//! Phase 2 W4: scratch savestates (design rev 3 §7), Fuse 48K only.
//!
//! **Tier A, for the reviewer.** Like [`crate::cheat_finder::write_op`],
//! every operation starts with the read-only identity check (bound game,
//! CRC, 48K ROM canary, memory-size rule; paused), sends only fixed command
//! text, and judges every reply. Measured on RetroArch 1.21.0 with Fuse
//! (ledger `W4-ACCEPTANCE-20261127.md`, measurements):
//! - `SAVE_STATE` has no reply; while paused it writes the slot file at the
//!   exact slot path within 0.1 s. One sent right after frame stepping was
//!   ignored once, so a save is confirmed only by the file itself.
//! - `LOAD_STATE_SLOT <n>` replies `LOAD_STATE_SLOT <n>` with no newline,
//!   the same whether or not the load worked; the game stays paused and its
//!   RAM reads back as saved at once, with no frame run.
//!
//! So a restore is confirmed only by reading back, paused, in one atomic
//! exchange with the canary, the verification set recorded at the save.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::cheat_finder::retroarch_stdin::link::{BATCH_TIMEOUT, Link};
use crate::cheat_finder::retroarch_stdin::protocol::{MemoryReply, Request, Status};
use crate::cheat_finder::write::{BATCH_TEXT_LIMIT, Canary, SessionIdentity, Span};
use crate::cheat_finder::write_op::identity_check;

/// The slot every finder session uses (forced in its generated config;
/// slot keys unbound, auto index off).
pub const STATE_SLOT: u32 = 0;
/// How long a save may take to appear and settle.
pub const SAVE_WAIT: Duration = Duration::from_secs(3);
const SAVE_POLL: Duration = Duration::from_millis(100);
/// §7: the verification set holds at least 8 bytes, and 32 unless more are
/// needed: every edited byte is checked, with at least [`LIVE_BYTES`] places
/// the game itself changed, if there are that many.
pub const MIN_CHECK_BYTES: usize = 8;
pub const MAX_CHECK_BYTES: usize = 32;
const LIVE_BYTES: usize = MAX_CHECK_BYTES / 2;
/// More edited bytes than this cannot be read back in the one write that
/// confirms a restore ([`BATCH_TEXT_LIMIT`]): such a save is refused.
pub const MAX_EDITED_BYTES: usize = 144;
/// The most check bytes one read-back holds.
pub const MAX_SET_BYTES: usize = MAX_EDITED_BYTES + LIVE_BYTES;
/// §7: a restore is offered only when at least 4 of them differ now.
pub const MIN_DIFFERING: usize = 4;

/// A slot file this session saved and confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotFile {
    pub path: PathBuf,
    pub sha256: [u8; 32],
    pub len: u64,
}

/// Why a state operation did not happen or was not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateFailure {
    /// Nothing was sent that changes the game; the session goes on.
    Refused(String),
    /// The identity check, the load's reply or the read-back did not
    /// confirm: the caller closes writing for the session and keeps the
    /// replies as evidence.
    Serious {
        reason: String,
        replies: Vec<String>,
    },
}

/// The bound game's slot file: `<scratch>/states/<content stem>.state`, as
/// RetroArch names slot 0 with this session's forced settings (measured).
pub fn slot_path(content_copy: &Path) -> Option<PathBuf> {
    let stem = content_copy.file_stem()?.to_str()?;
    let scratch = content_copy.parent()?.parent()?;
    Some(scratch.join("states").join(format!("{stem}.state")))
}

/// SHA-256 of a file, read whole (slot files are small: about 18 KB).
pub fn hash_file(path: &Path) -> Result<[u8; 32], String> {
    let bytes = fs::read(path).map_err(|e| format!("it could not be read ({e})"))?;
    Ok(Sha256::digest(&bytes).into())
}

/// (length, modification time in ns) or `None` when absent. A link at the
/// slot path is never followed or used.
fn meta(path: &Path) -> Result<Option<(u64, i128)>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => Ok(Some((
            m.len(),
            i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        ))),
        Ok(_) => Err("the slot path is not a plain file".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("the slot file could not be checked ({e})")),
    }
}

/// What the identity check needs.
pub(crate) struct Bound<'a> {
    pub profile_id: &'a str,
    pub identity: &'a SessionIdentity,
    pub canary: &'a Canary,
    pub machine_from_content: bool,
}

fn check(link: &mut Link, bound: &Bound<'_>, timeout: Duration) -> Result<(), StateFailure> {
    identity_check(
        link,
        bound.profile_id,
        bound.identity,
        bound.canary,
        bound.machine_from_content,
        true,
        timeout.min(BATCH_TIMEOUT),
    )
    .map_err(|(reason, replies)| StateFailure::Serious { reason, replies })
}

/// §7 Save: identity check (paused), `SAVE_STATE`, then the file must
/// appear (or change) at the exact slot path, be non-empty and stop
/// changing within [`SAVE_WAIT`]. Then it is hashed.
pub(crate) fn save_state(
    link: &mut Link,
    bound: &Bound<'_>,
    path: &Path,
    timeout: Duration,
) -> Result<SlotFile, StateFailure> {
    let before = meta(path).map_err(StateFailure::Refused)?;
    check(link, bound, timeout)?;
    link.send(&[Request::SaveState])
        .map_err(|e| StateFailure::Serious {
            reason: format!("the save could not be sent: {e}"),
            replies: vec![],
        })?;
    let deadline = Instant::now() + SAVE_WAIT;
    let mut last: Option<(u64, i128)> = None;
    loop {
        std::thread::sleep(SAVE_POLL);
        let now = meta(path).map_err(StateFailure::Refused)?;
        let fresh = matches!(now, Some((len, t)) if len > 0 && before.is_none_or(|(_, b)| b != t));
        if fresh && now == last {
            break;
        }
        last = now;
        if Instant::now() >= deadline {
            return Err(StateFailure::Refused(
                "RetroArch did not save the state (no new slot file appeared); nothing was \
                 changed, try again"
                    .into(),
            ));
        }
    }
    let sha256 = hash_file(path).map_err(StateFailure::Refused)?;
    let len = last.map_or(0, |(l, _)| l);
    Ok(SlotFile {
        path: path.to_path_buf(),
        sha256,
        len,
    })
}

fn same_game(status: &Status, identity: &SessionIdentity) -> Result<(), String> {
    match status {
        Status::Content(s)
            if s.system == identity.system
                && s.basename == identity.basename
                && s.crc32 == identity.crc32 =>
        {
            if s.paused {
                Ok(())
            } else {
                Err("the game is not paused".into())
            }
        }
        Status::Content(s) => Err(format!(
            "the game is not the bound one ({} {} crc32 {:08x})",
            s.system, s.basename, s.crc32
        )),
        Status::Contentless => Err("no game is running".into()),
    }
}

/// §7 Restore, after the caller checked the slot file's hash and that at
/// least [`MIN_DIFFERING`] check bytes differ: identity check (paused),
/// `LOAD_STATE_SLOT` with `GET_STATUS` right behind it (still paused, the
/// bound game), then ONE exchange: status, canary, every check byte,
/// status. Confirmed only if all of it is exactly as recorded.
pub(crate) fn load_state(
    link: &mut Link,
    bound: &Bound<'_>,
    set: &[(u32, u8)],
    timeout: Duration,
) -> Result<(), StateFailure> {
    let timeout = timeout.min(BATCH_TIMEOUT);
    // One write: the read-back cannot be split by a frame. One that does not
    // fit could be, so it is refused before anything is loaded.
    let mut asks = vec![
        Request::GetStatus,
        Request::ReadCoreMemory {
            address: bound.canary.address,
            len: bound.canary.bytes.len() as u32,
        },
    ];
    asks.extend(
        set.iter()
            .map(|&(address, _)| Request::ReadCoreMemory { address, len: 1 }),
    );
    asks.push(Request::GetStatus);
    if asks.iter().map(|r| r.line().len()).sum::<usize>() > BATCH_TEXT_LIMIT {
        return Err(StateFailure::Refused(
            "the saved check bytes do not fit in one read, so a restore could not be confirmed"
                .into(),
        ));
    }
    check(link, bound, timeout)?;
    let mut replies = Vec::new();
    let fail = |why: String, replies: Vec<String>| StateFailure::Serious {
        reason: format!("the restore was not confirmed: {why}"),
        replies,
    };
    if let Err(e) = link.send(&[Request::LoadStateSlot(STATE_SLOT), Request::GetStatus]) {
        return Err(fail(format!("it could not be sent: {e}"), replies));
    }
    match link.expect_load_then_status(timeout, STATE_SLOT) {
        Ok(s) => {
            replies.push(format!("load {STATE_SLOT}; {s:?}"));
            if let Err(why) = same_game(&s, bound.identity) {
                return Err(fail(why, replies));
            }
        }
        Err(e) => return Err(fail(format!("no load reply: {e}"), replies)),
    }
    if let Err(e) = link.send(&asks) {
        return Err(fail(
            format!("the read-back could not be sent: {e}"),
            replies,
        ));
    }
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    // Take every reply before judging, so the link stays in step.
    let first = link.expect_status(left());
    let canary = link.expect_memory(left(), bound.canary.address);
    let mut got = Vec::new();
    for &(address, _) in set {
        got.push(link.expect_memory(left(), address));
    }
    let last = link.expect_status(left());
    let mut problem: Option<String> = None;
    for (what, s) in [("status before", &first), ("status after", &last)] {
        match s {
            Ok(s) => {
                replies.push(format!("{what}: {s:?}"));
                if let Err(why) = same_game(s, bound.identity) {
                    problem.get_or_insert(format!("{what}: {why}"));
                }
            }
            Err(e) => {
                problem.get_or_insert(format!("{what}: {e}"));
            }
        }
    }
    match &canary {
        Ok(MemoryReply::Bytes { bytes, .. }) if *bytes == bound.canary.bytes => {
            replies.push("canary: as measured".into());
        }
        Ok(r) => {
            replies.push(format!("canary: {r:?}"));
            problem.get_or_insert("the machine check does not match".into());
        }
        Err(e) => {
            problem.get_or_insert(format!("machine check: {e}"));
        }
    }
    for (&(address, want), r) in set.iter().zip(&got) {
        match r {
            Ok(MemoryReply::Bytes { bytes, .. }) if bytes.as_slice() == [want] => {}
            Ok(r) => {
                replies.push(format!("{address:#06x}: {r:?}, saved {want:02x}"));
                problem.get_or_insert(format!("{address:#06x} does not hold its saved value"));
            }
            Err(e) => {
                problem.get_or_insert(format!("{address:#06x}: {e}"));
            }
        }
    }
    match problem {
        None => Ok(()),
        Some(why) => Err(fail(why, replies)),
    }
}

/// Memory regions laid out one after the other, so that their bytes can be
/// kept in one buffer. Regions need not touch: no address is computed across
/// a region's end.
#[derive(Debug, Clone, Copy)]
pub struct RamMap(pub &'static [Span]);

impl RamMap {
    pub fn len(&self) -> usize {
        self.0
            .iter()
            .map(|s| (s.end - u64::from(s.start)) as usize)
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where in the buffer an address is kept.
    pub fn index(&self, address: u32) -> Option<usize> {
        let mut at = 0;
        for s in self.0 {
            let n = (s.end - u64::from(s.start)) as usize;
            if s.start <= address && u64::from(address) < s.end {
                return Some(at + (address - s.start) as usize);
            }
            at += n;
        }
        None
    }

    /// Reads of at most `most` bytes that cover every region, in order, none
    /// crossing a region's end: (address, place in the buffer, length).
    pub fn reads(&self, most: usize) -> Vec<(u32, usize, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        for s in self.0 {
            let n = (s.end - u64::from(s.start)) as usize;
            for k in (0..n).step_by(most) {
                out.push((s.start + k as u32, at + k, most.min(n - k)));
            }
            at += n;
        }
        out
    }

    /// The address of every byte in the buffer, in order.
    fn addresses(&self) -> impl Iterator<Item = u32> + '_ {
        self.0
            .iter()
            .flat_map(|s| (0..(s.end - u64::from(s.start)) as u32).map(move |k| s.start + k))
    }
}

/// The game hardly changed its memory, so nothing would prove a restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooQuiet;

/// Every edited byte in order, or why they cannot all be checked.
pub fn edited_bytes(
    ram: RamMap,
    edited: impl IntoIterator<Item = u32>,
) -> Result<BTreeSet<u32>, String> {
    let all: BTreeSet<u32> = edited.into_iter().collect();
    if let Some(a) = all.iter().find(|a| ram.index(**a).is_none()) {
        return Err(format!(
            "the change at {a:#06x} is outside the memory a restore is checked by"
        ));
    }
    if all.len() > MAX_EDITED_BYTES {
        return Err(format!(
            "{} changed bytes cannot all be checked after a restore (at most \
             {MAX_EDITED_BYTES}): restore some originals first",
            all.len()
        ));
    }
    Ok(all)
}

/// §7: the verification set from two reads of the same regions with the game
/// run in between: places that changed are live game state. Every edited
/// place comes first, then evenly spread live bytes, each with its value in
/// `after`.
pub fn verification_set(
    ram: RamMap,
    before: &[u8],
    after: &[u8],
    edited: &BTreeSet<u32>,
) -> Result<Vec<(u32, u8)>, TooQuiet> {
    let at = |a: u32| ram.index(a).and_then(|i| after.get(i).copied());
    let mut set: Vec<(u32, u8)> = edited
        .iter()
        .filter_map(|&a| at(a).map(|v| (a, v)))
        .collect();
    let live: Vec<(u32, u8)> = ram
        .addresses()
        .zip(before.iter().zip(after))
        .filter(|(_, (x, y))| x != y)
        .map(|(a, (_, &y))| (a, y))
        .filter(|(a, _)| !edited.contains(a))
        .collect();
    // Evenly spread over all live bytes: as many as there is room for.
    let room = MAX_CHECK_BYTES.saturating_sub(set.len()).max(LIVE_BYTES);
    let take = room.min(live.len());
    set.extend((0..take).map(|k| live[k * live.len() / take]));
    if set.len() < MIN_CHECK_BYTES || live.len() < MIN_CHECK_BYTES / 2 {
        return Err(TooQuiet);
    }
    Ok(set)
}

/// Reads that cover every place in the set: one per memory block of at most
/// `most` bytes that holds any, so many places cost few round trips.
pub fn set_reads(ram: RamMap, set: &[(u32, u8)], most: usize) -> Vec<(u32, usize)> {
    ram.reads(most)
        .into_iter()
        .filter_map(|(start, _, n)| {
            let inside = || {
                set.iter()
                    .map(|(a, _)| *a)
                    .filter(|a| (start..start + n as u32).contains(a))
            };
            let (first, last) = (inside().min()?, inside().max()?);
            Some((first, (last - first) as usize + 1))
        })
        .collect()
}

#[cfg(test)]
#[path = "state_op/tests.rs"]
mod tests;
