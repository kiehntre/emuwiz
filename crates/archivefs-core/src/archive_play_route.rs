//! How a game inside an archive is best played, decided from the archive's
//! headers alone, and the readers that make "each source byte is fetched at
//! most once" true.
//!
//! Why this exists: Ratarmount 1.3 reads ZIP members through Python's
//! `zipfile`. Its saved index holds the file list only, so a backward seek
//! inside a member starts again at the member's beginning: decompressing
//! again for a compressed member, and plainly re-reading for an uncompressed
//! one. On a local disk that is a pause; on remote-backed storage it is the
//! same data downloaded again. No saved index changes that. What does is
//! choosing, per game, a route whose cost is known before any game data is
//! read:
//!
//! - a container the emulator itself reads block by block (CHD, CSO, RVZ...)
//!   is opened where it is;
//! - an uncompressed member is a plain byte range of the archive
//!   ([`StoredWindow`]): any seek costs nothing;
//! - a compressed member is decoded forwards once and what was decoded is
//!   kept ([`OnceCache`]), so going back never touches the source again;
//! - what fits the memory budget can be read once whole; the rest is
//!   prepared once.
//!
//! Only the choice ([`plan_member`], [`plan_set`]) and the two readers are
//! here, with [`CountedSource`] to prove what they read. Presenting a reader
//! to an emulator as a file needs a mount backend that does not exist yet
//! (see [`Backends`]); until one does, the planner never picks those routes.

use crate::dat::archive::zip_preflight::ZipPreflightInfo;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

const MIB: u64 = 1024 * 1024;

/// What the headers say about one member, before any of it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberCost {
    /// Its size as the game sees it.
    pub size: u64,
    /// Its size inside the archive.
    pub packed: u64,
    /// Kept without compression: a plain byte range of the archive.
    pub stored: bool,
    /// Source bytes that must be read and decoded before its first byte (a
    /// solid archive's earlier members). Zero in a ZIP.
    pub solid_before: u64,
}

/// Which routes this machine can serve as a file an emulator opens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Backends {
    /// A mount that shows an uncompressed member as a byte range.
    pub stored_window: bool,
    /// A mount that keeps what it has decoded (each byte fetched once).
    pub lazy_cache: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// The most that is read whole into memory for one game.
    pub memory: u64,
    /// The most a kept-while-playing cache may grow to for one game.
    pub cache: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            memory: 64 * MIB,
            cache: 1024 * MIB,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayRoute {
    /// The emulator opens the file where it is and reads it block by block.
    NativeContainer,
    /// An uncompressed member shown as a byte range: any seek is free.
    StoredWindow,
    /// Decoded forwards on demand and kept until the game is quit.
    LazyCache,
    /// Read whole, once, into memory.
    MemoryStage,
    /// A verified prepared copy is made once and reused.
    Prepare,
}

/// The chosen route and what it costs, all known before any game data is
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutePlan {
    pub route: PlayRoute,
    /// The most source bytes the route fetches in one session. Each is
    /// fetched at most once, whatever the game seeks to.
    pub source_bytes_at_most: u64,
    /// Bytes fetched before the game can start at all.
    pub before_start: u64,
    /// Memory or disk held while playing (or, for Prepare, until evicted).
    pub held_locally: u64,
}

impl RoutePlan {
    /// One plain line for the person.
    pub fn label(&self) -> String {
        let size = |bytes: u64| {
            if bytes >= 1024 * MIB {
                format!("{:.1} GiB", bytes as f64 / (1024 * MIB) as f64)
            } else {
                format!("{} MiB", bytes.div_ceil(MIB).max(1))
            }
        };
        match self.route {
            PlayRoute::NativeContainer | PlayRoute::StoredWindow => {
                "Plays straight from where it is kept".into()
            }
            PlayRoute::LazyCache => format!(
                "Plays straight from its archive, keeping up to {} while you play",
                size(self.held_locally)
            ),
            PlayRoute::MemoryStage => {
                format!("Reads {} into memory once", size(self.before_start))
            }
            PlayRoute::Prepare => format!("Prepares {} once", size(self.held_locally)),
        }
    }
}

/// Disc and game containers emulators read block by block themselves, by
/// name only. Such a file needs no archive route at all.
pub fn is_native_seekable_container(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["chd", "cso", "zso", "rvz", "wia", "gcz", "wua", "z3ds"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// The route for one member.
pub fn plan_member(member: MemberCost, budget: Budget, backends: Backends) -> RoutePlan {
    plan_set(&[member], budget, backends)
}

/// The route for members that are played together (a disc's sheet and
/// tracks): one route for the set, costed over all of it.
pub fn plan_set(members: &[MemberCost], budget: Budget, backends: Backends) -> RoutePlan {
    let total = |of: fn(&MemberCost) -> u64| members.iter().map(of).fold(0u64, u64::saturating_add);
    let (size, packed) = (
        total(|m: &MemberCost| m.size),
        total(|m: &MemberCost| m.packed),
    );
    // Members of one solid block share what comes before them.
    let before = members.iter().map(|m| m.solid_before).max().unwrap_or(0);
    let fetched = packed.saturating_add(before);
    let plan = |route, before_start, held_locally| RoutePlan {
        route,
        source_bytes_at_most: fetched,
        before_start,
        held_locally,
    };
    if backends.stored_window && before == 0 && members.iter().all(|m| m.stored) {
        return RoutePlan {
            source_bytes_at_most: size,
            ..plan(PlayRoute::StoredWindow, 0, 0)
        };
    }
    if fetched.max(size) <= budget.memory {
        return plan(PlayRoute::MemoryStage, fetched, size);
    }
    if backends.lazy_cache && before == 0 && size <= budget.cache {
        return plan(PlayRoute::LazyCache, 0, size);
    }
    plan(PlayRoute::Prepare, fetched, size)
}

/// What a ZIP's own directory says about each file in it. The directory is
/// all that was read to know it.
pub fn zip_member_costs(info: &ZipPreflightInfo) -> Vec<MemberCost> {
    info.entries
        .iter()
        .filter(|entry| !entry.is_directory)
        .map(|entry| MemberCost {
            size: entry.logical_size,
            packed: entry.compressed_size,
            stored: entry.method == 0,
            solid_before: 0,
        })
        .collect()
}

/// A source that counts what is read from it: how many bytes, and how many
/// of those had been read before. The proof behind "fetched once".
#[derive(Debug)]
pub struct CountedSource<R> {
    inner: R,
    at: u64,
    fetched: u64,
    refetched: u64,
    /// What has been read, as sorted ranges that neither touch nor overlap.
    seen: Vec<Range<u64>>,
}

impl<R> CountedSource<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            at: 0,
            fetched: 0,
            refetched: 0,
            seen: Vec::new(),
        }
    }

    /// Every byte read, counting a byte again each time it was read again.
    pub fn fetched(&self) -> u64 {
        self.fetched
    }

    /// Bytes read that had already been read before.
    pub fn refetched(&self) -> u64 {
        self.refetched
    }

    /// How many distinct bytes inside `range` were ever read.
    pub fn seen_within(&self, range: Range<u64>) -> u64 {
        self.seen
            .iter()
            .map(|seen| {
                seen.end
                    .min(range.end)
                    .saturating_sub(seen.start.max(range.start))
            })
            .sum()
    }

    fn note(&mut self, read: Range<u64>) {
        if read.is_empty() {
            return;
        }
        self.fetched += read.end - read.start;
        self.refetched += self.seen_within(read.clone());
        let mut merged = read;
        self.seen.retain(|seen| {
            let apart = seen.end < merged.start || seen.start > merged.end;
            if !apart {
                merged = seen.start.min(merged.start)..seen.end.max(merged.end);
            }
            apart
        });
        let place = self.seen.partition_point(|seen| seen.start < merged.start);
        self.seen.insert(place, merged);
    }
}

impl<R: Read> Read for CountedSource<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.note(self.at..self.at + count as u64);
        self.at += count as u64;
        Ok(count)
    }
}

impl<R: Seek> Seek for CountedSource<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = self.inner.seek(to)?;
        Ok(self.at)
    }
}

fn seek_within(len: u64, at: u64, to: SeekFrom) -> io::Result<u64> {
    let target = match to {
        SeekFrom::Start(offset) => Some(offset),
        SeekFrom::End(offset) => len.checked_add_signed(offset),
        SeekFrom::Current(offset) => at.checked_add_signed(offset),
    };
    target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))
}

/// An uncompressed archive member as a file of its own: the byte range
/// `start..start + len` of the archive. A read of the member is the same
/// read of the archive, so a seek costs nothing in either direction.
#[derive(Debug)]
pub struct StoredWindow<R> {
    inner: R,
    start: u64,
    len: u64,
    at: u64,
}

impl<R: Read + Seek> StoredWindow<R> {
    pub fn new(inner: R, range: Range<u64>) -> Self {
        Self {
            inner,
            start: range.start,
            len: range.end.saturating_sub(range.start),
            at: 0,
        }
    }

    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read + Seek> Read for StoredWindow<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.at);
        let want = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        if want == 0 {
            return Ok(0);
        }
        self.inner.seek(SeekFrom::Start(self.start + self.at))?;
        let count = self.inner.read(&mut buffer[..want])?;
        self.at += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for StoredWindow<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = seek_within(self.len, self.at, to)?;
        Ok(self.at)
    }
}

/// A forward-only decoder (a compressed member being unpacked) as a file
/// that can be read anywhere. It decodes forwards only as far as a read
/// needs and keeps what it decoded, so going back is served from what is
/// kept and the source is never read twice. What is kept is bounded by
/// `budget`: a read past it is refused, never silently unbounded.
#[derive(Debug)]
pub struct OnceCache<D> {
    decoder: D,
    kept: Vec<u8>,
    len: u64,
    at: u64,
    budget: u64,
    ended: bool,
}

impl<D: Read> OnceCache<D> {
    /// `len` is the member's size as its archive's directory gives it.
    pub fn new(decoder: D, len: u64, budget: u64) -> Self {
        Self {
            decoder,
            kept: Vec::new(),
            len,
            at: 0,
            budget,
            ended: false,
        }
    }

    /// How much has been decoded and is kept.
    pub fn kept(&self) -> u64 {
        self.kept.len() as u64
    }

    pub fn into_inner(self) -> D {
        self.decoder
    }

    /// Decodes forwards until `upto` bytes are kept, or the member ends.
    fn decode_to(&mut self, upto: u64) -> io::Result<()> {
        if upto > self.budget {
            return Err(io::Error::other(
                "reading this far would keep more than the cache budget",
            ));
        }
        let mut block = [0u8; 64 * 1024];
        while !self.ended && self.kept() < upto {
            let want = block
                .len()
                .min(usize::try_from(upto - self.kept()).unwrap_or(usize::MAX));
            match self.decoder.read(&mut block[..want])? {
                0 => self.ended = true,
                count => self.kept.extend_from_slice(&block[..count]),
            }
        }
        Ok(())
    }
}

impl<D: Read> Read for OnceCache<D> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let end = self.len.min(self.at.saturating_add(buffer.len() as u64));
        if end <= self.at {
            return Ok(0);
        }
        self.decode_to(end)?;
        let from = usize::try_from(self.at).unwrap_or(usize::MAX);
        let have = &self.kept[from.min(self.kept.len())..];
        let count = have.len().min((end - self.at) as usize);
        buffer[..count].copy_from_slice(&have[..count]);
        self.at += count as u64;
        Ok(count)
    }
}

impl<D: Read> Seek for OnceCache<D> {
    /// Moves only; nothing is decoded until the next read.
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = seek_within(self.len, self.at, to)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::archive::limits::ArchiveLimits;
    use crate::dat::archive::zip_preflight::preflight_zip;
    use std::io::{Cursor, Write};
    use std::sync::atomic::AtomicBool;

    const SECTOR: usize = 2352;

    /// Bytes that barely compress and differ everywhere.
    fn noise(len: usize, mut state: u32) -> Vec<u8> {
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect()
    }

    /// A track that compresses well, with every sector different.
    fn track(sectors: usize) -> Vec<u8> {
        (0..sectors)
            .flat_map(|sector| {
                let mut bytes = vec![(sector % 251) as u8; SECTOR];
                bytes[..8].copy_from_slice(&(sector as u64).to_le_bytes());
                bytes
            })
            .collect()
    }

    /// A disc ZIP: sheet, one uncompressed track and one compressed track.
    fn disc_zip(stored: &[u8], packed: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = |method| zip::write::SimpleFileOptions::default().compression_method(method);
        for (name, bytes, method) in [
            (
                "d.cue",
                b"FILE \"a.bin\" BINARY\n".as_slice(),
                zip::CompressionMethod::Stored,
            ),
            ("a.bin", stored, zip::CompressionMethod::Stored),
            ("b.bin", packed, zip::CompressionMethod::Deflated),
        ] {
            writer.start_file(name, options(method)).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn listed(source: &mut CountedSource<Cursor<Vec<u8>>>) -> ZipPreflightInfo {
        let len = source.inner.get_ref().len() as u64;
        preflight_zip(
            source,
            len,
            &ArchiveLimits::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    /// Sector numbers a disc game might ask for: forwards, far back, to the
    /// end, back again, and the same place twice.
    fn jumps(sectors: usize) -> Vec<usize> {
        let last = sectors - 1;
        vec![0, 16, last, 1, last / 2, 17, last - 1, 2, last / 2, last, 0]
    }

    #[test]
    fn the_route_is_known_from_the_end_of_the_archive_alone() {
        let zip = disc_zip(&noise(3000 * SECTOR, 7), &track(400));
        let size = zip.len() as u64;
        let mut source = CountedSource::new(Cursor::new(zip));
        let info = listed(&mut source);
        let costs = zip_member_costs(&info);
        assert_eq!(costs.len(), 3);
        assert!(costs[1].stored && costs[1].size == costs[1].packed);
        assert!(!costs[2].stored && costs[2].packed < costs[2].size);
        // Listing reads the archive's last 64 KiB (where a ZIP keeps its
        // directory, wherever that starts) and each file's short header:
        // a fixed small cost however large the archive is.
        assert!(source.fetched() < 80 * 1024, "{}", source.fetched());
        assert!(source.fetched() < size / 50);
        // Game data is only ever touched where it lies in that last 64 KiB.
        let data: u64 = info
            .entries
            .iter()
            .map(|entry| source.seen_within(entry.data_start..entry.data_end))
            .sum();
        assert!(data <= 65_557, "{data}");
        assert_eq!(
            source.seen_within(info.entries[0].data_start..info.entries[0].data_end),
            0
        );
        // The directory entries are read a second time out of that tail.
        assert!(source.refetched() < 4096, "{}", source.refetched());
    }

    #[test]
    fn an_uncompressed_member_read_as_a_window_costs_exactly_what_is_asked_for() {
        let data = noise(300 * SECTOR, 7);
        let zip = disc_zip(&data, &track(4));
        let info = listed(&mut CountedSource::new(Cursor::new(zip.clone())));
        let entry = &info.entries[1];
        // Counted from here: the reads of the member alone.
        let source = CountedSource::new(Cursor::new(zip));
        let mut window = StoredWindow::new(source, entry.data_start..entry.data_end);
        let mut asked = 0u64;
        let mut places = std::collections::BTreeSet::new();
        for sector in jumps(300) {
            let mut got = [0u8; SECTOR];
            window
                .seek(SeekFrom::Start((sector * SECTOR) as u64))
                .unwrap();
            window.read_exact(&mut got).unwrap();
            assert_eq!(got, data[sector * SECTOR..][..SECTOR]);
            asked += SECTOR as u64;
            places.insert(sector);
        }
        // The window ends where the member ends.
        assert_eq!(window.seek(SeekFrom::End(0)).unwrap(), data.len() as u64);
        assert_eq!(window.read(&mut [0u8; 16]).unwrap(), 0);
        assert!(
            window
                .seek(SeekFrom::Current(-(data.len() as i64) - 1))
                .is_err()
        );
        let source = window.into_inner();
        // Backwards or forwards, every read of the member was that one read
        // of the archive and nothing else: no read-through, no re-read.
        assert_eq!(source.fetched(), asked);
        let distinct = (places.len() * SECTOR) as u64;
        assert_eq!(
            source.seen_within(entry.data_start..entry.data_end),
            distinct
        );
        // Only what the game itself asked for twice was fetched twice.
        assert_eq!(source.refetched(), asked - distinct);
    }

    #[test]
    fn a_compressed_member_is_fetched_once_however_the_game_seeks() {
        let data = track(400);
        let zip = disc_zip(&noise(SECTOR, 3), &data);
        let info = listed(&mut CountedSource::new(Cursor::new(zip.clone())));
        let entry = info.entries[2].clone();
        let source = CountedSource::new(Cursor::new(zip));
        let packed = StoredWindow::new(source, entry.data_start..entry.data_end);
        let decoder = flate2::read::DeflateDecoder::new(packed);
        let mut member = OnceCache::new(decoder, entry.logical_size, u64::MAX);
        // Nothing is decoded by opening or by seeking.
        member.seek(SeekFrom::End(-(SECTOR as i64))).unwrap();
        member.seek(SeekFrom::Start(0)).unwrap();
        assert_eq!(member.kept(), 0);
        for sector in jumps(400) {
            let mut got = [0u8; SECTOR];
            member
                .seek(SeekFrom::Start((sector * SECTOR) as u64))
                .unwrap();
            member.read_exact(&mut got).unwrap();
            assert_eq!(got, data[sector * SECTOR..][..SECTOR], "sector {sector}");
        }
        assert_eq!(member.kept(), data.len() as u64);
        member.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(member.read(&mut [0u8; 16]).unwrap(), 0);
        let source = member.into_inner().into_inner().into_inner();
        // Six jumps backwards, some from the very end to the start: the
        // source was read once, front to back, and never again. Read the
        // way `zipfile` reads it, each of those jumps starts over.
        assert_eq!(source.refetched(), 0);
        let fetched = source.fetched();
        assert!(fetched <= entry.compressed_size, "{fetched}");
        assert_eq!(
            source.seen_within(entry.data_start..entry.data_end),
            fetched
        );
    }

    #[test]
    fn only_what_a_read_needs_is_decoded_and_the_budget_is_never_passed() {
        // Barely compressible, so what is read from the source tracks what
        // is decoded.
        let data = noise(400 * SECTOR, 11);
        let zip = disc_zip(&noise(SECTOR, 3), &data);
        let info = listed(&mut CountedSource::new(Cursor::new(zip.clone())));
        let entry = info.entries[2].clone();
        let source = CountedSource::new(Cursor::new(zip));
        let packed = StoredWindow::new(source, entry.data_start..entry.data_end);
        let budget = (100 * SECTOR) as u64;
        let mut member = OnceCache::new(
            flate2::read::DeflateDecoder::new(packed),
            entry.logical_size,
            budget,
        );
        let mut got = [0u8; SECTOR];
        member.seek(SeekFrom::Start((40 * SECTOR) as u64)).unwrap();
        member.read_exact(&mut got).unwrap();
        assert_eq!(got, data[40 * SECTOR..][..SECTOR]);
        // Kept: up to the end of that read, no further.
        assert_eq!(member.kept(), (41 * SECTOR) as u64);
        // Past the budget is refused, and what is kept still reads.
        member.seek(SeekFrom::Start((200 * SECTOR) as u64)).unwrap();
        assert!(member.read(&mut got).is_err());
        assert!(member.kept() <= budget);
        member.seek(SeekFrom::Start(0)).unwrap();
        member.read_exact(&mut got).unwrap();
        assert_eq!(got, data[..SECTOR]);
        let source = member.into_inner().into_inner().into_inner();
        // A tenth of the track was wanted: about that much of the source
        // was read (and one read-ahead block), nowhere near all of it.
        assert!(
            source.fetched() < entry.compressed_size / 4,
            "{}",
            source.fetched()
        );
        assert_eq!(source.refetched(), 0);
    }

    #[test]
    fn the_route_follows_what_the_headers_say_and_what_this_machine_can_serve() {
        let member = |size: u64, stored: bool, solid_before: u64| MemberCost {
            size,
            packed: if stored { size } else { size / 2 },
            stored,
            solid_before,
        };
        let budget = Budget::default();
        let all = Backends {
            stored_window: true,
            lazy_cache: true,
        };
        let route = |m, backends| plan_member(m, budget, backends).route;
        // With every backend: uncompressed is a window whatever its size...
        let big_stored = member(600 * MIB, true, 0);
        assert_eq!(route(big_stored, all), PlayRoute::StoredWindow);
        let plan = plan_member(big_stored, budget, all);
        assert_eq!((plan.before_start, plan.held_locally), (0, 0));
        assert_eq!(plan.label(), "Plays straight from where it is kept");
        // ... small things are read once whole, large compressed ones are
        // decoded as played and kept, and what is too large is prepared.
        assert_eq!(
            route(member(8 * MIB, false, 0), all),
            PlayRoute::MemoryStage
        );
        let big_packed = member(600 * MIB, false, 0);
        let plan = plan_member(big_packed, budget, all);
        assert_eq!(plan.route, PlayRoute::LazyCache);
        assert_eq!(plan.source_bytes_at_most, 300 * MIB);
        assert_eq!(plan.before_start, 0);
        assert!(plan.label().contains("keeping up to 600 MiB"));
        assert_eq!(route(member(4096 * MIB, false, 0), all), PlayRoute::Prepare);
        // A late member of a solid archive costs everything before it.
        let solid = plan_member(member(600 * MIB, false, 900 * MIB), budget, all);
        assert_eq!(solid.route, PlayRoute::Prepare);
        assert_eq!(solid.before_start, 1200 * MIB);
        assert_eq!(solid.label(), "Prepares 600 MiB once");
        let small_solid = plan_member(member(2 * MIB, false, 20 * MIB), budget, all);
        assert_eq!(small_solid.route, PlayRoute::MemoryStage);
        assert_eq!(small_solid.label(), "Reads 21 MiB into memory once");

        // Today no such backend exists: nothing is promised that cannot be
        // served, and the cost is still said honestly.
        let none = Backends::default();
        assert_eq!(route(big_stored, none), PlayRoute::Prepare);
        assert_eq!(route(big_packed, none), PlayRoute::Prepare);
        assert_eq!(
            route(member(8 * MIB, true, 0), none),
            PlayRoute::MemoryStage
        );
        assert_eq!(
            plan_member(member(2048 * MIB, true, 0), budget, none).label(),
            "Prepares 2.0 GiB once"
        );

        // A disc is one decision over its sheet and all its tracks.
        let disc = [
            member(1024, true, 0),
            member(40 * MIB, true, 0),
            member(40 * MIB, false, 0),
        ];
        assert_eq!(plan_set(&disc, budget, none).route, PlayRoute::Prepare);
        assert_eq!(plan_set(&disc, budget, all).route, PlayRoute::LazyCache);
        assert_eq!(
            plan_set(&disc[..2], budget, all).route,
            PlayRoute::StoredWindow
        );
        assert_eq!(
            plan_set(&disc[..2], budget, none).route,
            PlayRoute::MemoryStage
        );

        assert!(is_native_seekable_container(Path::new("/g/Game (USA).CHD")));
        assert!(is_native_seekable_container(Path::new("/g/game.rvz")));
        assert!(!is_native_seekable_container(Path::new("/g/game.zip")));
        assert!(!is_native_seekable_container(Path::new("/g/chd")));
    }
}
