//! A pretend xemu for tests: a monitor (QMP) over a machine whose RAM is a
//! vector, shared with a pretend GDB stub (`xemu_work` tests).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use super::super::xemu_qmp::Qmp;
use super::{RETAIL_RAM, XemuBackend};

/// What the pretend machine holds and has been told.
pub(crate) struct Machine {
    pub(crate) ram: Vec<u8>,
    pub(crate) paused: bool,
    pub(crate) commands: Vec<String>,
    /// Bytes saved instead of the range asked for (a misbehaving emulator).
    pub(crate) short_by: usize,
    /// The size of every `pmemsave`, in order.
    pub(crate) saves: Vec<usize>,
}

/// A monitor over a pretend machine: `pmemsave` really writes the file.
pub(crate) struct Monitor {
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
                    machine.saves.push(size);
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
pub(crate) fn load_xbe(ram: &mut [u8], at: usize, title_id: u32, name: &str) {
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

pub(crate) struct World {
    pub(crate) machine: Arc<Mutex<Machine>>,
    pub(crate) folder: tempfile::TempDir,
}

pub(crate) const ROBIN: u32 = 0x4343_000C;

impl World {
    pub(crate) fn new() -> Self {
        let mut ram = vec![0u8; usize::try_from(RETAIL_RAM).unwrap()];
        load_xbe(&mut ram, 0x03a4_5000, ROBIN, "Robin Hood:DotC");
        Self {
            machine: Arc::new(Mutex::new(Machine {
                ram,
                paused: false,
                commands: Vec::new(),
                short_by: 0,
                saves: Vec::new(),
            })),
            folder: tempfile::tempdir().unwrap(),
        }
    }

    /// A new monitor connection to the machine.
    pub(crate) fn monitor(&self) -> Monitor {
        Monitor {
            machine: self.machine.clone(),
            pending: "{\"QMP\": {}}\n".bytes().collect(),
            line: Vec::new(),
        }
    }

    pub(crate) fn backend(&self, expected: u32) -> XemuBackend<Monitor> {
        let qmp = Qmp::connect(self.monitor()).unwrap();
        XemuBackend::new(qmp, self.folder.path(), RETAIL_RAM, expected).unwrap()
    }

    pub(crate) fn left_behind(&self) -> usize {
        std::fs::read_dir(self.folder.path()).unwrap().count()
    }
}
