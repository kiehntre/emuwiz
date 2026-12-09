use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};

use archivefs_memscan::{BackendError, ByteOrder, CapabilityStatus, MemoryBackend};

use super::{Halt, XeniaBackend, title_in};

const LOG: &str =
    "i> 00000006 Loading module\nTitle ID: 58411252\ni> 00000006 Title name: A Game\n";

/// Records what the backend asked of the process.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<&'static str>>>);

impl Halt for Recorder {
    fn hold(&mut self) -> Result<(), BackendError> {
        self.0.lock().unwrap().push("hold");
        Ok(())
    }
    fn release(&mut self) -> Result<(), BackendError> {
        self.0.lock().unwrap().push("release");
        Ok(())
    }
}

/// A sparse file laid out as Xenia's: a little at a guest address, and a
/// little of physical memory past 4 GiB.
fn memory() -> (tempfile::TempDir, File) {
    let dir = tempfile::tempdir().unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.path().join("xenia_memory_1"))
        .unwrap();
    file.set_len(0x1_2000_0000).unwrap();
    file.write_all_at(&[0x4d, 0x5a, 0x90, 0x00], 0x8200_0000)
        .unwrap();
    file.write_all_at(&[0x00, 0x00, 0x00, 0x2d], 0x1_0010_0000)
        .unwrap();
    (dir, file)
}

#[test]
fn the_title_is_the_last_one_xenia_stated() {
    assert_eq!(title_in(LOG), Some(0x5841_1252));
    assert_eq!(
        title_in("Title ID: 11111111\nTitle ID: 58411252\n"),
        Some(0x5841_1252)
    );
    assert_eq!(title_in("Title ID: 5841\n"), None);
    assert_eq!(title_in("nothing yet"), None);
}

#[test]
fn a_different_game_or_an_unstated_one_refuses() {
    let (_dir, file) = memory();
    let other = XeniaBackend::new(
        file.try_clone().unwrap(),
        Recorder::default(),
        LOG,
        0x4d53_07e6,
    );
    assert!(matches!(other, Err(BackendError::Refused(why)) if why.contains("58411252")));
    let unstated = XeniaBackend::new(file, Recorder::default(), "", 0x5841_1252);
    assert!(matches!(unstated, Err(BackendError::Refused(_))));
}

#[test]
fn only_memory_that_holds_data_is_offered_and_physical_memory_is_where_a_game_sees_it() {
    let (_dir, file) = memory();
    let halt = Recorder::default();
    let mut backend = XeniaBackend::new(file, halt.clone(), LOG, 0x5841_1252).unwrap();
    let report = backend.probe().unwrap();
    assert_eq!(report.identity.content_name, "58411252");
    assert_eq!(*halt.0.lock().unwrap(), ["hold", "release"]);
    let regions = backend.regions().to_vec();
    assert_eq!(regions.len(), 2);
    assert!(regions[0].start <= 0x8200_0000 && 0x8200_0000 < regions[0].start + regions[0].len);
    assert!(regions[1].start >= 0xA000_0000 && regions[1].start <= 0xA010_0000);
    assert!(
        regions
            .iter()
            .all(|r| r.byte_order.value == ByteOrder::Big && r.len < 64 << 20)
    );
    assert_eq!(backend.capabilities().scan, CapabilityStatus::Measured);
    assert_eq!(backend.capabilities().freeze, CapabilityStatus::Unsupported);

    assert_eq!(
        backend.read(0x8200_0000, 4).unwrap().bytes,
        [0x4d, 0x5a, 0x90, 0x00]
    );
    assert_eq!(
        backend.read(0xA010_0000, 4).unwrap().bytes,
        [0x00, 0x00, 0x00, 0x2d]
    );
    // A hole, and the far side of the physical view, are not the game's.
    assert!(matches!(
        backend.read(0x1000_0000, 4),
        Err(BackendError::Refused(_))
    ));
    assert!(matches!(
        backend.read(0xC010_0000, 4),
        Err(BackendError::Refused(_))
    ));
}

#[test]
fn a_read_stops_at_the_end_of_its_region() {
    let (_dir, file) = memory();
    let mut backend = XeniaBackend::new(file, Recorder::default(), LOG, 0x5841_1252).unwrap();
    backend.probe().unwrap();
    let region = backend.regions()[0].clone();
    let last = region.start + region.len - 2;
    assert_eq!(backend.read(last, 4096).unwrap().bytes.len(), 2);
}

#[test]
fn pausing_holds_the_process_and_frames_are_not_claimed() {
    let (_dir, file) = memory();
    let halt = Recorder::default();
    let mut backend = XeniaBackend::new(file, halt.clone(), LOG, 0x5841_1252).unwrap();
    backend.pause().unwrap();
    assert!(backend.is_paused().unwrap());
    backend.resume().unwrap();
    assert!(!backend.is_paused().unwrap());
    assert_eq!(*halt.0.lock().unwrap(), ["hold", "release"]);
    assert_eq!(backend.frame_count().unwrap(), None);
    assert!(backend.frame_advance().is_err());
}
