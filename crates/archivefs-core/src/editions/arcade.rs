//! Arcade editions: what a set's MAME description says, and whether the
//! *installed* MAME could play it from what the library holds.
//!
//! Three different facts, never merged:
//!
//! * the catalogue (MAME 0.174) audit: the set's files are all there, as that
//!   version lists them, and which sets are one family;
//! * the installed MAME's own `-listxml`: whether it knows the set, says it
//!   works, and which files, BIOS, devices and CHDs *it* needs, matched to the
//!   checksums the library recorded;
//! * whether the game was seen to run. Nothing here says so.
//!
//! The installed MAME is asked for machine data only. It opens no ROM, reads
//! no configuration and writes none.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use crate::bounded_paths::PathGate;

use super::tokens::{EditionClass, EditionTokens, note, revision};
use crate::playing_library::RevisionNumber;

pub type Sha1 = [u8; 20];

/// A set's files by name, with the checksum recorded for each (when one was).
pub type SetFiles = HashMap<String, Option<Sha1>>;

#[derive(Debug, Clone)]
struct NeededRom {
    name: String,
    sha1: Sha1,
    crc: Option<u32>,
    /// Logic-chip data: MAME warns when it differs and emulates without it.
    logic_chip: bool,
}

/// Longest the installed MAME may take to print its machine data.
const LISTXML_TIMEOUT: Duration = Duration::from_secs(90);
const LISTXML_LIMIT: u64 = 1 << 30;

pub fn parse_sha1(text: &str) -> Option<Sha1> {
    let text = text.trim().as_bytes();
    if text.len() != 40 {
        return None;
    }
    let mut out = [0; 20];
    for (byte, pair) in out.iter_mut().zip(text.chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Descriptions
// ---------------------------------------------------------------------------

fn region_word(word: &str) -> Option<&'static str> {
    Some(match word {
        "World" | "Worldwide" => "World",
        "Euro" | "Europe" | "European" | "EU" => "Europe",
        "UK" => "United Kingdom",
        "US" | "USA" | "U.S." | "U.S.A." | "U.S" | "U.S.A" => "USA",
        "Japan" | "Japanese" => "Japan",
        "Asia" => "Asia",
        "Korea" | "Korean" => "Korea",
        "Taiwan" => "Taiwan",
        "China" | "Chinese" => "China",
        "Brazil" => "Brazil",
        "Germany" => "Germany",
        "France" => "France",
        "Italy" => "Italy",
        "Spain" => "Spain",
        "Hispanic" => "Hispanic",
        "Australia" => "Australia",
        "Canada" => "Canada",
        "Netherlands" => "Netherlands",
        "Russia" => "Russia",
        _ => return None,
    })
}

fn language_word(word: &str) -> Option<&'static str> {
    Some(match word {
        "English" => "En",
        "German" => "De",
        "French" => "Fr",
        "Italian" => "It",
        "Spanish" => "Es",
        "Dutch" => "Nl",
        "Portuguese" => "Pt",
        _ => return None,
    })
}

/// Konami's own board codes, `ver EAA`: the first letter is the region. Read
/// only for Konami, after `ver`/`version`, and only as three capitals.
fn konami_region(word: &str) -> Option<&'static str> {
    if word.len() != 3 || !word.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(match word.as_bytes()[0] {
        b'J' => "Japan",
        b'U' => "USA",
        b'E' => "Europe",
        b'A' => "Asia",
        b'K' => "Korea",
        _ => return None,
    })
}

/// A six-digit build date (`World 910522`), comparable as a revision.
fn build_date(word: &str) -> Option<RevisionNumber> {
    if word.len() != 6 || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u16 = word[..2].parse().ok()?;
    let month: u16 = word[2..4].parse().ok()?;
    let day: u16 = word[4..].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Two-digit years: 70-99 are 19xx.
    let year = if year >= 70 { year } else { year + 100 };
    Some(RevisionNumber {
        major: year * 100 + month,
        minor: day,
        letter: '\0',
    })
}

/// Reads one MAME description and manufacturer. An unmarked set has no
/// region and no language: neither is assumed.
pub fn arcade_tokens(description: &str, manufacturer: Option<&str>) -> EditionTokens {
    let mut tokens = EditionTokens {
        title: description
            .split(" (")
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
        edition_key: description.trim().to_string(),
        ..EditionTokens::default()
    };
    let maker = manufacturer.unwrap_or_default().to_ascii_lowercase();
    let konami = maker.contains("konami");
    let mut class = EditionClass::Official;
    if maker.contains("bootleg") {
        class = class.max(EditionClass::Pirate);
    }
    if maker.contains("hack") {
        class = class.max(EditionClass::Hack);
    }
    let mut after_title = String::new();
    let mut rest = description;
    while let Some(start) = rest.find('(') {
        let Some(end) = rest[start..].find(')') else {
            break;
        };
        after_title.push_str(&rest[start + 1..start + end]);
        after_title.push(',');
        rest = &rest[start + end + 1..];
    }
    let lower = after_title.to_ascii_lowercase();
    let has_word = |wanted: &str| {
        lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|word| word == wanted)
    };
    if has_word("bootleg") || has_word("bootlegs") || has_word("pirate") {
        class = class.max(EditionClass::Pirate);
    }
    if has_word("hack") {
        class = class.max(EditionClass::Hack);
    }
    if has_word("prototype") || has_word("beta") || lower.contains("location test") {
        class = class.max(EditionClass::PreRelease);
    }
    tokens.class = class;
    for part in after_title.split(',').map(str::trim) {
        let words: Vec<&str> = part
            .split([' ', '/', '~'])
            .map(|word| word.trim_matches(|ch: char| matches!(ch, '\'' | '"' | ':' | ';')))
            .filter(|word| !word.is_empty())
            .collect();
        for (at, word) in words.iter().enumerate() {
            if let Some(region) = region_word(word) {
                note(&mut tokens.regions, region);
            } else if let Some(language) = language_word(word) {
                note(&mut tokens.languages, language);
            }
            let previous = at.checked_sub(1).map(|at| words[at].to_ascii_lowercase());
            let versioned = previous
                .as_deref()
                .is_some_and(|word| matches!(word, "ver" | "ver." | "version"));
            if konami
                && versioned
                && let Some(region) = konami_region(word)
            {
                note(&mut tokens.regions, region);
            }
            let found = build_date(word).or_else(|| {
                let previous = previous.as_deref()?;
                if matches!(previous, "rev" | "rev." | "revision") {
                    revision(&format!("Rev {word}"))
                } else if versioned {
                    revision(&format!("v{}", word.trim_start_matches(['v', 'V'])))
                } else {
                    None
                }
            });
            match (found, tokens.revision) {
                (Some(found), Some(seen)) if found != seen => tokens.contradictory_revision = true,
                (Some(found), None) => tokens.revision = Some(found),
                _ => {}
            }
        }
    }
    // A description that names two regions (an unlicensed copy of one release
    // sold elsewhere) still lists both; the better one ranks.
    tokens
}

// ---------------------------------------------------------------------------
// The installed MAME
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Machine {
    preliminary: bool,
    imperfect: bool,
    not_runnable: bool,
    /// BIOS or device.
    support: bool,
    clone_of: Option<String>,
    rom_of: Option<String>,
    roms: Vec<NeededRom>,
    disks: Vec<String>,
    devices: Vec<String>,
}

/// The installed MAME's machine data.
#[derive(Debug, Clone, Default)]
pub struct InstalledMame {
    /// `0.264`.
    pub version: String,
    machines: HashMap<String, Machine>,
}

fn attribute(element: &BytesStart<'_>, name: &[u8]) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == name)
        .and_then(|attribute| {
            let text = std::str::from_utf8(&attribute.value).ok()?;
            quick_xml::escape::unescape(text)
                .ok()
                .map(|text| text.into_owned())
        })
}

#[derive(Default)]
struct Building {
    name: String,
    machine: Machine,
    bios: Vec<(String, bool)>,
    roms: Vec<(NeededRom, Option<String>)>,
}

impl Building {
    fn finish(mut self) -> (String, Machine) {
        // Files of a BIOS version MAME does not start by default are never
        // needed. Unless the list names a version it does not declare.
        let default = self
            .bios
            .iter()
            .find(|(_, default)| *default)
            .or(self.bios.first())
            .map(|(name, _)| name.clone());
        let trusted = self.roms.iter().all(|(_, bios)| {
            bios.as_ref()
                .is_none_or(|bios| self.bios.iter().any(|(name, _)| name == bios))
        });
        self.machine.roms = self
            .roms
            .into_iter()
            .filter(|(_, bios)| !trusted || bios.is_none() || *bios == default)
            .map(|(rom, _)| rom)
            .collect();
        (self.name, self.machine)
    }
}

impl InstalledMame {
    /// Reads `-listxml` output. A truncated document is an error: half the
    /// machine list must never read as "this MAME does not know the set".
    pub fn parse(input: impl Read) -> Result<Self, String> {
        let mut reader = Reader::from_reader(BufReader::with_capacity(1 << 20, input));
        let mut buffer = Vec::new();
        let mut mame = Self::default();
        let mut building: Option<Building> = None;
        let mut closed = false;
        loop {
            buffer.clear();
            let event = reader
                .read_event_into(&mut buffer)
                .map_err(|error| format!("unreadable MAME machine data: {error}"))?;
            let empty = matches!(event, Event::Empty(_));
            match event {
                Event::Eof => break,
                Event::Start(element) | Event::Empty(element) => {
                    let yes = |name: &[u8]| attribute(&element, name).as_deref() == Some("yes");
                    let tag = element.name();
                    if tag.as_ref() == b"mame" {
                        mame.version = attribute(&element, b"build")
                            .unwrap_or_default()
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_string();
                        continue;
                    }
                    if tag.as_ref() == b"machine" {
                        let machine = Building {
                            name: attribute(&element, b"name").unwrap_or_default(),
                            machine: Machine {
                                support: yes(b"isbios") || yes(b"isdevice"),
                                not_runnable: attribute(&element, b"runnable").as_deref()
                                    == Some("no"),
                                clone_of: attribute(&element, b"cloneof"),
                                rom_of: attribute(&element, b"romof"),
                                ..Machine::default()
                            },
                            ..Building::default()
                        };
                        if empty {
                            let (name, machine) = machine.finish();
                            mame.machines.insert(name, machine);
                        } else {
                            building = Some(machine);
                        }
                        continue;
                    }
                    let Some(current) = &mut building else {
                        continue;
                    };
                    let no_dump = || attribute(&element, b"status").as_deref() == Some("nodump");
                    match tag.as_ref() {
                        b"driver" => {
                            let status = attribute(&element, b"status");
                            let emulation = attribute(&element, b"emulation");
                            let says = |word: &str| {
                                status.as_deref() == Some(word)
                                    || emulation.as_deref() == Some(word)
                            };
                            current.machine.preliminary = says("preliminary");
                            current.machine.imperfect = says("imperfect");
                        }
                        b"biosset" => {
                            if let Some(name) = attribute(&element, b"name") {
                                current.bios.push((name, yes(b"default")));
                            }
                        }
                        b"rom" if !no_dump() && !yes(b"optional") => {
                            if let Some(sha1) =
                                attribute(&element, b"sha1").as_deref().and_then(parse_sha1)
                            {
                                let rom = NeededRom {
                                    name: attribute(&element, b"name").unwrap_or_default(),
                                    sha1,
                                    crc: attribute(&element, b"crc")
                                        .and_then(|crc| u32::from_str_radix(&crc, 16).ok()),
                                    logic_chip: attribute(&element, b"region")
                                        .is_some_and(|region| region.contains("pld")),
                                };
                                current.roms.push((rom, attribute(&element, b"bios")));
                            }
                        }
                        b"disk" if !no_dump() && !yes(b"optional") => {
                            if let Some(name) = attribute(&element, b"name") {
                                current.machine.disks.push(name);
                            }
                        }
                        b"device_ref" => {
                            if let Some(name) = attribute(&element, b"name")
                                && !current.machine.devices.contains(&name)
                            {
                                current.machine.devices.push(name);
                            }
                        }
                        _ => {}
                    }
                }
                Event::End(element) => match element.name().as_ref() {
                    b"machine" => {
                        if let Some(done) = building.take() {
                            let (name, machine) = done.finish();
                            mame.machines.insert(name, machine);
                        }
                    }
                    b"mame" => closed = true,
                    _ => {}
                },
                _ => {}
            }
        }
        if !closed || mame.machines.is_empty() || mame.version.is_empty() {
            return Err("MAME's machine data was incomplete".into());
        }
        Ok(mame)
    }

    /// Asks the installed MAME. Bounded, read only, no shell.
    pub fn query(executable: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self, String> {
        let mut child = Command::new(executable)
            .args(["-noreadconfig", "-nowriteconfig", "-listxml"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| format!("the installed MAME could not be asked: {error}"))?;
        let output = child.stdout.take().ok_or("no output from MAME")?;
        let deadline = Instant::now() + LISTXML_TIMEOUT;
        let stop = Arc::new(AtomicBool::new(false));
        let pipe = BoundedPipe {
            output,
            stop: stop.clone(),
            deadline,
        };
        let parser = std::thread::spawn(move || Self::parse(pipe.take(LISTXML_LIMIT)));
        let mut stopped = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if cancelled() => stopped = Some("stopped"),
                Ok(None) if Instant::now() >= deadline => stopped = Some("MAME took too long"),
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(_) => stopped = Some("MAME could not be followed"),
            }
            // SAFETY: the group is our own just-started, unreaped child's.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            break None;
        };
        // MAME has ended, but something it started may still hold the pipe.
        while stopped.is_none() && !parser.is_finished() {
            if cancelled() {
                stopped = Some("stopped");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(stopped.is_some(), Ordering::Relaxed);
        let parsed = parser
            .join()
            .map_err(|_| "MAME's machine data could not be read".to_string())?;
        match (stopped, status) {
            (Some(why), _) => Err(why.into()),
            (None, Some(status)) if status.success() => parsed,
            _ => Err("the installed MAME reported an error".into()),
        }
    }
}

/// MAME's output. A read never outlasts the deadline or a stop, whoever still
/// holds the other end.
struct BoundedPipe {
    output: std::process::ChildStdout,
    stop: Arc<AtomicBool>,
    deadline: Instant,
}

impl Read for BoundedPipe {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Relaxed) || Instant::now() >= self.deadline {
                return Err(std::io::Error::other("MAME took too long or was stopped"));
            }
            let mut poll = libc::pollfd {
                fd: self.output.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for an open descriptor.
            match unsafe { libc::poll(&mut poll, 1, 50) } {
                0 => {}
                ready if ready > 0 => return self.output.read(buffer),
                _ => {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }
}

/// What the installed MAME needs for one set, against what the library holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArcadeCheck {
    /// The installed MAME has a machine of this name.
    pub known: bool,
    /// The installed MAME says it can be run.
    pub runnable: bool,
    /// The installed MAME says it does not work.
    pub not_working: bool,
    /// Seen not to run here before.
    pub seen_failing: bool,
    pub imperfect: bool,
    /// Needed ROMs with no file of that name. MAME will not start.
    pub missing_roms: usize,
    /// ROMs that are there with other contents. MAME starts with a warning.
    pub differing_roms: usize,
    /// The same, in logic-chip data only.
    pub differing_chips: usize,
    pub missing_disks: Vec<String>,
    /// CHDs that are there. Their contents are not checked.
    pub disks_present: usize,
    /// Sets that are there but whose files were never checksummed.
    pub unchecked: BTreeSet<String>,
    /// Other sets this one takes files from: parent, BIOS, device.
    pub uses: BTreeSet<String>,
}

impl ArcadeCheck {
    pub fn has_files(&self) -> bool {
        self.missing_roms == 0 && self.missing_disks.is_empty()
    }

    pub fn can_play(&self) -> bool {
        self.known && self.runnable && !self.not_working && !self.seen_failing && self.has_files()
    }
}

/// A set's recorded checksums, and the folder that set is in.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub folder: PathBuf,
    pub files: SetFiles,
}

/// A folder's listings, by set.
type FolderListings = HashMap<String, Rc<Vec<Listing>>>;

/// What the library holds, for [`InstalledMame::check_set`].
pub struct Holdings<'a> {
    /// Sets that are in the library now, in one known place.
    pub recorded: &'a HashMap<String, Recorded>,
    gate: &'a PathGate,
    listed: RefCell<HashMap<PathBuf, FolderListings>>,
    /// Storage did not answer: nothing was learned, so no check may use it.
    unanswered: Cell<bool>,
}

/// What is known of a set no checksums were recorded for.
enum Listing {
    /// A folder: names only.
    Folder(HashSet<String>),
    /// A zip's own file list: name and CRC. Nothing in it is unpacked.
    Zip(Vec<(String, u32)>),
    /// Something that is there and cannot be listed.
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Found {
    Matches,
    Unchecked,
    Differs,
    Absent,
}

impl<'a> Holdings<'a> {
    pub fn new(recorded: &'a HashMap<String, Recorded>, gate: &'a PathGate) -> Self {
        Self {
            recorded,
            gate,
            listed: Default::default(),
            unanswered: Cell::new(false),
        }
    }

    fn ask<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if self.unanswered.get() {
            return None;
        }
        let answer = self.gate.ask(path, look);
        self.unanswered.set(answer.is_none());
        answer
    }

    /// The checksums recorded for `set`, if that set is the one in `root`.
    fn recorded_in(&self, root: &Path, set: &str) -> Option<&SetFiles> {
        self.recorded
            .get(set)
            .filter(|recorded| recorded.folder == root)
            .map(|recorded| &recorded.files)
    }

    fn listed(&self, root: &Path, set: &str) -> Rc<Vec<Listing>> {
        let known = self.listed.borrow();
        if let Some(known) = known.get(root).and_then(|sets| sets.get(set)) {
            return known.clone();
        }
        drop(known);
        let mut found = Vec::new();
        if safe_name(set) {
            let is_file = |path: PathBuf| {
                let at = path.clone();
                self.ask(&path, move || {
                    std::fs::metadata(at).is_ok_and(|file| file.is_file())
                })
                .unwrap_or(false)
            };
            if self.recorded_in(root, set).is_none() {
                let folder = root.join(set);
                let at = folder.clone();
                let names = self.ask(&folder, move || {
                    Some(
                        std::fs::read_dir(at)
                            .ok()?
                            .flatten()
                            .take(MAX_LISTED)
                            .filter_map(|file| file.file_name().into_string().ok())
                            .collect(),
                    )
                });
                found.extend(names.flatten().map(Listing::Folder));
            }
            let zip = root.join(format!("{set}.zip"));
            if is_file(zip.clone()) {
                let at = zip.clone();
                let listing = self.ask(&zip, move || zip_listing(&at).unwrap_or(Listing::Closed));
                found.extend(listing);
            }
            if is_file(root.join(format!("{set}.7z"))) {
                found.push(Listing::Closed);
            }
        }
        let found = Rc::new(found);
        self.listed
            .borrow_mut()
            .entry(root.to_path_buf())
            .or_default()
            .insert(set.to_string(), found.clone());
        found
    }

    /// Whether the set, in one of `roots`, has the file. MAME finds an unpacked
    /// file by its name, and one in a zip by its CRC or name.
    fn find(&self, roots: &[PathBuf], set: &str, rom: &NeededRom) -> Found {
        let mut best = Found::Absent;
        for root in roots {
            let recorded = self
                .recorded_in(root, set)
                .map(|files| files.get(&rom.name));
            best = best.min(match recorded.flatten() {
                Some(Some(sha1)) if *sha1 == rom.sha1 => return Found::Matches,
                Some(Some(_)) => Found::Differs,
                Some(None) => Found::Unchecked,
                None => Found::Absent,
            });
            for listing in self.listed(root, set).iter() {
                best = best.min(match listing {
                    Listing::Closed => Found::Unchecked,
                    Listing::Folder(files) if files.contains(&rom.name) => Found::Unchecked,
                    Listing::Folder(_) => Found::Absent,
                    Listing::Zip(files) => match rom.crc {
                        Some(crc) if files.iter().any(|(_, held)| *held == crc) => Found::Matches,
                        _ if files
                            .iter()
                            .any(|(name, _)| name.eq_ignore_ascii_case(&rom.name)) =>
                        {
                            Found::Differs
                        }
                        _ => Found::Absent,
                    },
                });
            }
        }
        best
    }

    /// The folder a CHD is in: one of `sets`, or `""` beside them.
    fn disk<'s>(&self, roots: &[PathBuf], sets: &'s [String], disk: &str) -> Option<&'s str> {
        if !safe_name(disk) {
            return None;
        }
        let name = format!("{disk}.chd");
        sets.iter()
            .map(String::as_str)
            .filter(|set| safe_name(set))
            .chain([""])
            .find(|set| {
                roots.iter().any(|root| {
                    let path = root.join(set).join(&name);
                    let at = path.clone();
                    self.ask(&path, move || {
                        std::fs::metadata(at).is_ok_and(|file| file.is_file())
                    })
                    .unwrap_or(false)
                })
            })
    }
}

const MAX_LISTED: usize = 4096;

fn zip_listing(path: &Path) -> Option<Listing> {
    let mut zip = zip::ZipArchive::new(BufReader::new(std::fs::File::open(path).ok()?)).ok()?;
    if zip.len() > MAX_LISTED {
        return None;
    }
    (0..zip.len())
        .map(|at| {
            let file = zip.by_index_raw(at).ok()?;
            let name = file.name().ok()?.rsplit('/').next()?.to_string();
            Some((name, file.crc32()))
        })
        .collect::<Option<Vec<_>>>()
        .map(Listing::Zip)
}

fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\0'])
}

impl InstalledMame {
    /// The set itself, its parent, and every set those take files from.
    fn chain(&self, set: &str) -> Vec<String> {
        let mut chain = vec![set.to_string()];
        let mut at = 0;
        while at < chain.len() && chain.len() < 16 {
            if let Some(machine) = self.machines.get(&chain[at]) {
                for next in [&machine.clone_of, &machine.rom_of].into_iter().flatten() {
                    if !chain.contains(next) {
                        chain.push(next.clone());
                    }
                }
            }
            at += 1;
        }
        chain
    }

    /// What the set needs, against what MAME would find in `roots`: the folders
    /// it is started with. `None` when storage did not answer: a check on part of
    /// the answer is never given.
    pub fn check_set(
        &self,
        set: &str,
        roots: &[PathBuf],
        holdings: &Holdings<'_>,
    ) -> Option<ArcadeCheck> {
        let Some(machine) = self.machines.get(set) else {
            return Some(ArcadeCheck::default());
        };
        let mut check = ArcadeCheck {
            known: true,
            runnable: !machine.not_runnable && !machine.support,
            not_working: machine.preliminary,
            seen_failing: crate::arcade_mame_routing::known_failed(set),
            imperfect: machine.imperfect,
            ..ArcadeCheck::default()
        };
        let chain = self.chain(set);
        let need = |roms: &[NeededRom], providers: &[String], check: &mut ArcadeCheck| {
            for rom in roms {
                // The first provider with the best answer.
                let (found, provider) = providers
                    .iter()
                    .map(|provider| (holdings.find(roots, provider, rom), provider))
                    .min_by_key(|(found, _)| *found)
                    .unwrap_or((Found::Absent, &providers[0]));
                match found {
                    Found::Matches => {}
                    Found::Unchecked => {
                        check.unchecked.insert(provider.clone());
                    }
                    Found::Differs if rom.logic_chip => check.differing_chips += 1,
                    Found::Differs => check.differing_roms += 1,
                    Found::Absent => {
                        check.missing_roms += 1;
                        continue;
                    }
                }
                if provider != set {
                    check.uses.insert(provider.clone());
                }
            }
        };
        need(&machine.roms, &chain, &mut check);
        let mut devices: Vec<&str> = machine.devices.iter().map(String::as_str).collect();
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(device) = devices.pop() {
            if !seen.insert(device) || seen.len() > 512 {
                continue;
            }
            let Some(details) = self.machines.get(device) else {
                continue;
            };
            let mut providers = chain.clone();
            providers.extend(self.chain(device));
            need(&details.roms, &providers, &mut check);
            devices.extend(details.devices.iter().map(String::as_str));
        }
        for disk in &machine.disks {
            match holdings.disk(roots, &chain, disk) {
                Some(provider) => {
                    check.disks_present += 1;
                    if !provider.is_empty() && provider != set {
                        check.uses.insert(provider.to_string());
                    }
                }
                None => check.missing_disks.push(disk.clone()),
            }
        }
        (!holdings.unanswered.get()).then_some(check)
    }
}
