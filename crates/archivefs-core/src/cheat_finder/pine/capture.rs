//! A memory capture: main memory as PCSX2 wrote it into a save state.
//!
//! PCSX2 cannot be paused from outside (measured, ledger
//! `caliburn/FINDINGS.md`), so a search does not read a running game byte by
//! byte. It asks PCSX2 for a save state into the session's own scratch slot
//! and reads `eeMemory.bin` from it: one moment of the whole memory. The
//! game keeps running; nothing here says otherwise.
//!
//! A PCSX2 state is a ZIP whose members are Zstandard streams. Read-only,
//! bounded, no links followed.

use std::io::Read;
use std::path::Path;

use super::EE_RAM;
use crate::save_library::states::{MAX_STATE_BYTES, open_plain};

const VERSION_MEMBER: &str = "PCSX2 Savestate Version.id";
const MEMORY_MEMBER: &str = "eeMemory.bin";
/// Most a 32 MiB memory may take in the file (Zstandard never grows it by
/// more than a fraction of a percent).
const MAX_STORED: u64 = EE_RAM as u64 + 1024 * 1024;

/// The 32 MiB of main memory in the save state at `path`.
pub fn ee_memory(path: &Path) -> Result<Vec<u8>, String> {
    let (file, _) = open_plain(path, MAX_STATE_BYTES)?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("not a PCSX2 save state: {e}"))?;
    if archive.index_for_name(VERSION_MEMBER).is_none() {
        return Err("not a PCSX2 save state (it has no version record)".into());
    }
    let index = archive
        .index_for_name(MEMORY_MEMBER)
        .ok_or("the save state has no main memory in it")?;
    let member = archive.by_index_raw(index).map_err(|e| e.to_string())?;
    if member.size() != u64::from(EE_RAM) {
        return Err(format!(
            "the save state's main memory is {} bytes, not the PlayStation 2's 32 MiB",
            member.size()
        ));
    }
    if member.compressed_size() > MAX_STORED {
        return Err("the save state's main memory is larger than EmuWiz reads".into());
    }
    let plain = member.compression() == zip::CompressionMethod::Stored;
    let mut stored = Vec::with_capacity(member.compressed_size() as usize);
    member
        .take(MAX_STORED + 1)
        .read_to_end(&mut stored)
        .map_err(|e| e.to_string())?;
    let memory = if plain {
        stored
    } else {
        // Anything that is not a Zstandard stream fails at its first bytes.
        let mut memory = Vec::with_capacity(EE_RAM as usize);
        ruzstd::decoding::StreamingDecoder::new(&stored[..])
            .map_err(|e| format!("the save state's main memory cannot be read: {e}"))?
            .take(u64::from(EE_RAM) + 1)
            .read_to_end(&mut memory)
            .map_err(|e| format!("the save state's main memory cannot be read: {e}"))?;
        memory
    };
    if memory.len() != EE_RAM as usize {
        return Err("the save state's main memory is not 32 MiB".into());
    }
    Ok(memory)
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
