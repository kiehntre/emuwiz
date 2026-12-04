//! xemu's machine monitor (QMP, as in QEMU), as far as the Cheat Finder
//! needs it: pause, resume, whether it is paused, and a copy of physical
//! RAM into a file in the Finder's own folder. Measured on xemu 2026-12-04.
//!
//! Read-only towards the game: nothing here writes guest memory. The
//! stream is the caller's (a Unix socket in the Finder's folder); its read
//! timeout bounds a wait here.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::Path;

use archivefs_memscan::BackendError;
use serde_json::{Value, json};

/// The longest line believed from the monitor.
const MAX_LINE: u64 = 1024 * 1024;
/// Events and other lines skipped while waiting for one answer.
const MAX_SKIPPED: usize = 256;

/// A connection to the monitor over `S`.
pub struct Qmp<S: Read + Write> {
    stream: BufReader<S>,
}

impl<S: Read + Write> Qmp<S> {
    /// Reads the monitor's greeting and leaves its negotiation mode, after
    /// which commands are accepted.
    pub fn connect(stream: S) -> Result<Self, BackendError> {
        let mut qmp = Self {
            stream: BufReader::new(stream),
        };
        let greeting = qmp.line()?;
        if greeting.get("QMP").is_none() {
            return Err(BackendError::Protocol("no monitor greeting".into()));
        }
        qmp.run("qmp_capabilities", None)?;
        Ok(qmp)
    }

    /// Whether the machine is paused.
    pub fn is_paused(&mut self) -> Result<bool, BackendError> {
        let status = self.run("query-status", None)?;
        status
            .get("running")
            .and_then(Value::as_bool)
            .map(|running| !running)
            .ok_or_else(|| BackendError::Protocol("no running state in the status".into()))
    }

    /// Pauses the machine and confirms it is paused.
    pub fn pause(&mut self) -> Result<(), BackendError> {
        self.run("stop", None)?;
        self.expect_paused(true)
    }

    /// Resumes the machine and confirms it runs.
    pub fn resume(&mut self) -> Result<(), BackendError> {
        self.run("cont", None)?;
        self.expect_paused(false)
    }

    /// Has the emulator write `len` bytes of physical RAM from `start` into
    /// `file`, which must be a path the emulator can write (the Finder's own
    /// folder). The caller reads and removes the file.
    pub fn save_physical(&mut self, start: u64, len: u64, file: &Path) -> Result<(), BackendError> {
        let name = file
            .to_str()
            .ok_or_else(|| BackendError::Refused("the file name is not plain text".into()))?;
        self.run(
            "pmemsave",
            Some(json!({ "val": start, "size": len, "filename": name })),
        )?;
        Ok(())
    }

    /// Asks the emulator to close. A connection that ends instead of
    /// answering counts as closed.
    pub fn quit(&mut self) -> Result<(), BackendError> {
        match self.run("quit", None) {
            Ok(_) | Err(BackendError::NotRunning) => Ok(()),
            Err(other) => Err(other),
        }
    }

    fn expect_paused(&mut self, paused: bool) -> Result<(), BackendError> {
        if self.is_paused()? == paused {
            return Ok(());
        }
        Err(BackendError::Refused(if paused {
            "the emulator did not pause".into()
        } else {
            "the emulator did not resume".into()
        }))
    }

    /// Sends one command and returns what it returned. Events that arrive
    /// meanwhile are skipped; an error answer is a refusal.
    fn run(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, BackendError> {
        let mut request = json!({ "execute": command });
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        let mut text = request.to_string();
        text.push('\n');
        let stream = self.stream.get_mut();
        stream.write_all(text.as_bytes()).map_err(transport)?;
        stream.flush().map_err(transport)?;
        for _ in 0..MAX_SKIPPED {
            let mut answer = self.line()?;
            if let Some(returned) = answer.get_mut("return") {
                return Ok(returned.take());
            }
            if let Some(error) = answer.get("error") {
                let why = error
                    .get("desc")
                    .and_then(Value::as_str)
                    .unwrap_or("no reason given");
                return Err(BackendError::Refused(format!("{command}: {why}")));
            }
        }
        Err(BackendError::Protocol(format!("no answer to {command}")))
    }

    fn line(&mut self) -> Result<Value, BackendError> {
        let mut text = String::new();
        let read = (&mut self.stream).take(MAX_LINE).read_line(&mut text);
        match read {
            Ok(0) => Err(BackendError::NotRunning),
            Ok(_) if !text.ends_with('\n') => {
                Err(BackendError::Protocol("a monitor line is too long".into()))
            }
            Ok(_) => serde_json::from_str(&text)
                .map_err(|e| BackendError::Protocol(format!("a monitor line is not JSON: {e}"))),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                Err(BackendError::Timeout)
            }
            Err(e) => Err(transport(e)),
        }
    }
}

fn transport(error: std::io::Error) -> BackendError {
    BackendError::Transport(error.to_string())
}

#[cfg(test)]
mod tests;
