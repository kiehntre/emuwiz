//! Which NES files the genuine Nestopia core can start.
//!
//! Nestopia opens an NES game only when its file carries a cartridge header
//! (iNES / NES 2.0, UNIF) or is a Famicom Disk System image. A headerless
//! dump (the No-Intro `.unh` form, or a `.nes` without its 16-byte header) is
//! not recognised: RetroArch starts, the core refuses the file and RetroArch
//! closes again without showing the game, so EmuWiz used to call the game
//! Ready to play and then finish "successfully" (measured 2026-12-06 with the
//! real `nestopia_libretro.so`, a headered copy of the same game playing
//! normally). Mesen's core and native Mesen start such dumps.
//!
//! Only the genuine core is judged: on a machine where `nestopia_libretro.so`
//! is another core under that name, the file name resolved through links says
//! so and nothing is refused. Anything that cannot be read leaves the game as
//! it was (never a refusal on a guess). Nothing is converted, renamed or
//! written, and no emulator preference is changed.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The plain reason shown instead of Ready to play.
pub const NESTOPIA_NEEDS_HEADER: &str = "This NES game file has no cartridge header, and RetroArch's Nestopia core can't start it: it would open and close again without showing the game. Mesen can start it, so if Mesen is installed choose it for this game on the Launch page. EmuWiz changes nothing by itself.";

const NESTOPIA_CORE_FILE: &str = "nestopia_libretro.so";
const HEAD_BYTES: usize = 16;
const ANSWER_LIMIT: usize = 256;

/// Whether `head` (a cartridge file's first bytes) starts with a header
/// Nestopia reads: iNES / NES 2.0, UNIF or a Famicom Disk System image.
pub fn has_cartridge_header(head: &[u8]) -> bool {
    head.starts_with(b"NES\x1a") || head.starts_with(b"UNIF") || head.starts_with(b"FDS\x1a")
}

/// Whether the core at `core_library` is the genuine Nestopia: its file name
/// once links are resolved.
pub fn is_genuine_nestopia(core_library: &Path) -> bool {
    std::fs::canonicalize(core_library)
        .ok()
        .and_then(|real| real.file_name().map(|name| name.to_owned()))
        .is_some_and(|name| name == NESTOPIA_CORE_FILE)
}

/// Whether a headerless NES dump is what `content` holds: a loose `.nes` /
/// `.unh` file, or the one cartridge member of a ZIP, without a header.
fn is_headerless_dump(content: &Path, platform_id: &str) -> bool {
    let zipped = content
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("zip"));
    let (format, head) = if zipped {
        match crate::zip_cartridge_stage::zip_cartridge_member_head(
            content,
            platform_id,
            HEAD_BYTES,
        ) {
            Some(found) => found,
            None => return false,
        }
    } else {
        let format = match content
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("nes") => "nes",
            Some("unh") => "unh",
            _ => return false,
        };
        let Ok(file) = std::fs::File::open(content) else {
            return false;
        };
        let mut head = Vec::new();
        if std::io::Read::read_to_end(&mut std::io::Read::take(file, HEAD_BYTES as u64), &mut head)
            .is_err()
        {
            return false;
        }
        (format, head)
    };
    // Only the NES cartridge formats a headerless dump can come in; a raw
    // Disk System image (`.fds`) has no header by design.
    matches!(format, "nes" | "unh") && head.len() >= 4 && !has_cartridge_header(&head)
}

type Key = (PathBuf, PathBuf);
type Answers = Mutex<HashMap<Key, bool>>;

fn answers() -> &'static Answers {
    static ANSWERS: OnceLock<Answers> = OnceLock::new();
    ANSWERS.get_or_init(Default::default)
}

/// What an earlier [`nestopia_cannot_start`] found for this game and core,
/// without touching any file: `false` when nothing was found yet. For code on
/// the UI thread, which must never open a game file or a ZIP that may sit on
/// a remote mount; the background check fills this in and the card is
/// projected again when its answer arrives.
pub fn nestopia_cannot_start_cached(
    core_library: &Path,
    platform_id: &str,
    content: &Path,
) -> bool {
    platform_id == "NES"
        && answers().lock().is_ok_and(|map| {
            map.get(&(content.to_path_buf(), core_library.to_path_buf()))
                .copied()
                .unwrap_or(false)
        })
}

/// Whether the NES game `content` cannot be started by the core at
/// `core_library`: it is the genuine Nestopia and the game is a headerless
/// dump. This opens the core's links and the game file (or the ZIP's central
/// directory), so it belongs on a background thread only; the answer is kept
/// for [`nestopia_cannot_start_cached`].
pub fn nestopia_cannot_start(core_library: &Path, platform_id: &str, content: &Path) -> bool {
    if platform_id != "NES" {
        return false;
    }
    let answer = is_genuine_nestopia(core_library) && is_headerless_dump(content, platform_id);
    if let Ok(mut map) = answers().lock() {
        if map.len() >= ANSWER_LIMIT {
            map.clear();
        }
        map.insert((content.to_path_buf(), core_library.to_path_buf()), answer);
    }
    answer
}

#[cfg(test)]
mod tests;
