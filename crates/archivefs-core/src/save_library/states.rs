//! DuckStation and PCSX2 save states: which game, which slot, and the
//! screenshot the emulator stored. Read-only, bounded, no links followed.
//!
//! A DuckStation state names its game, its disc code and the game file it was
//! made with in its own header. A PCSX2 state is a ZIP that names none of
//! them inside; PCSX2 puts the disc code in the file name.

use super::StateEmulator;
use serde::Serialize;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Largest state file accepted.
pub const MAX_STATE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SCREENSHOT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SCREENSHOT_SIDE: u32 = 4096;
/// A picture is kept no larger than this, whatever is stored.
const PICTURE_SIDE: u32 = 320;
const MAX_PATH_BYTES: u32 = 4096;
const DUCKSTATION_MAGIC: u32 = 0x4343_5544;
/// The oldest header with the layout read here (a compressed screenshot).
const DUCKSTATION_OLDEST: u32 = 69;
const DUCKSTATION_HEADER: usize = 168 + 12 * 4;
const PCSX2_VERSION_MEMBER: &str = "PCSX2 Savestate Version.id";
const PCSX2_SCREENSHOT: &str = "Screenshot.png";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Slot {
    Number(u32),
    /// Written by the emulator when the game was closed.
    Resume,
    /// The previous contents of a slot, kept by the emulator.
    Backup(Box<Slot>),
    Other,
}

impl Slot {
    pub fn label(&self) -> String {
        match self {
            Self::Number(number) => format!("Slot {number}"),
            Self::Resume => "Resume point".to_string(),
            Self::Backup(of) => format!("{} (previous)", of.label()),
            Self::Other => "Save state".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateInfo {
    pub slot: Slot,
    pub title: Option<String>,
    pub product_code: Option<String>,
    pub code_evidence: &'static str,
    pub game_file: Option<PathBuf>,
    pub version: Option<u32>,
    /// The emulator version a PCSX2 state says it was made with, such as
    /// `2.6.3`. PCSX2 refuses to load a state made by an incompatible version.
    pub made_by: Option<String>,
}

/// RGBA, eight bits each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn named_like_a_state(emulator: StateEmulator, path: &Path) -> bool {
    let name = file_name(path).to_ascii_lowercase();
    match emulator {
        StateEmulator::DuckStation => name.ends_with(".sav") || name.ends_with(".bak"),
        StateEmulator::Pcsx2 => name.ends_with(".p2s") || name.ends_with(".p2s.backup"),
    }
}

/// `SLUS-20915`: four letters, a dash, five digits.
fn disc_code(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    (bytes.len() == 10
        && bytes[..4].iter().all(u8::is_ascii_uppercase)
        && bytes[4] == b'-'
        && bytes[5..].iter().all(u8::is_ascii_digit))
    .then(|| text.to_string())
}

fn slot_from(text: &str) -> Slot {
    if text.eq_ignore_ascii_case("resume") {
        return Slot::Resume;
    }
    text.parse().map_or(Slot::Other, Slot::Number)
}

/// Opens a plain file without following a link, and bounds its size.
pub(crate) fn open_plain(path: &Path, limit: u64) -> Result<(fs::File, u64), String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| format!("cannot be opened: {error}"))?;
    let meta = file
        .metadata()
        .map_err(|error| format!("cannot be read: {error}"))?;
    if !meta.is_file() {
        return Err("not a plain file".into());
    }
    if meta.len() > limit {
        return Err(format!("{} bytes is larger than EmuWiz reads", meta.len()));
    }
    Ok((file, meta.len()))
}

pub fn read_state(emulator: StateEmulator, path: &Path) -> Result<StateInfo, String> {
    match emulator {
        StateEmulator::DuckStation => read_duckstation(path),
        StateEmulator::Pcsx2 => read_pcsx2(path),
    }
}

pub fn screenshot(emulator: StateEmulator, path: &Path) -> Result<Option<Screenshot>, String> {
    match emulator {
        StateEmulator::DuckStation => duckstation_screenshot(path),
        StateEmulator::Pcsx2 => pcsx2_screenshot(path),
    }
}

/// The header fields used, by name.
struct DuckStationHeader {
    version: u32,
    title: String,
    serial: String,
    media_path: (u32, u32),
    screenshot_compression: u32,
    screenshot_size: (u32, u32),
    screenshot: (u32, u32),
}

fn duckstation_header(file: &mut fs::File) -> Result<DuckStationHeader, String> {
    let mut head = [0u8; DUCKSTATION_HEADER];
    file.read_exact(&mut head)
        .map_err(|_| "too short to be a DuckStation save state".to_string())?;
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    if word(0) != DUCKSTATION_MAGIC {
        return Err("not a DuckStation save state".into());
    }
    let text = |from: usize, to: usize| {
        let field = &head[from..to];
        let end = field
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(field.len());
        String::from_utf8_lossy(&field[..end]).trim().to_string()
    };
    Ok(DuckStationHeader {
        version: word(4),
        title: text(8, 136),
        serial: text(136, 168),
        media_path: (word(172), word(168)),
        screenshot_compression: word(180),
        screenshot_size: (word(184), word(188)),
        screenshot: (word(196), word(192)),
    })
}

/// Reads `length` bytes at `offset`, refusing anything past the file's end.
fn read_at(
    file: &mut fs::File,
    total: u64,
    (offset, length): (u32, u32),
    limit: u64,
) -> Option<Vec<u8>> {
    let (offset, length) = (u64::from(offset), u64::from(length));
    if length == 0 || length > limit || offset.checked_add(length)? > total {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = vec![0; usize::try_from(length).ok()?];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn read_duckstation(path: &Path) -> Result<StateInfo, String> {
    let (mut file, total) = open_plain(path, MAX_STATE_BYTES)?;
    let header = duckstation_header(&mut file)?;
    let name = file_name(path);
    let (stem, backup) = match name.to_ascii_lowercase().ends_with(".bak") {
        true => (&name[..name.len() - 4], true),
        false => (name.strip_suffix(".sav").unwrap_or(&name), false),
    };
    let slot = stem
        .rsplit_once('_')
        .map_or(Slot::Other, |(_, slot)| slot_from(slot));
    let game_file = (header.version >= DUCKSTATION_OLDEST)
        .then(|| read_at(&mut file, total, header.media_path, MAX_PATH_BYTES.into()))
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| PathBuf::from(text.trim_end_matches('\0')))
        .filter(|path| path.is_absolute());
    Ok(StateInfo {
        slot: if backup {
            Slot::Backup(Box::new(slot))
        } else {
            slot
        },
        title: (!header.title.is_empty()).then_some(header.title),
        product_code: disc_code(&header.serial),
        code_evidence: "written by DuckStation inside the save state",
        game_file,
        made_by: None,
        version: Some(header.version),
    })
}

fn duckstation_screenshot(path: &Path) -> Result<Option<Screenshot>, String> {
    let (mut file, total) = open_plain(path, MAX_STATE_BYTES)?;
    let header = duckstation_header(&mut file)?;
    let (width, height) = header.screenshot_size;
    if header.version < DUCKSTATION_OLDEST
        || width == 0
        || height == 0
        || width > MAX_SCREENSHOT_SIDE
        || height > MAX_SCREENSHOT_SIDE
    {
        return Ok(None);
    }
    let Some(stored) = read_at(&mut file, total, header.screenshot, MAX_SCREENSHOT_BYTES) else {
        return Ok(None);
    };
    let wanted = u64::from(width) * u64::from(height) * 4;
    if wanted > MAX_SCREENSHOT_BYTES {
        return Ok(None);
    }
    let mut rgba = Vec::new();
    let limit = wanted + 1;
    match header.screenshot_compression {
        0 => rgba = stored,
        1 => {
            flate2::read::ZlibDecoder::new(&stored[..])
                .take(limit)
                .read_to_end(&mut rgba)
                .map_err(|error| error.to_string())?;
        }
        2 => {
            ruzstd::decoding::StreamingDecoder::new(&stored[..])
                .map_err(|error| error.to_string())?
                .take(limit)
                .read_to_end(&mut rgba)
                .map_err(|error| error.to_string())?;
        }
        _ => return Ok(None),
    }
    if rgba.len() as u64 != wanted {
        return Ok(None);
    }
    let picture = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or("the screenshot is not the size it says")?;
    Ok(Some(small(image::DynamicImage::from(picture))))
}

/// Reduced to what is shown.
fn small(picture: image::DynamicImage) -> Screenshot {
    let mut picture = if picture.width().max(picture.height()) > PICTURE_SIDE {
        picture.thumbnail(PICTURE_SIDE, PICTURE_SIDE)
    } else {
        picture
    }
    .into_rgba8();
    // The fourth byte is not always written as opaque.
    for pixel in picture.pixels_mut() {
        pixel[3] = 255;
    }
    Screenshot {
        width: picture.width(),
        height: picture.height(),
        rgba: picture.into_raw(),
    }
}

/// `SLUS-20915 (AA31B5BF).01.p2s` -> code and slot.
fn pcsx2_name(name: &str) -> (Option<String>, Slot) {
    let (name, backup) = match name.strip_suffix(".backup") {
        Some(rest) => (rest, true),
        None => (name, false),
    };
    let stem = name.strip_suffix(".p2s").unwrap_or(name);
    let (head, slot) = match stem.rsplit_once('.') {
        Some((head, slot)) => (head, slot_from(slot)),
        None => (stem, Slot::Other),
    };
    let code = head
        .split_once(" (")
        .filter(|(_, crc)| {
            crc.strip_suffix(')')
                .is_some_and(|crc| crc.len() == 8 && crc.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .and_then(|(code, _)| disc_code(code));
    (
        code,
        if backup {
            Slot::Backup(Box::new(slot))
        } else {
            slot
        },
    )
}

fn pcsx2_archive(path: &Path) -> Result<zip::ZipArchive<fs::File>, String> {
    let (file, _) = open_plain(path, MAX_STATE_BYTES)?;
    let archive = zip::ZipArchive::new(file)
        .map_err(|error| format!("not a readable PCSX2 save state: {error}"))?;
    if archive.index_for_name(PCSX2_VERSION_MEMBER).is_none() {
        return Err("not a PCSX2 save state (it has no version record)".into());
    }
    Ok(archive)
}

/// The version record is 4 bytes of save format, then the emulator version as
/// a NUL-ended text. PCSX2 writes it zstd-compressed (a method the zip reader
/// here does not decode), so the stored bytes are read raw and decoded with the
/// bounded decoder used elsewhere in this file. Anything unexpected is `None`.
fn pcsx2_made_by(archive: &mut zip::ZipArchive<fs::File>) -> Option<String> {
    const MAX_RECORD: u64 = 4096;
    let index = archive.index_for_name(PCSX2_VERSION_MEMBER)?;
    let member = archive.by_index_raw(index).ok()?;
    if member.compressed_size() > MAX_RECORD || member.size() > MAX_RECORD {
        return None;
    }
    let method = member.compression();
    let mut stored = Vec::new();
    member.take(MAX_RECORD + 1).read_to_end(&mut stored).ok()?;
    let record = match method {
        zip::CompressionMethod::Stored => stored,
        // `ZSTD` is `Unsupported(93)` or a named variant depending on which
        // features the build unified, so the constant is compared, not a pattern.
        method if method == zip::CompressionMethod::ZSTD => {
            let mut record = Vec::new();
            ruzstd::decoding::StreamingDecoder::new(&stored[..])
                .ok()?
                .take(MAX_RECORD + 1)
                .read_to_end(&mut record)
                .ok()?;
            record
        }
        _ => return None,
    };
    parse_pcsx2_made_by(&record)
}

fn parse_pcsx2_made_by(record: &[u8]) -> Option<String> {
    let text = record.get(4..)?;
    let text = &text[..text.iter().position(|byte| *byte == 0)?];
    let text = std::str::from_utf8(text).ok()?;
    let version = text.strip_prefix('v').unwrap_or(text);
    let plausible = !version.is_empty()
        && version.len() <= 32
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
    plausible.then(|| version.to_string())
}

fn read_pcsx2(path: &Path) -> Result<StateInfo, String> {
    let mut archive = pcsx2_archive(path)?;
    let made_by = pcsx2_made_by(&mut archive);
    let (product_code, slot) = pcsx2_name(&file_name(path));
    Ok(StateInfo {
        slot,
        title: None,
        product_code,
        code_evidence: "written by PCSX2 in the save state's file name",
        game_file: None,
        made_by,
        version: None,
    })
}

fn pcsx2_screenshot(path: &Path) -> Result<Option<Screenshot>, String> {
    let mut archive = pcsx2_archive(path)?;
    let Some(index) = archive.index_for_name(PCSX2_SCREENSHOT) else {
        return Ok(None);
    };
    let member = archive.by_index(index).map_err(|error| error.to_string())?;
    if member.size() > MAX_SCREENSHOT_BYTES {
        return Ok(None);
    }
    let mut png = Vec::new();
    member
        .take(MAX_SCREENSHOT_BYTES + 1)
        .read_to_end(&mut png)
        .map_err(|error| error.to_string())?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SCREENSHOT_SIDE);
    limits.max_image_height = Some(MAX_SCREENSHOT_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().map_err(|error| error.to_string())?;
    Ok(Some(small(picture)))
}
