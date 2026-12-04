use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use archivefs_memscan::{BackendError, CapabilityStatus, MemoryBackend};

use super::super::xemu_qmp::Qmp;
use super::{RETAIL_RAM, XemuBackend};

/// What the pretend machine holds and has been told.
struct Machine {
    ram: Vec<u8>,
    paused: bool,
    commands: Vec<String>,
    /// Bytes saved instead of the range asked for (a misbehaving emulator).
    short_by: usize,
}

/// A monitor over a pretend machine: `pmemsave` really writes the file.
struct Monitor {
    machine: Arc<Mutex<Machine>>,
    pending: VecDeque<u8>,
    line: Vec<u8>,
}

impl Read for Monitor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            let Some(byte) = self.pending.pop_front() else {
                break;
            };
            buf[n] = byte;
            n += 1;
        }
        Ok(n)
    }
}

impl Write for Monitor {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for byte in buf {
            if *byte != b'\n' {
                self.line.push(*byte);
                continue;
            }
            let asked: serde_json::Value = serde_json::from_slice(&self.line).unwrap();
            self.line.clear();
            let mut machine = self.machine.lock().unwrap();
            let command = asked["execute"].as_str().unwrap().to_string();
            let answer = match command.as_str() {
                "stop" => {
                    machine.paused = true;
                    "{\"return\": {}}".to_string()
                }
                "cont" => {
                    machine.paused = false;
                    "{\"return\": {}}".to_string()
                }
                "query-status" => format!("{{\"return\": {{\"running\": {}}}}}", !machine.paused),
                "pmemsave" => {
                    let start =
                        usize::try_from(asked["arguments"]["val"].as_u64().unwrap()).unwrap();
                    let size =
                        usize::try_from(asked["arguments"]["size"].as_u64().unwrap()).unwrap();
                    let file = asked["arguments"]["filename"].as_str().unwrap();
                    let end = start + size - machine.short_by;
                    std::fs::write(file, &machine.ram[start..end]).unwrap();
                    "{\"return\": {}}".to_string()
                }
                _ => "{\"return\": {}}".to_string(),
            };
            machine.commands.push(command);
            self.pending.extend(answer.bytes());
            self.pending.push_back(b'\n');
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Puts a loaded XBE header naming `title_id` at physical `at`.
fn load_xbe(ram: &mut [u8], at: usize, title_id: u32, name: &str) {
    ram[at..at + 4].copy_from_slice(b"XBEH");
    ram[at + 0x104..at + 0x108].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    ram[at + 0x118..at + 0x11c].copy_from_slice(&0x0001_0184u32.to_le_bytes());
    let certificate = at + 0x184;
    ram[certificate + 8..certificate + 12].copy_from_slice(&title_id.to_le_bytes());
    for (n, unit) in name.encode_utf16().enumerate() {
        let to = certificate + 12 + n * 2;
        ram[to..to + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

struct World {
    machine: Arc<Mutex<Machine>>,
    folder: tempfile::TempDir,
}

const ROBIN: u32 = 0x4343_000C;

impl World {
    fn new() -> Self {
        let mut ram = vec![0u8; usize::try_from(RETAIL_RAM).unwrap()];
        load_xbe(&mut ram, 0x03a4_5000, ROBIN, "Robin Hood:DotC");
        Self {
            machine: Arc::new(Mutex::new(Machine {
                ram,
                paused: false,
                commands: Vec::new(),
                short_by: 0,
            })),
            folder: tempfile::tempdir().unwrap(),
        }
    }

    fn backend(&self, expected: u32) -> XemuBackend<Monitor> {
        let monitor = Monitor {
            machine: self.machine.clone(),
            pending: "{\"QMP\": {}}\n".bytes().collect(),
            line: Vec::new(),
        };
        let qmp = Qmp::connect(monitor).unwrap();
        XemuBackend::new(qmp, self.folder.path(), RETAIL_RAM, expected).unwrap()
    }

    fn left_behind(&self) -> usize {
        std::fs::read_dir(self.folder.path()).unwrap().count()
    }
}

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
            Qmp::connect(Monitor {
                machine: world.machine.clone(),
                pending: "{\"QMP\": {}}\n".bytes().collect(),
                line: Vec::new(),
            })
            .unwrap(),
            world.folder.path(),
            32 * 1024 * 1024,
            ROBIN
        )
        .is_err()
    );
}
