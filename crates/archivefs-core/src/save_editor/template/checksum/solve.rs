//! Checksums with a constant of the game's own: a sum that starts from (or
//! must add up to) any value, an exclusive-or that starts from one, and CRCs
//! with any starting value and final flip.
//!
//! The constant is not guessed: two copies whose checksum differs are
//! compared, and the constant cancels out of the difference. For sums the
//! difference of two copies' sums is the sum of their differences; for
//! exclusive-ors and CRCs (both linear over bits) the exclusive-or of two
//! copies' values is the plain CRC, started from zero, of the bytes' own
//! exclusive-or. CRC RevEng finds unknown CRC parameters the same way. Every
//! start (or end) of a range is then one lookup in a table of running
//! values, as for the plain sums, and the constant follows from one copy.
//!
//! Working the constant out uses up one copy's worth of evidence, so these
//! rules need more copies (or more slots) agreeing before they are offered.
//!
//! Save slots share one rule and one constant. The file is therefore also
//! searched folded at each likely slot distance: every slot of every copy
//! becomes one sample of a single slot, so slots that each changed only
//! once still add up to enough evidence, and a rule is only kept if one
//! constant fits them all.

use super::{
    Algorithm, ByteOrder, ENCLOSING_WINDOW, Finish, FoundChecksum, Hit, MIN_COVERED, Span,
    TemplateChecksum, Totals, found, holds_data, shape, word,
};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

/// Longest range followed byte by byte from a place (a CRC after it).
const MAX_FOLLOW: usize = 64 * 1024;
/// Bytes of CRC work allowed for following ranges, over the whole search.
pub(super) const FOLLOW_BUDGET: usize = 96 * 1024 * 1024;
/// Hit groups checked against every copy, per place and form.
const MAX_GROUPS: usize = 16;
/// Bytes around a place that must not be one repeated value for a copy to
/// count as using it.
const AROUND: usize = 16;
/// How far a covered range may end before its checksum, or start after it
/// (other header fields between, as in many games).
const HEADER: usize = 32;

/// The CRC families searched, each by one plain (zero-start) member, with
/// the named variants a found rule may turn out to be.
pub(super) const CRC_FAMILIES: [(Algorithm, u64, u32, bool, &[Algorithm]); 7] = [
    (
        Algorithm::Crc16Xmodem,
        0x1021,
        16,
        false,
        &[Algorithm::Crc16Ccitt, Algorithm::Crc16Xmodem],
    ),
    (
        Algorithm::Crc16Kermit,
        0x1021,
        16,
        true,
        &[Algorithm::Crc16X25, Algorithm::Crc16Kermit],
    ),
    (
        Algorithm::Crc16Arc,
        0x8005,
        16,
        true,
        &[Algorithm::Crc16Arc, Algorithm::Crc16Modbus],
    ),
    (
        Algorithm::Crc16Umts,
        0x8005,
        16,
        false,
        &[Algorithm::Crc16Umts],
    ),
    (Algorithm::Crc32, 0x04C1_1DB7, 32, true, &[Algorithm::Crc32]),
    (
        Algorithm::Crc32Bzip2,
        0x04C1_1DB7,
        32,
        false,
        &[Algorithm::Crc32Bzip2],
    ),
    (
        Algorithm::Crc32c,
        0x1EDC_6F41,
        32,
        true,
        &[Algorithm::Crc32c],
    ),
];

/// The sums and exclusive-ors searched with a constant.
/// (A 32-bit sum of bytes is left out: next to a 16-bit checksum and two
/// unchanged bytes it would fit as well, with a constant, and it is rare.)
pub(super) const SOLVED_SUMS: [Algorithm; 5] = [
    Algorithm::Sum16,
    Algorithm::Words16,
    Algorithm::Words32,
    Algorithm::Xor16,
    Algorithm::Xor32,
];

/// Polynomial arithmetic of one CRC, unreflected, started from zero.
struct Lin {
    poly: u64,
    width: u32,
    reflected: bool,
    mask: u64,
    table: Vec<u64>,
}

impl Lin {
    fn new(poly: u64, width: u32, reflected: bool) -> Self {
        let mask = (1u64 << width) - 1;
        let top = 1u64 << (width - 1);
        let table = (0..256u64)
            .map(|i| {
                let mut r = i << (width - 8);
                for _ in 0..8 {
                    r = if r & top != 0 {
                        ((r << 1) ^ poly) & mask
                    } else {
                        (r << 1) & mask
                    };
                }
                r
            })
            .collect();
        Lin {
            poly,
            width,
            reflected,
            mask,
            table,
        }
    }

    fn feed(&self, r: u64, byte: u8) -> u64 {
        let byte = if self.reflected {
            byte.reverse_bits()
        } else {
            byte
        };
        let index = ((r >> (self.width - 8)) as u8 ^ byte) as usize;
        ((r << 8) & self.mask) ^ self.table[index]
    }

    fn times_x(&self, r: u64) -> u64 {
        let carry = r >> (self.width - 1) & 1;
        let r = (r << 1) & self.mask;
        if carry == 1 { r ^ self.poly } else { r }
    }

    /// `a` times `b`, modulo the polynomial.
    fn mul(&self, a: u64, b: u64) -> u64 {
        let mut out = 0;
        for bit in (0..self.width).rev() {
            out = self.times_x(out);
            if b >> bit & 1 == 1 {
                out ^= a;
            }
        }
        out
    }

    /// A stored value in the unreflected form the arithmetic uses.
    fn plain(&self, value: u64) -> u64 {
        if self.reflected {
            value.reverse_bits() >> (64 - self.width)
        } else {
            value
        }
    }
}

/// What the whole search shares: which bytes differ between the copies.
pub(super) struct Shared<'a> {
    copies: &'a [&'a [u8]],
    /// Folded: the samples are `slots` runs of `per` copies, slot by slot.
    slots: usize,
    per: usize,
    /// Positions (before each byte) of bytes differing in some copy, as a
    /// running count.
    differing: Vec<u32>,
    /// How many bytes each two copies differ in.
    apart: Vec<usize>,
    ranked: std::cell::OnceCell<Vec<(usize, usize)>>,
    pub(super) follow_budget: usize,
    pub(super) follow_cut: bool,
    /// Set from another thread to stop the search early.
    pub(super) stop: &'a AtomicBool,
}

impl<'a> Shared<'a> {
    pub(super) fn new(copies: &'a [&'a [u8]], stop: &'a AtomicBool) -> Self {
        let mut differing = Vec::with_capacity(copies[0].len() + 1);
        differing.push(0);
        for i in 0..copies[0].len() {
            let differs = copies[1..].iter().any(|c| c[i] != copies[0][i]);
            differing.push(differing[i] + u32::from(differs));
        }
        let n = copies.len();
        let mut apart = vec![0usize; n * n];
        for a in 0..n {
            for b in a + 1..n {
                let count = copies[a]
                    .iter()
                    .zip(copies[b].iter())
                    .filter(|(x, y)| x != y)
                    .count();
                apart[a * n + b] = count;
                apart[b * n + a] = count;
            }
        }
        Shared {
            copies,
            apart,
            ranked: std::cell::OnceCell::new(),
            slots: 1,
            per: copies.len(),
            differing,
            follow_budget: FOLLOW_BUDGET,
            follow_cut: false,
            stop,
        }
    }

    /// Of sorted positions `step` apart, only those a copy can tell from
    /// their neighbours: the ends of each run, and the positions either side
    /// of a byte some copy changes. Positions in between describe the same
    /// rule (an edge in unchanged bytes), so the search need not visit them.
    fn edges_only(&self, list: Vec<usize>, step: usize) -> Vec<usize> {
        let n = list.len();
        (0..n)
            .filter(|&i| {
                let p = list[i];
                let starts = i == 0 || list[i - 1] + step != p || !self.same_between(p - step, p);
                let ends = i + 1 == n || list[i + 1] != p + step || !self.same_between(p, p + step);
                starts || ends
            })
            .map(|i| list[i])
            .collect()
    }

    /// Every two copies, those telling range edges apart best first: two
    /// slots before two copies of one slot, then the most bytes differing.
    fn ranked(&self) -> &[(usize, usize)] {
        self.ranked.get_or_init(|| {
            let n = self.copies.len();
            let mut pairs: Vec<(usize, usize)> = (0..n)
                .flat_map(|a| (a + 1..n).map(move |b| (a, b)))
                .collect();
            let slot = |i: usize| i / self.per;
            pairs.sort_by_key(|&(a, b)| {
                (
                    std::cmp::Reverse((slot(a) != slot(b), self.apart[a * n + b])),
                    a,
                    b,
                )
            });
            pairs
        })
    }

    /// No copy differs anywhere between the two positions.
    fn same_between(&self, a: usize, b: usize) -> bool {
        let (a, b) = (a.min(b), a.max(b));
        self.differing[b] == self.differing[a]
    }

    /// The copies that seem to use the place (the bytes around it are not
    /// one repeated value), as (copy, stored value).
    fn users(&self, at: usize, width: usize, order: ByteOrder) -> Vec<(usize, u64)> {
        let size = self.copies[0].len();
        let window = at.saturating_sub(AROUND)..(at + width + AROUND).min(size);
        self.copies
            .iter()
            .enumerate()
            .filter(|(_, copy)| !uniform(&copy[window.clone()]))
            .map(|(index, copy)| (index, word(&copy[at..at + width], order)))
            .collect()
    }
}

fn uniform(bytes: &[u8]) -> bool {
    bytes.iter().all(|b| *b == bytes[0])
}

/// The covered bytes (less the gap) in `copy` are all one value: the copy
/// does not use this place, and shows nothing about it.
pub(super) fn unused(copy: &[u8], checksum: &TemplateChecksum) -> bool {
    let gap = checksum.gap.map(|g| g.start as usize..g.end as usize);
    let mut bytes = (checksum.start as usize..checksum.end as usize)
        .filter(|i| gap.as_ref().is_none_or(|g| !g.contains(i)))
        .map(|i| copy[i]);
    let Some(first) = bytes.next() else {
        return true;
    };
    bytes.all(|b| b == first)
}

/// Holds in every copy that uses it, and at least two use it. Folded, it
/// must hold in every copy of each slot from the first on, for at least two
/// slots in use; what follows the last slot that holds is not a slot.
fn fits(shared: &Shared, checksum: &TemplateChecksum) -> bool {
    held_slots(shared, checksum) >= 2
}

/// The slots (from the first) holding in every copy that uses them, as the
/// number of slots up to the last one some copy uses; unfolded, 2 for a
/// rule holding in at least two copies, else 0.
fn held_slots(shared: &Shared, checksum: &TemplateChecksum) -> usize {
    let mut users = 0;
    let mut used_slots = 0;
    let mut through = 0;
    'slots: for slot in 0..shared.slots {
        let mut used = false;
        for copy in &shared.copies[slot * shared.per..(slot + 1) * shared.per] {
            if unused(copy, checksum) {
                continue;
            }
            if !checksum.ok(copy) {
                if shared.slots == 1 {
                    return 0;
                }
                break 'slots;
            }
            used = true;
            users += 1;
        }
        if used {
            used_slots += 1;
            through = slot + 1;
        }
    }
    if shared.slots == 1 {
        return if users >= 2 { 2 } else { 0 };
    }
    if users >= 2 && used_slots >= 2 {
        through
    } else {
        0
    }
}

/// The pairs of copies compared at a place, each two that use it and store
/// different values there. Only where a pair differs can a range edge be
/// told apart (where they agree every edge fits both, and the true one may
/// be lost among them), so the pairs differing in the most bytes come first
/// (folded, two different slots before one); this does not depend on the
/// order the copies were given in. As a copy that only looks used (leftover
/// bytes in an empty slot) may be among those, the first copy using the
/// place is also compared with the next one, as given. Whatever any pair finds is
/// checked against every copy.
fn pairs(shared: &Shared, users: &[(usize, u64)]) -> Vec<(usize, usize, u64, u64)> {
    let mut value = vec![None; shared.copies.len()];
    for &(i, v) in users {
        value[i] = Some(v);
    }
    let usable = |&(a, b): &(usize, usize)| match (value[a], value[b]) {
        (Some(va), Some(vb)) if va != vb => Some((a, b, va, vb)),
        _ => None,
    };
    let ranked = shared.ranked();
    let mut out: Vec<(usize, usize, u64, u64)> =
        ranked.iter().filter_map(usable).take(PAIRS - 1).collect();
    // The first copy that uses the place, with the next one (in another
    // slot if it can be) that stores a different value.
    let slot = |i: usize| i / shared.per;
    if let Some(&(a, va)) = users.first()
        && let Some(&(b, vb)) = users
            .iter()
            .find(|(i, v)| *v != va && slot(*i) != slot(a))
            .or_else(|| users.iter().find(|(_, v)| *v != va))
        && !out.iter().any(|p| (p.0, p.1) == (a.min(b), a.max(b)))
    {
        out.push((a, b, va, vb));
    }
    out
}

/// Pairs of copies compared at each place.
const PAIRS: usize = 2;

/// Hits of one form at one place, as (covered, gap); the free edge is the
/// start for `before`, the end otherwise.
struct Hits {
    before: bool,
    list: Vec<Hit>,
}

/// Groups hits whose free edges no copy tells apart, widest first in each,
/// with the span the edge may lie in.
fn groups(shared: &Shared, hits: Hits) -> Vec<(Vec<Hit>, Option<Span>)> {
    let edge = |covered: &Range<usize>| {
        if hits.before {
            covered.start
        } else {
            covered.end
        }
    };
    let mut list = hits.list;
    list.sort_by_key(|(covered, _)| (covered.start, covered.end));
    let mut out: Vec<Vec<Hit>> = Vec::new();
    for hit in list {
        match out.last_mut() {
            Some(group)
                if {
                    let last = &group.last().unwrap().0;
                    let fixed_same = if hits.before {
                        last.end == hit.0.end
                    } else {
                        last.start == hit.0.start
                    };
                    fixed_same && shared.same_between(edge(last), edge(&hit.0))
                } =>
            {
                group.push(hit)
            }
            _ => out.push(vec![hit]),
        }
    }
    out.into_iter()
        .map(|mut group| {
            let edges: Vec<usize> = group.iter().map(|(c, _)| edge(c)).collect();
            let (lo, hi) = (*edges.iter().min().unwrap(), *edges.iter().max().unwrap());
            // Widest first.
            if hits.before {
                group.sort_by_key(|(c, _)| c.start);
            } else {
                group.sort_by_key(|(c, _)| std::cmp::Reverse(c.end));
            }
            let uncertain = (lo != hi).then_some(Span {
                start: lo as u64,
                end: hi as u64,
            });
            (group, uncertain)
        })
        .collect()
}

/// The finish a sum or exclusive-or needs for copy `a`, in its plainest
/// form.
fn sum_finish(algorithm: Algorithm, total: bool, stored: u64, value: u64) -> Finish {
    let mask = algorithm.mask();
    if algorithm.is_xor() {
        return match (stored ^ value) & mask {
            0 => Finish::None,
            k if k == mask => Finish::Invert,
            k => Finish::Xor(k),
        };
    }
    if total {
        match stored.wrapping_add(value) & mask {
            k if k == mask => Finish::Invert,
            k => Finish::Total(k),
        }
    } else {
        match stored.wrapping_sub(value) & mask {
            0 => Finish::None,
            k => Finish::Offset(k),
        }
    }
}

/// Turns grouped hits into checked candidates.
fn settle(
    shared: &Shared,
    at: usize,
    word_size: usize,
    hits: Hits,
    make: &dyn Fn(Range<usize>, Option<Range<usize>>) -> Option<TemplateChecksum>,
) -> Vec<FoundChecksum> {
    let copies = shared.copies;
    let mut out = Vec::new();
    for (group, uncertain) in groups(shared, hits).into_iter().take(MAX_GROUPS) {
        // Widest that holds in every copy; with an edge in unchanged bytes
        // any of the group would, so a few tries are enough.
        for (covered, gap) in group.into_iter().take(4) {
            let Some(checksum) = make(covered.clone(), gap.clone()) else {
                continue;
            };
            if checksum.check(copies[0].len() as u64).is_err() || !fits(shared, &checksum) {
                continue;
            }
            if !holds_data(copies, &covered, gap.as_ref(), word_size, &uncertain) {
                break;
            }
            let _ = at;
            out.push(found(checksum, false, uncertain));
            break;
        }
    }
    out
}

/// Sums and exclusive-ors with a constant, at the places given.
pub(super) fn find_sums(
    shared: &Shared,
    algorithm: Algorithm,
    order: ByteOrder,
    places: &[usize],
) -> Vec<FoundChecksum> {
    let copies = shared.copies;
    let size = copies[0].len();
    let word_size = algorithm.word();
    let width = algorithm.width();
    let mask = algorithm.mask();
    let xor = algorithm.is_xor();
    let end = size - size % word_size;
    let totals: Vec<Totals> = copies
        .iter()
        .map(|copy| Totals::new(copy, word_size, order))
        .collect();
    // Per compared pair: the running difference (or exclusive-or) of the two
    // copies, and where each value occurs.
    // Per (start, word size): the running totals, and where each occurs.
    type Table = (Vec<u64>, HashMap<u64, Vec<usize>>);
    let mut tables: HashMap<(usize, usize), Table> = HashMap::new();
    let mut out = Vec::new();
    for &at in places {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        if !at.is_multiple_of(word_size) || !(at + width).is_multiple_of(word_size) {
            continue;
        }
        let users = shared.users(at, width, order);
        for (a, b, va, vb) in pairs(shared, &users) {
            let (running, by_value) = tables.entry((a, b)).or_insert_with(|| {
                let running: Vec<u64> = if xor {
                    totals[a]
                        .mix
                        .iter()
                        .zip(&totals[b].mix)
                        .map(|(x, y)| (x ^ y) & mask)
                        .collect()
                } else {
                    totals[a]
                        .sum
                        .iter()
                        .zip(&totals[b].sum)
                        .map(|(x, y)| y.wrapping_sub(*x) & mask)
                        .collect()
                };
                let mut by_value: HashMap<u64, Vec<usize>> = HashMap::new();
                for (index, value) in running.iter().enumerate() {
                    by_value.entry(*value).or_default().push(index * word_size);
                }
                for list in by_value.values_mut() {
                    *list = shared.edges_only(std::mem::take(list), word_size);
                }
                (running, by_value)
            });
            let lookup = |value: u64| by_value.get(&(value & mask)).map_or(&[][..], Vec::as_slice);
            let at_value = |position: usize| running[position / word_size];
            let after = at + width;
            let place_value = if xor {
                at_value(after) ^ at_value(at)
            } else {
                at_value(after).wrapping_sub(at_value(at))
            };
            let kinds: &[bool] = if xor { &[false] } else { &[false, true] };
            for &total in kinds {
                // What the covered bytes' difference must come to.
                let need = if xor {
                    va ^ vb
                } else if total {
                    va.wrapping_sub(vb) & mask
                } else {
                    vb.wrapping_sub(va) & mask
                };
                let combine = |base: u64, more: u64| {
                    if xor {
                        (base ^ more) & mask
                    } else {
                        base.wrapping_add(more) & mask
                    }
                };
                let undo = |base: u64, more: u64| {
                    if xor {
                        (base ^ more) & mask
                    } else {
                        base.wrapping_sub(more) & mask
                    }
                };
                let make = |covered: Range<usize>, gap: Option<Range<usize>>| {
                    let plain = shape(algorithm, order, Finish::None, at, covered, gap);
                    let value = plain.expected(copies[a]);
                    let finish = sum_finish(algorithm, total, va, value);
                    Some(TemplateChecksum { finish, ..plain })
                };
                // Before: [s, e), ending at the place or a little before it.
                let earliest = at.saturating_sub(HEADER);
                for e in (earliest - earliest % word_size..=at)
                    .rev()
                    .step_by(word_size)
                {
                    if e < MIN_COVERED {
                        break;
                    }
                    let list = lookup(undo(at_value(e), need))
                        .iter()
                        .filter(|&&s| s + MIN_COVERED <= e)
                        .map(|&s| (s..e, None))
                        .collect();
                    let hits = Hits { before: true, list };
                    out.extend(settle(shared, at, word_size, hits, &make));
                }
                // After: [s, e), starting just after the place or a little later.
                for s in (after..=(after + HEADER).min(end)).step_by(word_size) {
                    if s + MIN_COVERED > end {
                        break;
                    }
                    let list = lookup(combine(at_value(s), need))
                        .iter()
                        .filter(|&&e| e >= s + MIN_COVERED)
                        .map(|&e| (s..e, None))
                        .collect();
                    let hits = Hits {
                        before: false,
                        list,
                    };
                    out.extend(settle(shared, at, word_size, hits, &make));
                }
                // Around, counting itself as zero.
                let lowest = at.saturating_sub(ENCLOSING_WINDOW);
                for s in (lowest - lowest % word_size..at).step_by(word_size) {
                    let target = combine(combine(at_value(s), place_value), need);
                    let list = lookup(target)
                        .iter()
                        .filter(|&&e| e > after && e - s >= MIN_COVERED + width)
                        .map(|&e| (s..e, Some(at..after)))
                        .collect();
                    out.extend(settle(
                        shared,
                        at,
                        word_size,
                        Hits {
                            before: false,
                            list,
                        },
                        &make,
                    ));
                }
            }
        }
    }
    out
}

/// CRCs of one family with any starting value and final flip, at the
/// places given: ranges ending at the place (any start) and ranges starting
/// just after it (any end, up to a limit).
pub(super) fn find_crcs(
    shared: &mut Shared,
    family: (Algorithm, u64, u32, bool, &[Algorithm]),
    order: ByteOrder,
    places: &[usize],
) -> Vec<FoundChecksum> {
    let (base, poly, bits, reflected, named) = family;
    let lin = Lin::new(poly, bits, reflected);
    let copies = shared.copies;
    let size = copies[0].len();
    let width = base.width();
    let mask = base.mask();
    let x8 = lin.feed(1, 0);
    // Per compared pair: running plain CRC of the copies' exclusive-or, the
    // power of x^8 to the end of the file before each position, and each
    // running value carried to the end (so a range ending anywhere is one
    // lookup).
    struct Pair {
        running: Vec<u64>,
        to_end: Vec<u64>,
        by_value: HashMap<u64, Vec<usize>>,
    }
    let mut tables: HashMap<(usize, usize), Pair> = HashMap::new();
    let mut out = Vec::new();
    for &at in places {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let users = shared.users(at, width, order);
        for (a, b, va, vb) in pairs(shared, &users) {
            let table = tables.entry((a, b)).or_insert_with(|| {
                let mut running = Vec::with_capacity(size + 1);
                running.push(0u64);
                for i in 0..size {
                    let r = lin.feed(running[i], copies[a][i] ^ copies[b][i]);
                    running.push(r);
                }
                let mut to_end = vec![0u64; size + 1];
                let mut power = 1u64;
                for s in (0..=size).rev() {
                    to_end[s] = power;
                    power = lin.mul(power, x8);
                }
                let mut by_value: HashMap<u64, Vec<usize>> = HashMap::new();
                for s in 0..=size {
                    by_value
                        .entry(lin.mul(running[s], to_end[s]))
                        .or_default()
                        .push(s);
                }
                for list in by_value.values_mut() {
                    *list = shared.edges_only(std::mem::take(list), 1);
                }
                Pair {
                    running,
                    to_end,
                    by_value,
                }
            });
            let need = lin.plain(va ^ vb);
            let make = |covered: Range<usize>, _gap: Option<Range<usize>>| {
                // The named variant that fits copy `a` with no finish, or one
                // flipped by a constant.
                let mut best: Option<TemplateChecksum> = None;
                for &algorithm in named {
                    let plain = shape(algorithm, order, Finish::None, at, covered.clone(), None);
                    let k = (plain.expected(copies[a]) ^ va) & mask;
                    let finish = match k {
                        0 => Finish::None,
                        k if k == mask => Finish::Invert,
                        k => Finish::Xor(k),
                    };
                    let candidate = TemplateChecksum { finish, ..plain };
                    let plainer = |c: &TemplateChecksum| !c.finish.solved();
                    if best
                        .as_ref()
                        .is_none_or(|b| plainer(&candidate) && !plainer(b))
                    {
                        best = Some(candidate);
                    }
                }
                best
            };
            // Before: [s, e), ending at the place or a little before it.
            for e in (at.saturating_sub(HEADER)..=at).rev() {
                if e < MIN_COVERED {
                    break;
                }
                let key = lin.mul(table.running[e] ^ need, table.to_end[e]);
                let list = table
                    .by_value
                    .get(&key)
                    .map_or(&[][..], Vec::as_slice)
                    .iter()
                    .filter(|&&s| s + MIN_COVERED <= e)
                    .map(|&s| (s..e, None))
                    .collect();
                let hits = Hits { before: true, list };
                out.extend(settle(shared, at, 1, hits, &make));
            }
            // After: [at + width, e), followed byte by byte.
            let after = at + width;
            let last = size.min(after + MAX_FOLLOW);
            if after + MIN_COVERED <= size {
                if shared.follow_budget < last - after {
                    shared.follow_cut = true;
                } else {
                    shared.follow_budget -= last - after;
                    let mut r = 0u64;
                    let mut list = Vec::new();
                    let pairs = copies[a][after..last].iter().zip(&copies[b][after..last]);
                    for (e, (x, y)) in (after..last).zip(pairs) {
                        r = lin.feed(r, x ^ y);
                        if r == need && e + 1 >= after + MIN_COVERED {
                            list.push((after..e + 1, None));
                        }
                    }
                    out.extend(settle(
                        shared,
                        at,
                        1,
                        Hits {
                            before: false,
                            list,
                        },
                        &make,
                    ));
                }
            }
        }
    }
    out
}

/// Likely distances between save slots: how far apart places lie that
/// rules with a constant fit with the same layout around them (slots share
/// it; rules fitting by chance do not), most often first.
pub(super) fn strides(size: usize, loose: &[FoundChecksum]) -> Vec<usize> {
    type Layout = (Algorithm, ByteOrder, u8, i64, i64);
    let mut places: HashMap<Layout, Vec<usize>> = HashMap::new();
    for f in loose {
        let kind = match f.checksum.finish {
            Finish::Offset(_) => 0,
            Finish::Total(_) | Finish::Invert => 1,
            _ => 2,
        };
        let c = &f.checksum;
        let rel = |v: u64| v as i64 - c.at as i64;
        let at = c.at as usize;
        // Keyed by each edge, as one of them may lie in unchanged bytes.
        for edge in [(rel(c.start), i64::MIN), (i64::MIN, rel(c.end))] {
            let list = places
                .entry((c.algorithm, c.order, kind, edge.0, edge.1))
                .or_default();
            if !list.contains(&at) && list.len() < MAX_STRIDE_PLACES {
                list.push(at);
            }
        }
    }
    let mut count: HashMap<usize, usize> = HashMap::new();
    for list in places.values() {
        for (i, a) in list.iter().enumerate() {
            for b in &list[i + 1..] {
                let d = a.abs_diff(*b);
                if (MIN_STRIDE..=size / 2).contains(&d) {
                    *count.entry(d).or_default() += 1;
                }
            }
        }
    }
    let mut list: Vec<(usize, usize)> = count.into_iter().collect();
    list.sort_by_key(|(d, n)| (std::cmp::Reverse(*n), *d));
    list.into_iter().take(MAX_STRIDES).map(|(d, _)| d).collect()
}

/// Shortest slot distance tried folded.
const MIN_STRIDE: usize = 32;
/// Slot distances tried folded.
const MAX_STRIDES: usize = 4;
/// Places per kind of rule looked at for slot distances.
const MAX_STRIDE_PLACES: usize = 256;
/// Most slots folded together.
const MAX_SLOTS: usize = 16;

/// Rules with a constant found with the file folded at `stride`: each
/// returned once per slot in use, with one constant, so they are grouped
/// into one repeated rule like any other.
pub(super) fn find_folded(
    copies: &[&[u8]],
    stride: usize,
    changed: &dyn Fn(usize, usize) -> Vec<usize>,
    skip: &dyn Fn(usize) -> bool,
    budget: &mut usize,
    cut: &mut bool,
    stop: &AtomicBool,
) -> Vec<FoundChecksum> {
    let size = copies[0].len();
    let Some(first) = (0..size).find(|&i| copies.iter().any(|c| c[i] != copies[0][i])) else {
        return Vec::new();
    };
    // As many slots as follow the first change with room for a whole one
    // (the first slot starts at or before it).
    let slots = ((size - first) / stride).min(MAX_SLOTS);
    if slots < 2 {
        return Vec::new();
    }
    let len = size - (slots - 1) * stride;
    let samples: Vec<&[u8]> = (0..slots)
        .flat_map(|slot| {
            copies
                .iter()
                .map(move |c| &c[slot * stride..slot * stride + len])
        })
        .collect();
    let mut shared = Shared::new(&samples, stop);
    shared.slots = slots;
    shared.per = copies.len();
    shared.follow_budget = *budget;
    // A place in any slot, seen from the first.
    let places = |width: usize, step: usize| -> Vec<usize> {
        let mut out: Vec<usize> = changed(width, step)
            .into_iter()
            .flat_map(|q| (0..slots).filter_map(move |k| q.checked_sub(k * stride)))
            .filter(|&p| p + width <= len && p % step == 0 && !skip(p))
            .collect();
        out.sort_unstable();
        out.dedup();
        out.truncate(super::MAX_PLACES);
        out
    };
    let mut found = Vec::new();
    for algorithm in SOLVED_SUMS {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            if algorithm.word() == 1 && order == ByteOrder::Big {
                continue;
            }
            let at = places(algorithm.width(), algorithm.word());
            found.extend(find_sums(&shared, algorithm, order, &at));
        }
    }
    for family in CRC_FAMILIES {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let at = places(family.0.width(), 1);
            found.extend(find_crcs(&mut shared, family, order, &at));
        }
    }
    *budget = shared.follow_budget;
    *cut |= shared.follow_cut;
    // One per slot in use, placed in the file, if the slots that hold show
    // enough different values to rule out chance.
    let mut out = Vec::new();
    for f in found {
        let held = held_slots(&shared, &f.checksum);
        let mut values = Vec::new();
        for sample in &shared.copies[..held * shared.per] {
            if !unused(sample, &f.checksum) {
                let value = f.checksum.stored(sample);
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
        if !super::enough_evidence(&f.checksum, values.len()) {
            continue;
        }
        for slot in 0..held {
            let by = (slot * stride) as u64;
            let mut moved = f.clone();
            let c = &mut moved.checksum;
            c.at += by;
            c.start += by;
            c.end += by;
            c.gap = c.gap.map(|g| Span {
                start: g.start + by,
                end: g.end + by,
            });
            moved.uncertain = moved.uncertain.map(|u| Span {
                start: u.start + by,
                end: u.end + by,
            });
            let used = copies.iter().any(|copy| !unused(copy, c));
            if used && copies.iter().all(|copy| unused(copy, c) || c.ok(copy)) {
                out.push(moved);
            }
        }
    }
    out
}
