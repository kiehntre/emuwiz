//! The read-only contract every [`MemoryBackend`] must pass.
//!
//! Adapters run [`run_contract`] against a live or replayed backend. It only
//! reads, pauses, resumes and frame-advances: nothing is written. It leaves
//! the backend paused.

use crate::backend::MemoryBackend;
use crate::progress::{Cancellation, NoProgress};
use crate::read_loop::{ReadOptions, read_range};
use crate::snapshot::{SnapshotError, SnapshotOptions, take_snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContractCheck {
    /// `probe` succeeds and its identity equals `identity()`.
    ProbeIdentity,
    /// At least one region; none empty, overflowing or overlapping.
    RegionsWellFormed,
    /// Write, freeze, save-state and export are not offered in Phase 1.
    ReadOnlyCapabilities,
    /// After `pause`, `is_paused` is true.
    PauseHonoured,
    /// Every region reads completely, each reply verified.
    RegionsReadable,
    /// Two paused passes return identical bytes.
    PausedReadsStable,
    /// The frame counter does not move while paused and reading.
    PausedFrameStable,
    /// A read just past a region's end returns an error, not bytes.
    PastEndRefused,
    /// `frame_advance` moves the frame counter by exactly one and stays paused.
    FrameAdvanceSingleStep,
    /// A snapshot succeeds while paused.
    SnapshotWhilePaused,
    /// A snapshot is refused while running.
    SnapshotRefusedWhileRunning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractReport {
    pub results: Vec<(ContractCheck, Result<(), String>)>,
}

impl ContractReport {
    pub fn passed(&self) -> bool {
        self.results.iter().all(|(_, r)| r.is_ok())
    }

    pub fn failures(&self) -> Vec<(ContractCheck, &str)> {
        self.results
            .iter()
            .filter_map(|(c, r)| r.as_ref().err().map(|e| (*c, e.as_str())))
            .collect()
    }

    pub fn result(&self, check: ContractCheck) -> Option<&Result<(), String>> {
        self.results
            .iter()
            .find(|(c, _)| *c == check)
            .map(|(_, r)| r)
    }
}

fn ok_if(cond: bool, msg: impl FnOnce() -> String) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg()) }
}

/// Runs every check. A check that cannot run because an earlier one failed
/// reports that as its own failure.
pub fn run_contract(backend: &mut dyn MemoryBackend, options: &ReadOptions) -> ContractReport {
    let mut results = Vec::new();
    let cancel = Cancellation::new();

    // Probe and identity.
    let identity = match (backend.probe(), backend.identity()) {
        (Ok(report), Ok(id)) => {
            results.push((
                ContractCheck::ProbeIdentity,
                ok_if(report.identity == id, || {
                    "probe identity differs from identity()".into()
                }),
            ));
            Some(id)
        }
        (Err(e), _) | (_, Err(e)) => {
            results.push((ContractCheck::ProbeIdentity, Err(e.to_string())));
            None
        }
    };

    // Regions.
    let regions = backend.regions().to_vec();
    let mut sorted: Vec<_> = regions.iter().collect();
    sorted.sort_by_key(|r| r.start);
    let well_formed = if regions.is_empty() {
        Err("no regions".to_string())
    } else if let Some(r) = regions.iter().find(|r| r.len == 0 || r.end().is_none()) {
        Err(format!("region {} is empty or overflows", r.id.0))
    } else if let Some(w) = sorted
        .windows(2)
        .find(|w| w[0].start + w[0].len > w[1].start)
    {
        Err(format!("regions {} and {} overlap", w[0].id.0, w[1].id.0))
    } else {
        Ok(())
    };
    results.push((ContractCheck::RegionsWellFormed, well_formed));

    // Capabilities.
    let caps = *backend.capabilities();
    results.push((
        ContractCheck::ReadOnlyCapabilities,
        ok_if(
            !caps.write.is_usable()
                && !caps.freeze.is_usable()
                && !caps.savestate.is_usable()
                && !caps.export.is_usable(),
            || "a write-class capability is reported as usable in Phase 1".into(),
        ),
    ));

    // Pause.
    let paused = backend.pause().and_then(|()| backend.is_paused());
    results.push((
        ContractCheck::PauseHonoured,
        match paused {
            Ok(true) => Ok(()),
            Ok(false) => Err("is_paused is false after pause".into()),
            Err(e) => Err(e.to_string()),
        },
    ));

    // Two paused passes.
    let frame_before = backend.frame_count();
    let pass = |backend: &mut dyn MemoryBackend| -> Result<Vec<Vec<u8>>, String> {
        regions
            .iter()
            .map(|r| {
                read_range(backend, r, r.start, r.len, options, &NoProgress, &cancel)
                    .map(|read| read.bytes)
                    .map_err(|e| format!("region {}: {e}", r.id.0))
            })
            .collect()
    };
    let first = pass(backend);
    let second = pass(backend);
    let frame_after = backend.frame_count();
    results.push((
        ContractCheck::RegionsReadable,
        first.as_ref().map(|_| ()).map_err(Clone::clone),
    ));
    results.push((
        ContractCheck::PausedReadsStable,
        match (&first, &second) {
            (Ok(a), Ok(b)) => ok_if(a == b, || "paused passes differ".into()),
            _ => Err("regions could not be read".into()),
        },
    ));
    results.push((
        ContractCheck::PausedFrameStable,
        match (frame_before, frame_after) {
            (Ok(a), Ok(b)) => ok_if(a == b, || format!("frame moved from {a:?} to {b:?}")),
            (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
        },
    ));

    // Past the end of each region that is not followed by another.
    let mut past_end = Ok(());
    for r in &regions {
        let Some(end) = r.end() else { continue };
        if regions.iter().any(|o| o.contains_range(end, 1)) {
            continue;
        }
        if let Ok(reply) = backend.read(end, 1)
            && !reply.bytes.is_empty()
        {
            past_end = Err(format!(
                "bytes returned at {end:#x}, past region {}",
                r.id.0
            ));
            break;
        }
    }
    results.push((ContractCheck::PastEndRefused, past_end));

    // Frame advance.
    let advance = match backend.frame_count() {
        Ok(Some(before)) => match backend.frame_advance() {
            Ok(()) => match (backend.frame_count(), backend.is_paused()) {
                (Ok(Some(after)), Ok(true)) => ok_if(
                    after.value == before.value + 1 && after.epoch == before.epoch,
                    || format!("frame went from {} to {}", before.value, after.value),
                ),
                (Ok(_), Ok(false)) => Err("not paused after frame_advance".into()),
                (Ok(None), _) => Err("frame count disappeared".into()),
                (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
            },
            Err(e) => Err(e.to_string()),
        },
        // Without a frame counter only "stays paused" can be checked.
        Ok(None) => match backend.frame_advance().and_then(|()| backend.is_paused()) {
            Ok(true) => Ok(()),
            Ok(false) => Err("not paused after frame_advance".into()),
            Err(e) => Err(e.to_string()),
        },
        Err(e) => Err(e.to_string()),
    };
    results.push((ContractCheck::FrameAdvanceSingleStep, advance));

    // Snapshots.
    let snap_options = SnapshotOptions {
        read: *options,
        ..SnapshotOptions::default()
    };
    match identity {
        Some(id) => {
            let _ = backend.pause();
            let paused_snap =
                take_snapshot(backend, &id, None, &snap_options, &NoProgress, &cancel);
            results.push((
                ContractCheck::SnapshotWhilePaused,
                paused_snap.map(|_| ()).map_err(|e| e.to_string()),
            ));
            let running = backend
                .resume()
                .map_err(|e| e.to_string())
                .map(|()| take_snapshot(backend, &id, None, &snap_options, &NoProgress, &cancel));
            results.push((
                ContractCheck::SnapshotRefusedWhileRunning,
                match running {
                    Ok(Err(SnapshotError::NotPaused)) => Ok(()),
                    Ok(Ok(_)) => Err("a snapshot succeeded while running".into()),
                    Ok(Err(e)) => Err(format!("unexpected error: {e}")),
                    Err(e) => Err(e),
                },
            ));
        }
        None => {
            for check in [
                ContractCheck::SnapshotWhilePaused,
                ContractCheck::SnapshotRefusedWhileRunning,
            ] {
                results.push((check, Err("no identity".into())));
            }
        }
    }
    let _ = backend.pause();

    ContractReport { results }
}
