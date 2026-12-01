//! Test-only stand-in for RetroArch 1.21.0's stdin command handling.
//!
//! It models what the adapter depends on, from the source: one main-loop
//! pass reads every complete command line available, answers data
//! commands at once, then applies `PAUSE_TOGGLE`/`FRAMEADVANCE` only on a
//! key-press edge (pressed this pass, not last pass), then runs a frame if
//! playing or frame-stepping. The reply formats are RetroArch's exactly. A
//! frame counter at 0x5C78 (little-endian) moves once per frame, like the
//! Spectrum's `FRAMES`. Faults can be switched on to test the adapter.

use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct MockFaults {
    /// Reply one byte short on every read longer than one byte.
    pub short_by_one: bool,
    /// `FRAMEADVANCE` does not run a frame.
    pub frame_advance_stuck: bool,
    /// No content loaded.
    pub contentless: bool,
    /// Ignore `QUIT`.
    pub ignore_quit: bool,
    /// RetroArch's `quit_press_twice` (default on): a `QUIT` edge quits only
    /// if another came within 3 s. The finder's config turns it off.
    pub quit_press_twice: bool,
    /// A second per-frame byte counter (to test "lowest address wins").
    pub second_counter: Option<u32>,
    /// After this many steps, every read is refused ("no data").
    pub refuse_reads_after_steps: Option<u64>,
    /// Print a banner line without a newline before each status reply.
    pub glue_noise: bool,
    /// The game never updates `FRAMES` (interrupts off / ROM routine replaced).
    pub frozen_frames: bool,
    /// The game keeps its own per-frame byte counter here.
    pub game_counter: Option<u32>,
    /// After this many `FRAMEADVANCE` steps, `FRAMES` moves by 2 per frame.
    pub frames_jump_after_steps: Option<u64>,
    /// After this many steps, `game_counter` moves by 2 per frame.
    pub game_counter_jump_after_steps: Option<u64>,
    /// A byte that changes on every read reply covering it, not on frames
    /// (like an I/O latch). With one read per snapshot it rises by one per
    /// step, yet it changes while paused.
    pub read_ticker: Option<u32>,
    /// Bytes set the first time the game is paused.
    pub at_pause: Vec<(u32, u8)>,
}

pub struct MockRetroArch {
    /// `(start, bytes)` descriptors.
    descriptors: Vec<(u32, Vec<u8>)>,
    paused: bool,
    frames: u64,
    old_pause: bool,
    old_advance: bool,
    faults: MockFaults,
    pass: u64,
    steps: u64,
    old_quit: bool,
    last_quit: Option<std::time::Instant>,
    paused_once: bool,
}

pub struct MockHandle {
    pub stdin: PipeWriter,
    pub stdout: PipeReader,
    /// Kept so the mock thread is not detached silently; tests may join it.
    #[allow(dead_code)]
    pub thread: thread::JoinHandle<u64>,
}

impl MockRetroArch {
    /// A 64 KiB Spectrum-like map in 32 descriptors of 2 KiB.
    pub fn spectrum() -> Self {
        let descriptors = (0..32u32)
            .map(|i| {
                let start = i * 2048;
                let bytes = (0..2048u32).map(|j| ((start + j) % 251) as u8).collect();
                (start, bytes)
            })
            .collect();
        Self {
            descriptors,
            paused: false,
            frames: 0,
            old_pause: false,
            old_advance: false,
            faults: MockFaults::default(),
            pass: 0,
            steps: 0,
            old_quit: false,
            last_quit: None,
            paused_once: false,
        }
    }

    pub fn with_faults(mut self, faults: MockFaults) -> Self {
        self.faults = faults;
        self
    }

    pub fn start(self) -> MockHandle {
        let (cmd_reader, stdin) = std::io::pipe().unwrap();
        let (stdout, out_writer) = std::io::pipe().unwrap();
        // SAFETY: fcntl on a descriptor this test owns.
        unsafe {
            let fd = cmd_reader.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let thread = thread::spawn(move || self.run(cmd_reader, out_writer));
        MockHandle {
            stdin,
            stdout,
            thread,
        }
    }

    fn byte_mut(&mut self, addr: u32) -> Option<&mut u8> {
        self.descriptors.iter_mut().find_map(|(s, b)| {
            (addr >= *s && ((addr - *s) as usize) < b.len()).then(|| &mut b[(addr - *s) as usize])
        })
    }

    fn run_frame(&mut self) {
        self.frames += 1;
        let game_ticks = match self.faults.game_counter_jump_after_steps {
            Some(after) if self.steps > after => 2,
            _ => 1,
        };
        if let Some(addr) = self.faults.game_counter
            && let Some(b) = self.byte_mut(addr)
        {
            *b = b.wrapping_add(game_ticks);
        }
        if let Some(addr) = self.faults.second_counter
            && let Some(b) = self.byte_mut(addr)
        {
            *b = b.wrapping_add(1);
        }
        if self.faults.frozen_frames {
            return;
        }
        let ticks = match self.faults.frames_jump_after_steps {
            Some(after) if self.steps > after => 2,
            _ => 1,
        };
        for _ in 0..ticks {
            let lo = self.byte_mut(0x5C78).map(|b| {
                *b = b.wrapping_add(1);
                *b
            });
            if lo == Some(0)
                && let Some(hi) = self.byte_mut(0x5C79)
            {
                *hi = hi.wrapping_add(1);
            }
        }
    }

    fn read_reply(&self, addr: u32, n: u32) -> String {
        let mut out = format!("READ_CORE_MEMORY {addr:x}");
        let Some((start, bytes)) = self
            .descriptors
            .iter()
            .find(|(s, b)| addr >= *s && ((addr - *s) as usize) < b.len())
        else {
            out.push_str(" -1 no descriptor for address\n");
            return out;
        };
        if self
            .faults
            .refuse_reads_after_steps
            .is_some_and(|n| self.steps > n)
        {
            out.push_str(" -1 no data for descriptor\n");
            return out;
        }
        let off = (addr - start) as usize;
        let mut take = (n as usize).min(bytes.len() - off);
        if self.faults.short_by_one && take > 1 {
            take -= 1;
        }
        for b in &bytes[off..off + take] {
            out.push_str(&format!(" {b:02X}"));
        }
        out.push('\n');
        out
    }

    fn status(&self) -> String {
        if self.faults.contentless {
            return "GET_STATUS CONTENTLESS".into();
        }
        let state = if self.paused { "PAUSED" } else { "PLAYING" };
        format!("GET_STATUS {state} zx_spectrum,frogger,crc32=5f827fbc\n")
    }

    /// Returns the number of frames run.
    fn run(mut self, mut input: PipeReader, mut out: PipeWriter) -> u64 {
        let _ = out.write_all(b"Fuse banner: starting up\nfuse: tape loaded\n");
        let mut buf = Vec::new();
        loop {
            self.pass += 1;
            let mut chunk = [0u8; 4096];
            let mut eof = false;
            loop {
                match input.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
            let mut pause_pressed = false;
            let mut advance_pressed = false;
            let mut quit_pressed = false;
            while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line[..line.len() - 1]).to_string();
                let reply = match line.as_str() {
                    "GET_STATUS" => {
                        if self.faults.glue_noise {
                            let _ = out.write_all(b"[core] chatter without newline ");
                        }
                        Some(self.status())
                    }
                    "VERSION" => Some("1.21.0\n".into()),
                    "PAUSE_TOGGLE" => {
                        pause_pressed = true;
                        None
                    }
                    "FRAMEADVANCE" => {
                        advance_pressed = true;
                        None
                    }
                    "QUIT" => {
                        quit_pressed = true;
                        None
                    }
                    l if l.starts_with("READ_CORE_MEMORY ") => {
                        let mut parts = l[17..].split(' ');
                        let addr = u32::from_str_radix(parts.next().unwrap_or(""), 16);
                        let n: Result<u32, _> = parts.next().unwrap_or("").parse();
                        match (addr, n) {
                            (Ok(a), Ok(n)) => {
                                let reply = self.read_reply(a, n);
                                if let Some(t) = self.faults.read_ticker
                                    && t >= a
                                    && u64::from(t) < u64::from(a) + u64::from(n)
                                    && let Some(b) = self.byte_mut(t)
                                {
                                    *b = b.wrapping_add(1);
                                }
                                Some(reply)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(reply) = reply {
                    let _ = out.write_all(reply.as_bytes());
                }
            }
            let _ = out.flush();
            // Like RetroArch's quit hotkey: an edge, and with
            // quit_press_twice a second edge within 3 s.
            let quit_trigger = quit_pressed && !self.old_quit;
            self.old_quit = quit_pressed;
            if quit_trigger && !self.faults.ignore_quit {
                let now = std::time::Instant::now();
                let twice = self
                    .last_quit
                    .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3));
                if !self.faults.quit_press_twice || twice {
                    return self.frames;
                }
                self.last_quit = Some(now);
            }
            let pause_trigger = pause_pressed && !self.old_pause;
            let advance_trigger = advance_pressed && !self.old_advance;
            self.old_pause = pause_pressed;
            self.old_advance = advance_pressed;
            if pause_trigger {
                self.paused = !self.paused;
            }
            if advance_trigger && !self.paused {
                self.paused = true;
            }
            let step = advance_trigger && !self.faults.frame_advance_stuck;
            if self.paused && !self.paused_once {
                self.paused_once = true;
                for (address, value) in self.faults.at_pause.clone() {
                    *self.byte_mut(address).unwrap() = value;
                }
            }
            if step {
                self.steps += 1;
            }
            if !self.paused || step {
                self.run_frame();
            }
            if self.pass.is_multiple_of(500) {
                let _ = out.write_all(b"fuse: periodic core message\n");
            }
            if eof {
                return self.frames;
            }
            thread::sleep(Duration::from_micros(300));
        }
    }
}
