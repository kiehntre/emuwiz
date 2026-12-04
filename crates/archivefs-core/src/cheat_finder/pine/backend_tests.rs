use archivefs_memscan::{Cancellation, NoProgress, SnapshotOptions, take_snapshot};

use super::super::fake::{Fake, state_with};
use super::*;

fn rig() -> (tempfile::TempDir, PineBackend<Fake>) {
    let tmp = tempfile::tempdir().unwrap();
    let states = tmp.path().join("sstates");
    std::fs::create_dir(&states).unwrap();
    let backend = PineBackend::connect(Pine::new(Fake::new()), states).unwrap();
    (tmp, backend)
}

/// The fake writes this memory as the capture on the next request.
fn next_capture(backend: &mut PineBackend<Fake>, mark: u8) {
    let mut memory = vec![0u8; EE_RAM as usize];
    memory[0x13_3918] = mark;
    let path = backend.capture_path();
    backend.pine.stream.state = Some((path, state_with(&memory)));
}

#[test]
fn it_binds_the_running_game_and_says_it_cannot_pause() {
    let (_tmp, mut backend) = rig();
    let report = backend.probe().unwrap();
    assert_eq!(report.frontend_version.as_deref(), Some("PCSX2 v2.8.2"));
    assert_eq!(report.identity.content_name, "SCUS-97472");
    assert_eq!(report.identity.content_crc32, Some(0xC19A_374E));
    assert_eq!(backend.capabilities().pause, CapabilityStatus::Unsupported);
    assert_eq!(
        backend.capabilities().frame_advance,
        CapabilityStatus::Unsupported
    );
    assert!(!backend.is_paused().unwrap(), "no capture is held yet");
    assert_eq!(backend.frame_count().unwrap(), None);
    assert!(backend.frame_advance().is_err());
    assert!(
        backend
            .capture_path()
            .ends_with("sstates/SCUS-97472 (C19A374E).255.p2s")
    );
}

#[test]
fn no_game_running_is_refused() {
    let mut fake = Fake::new();
    fake.running = false;
    assert!(matches!(
        PineBackend::connect(Pine::new(fake), "/nowhere".into()),
        Err(BackendError::Refused(_))
    ));
}

#[test]
fn a_serial_that_could_leave_the_folder_is_refused() {
    for serial in ["../SCUS-97472", "a/b", "", ".hidden"] {
        let mut fake = Fake::new();
        fake.serial = serial;
        assert!(
            PineBackend::connect(Pine::new(fake), "/nowhere".into()).is_err(),
            "{serial:?}"
        );
    }
}

#[test]
fn a_capture_holds_memory_still_while_the_game_changes() {
    let (_tmp, mut backend) = rig();
    backend.pine.stream.ram[0x13_3918] = 5;
    assert_eq!(backend.read(0x13_3918, 1).unwrap().bytes, [5], "live");

    next_capture(&mut backend, 0xE0);
    backend.pause().unwrap();
    assert!(backend.holds_capture() && backend.is_paused().unwrap());
    backend.pine.stream.ram[0x13_3918] = 6; // the game carries on
    assert_eq!(backend.read(0x13_3918, 1).unwrap().bytes, [0xE0]);
    assert_eq!(backend.read(0, 0x40_0000).unwrap().bytes.len(), 0x40_0000);

    // The engine's snapshot takes the whole capture.
    let identity = backend.identity().unwrap();
    let snapshot = take_snapshot(
        &mut backend,
        &identity,
        None,
        &SnapshotOptions::default(),
        &NoProgress,
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(snapshot.total_bytes(), u64::from(EE_RAM));

    backend.resume().unwrap();
    assert!(!backend.is_paused().unwrap());
    assert_eq!(backend.read(0x13_3918, 1).unwrap().bytes, [6], "live again");
}

#[test]
fn a_second_capture_replaces_the_first() {
    let (_tmp, mut backend) = rig();
    next_capture(&mut backend, 1);
    backend.capture_memory().unwrap();
    assert_eq!(backend.read(0x13_3918, 1).unwrap().bytes, [1]);
    // A new file under the same name: seen as new by its inode or time.
    std::fs::remove_file(backend.capture_path()).unwrap();
    next_capture(&mut backend, 2);
    backend.capture_memory().unwrap();
    assert_eq!(backend.read(0x13_3918, 1).unwrap().bytes, [2]);
}

#[test]
fn an_old_file_is_never_taken_for_a_new_capture() {
    let (_tmp, mut backend) = rig();
    let mut old = vec![0u8; EE_RAM as usize];
    old[0x13_3918] = 0x77;
    std::fs::write(backend.capture_path(), state_with(&old)).unwrap();
    backend.set_wait(Duration::from_millis(200));
    // PCSX2 takes the request and writes nothing.
    assert!(matches!(
        backend.capture_memory(),
        Err(BackendError::Timeout)
    ));
    assert!(!backend.holds_capture());
}

#[test]
fn nothing_outside_main_memory_is_read() {
    let (_tmp, mut backend) = rig();
    for held in [false, true] {
        if held {
            next_capture(&mut backend, 0);
            backend.capture_memory().unwrap();
        }
        assert!(backend.read(u64::from(EE_RAM), 1).is_err());
        assert!(backend.read(0x7000_0000, 16).is_err());
        assert!(backend.read(0, 0).is_err());
        // A read that reaches the end is cut there.
        let reply = backend.read(u64::from(EE_RAM) - 2, 64).unwrap();
        assert_eq!(reply.bytes.len(), 2);
    }
}

#[test]
fn another_game_is_never_searched_as_this_one() {
    let (_tmp, mut backend) = rig();
    next_capture(&mut backend, 1);
    backend.capture_memory().unwrap();
    backend.pine.stream.crc = "0badf00d";
    assert!(matches!(backend.identity(), Err(BackendError::Refused(_))));
    assert!(!backend.holds_capture(), "the capture is let go");
    assert!(backend.capture_memory().is_err());
}

#[test]
fn a_file_that_is_not_a_capture_is_refused() {
    let (_tmp, mut backend) = rig();
    let path = backend.capture_path();
    backend.pine.stream.state = Some((path, b"not a save state".to_vec()));
    assert!(matches!(
        backend.capture_memory(),
        Err(BackendError::Protocol(_))
    ));
    assert!(!backend.holds_capture());
}
