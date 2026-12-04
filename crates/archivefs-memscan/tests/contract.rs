//! The backend contract: a correct fake passes; each broken fake fails the
//! check that names its fault, and only checks that depend on it.

mod common;

use archivefs_memscan::testing::{ContractCheck, FakeBackend, Fault, run_contract};
use archivefs_memscan::*;
use common::*;

fn failed(b: &mut dyn MemoryBackend) -> Vec<ContractCheck> {
    run_contract(b, &ReadOptions::default())
        .failures()
        .into_iter()
        .map(|(c, _)| c)
        .collect()
}

#[test]
fn correct_fake_passes_and_is_left_paused() {
    let mut b = fake64k();
    let report = run_contract(&mut b, &ReadOptions::default());
    assert!(report.passed(), "{:?}", report.failures());
    assert_eq!(report.results.len(), 11);
    assert_eq!(report.result(ContractCheck::PastEndRefused), Some(&Ok(())));
    assert!(b.is_paused().unwrap());
}

#[test]
fn fake_without_frame_counter_passes() {
    let mut b = fake64k().with_frame_reporting(false);
    assert_eq!(failed(&mut b), []);
}

#[test]
fn ignored_pause_is_caught() {
    let mut b = fake64k().ignoring_pause();
    let f = failed(&mut b);
    assert!(f.contains(&ContractCheck::PausedFrameStable), "{f:?}");
    assert!(f.contains(&ContractCheck::SnapshotWhilePaused), "{f:?}");
    assert!(
        f.contains(&ContractCheck::SnapshotRefusedWhileRunning),
        "{f:?}"
    );
}

#[test]
fn not_paused_after_pause_is_caught() {
    struct NeverPaused(FakeBackend);
    impl MemoryBackend for NeverPaused {
        fn probe(&mut self) -> Result<BackendReport, BackendError> {
            self.0.probe()
        }
        fn regions(&self) -> &[Region] {
            self.0.regions()
        }
        fn capabilities(&self) -> &Capabilities {
            self.0.capabilities()
        }
        fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
            self.0.identity()
        }
        fn read(&mut self, a: u64, n: usize) -> Result<ReadReply, BackendError> {
            self.0.read(a, n)
        }
        fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
            self.0.frame_count()
        }
        fn is_paused(&mut self) -> Result<bool, BackendError> {
            Ok(false)
        }
        fn pause(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn resume(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn frame_advance(&mut self) -> Result<(), BackendError> {
            self.0.frame_advance()
        }
    }
    let f = failed(&mut NeverPaused(fake64k()));
    assert!(f.contains(&ContractCheck::PauseHonoured), "{f:?}");
    assert!(f.contains(&ContractCheck::SnapshotWhilePaused), "{f:?}");
    assert!(f.contains(&ContractCheck::FrameAdvanceSingleStep), "{f:?}");
}

#[test]
fn write_capability_in_phase_one_is_caught() {
    let mut caps = Capabilities::untested();
    caps.write = CapabilityStatus::Measured;
    let mut b = fake64k().with_capabilities(caps);
    assert_eq!(failed(&mut b), [ContractCheck::ReadOnlyCapabilities]);
}

#[test]
fn malformed_regions_are_caught() {
    let mut overlap = fake64k().with_region(ram(1, 0x8000, 0x10, ByteOrder::Little), vec![0; 0x10]);
    assert!(failed(&mut overlap).contains(&ContractCheck::RegionsWellFormed));
    let mut empty = FakeBackend::new(id("g"));
    let f = failed(&mut empty);
    assert!(f.contains(&ContractCheck::RegionsWellFormed), "{f:?}");
    assert!(f.contains(&ContractCheck::SnapshotWhilePaused), "{f:?}");
}

#[test]
fn bad_replies_are_caught() {
    let patterned = || {
        FakeBackend::new(id("game")).with_region(
            ram(0, 0, 0x10000, ByteOrder::Little),
            (0..0x10000u32).map(|i| (i % 253) as u8).collect(),
        )
    };
    for fault in [
        Fault::WrongEcho,
        Fault::EmptyReply,
        Fault::Refuse,
        Fault::Timeout,
    ] {
        let mut b = patterned();
        b.inject_fault(fault);
        let f = failed(&mut b);
        assert!(
            f.contains(&ContractCheck::RegionsReadable),
            "{fault:?}: {f:?}"
        );
        assert!(
            f.contains(&ContractCheck::PausedReadsStable),
            "{fault:?}: {f:?}"
        );
    }
    // An extra byte inside a reply that is still shorter than the request
    // looks like data. It is caught only because it shifts what follows, so
    // the two paused passes disagree. Adapters must parse replies strictly.
    let mut b = patterned();
    b.inject_fault(Fault::Overlong);
    assert_eq!(failed(&mut b), [ContractCheck::PausedReadsStable]);
}

#[test]
fn bytes_past_the_end_are_caught() {
    struct Overreads(FakeBackend);
    impl MemoryBackend for Overreads {
        fn probe(&mut self) -> Result<BackendReport, BackendError> {
            self.0.probe()
        }
        fn regions(&self) -> &[Region] {
            self.0.regions()
        }
        fn capabilities(&self) -> &Capabilities {
            self.0.capabilities()
        }
        fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
            self.0.identity()
        }
        fn read(&mut self, a: u64, n: usize) -> Result<ReadReply, BackendError> {
            self.0.read(a, n).or(Ok(ReadReply {
                echoed_addr: a,
                bytes: vec![0],
            }))
        }
        fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
            self.0.frame_count()
        }
        fn is_paused(&mut self) -> Result<bool, BackendError> {
            self.0.is_paused()
        }
        fn pause(&mut self) -> Result<(), BackendError> {
            self.0.pause()
        }
        fn resume(&mut self) -> Result<(), BackendError> {
            self.0.resume()
        }
        fn frame_advance(&mut self) -> Result<(), BackendError> {
            self.0.frame_advance()
        }
    }
    assert_eq!(
        failed(&mut Overreads(fake64k())),
        [ContractCheck::PastEndRefused]
    );
}

#[test]
fn identity_mismatch_and_snapshot_while_running_are_caught() {
    struct Shifty {
        inner: FakeBackend,
        calls: u32,
    }
    impl MemoryBackend for Shifty {
        fn probe(&mut self) -> Result<BackendReport, BackendError> {
            self.inner.probe()
        }
        fn regions(&self) -> &[Region] {
            self.inner.regions()
        }
        fn capabilities(&self) -> &Capabilities {
            self.inner.capabilities()
        }
        fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
            self.calls += 1;
            Ok(id(if self.calls == 1 { "other" } else { "game" }))
        }
        fn read(&mut self, a: u64, n: usize) -> Result<ReadReply, BackendError> {
            self.inner.read(a, n)
        }
        fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
            self.inner.frame_count()
        }
        // Claims to be paused all the time, so the "running" snapshot succeeds.
        fn is_paused(&mut self) -> Result<bool, BackendError> {
            Ok(true)
        }
        fn pause(&mut self) -> Result<(), BackendError> {
            self.inner.pause()
        }
        fn resume(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn frame_advance(&mut self) -> Result<(), BackendError> {
            self.inner.frame_advance()
        }
    }
    let f = failed(&mut Shifty {
        inner: fake64k(),
        calls: 0,
    });
    assert!(f.contains(&ContractCheck::ProbeIdentity), "{f:?}");
    assert!(
        f.contains(&ContractCheck::SnapshotRefusedWhileRunning),
        "{f:?}"
    );
}

#[test]
fn probe_failure_is_reported() {
    struct Dead;
    impl MemoryBackend for Dead {
        fn probe(&mut self) -> Result<BackendReport, BackendError> {
            Err(BackendError::NotRunning)
        }
        fn regions(&self) -> &[Region] {
            &[]
        }
        fn capabilities(&self) -> &Capabilities {
            const C: Capabilities = Capabilities::untested();
            &C
        }
        fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
            Err(BackendError::NotRunning)
        }
        fn read(&mut self, _: u64, _: usize) -> Result<ReadReply, BackendError> {
            Err(BackendError::NotRunning)
        }
        fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
            Err(BackendError::NotRunning)
        }
        fn is_paused(&mut self) -> Result<bool, BackendError> {
            Err(BackendError::NotRunning)
        }
        fn pause(&mut self) -> Result<(), BackendError> {
            Err(BackendError::NotRunning)
        }
        fn resume(&mut self) -> Result<(), BackendError> {
            Err(BackendError::NotRunning)
        }
        fn frame_advance(&mut self) -> Result<(), BackendError> {
            Err(BackendError::NotRunning)
        }
    }
    let report = run_contract(&mut Dead, &ReadOptions::default());
    assert!(!report.passed());
    // With no regions the per-region checks have nothing to test;
    // RegionsWellFormed reports the missing regions instead.
    let failed: Vec<_> = report.failures().into_iter().map(|(c, _)| c).collect();
    assert_eq!(
        failed,
        [
            ContractCheck::ProbeIdentity,
            ContractCheck::RegionsWellFormed,
            ContractCheck::PauseHonoured,
            ContractCheck::PausedFrameStable,
            ContractCheck::FrameAdvanceSingleStep,
            ContractCheck::SnapshotWhilePaused,
            ContractCheck::SnapshotRefusedWhileRunning,
        ]
    );
}
