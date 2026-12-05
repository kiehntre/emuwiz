//! Boot command for a verified CPC disk, derived ONLY from the disk's own
//! AMSDOS directory. Caprice32 stays at the BASIC prompt unless told what to
//! run, so the adapter passes `--autocmd=<command>` (cap32 types it after
//! reset). Anything ambiguous or malformed yields `None` and the user types
//! the command; a guess is never made from the file name.

/// What the emulator is told to type after reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caprice32Autostart {
    /// `run"NAME` (or `run"NAME.EXT`) for the one runnable AMSDOS program.
    Run(String),
    /// `|cpm` for a system-format boot disk with no runnable AMSDOS file.
    Cpm,
}

impl Caprice32Autostart {
    pub fn command(&self) -> String {
        match self {
            Self::Run(name) => format!("run\"{name}"),
            Self::Cpm => "|cpm".to_owned(),
        }
    }
}

const DIRECTORY_SECTORS: u8 = 4;
const DIRECTORY_ENTRY: usize = 32;
const SECTOR_BYTES: usize = 512;
const DATA_FORMAT_FIRST_SECTOR: u8 = 0xC1;
const SYSTEM_FORMAT_FIRST_SECTOR: u8 = 0x41;

/// Directory of a DSK image (standard or extended CPCEMU container). `None`
/// for anything outside the two AMSDOS formats or any out-of-bounds field.
pub fn autostart_for_dsk(image: &[u8]) -> Option<Caprice32Autostart> {
    let disk = Disk::parse(image)?;
    let first = disk.track(0, 0)?.sectors.iter().map(|s| s.id).min()?;
    let (directory_track, system_format) = match first {
        DATA_FORMAT_FIRST_SECTOR => (0, false),
        SYSTEM_FORMAT_FIRST_SECTOR => (2, true),
        _ => return None,
    };
    let track = disk.track(directory_track, 0)?;
    let mut directory = Vec::with_capacity(SECTOR_BYTES * DIRECTORY_SECTORS as usize);
    for index in 0..DIRECTORY_SECTORS {
        let data = track.sector(first + index)?;
        if data.len() != SECTOR_BYTES {
            return None;
        }
        directory.extend_from_slice(data);
    }
    let mut programs: Vec<(String, String)> = Vec::new();
    for entry in directory.chunks_exact(DIRECTORY_ENTRY) {
        // User 0 only (what RUN" sees by default); first extent only.
        if entry[0] != 0 || entry[12] != 0 {
            continue;
        }
        let name = amsdos_text(&entry[1..9])?;
        let extension = amsdos_text(&entry[9..12])?;
        if name.is_empty() {
            return None;
        }
        if matches!(extension.as_str(), "" | "BAS" | "BIN") {
            programs.push((name, extension));
        }
    }
    let mut names: Vec<&str> = programs.iter().map(|(n, _)| n.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    match names.as_slice() {
        // One program name: type it as a user would and let AMSDOS resolve
        // the blank, .BAS, .BIN order itself.
        [only] => Some(Caprice32Autostart::Run((*only).to_owned())),
        [] if system_format => Some(Caprice32Autostart::Cpm),
        [] => None,
        _ => {
            let basic: Vec<_> = programs.iter().filter(|(_, e)| e == "BAS").collect();
            // A loader saved without an extension beside the `.BIN` parts it
            // loads (BLASTERO, BLASTER1.BIN, BLASTER2.BIN) is the one name a
            // user types. Only when it is the single such file.
            let plain: Vec<_> = programs.iter().filter(|(_, e)| e.is_empty()).collect();
            match (basic.as_slice(), plain.as_slice()) {
                ([(name, _)], _) => Some(Caprice32Autostart::Run(format!("{name}.BAS"))),
                ([], [(name, _)]) => Some(Caprice32Autostart::Run(name.clone())),
                _ => None,
            }
        }
    }
}

/// Upper-case A-Z, 0-9, `-` and `_` only (attribute bits stripped, padding
/// spaces trimmed). Anything else could be misread by cap32's key parser or
/// AMSDOS, so the whole disk is treated as "no safe autostart".
fn amsdos_text(raw: &[u8]) -> Option<String> {
    let text: String = raw.iter().map(|b| char::from(b & 0x7F)).collect();
    let text = text.trim_end_matches(' ');
    text.chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-' || c == '_')
        .then(|| text.to_owned())
}

struct Sector<'a> {
    id: u8,
    data: &'a [u8],
}

struct Track<'a> {
    sectors: Vec<Sector<'a>>,
}

impl Track<'_> {
    fn sector(&self, id: u8) -> Option<&[u8]> {
        let mut found = self.sectors.iter().filter(|s| s.id == id);
        let sector = found.next()?;
        // Duplicate sector IDs (copy protection) make "the" directory ambiguous.
        found.next().is_none().then_some(sector.data)
    }
}

struct Disk<'a> {
    image: &'a [u8],
    sides: usize,
    /// (offset, length) per track × side, in CPCEMU order.
    tracks: Vec<(usize, usize)>,
    extended: bool,
}

impl<'a> Disk<'a> {
    fn parse(image: &'a [u8]) -> Option<Self> {
        let extended = super::dsk_container(image)? == super::DskContainer::Extended;
        let header = image.get(..0x100)?;
        let (count, sides) = (usize::from(header[0x30]), usize::from(header[0x31]));
        if count == 0 || !(1..=2).contains(&sides) || count * sides > 0x100 - 0x34 {
            return None;
        }
        let mut tracks = Vec::with_capacity(count * sides);
        let mut offset = 0x100usize;
        for index in 0..count * sides {
            let length = if extended {
                usize::from(header[0x34 + index]) * 256
            } else {
                usize::from(u16::from_le_bytes([header[0x32], header[0x33]]))
            };
            tracks.push((offset, length));
            offset = offset.checked_add(length)?;
        }
        // An image shorter than its own geometry is damaged: no command.
        if offset > image.len() {
            return None;
        }
        Some(Self {
            image,
            sides,
            tracks,
            extended,
        })
    }

    fn track(&self, number: usize, side: usize) -> Option<Track<'a>> {
        let &(offset, length) = self.tracks.get(number * self.sides + side)?;
        let block = self.image.get(offset..offset.checked_add(length)?)?;
        if length < 0x100 || !block.starts_with(b"Track-Info\r\n") {
            return None;
        }
        let count = usize::from(block[0x15]);
        let mut sectors = Vec::with_capacity(count);
        let mut data = 0x100usize;
        for index in 0..count {
            let info = block.get(0x18 + 8 * index..0x20 + 8 * index)?;
            let size = if self.extended {
                usize::from(u16::from_le_bytes([info[6], info[7]]))
            } else {
                128usize.checked_shl(u32::from(info[3].min(6)))?
            };
            let end = data.checked_add(size)?;
            sectors.push(Sector {
                id: info[2],
                data: block.get(data..end)?,
            });
            data = end;
        }
        Some(Track { sectors })
    }
}
