use archivefs_memscan::{BackendError, CapabilityStatus, MemoryBackend};

use super::super::xemu_qmp::Qmp;
use super::fake::{ROBIN, World, load_xbe};
use super::{MAX_READ, RETAIL_RAM, SAVE_PIECE, XemuBackend};

#[test]
fn the_game_is_named_from_the_running_machine_and_the_machine_is_left_running() {
    let world = World::new();
    let mut backend = world.backend(ROBIN);
    let report = backend.probe().unwrap();
    assert_eq!(report.identity.content_name, "4343000C");
    assert_eq!(
        report.system_label.as_deref(),
        Some("Xbox: Robin Hood:DotC")
    );
    assert_eq!(backend.capabilities().scan, CapabilityStatus::Measured);
    assert_eq!(backend.capabilities().pause, CapabilityStatus::Measured);
    assert_eq!(
        backend.capabilities().frame_advance,
        CapabilityStatus::Unsupported
    );
    assert_eq!(backend.capabilities().write, CapabilityStatus::Untested);
    assert!(!world.machine.lock().unwrap().paused);
    assert_eq!(world.left_behind(), 0);
    // A machine found paused stays paused.
    backend.pause().unwrap();
    backend.probe().unwrap();
    assert!(backend.is_paused().unwrap());
}

#[test]
fn another_game_than_the_one_started_is_refused_and_the_machine_still_resumes() {
    let world = World::new();
    let mut backend = world.backend(0x4d53_0004);
    let refused = backend.probe().unwrap_err();
    assert!(
        refused.to_string().contains("Robin Hood:DotC") && refused.to_string().contains("4D530004"),
        "{refused}"
    );
    assert!(!world.machine.lock().unwrap().paused);
    assert_eq!(backend.capabilities().scan, CapabilityStatus::Untested);
    assert!(backend.identity().is_err());
}

#[test]
fn no_game_or_two_different_games_in_memory_is_refused() {
    let world = World::new();
    world.machine.lock().unwrap().ram[0x03a4_5000] = 0;
    assert!(
        world
            .backend(ROBIN)
            .probe()
            .unwrap_err()
            .to_string()
            .contains("no game is loaded")
    );
    let world = World::new();
    load_xbe(
        &mut world.machine.lock().unwrap().ram,
        0x0100_0000,
        0xFFFE_0000,
        "Dashboard",
    );
    assert!(
        world
            .backend(ROBIN)
            .probe()
            .unwrap_err()
            .to_string()
            .contains("two different games")
    );
    // The same game's header twice is one game.
    let world = World::new();
    load_xbe(
        &mut world.machine.lock().unwrap().ram,
        0x0100_0000,
        ROBIN,
        "Robin Hood:DotC",
    );
    world.backend(ROBIN).probe().unwrap();
}

#[test]
fn reads_return_the_bytes_asked_for_and_leave_no_file() {
    let world = World::new();
    world.machine.lock().unwrap().ram[0x2000..0x2004].copy_from_slice(&[1, 2, 3, 4]);
    let mut backend = world.backend(ROBIN);
    let reply = backend.read(0x2000, 4).unwrap();
    assert_eq!(
        (reply.echoed_addr, reply.bytes.as_slice()),
        (0x2000, &[1u8, 2, 3, 4][..])
    );
    // The end of memory: shorter, never past it.
    let reply = backend.read(RETAIL_RAM - 2, 16).unwrap();
    assert_eq!(reply.bytes.len(), 2);
    assert!(matches!(
        backend.read(RETAIL_RAM, 16),
        Err(BackendError::Refused(_))
    ));
    assert_eq!(world.left_behind(), 0);
}

#[test]
fn a_saved_file_of_the_wrong_size_is_not_believed() {
    let world = World::new();
    world.machine.lock().unwrap().short_by = 1;
    let mut backend = world.backend(ROBIN);
    assert!(matches!(
        backend.read(0x2000, 4),
        Err(BackendError::Protocol(_))
    ));
    assert_eq!(world.left_behind(), 0);
}

#[test]
fn a_file_already_at_the_read_s_name_is_left_alone() {
    let world = World::new();
    let theirs = world.folder.path().join("xemu-ram-1.bin");
    std::fs::write(&theirs, "theirs").unwrap();
    let mut backend = world.backend(ROBIN);
    assert!(matches!(
        backend.read(0x2000, 4),
        Err(BackendError::Refused(_))
    ));
    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    assert!(
        !world
            .machine
            .lock()
            .unwrap()
            .commands
            .contains(&"pmemsave".to_string())
    );
}

#[test]
fn frames_are_not_claimed() {
    let world = World::new();
    let mut backend = world.backend(ROBIN);
    assert_eq!(backend.frame_count().unwrap(), None);
    let refused = backend.frame_advance().unwrap_err();
    assert!(
        refused.to_string().contains("cannot step one frame"),
        "{refused}"
    );
    assert!(
        XemuBackend::new(
            Qmp::connect(world.monitor()).unwrap(),
            world.folder.path(),
            32 * 1024 * 1024,
            ROBIN
        )
        .is_err()
    );
}

#[test]
fn a_large_read_is_made_of_small_saves_and_comes_back_whole() {
    let world = World::new();
    let mut backend = world.backend(ROBIN);
    world.machine.lock().unwrap().saves.clear();
    {
        let mut machine = world.machine.lock().unwrap();
        for (n, byte) in machine.ram[0x10_0000..0x10_0000 + MAX_READ]
            .iter_mut()
            .enumerate()
        {
            *byte = (n % 251) as u8;
        }
    }
    let reply = backend.read(0x10_0000, MAX_READ).unwrap();
    let machine = world.machine.lock().unwrap();
    assert_eq!(reply.bytes, machine.ram[0x10_0000..0x10_0000 + MAX_READ]);
    assert_eq!(machine.saves.len(), MAX_READ / SAVE_PIECE);
    assert!(machine.saves.iter().all(|size| *size <= SAVE_PIECE));
    drop(machine);
    // The identity check reads the whole memory the same way.
    world.machine.lock().unwrap().saves.clear();
    backend.identity().unwrap();
    assert!(
        world
            .machine
            .lock()
            .unwrap()
            .saves
            .iter()
            .all(|size| *size <= SAVE_PIECE)
    );
    assert_eq!(world.left_behind(), 0);
}
