//! Patches for files too large for the in-memory patcher: applying BPS and
//! xdelta patches to a new copy, and exporting the Hex Workshop's changes
//! as xdelta.
//!
//! `standalone_patch` keeps the base and the result in memory, so it stops
//! at [`MAX_APPLY_BYTES`] (512 MiB). Here the base is read in sections, the
//! result goes straight to a staged new file, and only the patch itself (at
//! most [`MAX_PATCH_BYTES`]) is held in memory. The base is never written.
//!
//! xdelta work runs the same supervised `xdelta3` the patcher uses, with
//! the files handed over as pinned descriptors (`/dev/fd/N`) so a rename or
//! swap of a path in between cannot change what is read.

use super::checksums::{Checksums, Summer};
use super::document::HexError;
use super::sectioned::{ByteSource, FileSource, Progress, SCAN_BYTES, SectionedDocument, Staged};
use crate::dat::archive::external_process::{ProcessError, ProcessLimits, run_supervised};
use crate::identity_source::hashing::Crc32;
use crate::safe_read::TrustedRoots;
use crate::standalone_patch::{self, MAX_DECLARED_OUTPUT_BYTES, MAX_PATCH_BYTES, read_var};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub use crate::standalone_patch::MAX_APPLY_BYTES;

/// Overlapping BPS copies this short or shorter are repeated from memory.
const PATTERN_BYTES: u64 = 64 * 1024;

/// Room left free on the destination's filesystem after a write.
pub const SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// What a patch file holds, judged from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LargePatchFormat {
    Bps,
    Xdelta,
}

impl LargePatchFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bps => "BPS",
            Self::Xdelta => "xdelta",
        }
    }
}

/// A patched copy that was written and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub format: LargePatchFormat,
    pub length: u64,
    pub sums: Checksums,
}

/// Why a patch cannot be applied here, in words for the person.
fn unsupported(head: &[u8]) -> HexError {
    let kind = if head.starts_with(b"PATCH") {
        "an IPS patch"
    } else if head.starts_with(b"UPS1") {
        "a UPS patch"
    } else if head.starts_with(b"PPF") {
        "a PPF patch"
    } else {
        "not a patch EmuWiz recognises"
    };
    HexError::Unsupported(format!(
        "This file is {kind}. Large files take BPS and xdelta patches here; IPS, UPS and PPF \
         patches apply on the Patches page, to files up to {} MiB",
        MAX_APPLY_BYTES >> 20
    ))
}

pub fn detect(head: &[u8]) -> Option<LargePatchFormat> {
    if head.starts_with(b"BPS1") {
        Some(LargePatchFormat::Bps)
    } else if head.starts_with(&[0xD6, 0xC3, 0xC4]) {
        Some(LargePatchFormat::Xdelta)
    } else {
        None
    }
}

/// Applies the patch at `patch_path` to `base`, writing the result as a new
/// file at `destination`. Nothing is kept unless the result is complete and
/// passes the patch's own checks.
pub fn apply_to_copy(
    base: &FileSource,
    patch_path: &Path,
    trusted: &TrustedRoots,
    destination: &Path,
    progress: &Progress,
) -> Result<Applied, HexError> {
    let patch_source = FileSource::open(patch_path, trusted)?;
    if patch_source.len() > MAX_PATCH_BYTES as u64 {
        return Err(HexError::Unsupported(format!(
            "The patch is larger than {} MiB, the most EmuWiz reads",
            MAX_PATCH_BYTES >> 20
        )));
    }
    let mut head = vec![0; patch_source.len().min(8) as usize];
    patch_source.read_at(0, &mut head)?;
    match detect(&head) {
        Some(LargePatchFormat::Bps) => {
            let mut patch = vec![0; patch_source.len() as usize];
            patch_source.read_at(0, &mut patch)?;
            apply_bps(base, &patch, destination, progress)
        }
        Some(LargePatchFormat::Xdelta) => apply_xdelta(base, &patch_source, destination, progress),
        None => Err(unsupported(&head)),
    }
}

fn bps_refusal(why: impl std::fmt::Display) -> HexError {
    HexError::Unsupported(format!("The BPS patch cannot be used: {why}"))
}

/// Checks a BPS patch whole, then decodes it with the base read in
/// sections and the result written as it is made.
fn apply_bps(
    base: &FileSource,
    patch: &[u8],
    destination: &Path,
    progress: &Progress,
) -> Result<Applied, HexError> {
    if let Some(why) = standalone_patch::inspection_refusal(true, patch) {
        return Err(bps_refusal(why));
    }
    let mut at = 4;
    let source_len = read_var(patch, &mut at).map_err(bps_refusal)?;
    let target_len = read_var(patch, &mut at).map_err(bps_refusal)?;
    let metadata = read_var(patch, &mut at).map_err(bps_refusal)?;
    at = usize::try_from(metadata)
        .ok()
        .and_then(|metadata| at.checked_add(metadata))
        .ok_or_else(|| bps_refusal("its notes run past its end"))?;
    let footer = patch.len() - 12;
    let crc_at = |offset: usize| {
        u32::from_le_bytes(patch[offset..offset + 4].try_into().expect("four bytes"))
    };
    let (source_crc, target_crc) = (crc_at(footer), crc_at(footer + 4));
    if source_len != base.len() {
        return Err(HexError::Unsupported(format!(
            "This patch is for a file of {source_len} bytes; this one has {} bytes, so it is \
             not the file the patch was made for",
            base.len()
        )));
    }
    if target_len > MAX_DECLARED_OUTPUT_BYTES {
        return Err(bps_refusal("it would make a file over 4 GiB"));
    }
    let staged = Staged::create(destination)?;
    let result = (|| {
        staged.require_space(target_len, SPACE_MARGIN)?;
        // The whole base is read once first: the wrong file is refused
        // before anything is written.
        let mut crc = Crc32::new();
        let mut buffer = vec![0; SCAN_BYTES];
        let mut done = 0;
        while done < source_len {
            progress.step(done, source_len + target_len)?;
            let length = (source_len - done).min(SCAN_BYTES as u64) as usize;
            base.read_at(done, &mut buffer[..length])?;
            crc.update(&buffer[..length]);
            done += length as u64;
        }
        if crc.finish() != source_crc {
            return Err(HexError::Unsupported(
                "This patch is for a different version of the file (its CRC-32 does not match)"
                    .into(),
            ));
        }
        let mut output = Output::new(staged.file(), destination, target_len, source_len, progress);
        decode_bps(&patch[at..footer], base, &mut output)?;
        let sums = output.finish(target_crc)?;
        staged.finish()?;
        Ok(sums)
    })();
    match result {
        Ok(sums) => {
            staged.publish()?;
            Ok(Applied {
                format: LargePatchFormat::Bps,
                length: target_len,
                sums,
            })
        }
        Err(error) => {
            staged.discard();
            Err(error)
        }
    }
}

/// The BPS actions, applied in order.
fn decode_bps(actions: &[u8], base: &FileSource, output: &mut Output<'_>) -> Result<(), HexError> {
    let mut at = 0;
    let mut source_relative: u64 = 0;
    let mut target_relative: u64 = 0;
    let signed = |data: u64| -> i64 {
        let magnitude = (data >> 1) as i64;
        if data & 1 == 1 { -magnitude } else { magnitude }
    };
    let moved = |position: u64, delta: i64| -> Result<u64, HexError> {
        position
            .checked_add_signed(delta)
            .ok_or_else(|| bps_refusal("a copy starts outside the file"))
    };
    while at < actions.len() {
        let data = read_var(actions, &mut at).map_err(bps_refusal)?;
        let length = (data >> 2)
            .checked_add(1)
            .ok_or_else(|| bps_refusal("a length overflows"))?;
        match data & 3 {
            // SourceRead: the base's bytes at the same place.
            0 => {
                let from = output.len();
                output.copy_from_base(base, from, length)?;
            }
            // TargetRead: bytes carried in the patch.
            1 => {
                let end = usize::try_from(length)
                    .ok()
                    .and_then(|length| at.checked_add(length))
                    .filter(|end| *end <= actions.len())
                    .ok_or_else(|| bps_refusal("it ends in the middle of its bytes"))?;
                output.push(&actions[at..end])?;
                at = end;
            }
            // SourceCopy: the base's bytes from elsewhere.
            2 => {
                let delta = read_var(actions, &mut at).map_err(bps_refusal)?;
                source_relative = moved(source_relative, signed(delta))?;
                output.copy_from_base(base, source_relative, length)?;
                source_relative += length;
            }
            // TargetCopy: bytes already written, possibly overlapping.
            _ => {
                let delta = read_var(actions, &mut at).map_err(bps_refusal)?;
                target_relative = moved(target_relative, signed(delta))?;
                output.copy_from_output(target_relative, length)?;
                target_relative += length;
            }
        }
    }
    Ok(())
}

/// The result as it is written: kept in a 4 MiB buffer, flushed to the
/// staged file, and read back from either for target copies.
struct Output<'a> {
    file: &'a File,
    destination: &'a Path,
    flushed: u64,
    pending: Vec<u8>,
    limit: u64,
    summer: Summer,
    crc: Crc32,
    progress: &'a Progress,
    /// Bytes of the base checked before the result started.
    head: u64,
}

impl<'a> Output<'a> {
    fn new(
        file: &'a File,
        destination: &'a Path,
        limit: u64,
        head: u64,
        progress: &'a Progress,
    ) -> Self {
        Self {
            file,
            destination,
            flushed: 0,
            pending: Vec::with_capacity(SCAN_BYTES),
            limit,
            summer: Summer::new(),
            crc: Crc32::new(),
            progress,
            head,
        }
    }

    fn len(&self) -> u64 {
        self.flushed + self.pending.len() as u64
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), HexError> {
        if self.len() + bytes.len() as u64 > self.limit {
            return Err(bps_refusal("it writes past the size it declares"));
        }
        self.summer.update(bytes);
        self.crc.update(bytes);
        self.pending.extend_from_slice(bytes);
        if self.pending.len() >= SCAN_BYTES {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), HexError> {
        self.file
            .write_all_at(&self.pending, self.flushed)
            .map_err(|error| HexError::Io(format!("{}: {error}", self.destination.display())))?;
        self.flushed += self.pending.len() as u64;
        self.pending.clear();
        self.progress
            .step(self.head + self.flushed, self.head + self.limit)
    }

    fn copy_from_base(
        &mut self,
        base: &FileSource,
        from: u64,
        length: u64,
    ) -> Result<(), HexError> {
        let end = from
            .checked_add(length)
            .filter(|end| *end <= base.len())
            .ok_or_else(|| bps_refusal("it reads past the end of the file"))?;
        let mut buffer = vec![0; length.min(SCAN_BYTES as u64) as usize];
        let mut at = from;
        while at < end {
            let piece = (end - at).min(buffer.len() as u64) as usize;
            base.read_at(at, &mut buffer[..piece])?;
            self.push(&buffer[..piece])?;
            at += piece as u64;
        }
        Ok(())
    }

    /// Copies `length` bytes from `from` in what is written so far; where
    /// the two overlap, bytes written by this copy are read again, as BPS
    /// requires. An overlapping copy repeats the `written - from` bytes it
    /// starts with, so those are read once and repeated.
    fn copy_from_output(&mut self, from: u64, mut length: u64) -> Result<(), HexError> {
        let written = self.len();
        if from >= written {
            return Err(bps_refusal("a copy reads bytes not yet written"));
        }
        let distance = written - from;
        if distance < length && distance <= PATTERN_BYTES {
            let pattern = self.read_back(from, distance as usize)?;
            let repeats = (SCAN_BYTES / pattern.len()).max(1);
            let block = pattern.repeat(repeats);
            while length > 0 {
                let piece = length.min(block.len() as u64) as usize;
                self.push(&block[..piece])?;
                length -= piece as u64;
            }
            return Ok(());
        }
        let mut from = from;
        while length > 0 {
            let piece = length.min(distance).min(SCAN_BYTES as u64) as usize;
            let bytes = self.read_back(from, piece)?;
            self.push(&bytes)?;
            from += piece as u64;
            length -= piece as u64;
        }
        Ok(())
    }

    fn read_back(&self, from: u64, length: usize) -> Result<Vec<u8>, HexError> {
        let mut bytes = vec![0; length];
        let in_file = self.flushed.saturating_sub(from).min(length as u64) as usize;
        if in_file > 0 {
            self.file
                .read_exact_at(&mut bytes[..in_file], from)
                .map_err(|error| {
                    HexError::Io(format!("{}: {error}", self.destination.display()))
                })?;
        }
        if in_file < length {
            let start = (from + in_file as u64 - self.flushed) as usize;
            bytes[in_file..].copy_from_slice(&self.pending[start..start + length - in_file]);
        }
        Ok(bytes)
    }

    fn finish(mut self, target_crc: u32) -> Result<Checksums, HexError> {
        self.flush()?;
        if self.flushed != self.limit {
            return Err(bps_refusal("it makes fewer bytes than it declares"));
        }
        if self.crc.finish() != target_crc {
            return Err(HexError::Unsupported(
                "The patched result does not match the patch's own check (CRC-32); nothing was \
                 kept"
                    .into(),
            ));
        }
        Ok(self.summer.finish())
    }
}

/// How long one xdelta3 run may take: a minute, plus a second for every
/// 4 MiB of the file.
fn xdelta_time(length: u64) -> Duration {
    Duration::from_secs(60 + length / (4 << 20))
}

fn xdelta_limits(length: u64) -> ProcessLimits {
    ProcessLimits {
        address_space_bytes: 1024 * 1024 * 1024,
        cpu_seconds: xdelta_time(length).as_secs(),
    }
}

fn xdelta_tool() -> Result<std::path::PathBuf, HexError> {
    standalone_patch::locate_xdelta3().ok_or_else(|| {
        HexError::Unsupported(
            "xdelta patches need the xdelta3 program, which was not found. Install xdelta3, or \
             use BPS"
                .into(),
        )
    })
}

/// The descriptor of an open file, for xdelta3 to read it through.
fn descriptor(source: &FileSource) -> Result<RawFd, HexError> {
    source
        .fd()
        .ok_or_else(|| HexError::Io("the file is not open on disk".into()))
}

/// Whether xdelta3 is installed, so xdelta patches can be made and applied.
pub fn xdelta_available() -> bool {
    standalone_patch::locate_xdelta3().is_some()
}

/// The xdelta3 in use and its version banner (`Xdelta version 3.0.11, …`),
/// when one is installed.
pub fn xdelta_version() -> Option<(std::path::PathBuf, String)> {
    let tool = standalone_patch::locate_xdelta3()?;
    let version = standalone_patch::xdelta3_version(&tool).unwrap_or_else(|| "unknown".into());
    Some((tool, version))
}

/// For tests: the xdelta3 they must run with. Missing xdelta3 fails the
/// test, unless `EMUWIZ_ALLOW_NO_XDELTA3=1` asks to skip it; a skip is then
/// printed as SKIPPED (the test harness itself has no skipped state).
#[cfg(test)]
pub(crate) fn xdelta_for_test(test: &str) -> bool {
    match xdelta_version() {
        Some((tool, version)) => {
            eprintln!("{test}: using {} ({version})", tool.display());
            true
        }
        None if std::env::var_os("EMUWIZ_ALLOW_NO_XDELTA3").is_some_and(|v| v == "1") => {
            eprintln!("SKIPPED {test}: xdelta3 is not installed (EMUWIZ_ALLOW_NO_XDELTA3=1)");
            false
        }
        None => panic!(
            "{test} needs xdelta3 on PATH and it was not found. Install xdelta3, or set \
             EMUWIZ_ALLOW_NO_XDELTA3=1 to skip this test (it is then printed as SKIPPED, not run)"
        ),
    }
}

/// The path a child reads `fd` through.
fn fd_path(fd: RawFd) -> String {
    format!("/dev/fd/{fd}")
}

/// Runs xdelta3 with `arguments`, letting the child inherit `inherit`
/// (each is close-on-exec in this process), and hands its output to
/// `sink`, at most `limit` bytes of it.
fn run_xdelta(
    arguments: &[String],
    inherit: Vec<RawFd>,
    length: u64,
    limit: u64,
    sink: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), HexError> {
    let tool = xdelta_tool()?;
    let mut command = Command::new(tool);
    // -D/-R: never start an external (de)compressor named by a patch.
    command.args(["-D", "-R", "-q"]).args(arguments);
    let outcome = run_supervised(
        command,
        xdelta_limits(length),
        xdelta_time(length),
        limit,
        sink,
        Some(Box::new(move || {
            for &fd in &inherit {
                // SAFETY: runs in the forked child before exec; fcntl on a
                // descriptor number is async-signal-safe.
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                if flags < 0
                    || unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        })),
    );
    match outcome {
        Ok(outcome) if outcome.status.success() => Ok(()),
        Ok(outcome) => {
            let said = String::from_utf8_lossy(&outcome.stderr);
            let said = said.lines().next().unwrap_or("").trim();
            Err(HexError::Unsupported(format!(
                "xdelta3 could not use this patch{}{}",
                if said.is_empty() { "" } else { ": " },
                said.chars().take(200).collect::<String>()
            )))
        }
        Err(ProcessError::Sink { detail }) if detail == CANCELLED => Err(HexError::Cancelled),
        Err(ProcessError::Sink { detail }) => Err(HexError::Io(detail)),
        Err(ProcessError::OutputLimitExceeded { .. }) => Err(HexError::Unsupported(
            "xdelta3's result would not fit: it is larger than allowed or than the free space"
                .into(),
        )),
        Err(ProcessError::Timeout) => Err(HexError::Unsupported(format!(
            "xdelta3 took longer than {} seconds and was stopped",
            xdelta_time(length).as_secs()
        ))),
        Err(error) => Err(HexError::Io(format!("xdelta3: {error:?}"))),
    }
}

const CANCELLED: &str = "stopped";

/// Applies an xdelta patch with xdelta3, the result streamed straight into
/// a staged new file. xdelta3 checks each window of the result against the
/// patch's own Adler-32 checksums.
fn apply_xdelta(
    base: &FileSource,
    patch: &FileSource,
    destination: &Path,
    progress: &Progress,
) -> Result<Applied, HexError> {
    let staged = Staged::create(destination)?;
    let result = (|| {
        // xdelta does not say how large its result is: ask for at least
        // the base's size free, and stop the run if it would not fit.
        let free = staged.require_space(base.len(), SPACE_MARGIN)?;
        let limit = MAX_DECLARED_OUTPUT_BYTES.min(free - SPACE_MARGIN);
        let file = staged.file();
        let mut summer = Summer::new();
        let mut written = 0u64;
        let mut failed = None;
        let total = base.len().max(1);
        let (base_fd, patch_fd) = (descriptor(base)?, descriptor(patch)?);
        run_xdelta(
            &[
                "-d".into(),
                "-c".into(),
                "-s".into(),
                fd_path(base_fd),
                fd_path(patch_fd),
            ],
            vec![base_fd, patch_fd],
            base.len(),
            limit,
            |chunk| {
                if progress.step(written.min(total), total).is_err() {
                    return Err(CANCELLED.into());
                }
                if let Err(error) = file.write_all_at(chunk, written) {
                    failed = Some(error.to_string());
                    return Err(format!("{}: {error}", destination.display()));
                }
                summer.update(chunk);
                written += chunk.len() as u64;
                Ok(())
            },
        )?;
        // Both were read through pinned descriptors; refuse if either
        // changed meanwhile.
        base.unchanged()?;
        patch.unchanged()?;
        staged.finish()?;
        Ok((written, summer.finish()))
    })();
    match result {
        Ok((length, sums)) => {
            staged.publish()?;
            Ok(Applied {
                format: LargePatchFormat::Xdelta,
                length,
                sums,
            })
        }
        Err(error) => {
            staged.discard();
            Err(error)
        }
    }
}

/// A pipe whose read end a child inherits; both ends close-on-exec here.
fn pipe() -> Result<(File, File), HexError> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid two-element out-parameter.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(HexError::Io(format!(
            "pipe: {}",
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: both descriptors were just created and are owned by nothing else.
    Ok(unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) })
}

impl SectionedDocument {
    /// Exports the edits as an xdelta patch against the original, written as
    /// a new file. The edited view is streamed to xdelta3 through a pipe,
    /// so no edited copy is made on disk. Before the patch is kept it is
    /// decoded again and checked byte for byte against the edited view.
    pub fn export_xdelta(&self, destination: &Path, progress: &Progress) -> Result<(), HexError> {
        if !self.is_modified() {
            return Err(super::patch_export::PatchExportError::NoChanges.into());
        }
        // EmuWiz applies xdelta results up to 4 GiB; never make a patch it
        // could not apply again.
        if self.len() > MAX_DECLARED_OUTPUT_BYTES {
            return Err(HexError::Unsupported(format!(
                "xdelta patches in EmuWiz cover files up to {} GiB; this file is larger. \
                 Save a copy instead.",
                MAX_DECLARED_OUTPUT_BYTES >> 30
            )));
        }
        let Some(source_fd) = self.source_fd() else {
            return Err(HexError::Unsupported(
                "xdelta export needs the original file on disk".into(),
            ));
        };
        xdelta_tool()?;
        let staged = Staged::create(destination)?;
        let result = (|| {
            staged.require_space(0, SPACE_MARGIN)?;
            let total = self.len();
            let file = staged.file();
            let mut written = 0u64;
            let (reader, mut writer) = pipe()?;
            let encoded = std::thread::scope(|scope| {
                let feeder = scope.spawn(move || -> Result<(), HexError> {
                    let mut buffer = vec![0; SCAN_BYTES];
                    let mut at = 0;
                    while at < total {
                        progress.step(at / 2, total)?;
                        let length = (total - at).min(SCAN_BYTES as u64) as usize;
                        self.read_working(at, &mut buffer[..length])?;
                        // A refused write means xdelta3 stopped; its own
                        // outcome says why.
                        if writer.write_all(&buffer[..length]).is_err() {
                            return Ok(());
                        }
                        at += length as u64;
                    }
                    Ok(())
                    // `writer` closes here: the end of the edited view.
                });
                let run = run_xdelta(
                    &[
                        "-e".into(),
                        "-c".into(),
                        "-s".into(),
                        fd_path(source_fd),
                        fd_path(reader.as_raw_fd()),
                    ],
                    vec![source_fd, reader.as_raw_fd()],
                    total,
                    MAX_PATCH_BYTES as u64,
                    |chunk| {
                        if progress.is_cancelled() {
                            return Err(CANCELLED.into());
                        }
                        file.write_all_at(chunk, written)
                            .map_err(|error| format!("{}: {error}", destination.display()))?;
                        written += chunk.len() as u64;
                        Ok(())
                    },
                );
                // Let a feeder still writing see the pipe closed.
                drop(reader);
                let fed = feeder.join().unwrap_or_else(|_| {
                    Err(HexError::Io("the edited view could not be read".into()))
                });
                run.map_err(|error| match error {
                    HexError::Unsupported(why) if why.contains("would not fit") => {
                        HexError::Unsupported(format!(
                            "The changes make an xdelta patch over {} MiB, more than EmuWiz can \
                             apply again. Save a copy instead",
                            MAX_PATCH_BYTES >> 20
                        ))
                    }
                    other => other,
                })?;
                fed
            });
            encoded?;
            self.source_unchanged()?;
            // Prove it: decode the patch just written and compare every byte.
            let mut at = 0u64;
            let mut expected = Vec::new();
            run_xdelta(
                &[
                    "-d".into(),
                    "-c".into(),
                    "-s".into(),
                    fd_path(source_fd),
                    fd_path(file.as_raw_fd()),
                ],
                vec![source_fd, file.as_raw_fd()],
                total,
                total,
                |chunk| {
                    if progress.step(total / 2 + at / 2, total).is_err() {
                        return Err(CANCELLED.into());
                    }
                    expected.resize(chunk.len(), 0);
                    self.read_working(at, &mut expected)
                        .map_err(|error| error.to_string())?;
                    if expected != chunk {
                        return Err(format!(
                            "the patch does not reproduce the edited bytes near {at:X}"
                        ));
                    }
                    at += chunk.len() as u64;
                    Ok(())
                },
            )
            .map_err(|error| match error {
                HexError::Io(why) if why.contains("does not reproduce") => HexError::Patch(
                    super::patch_export::PatchExportError::VerificationFailed(why),
                ),
                other => other,
            })?;
            if at != total {
                return Err(HexError::Patch(
                    super::patch_export::PatchExportError::VerificationFailed(format!(
                        "the patch makes {at} bytes, not {total}"
                    )),
                ));
            }
            self.source_unchanged()?;
            progress.step(total, total)?;
            staged.finish()
        })();
        match result {
            Ok(()) => staged.publish(),
            Err(error) => {
                staged.discard();
                Err(error)
            }
        }
    }
}

#[cfg(test)]
#[path = "large_patch_tests.rs"]
mod tests;
