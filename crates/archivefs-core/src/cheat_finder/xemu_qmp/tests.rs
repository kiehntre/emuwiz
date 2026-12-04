use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;

use archivefs_memscan::BackendError;

use super::Qmp;

const GREETING: &str = "{\"QMP\": {\"version\": {}, \"capabilities\": []}}\n";
const DONE: &str = "{\"return\": {}}\n";
const PAUSED: &str = "{\"return\": {\"status\": \"paused\", \"running\": false}}\n";
const RUNNING: &str = "{\"return\": {\"status\": \"running\", \"running\": true}}\n";
const EVENT: &str = "{\"event\": \"STOP\", \"timestamp\": {\"seconds\": 1, \"microseconds\": 2}}\n";

/// A monitor played from a script: the greeting first, then one scripted
/// answer (which may hold several lines) per command line received.
struct Monitor {
    answers: VecDeque<String>,
    pending: VecDeque<u8>,
    sent: Vec<String>,
    line: Vec<u8>,
}

impl Monitor {
    fn new(greeting: &str, answers: &[&str]) -> Self {
        let mut all = vec![DONE.to_string()];
        all.extend(answers.iter().map(|answer| (*answer).to_string()));
        Self {
            answers: all.into(),
            pending: greeting.bytes().collect(),
            sent: Vec::new(),
            line: Vec::new(),
        }
    }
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
            let line = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            self.sent.push(line);
            if let Some(answer) = self.answers.pop_front() {
                self.pending.extend(answer.bytes());
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn sent(qmp: &mut Qmp<Monitor>) -> Vec<String> {
    qmp.stream.get_mut().sent.clone()
}

#[test]
fn pause_and_resume_are_only_done_once_the_emulator_confirms_them() {
    let stop = format!("{EVENT}{DONE}");
    let mut qmp = Qmp::connect(Monitor::new(
        GREETING,
        &[&stop, PAUSED, DONE, RUNNING, DONE, RUNNING],
    ))
    .unwrap();
    qmp.pause().unwrap();
    qmp.resume().unwrap();
    // Told to stop, still running: refused, not assumed.
    let refused = qmp.pause().unwrap_err();
    assert!(matches!(refused, BackendError::Refused(_)), "{refused}");
    assert_eq!(
        sent(&mut qmp)[..3],
        [
            "{\"execute\":\"qmp_capabilities\"}",
            "{\"execute\":\"stop\"}",
            "{\"execute\":\"query-status\"}"
        ]
    );
}

#[test]
fn ram_is_saved_to_the_named_file_and_a_refusal_is_reported() {
    let failed = "{\"error\": {\"class\": \"GenericError\", \"desc\": \"Could not open\"}}\n";
    let mut qmp = Qmp::connect(Monitor::new(GREETING, &[DONE, failed])).unwrap();
    qmp.save_physical(0, 64 << 20, Path::new("/scratch/ram.bin"))
        .unwrap();
    let refused = qmp
        .save_physical(0, 64 << 20, Path::new("/scratch/ram.bin"))
        .unwrap_err();
    assert!(refused.to_string().contains("Could not open"), "{refused}");
    let asked: serde_json::Value = serde_json::from_str(&sent(&mut qmp)[1]).unwrap();
    assert_eq!(asked["execute"], "pmemsave");
    assert_eq!(asked["arguments"]["val"], 0);
    assert_eq!(asked["arguments"]["size"], 67_108_864);
    assert_eq!(asked["arguments"]["filename"], "/scratch/ram.bin");
}

#[test]
fn something_that_is_not_the_monitor_is_not_talked_to() {
    assert!(matches!(
        Qmp::connect(Monitor::new("{\"hello\": 1}\n", &[])),
        Err(BackendError::Protocol(_))
    ));
    assert!(matches!(
        Qmp::connect(Monitor::new("not json\n", &[])),
        Err(BackendError::Protocol(_))
    ));
    assert!(matches!(
        Qmp::connect(Monitor::new("", &[])),
        Err(BackendError::NotRunning)
    ));
}

#[test]
fn an_emulator_that_closes_instead_of_answering_quit_has_closed() {
    let mut qmp = Qmp::connect(Monitor::new(GREETING, &[""])).unwrap();
    qmp.quit().unwrap();
    let mut qmp = Qmp::connect(Monitor::new(GREETING, &[""])).unwrap();
    assert!(matches!(qmp.is_paused(), Err(BackendError::NotRunning)));
}
