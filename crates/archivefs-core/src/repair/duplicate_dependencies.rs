//! What else depends on a file being exactly where it is: disc-set
//! descriptors and links.
//!
//! This only ever protects, so it fails closed. A descriptor protects every
//! file it can be read to name, present or not; one that cannot be fully
//! understood protects everything beside and below it; a folder that cannot be
//! listed protects everything in it. Remote and virtual paths are judged by
//! name and never opened.
use super::duplicate_storage::StorageMap;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

/// Extensions whose file only means something together with its companions.
const DESCRIPTOR_EXTENSIONS: &[&str] = &["cue", "gdi", "m3u", "m3u8", "ccd", "mds", "toc"];
/// Companions tied to a same-named descriptor rather than named inside one.
const PAIRED_EXTENSIONS: &[(&str, &str)] = &[
    ("img", "ccd"),
    ("sub", "ccd"),
    ("mdf", "mds"),
    ("iso", "mds"),
    ("bin", "toc"),
];
const MAX_DESCRIPTOR_BYTES: u64 = 1024 * 1024;
/// A link through more links than this is not followed further.
const MAX_LINK_HOPS: usize = 16;

fn lower_extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) fn is_descriptor(path: &Path) -> bool {
    DESCRIPTOR_EXTENSIONS.contains(&lower_extension(path).as_str())
}

fn is_playlist(path: &Path) -> bool {
    matches!(lower_extension(path).as_str(), "m3u" | "m3u8")
}

/// The path with `.` and `..` resolved by name only.
pub(crate) fn clean(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other),
        }
    }
    clean
}

/// Names are compared without case: a sheet written on Windows may differ.
fn key(path: &Path) -> String {
    clean(path).to_string_lossy().to_lowercase()
}

/// Every path `link` leads through, by name, and its real target when no step
/// is on remote or unknown storage.
pub(super) fn link_targets(link: &Path, map: &StorageMap) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut at = link.to_path_buf();
    for _ in 0..MAX_LINK_HOPS {
        let Ok(target) = std::fs::read_link(&at) else {
            if let Ok(real) = std::fs::canonicalize(link)
                && !found.contains(&real)
            {
                found.push(real);
            }
            return found;
        };
        let Some(parent) = at.parent() else {
            return found;
        };
        at = clean(&parent.join(target));
        if found.contains(&at) {
            return found;
        }
        found.push(at.clone());
        if !map.class_of(&at).is_comparable() {
            return found;
        }
    }
    found
}

/// A folder's descriptors and links, or `None` when it cannot all be listed.
struct FolderFacts {
    descriptors: Vec<PathBuf>,
    links: Vec<PathBuf>,
}

fn folder_facts(folder: &Path, map: &StorageMap) -> Option<FolderFacts> {
    if !map.class_of(folder).is_comparable() {
        return None;
    }
    let mut facts = FolderFacts {
        descriptors: Vec::new(),
        links: Vec::new(),
    };
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if entry.file_type().ok()?.is_symlink() {
            facts.links.push(path.clone());
        }
        if is_descriptor(&path) {
            facts.descriptors.push(path);
        }
    }
    Some(facts)
}

/// The folder of `path` and the one above it (where an M3U often sits). The
/// descriptors and links found there need not be library entries themselves.
fn nearby_folders(path: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let parent = path.parent();
    [parent, parent.and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .collect::<Vec<_>>()
        .into_iter()
}

/// One reference in a descriptor: the spellings it may have on disk.
struct Reference {
    spellings: Vec<String>,
    /// The line itself leaves doubt about where the name ends.
    doubtful: bool,
}

fn quoted(text: &str) -> Option<&str> {
    let start = text.find('"')? + 1;
    let end = text.rfind('"')?;
    (end > start).then(|| &text[start..end])
}

/// A name that may be quoted and may be followed by other words.
fn reference(text: &str) -> Option<Reference> {
    let text = text.trim();
    if let Some(name) = quoted(text) {
        return Some(Reference {
            spellings: vec![name.to_string()],
            doubtful: false,
        });
    }
    if text.is_empty() {
        return None;
    }
    let mut spellings = vec![text.to_string()];
    let mut rest = text;
    while let Some((before, _)) = rest.rsplit_once(char::is_whitespace) {
        rest = before.trim_end();
        spellings.push(rest.to_string());
    }
    Some(Reference {
        spellings,
        doubtful: true,
    })
}

fn references(extension: &str, text: &str) -> Vec<Reference> {
    let lines = text.split(['\n', '\r']).map(str::trim);
    let after_word = |line: &str, words: &[&str]| -> Option<Reference> {
        let end = line.find(|c: char| c.is_whitespace() || c == '"')?;
        let (word, rest) = line.split_at(end);
        words
            .iter()
            .any(|wanted| word.eq_ignore_ascii_case(wanted))
            .then(|| reference(rest))?
    };
    match extension {
        "cue" => lines.filter_map(|l| after_word(l, &["FILE"])).collect(),
        "toc" => lines
            .filter_map(|l| after_word(l, &["FILE", "AUDIOFILE", "DATAFILE"]))
            .collect(),
        // number, start, kind, sector size, name, offset
        "gdi" => lines
            .filter_map(|line| {
                let mut rest = line;
                for _ in 0..4 {
                    rest = rest.split_once(char::is_whitespace)?.1.trim_start();
                }
                reference(rest)
            })
            .collect(),
        _ => lines
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let mut spellings = vec![line.to_string()];
                for mark in ['|', '#'] {
                    if let Some((name, _)) = line.split_once(mark) {
                        spellings.push(name.trim_end().to_string());
                    }
                }
                if let Some(name) = quoted(line) {
                    spellings.push(name.to_string());
                }
                Reference {
                    spellings,
                    doubtful: line.contains("://") || line.contains('%'),
                }
            })
            .collect(),
    }
}

/// A descriptor (or folder) whose needs are not fully known.
struct Unclear {
    folder: PathBuf,
    /// Everything below `folder`; otherwise only files a disc sheet can name.
    everything: bool,
    by: PathBuf,
}

/// Which descriptors need which files.
#[derive(Default)]
pub(super) struct Ownership {
    owners: BTreeMap<String, BTreeSet<PathBuf>>,
    unclear: Vec<Unclear>,
}

/// Extensions of files a CUE, GDI, CCD, MDS or TOC can need.
const DISC_FILE_EXTENSIONS: &[&str] = &[
    "bin", "img", "iso", "raw", "wav", "wave", "ape", "flac", "ogg", "mp3", "aiff", "sub", "mdf",
    "cdi", "chd", "ecm", "sbi", "dat",
];

impl Ownership {
    /// The descriptors that need, or may need, this file.
    pub(super) fn of(&self, path: &Path) -> BTreeSet<PathBuf> {
        let mut owners = self.owners.get(&key(path)).cloned().unwrap_or_default();
        let disc_file = DISC_FILE_EXTENSIONS.contains(&lower_extension(path).as_str());
        for unclear in &self.unclear {
            if (unclear.everything || disc_file)
                && unclear.by != path
                && path.starts_with(&unclear.folder)
            {
                owners.insert(unclear.by.clone());
            }
        }
        owners
    }

    /// Whether `path` is a disc-set descriptor, or something needs it.
    pub(super) fn covers(&self, path: &Path) -> bool {
        is_descriptor(path) || !self.of(path).is_empty()
    }

    fn read_descriptor(&mut self, path: &Path, owner: &Path, map: &StorageMap) -> Vec<PathBuf> {
        let extension = lower_extension(path);
        for (companion, descriptor) in PAIRED_EXTENSIONS {
            if *descriptor == extension {
                self.owners
                    .entry(key(&path.with_extension(companion)))
                    .or_default()
                    .insert(owner.to_path_buf());
            }
        }
        if matches!(extension.as_str(), "ccd" | "mds") {
            return Vec::new();
        }
        let folder = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let Some((text, utf8)) = descriptor_text(path, map) else {
            self.unclear(folder, path, owner);
            return Vec::new();
        };
        let found = references(&extension, &text);
        let mut certain = utf8 && (!found.is_empty() || is_playlist(path));
        let mut named = Vec::new();
        for reference in found {
            let mut candidates = Vec::new();
            for spelling in &reference.spellings {
                for text in [spelling.clone(), spelling.replace('\\', "/")] {
                    // An absolute or foreign path may mean the file beside it.
                    let beside = text.rsplit('/').next().unwrap_or_default();
                    for name in [text.as_str(), beside] {
                        if name.is_empty() {
                            continue;
                        }
                        candidates.push(folder.join(name));
                        // The bytes as they stand in a sheet that is not UTF-8.
                        if let (false, Some(bytes)) = (utf8, latin1(name)) {
                            candidates.push(folder.join(std::ffi::OsString::from_vec(bytes)));
                        }
                    }
                }
            }
            candidates.sort();
            candidates.dedup();
            let mut present = false;
            let mut reached = Vec::new();
            for candidate in &candidates {
                match resolved(candidate, map) {
                    Reached::Nothing => {}
                    Reached::Unknown => {
                        present = true;
                        certain = false;
                    }
                    Reached::Paths(paths) => {
                        present |= std::fs::symlink_metadata(candidate).is_ok();
                        reached.extend(paths);
                    }
                }
            }
            candidates.extend(reached);
            let plain = reference
                .spellings
                .iter()
                .all(|spelling| spelling.is_ascii());
            if !present && (reference.doubtful || !plain) {
                certain = false;
            }
            named.extend(candidates);
        }
        for candidate in &named {
            self.owners
                .entry(key(candidate))
                .or_default()
                .insert(owner.to_path_buf());
        }
        if !certain {
            self.unclear(folder, path, owner);
        }
        named
    }

    fn unclear(&mut self, folder: PathBuf, descriptor: &Path, owner: &Path) {
        self.unclear.push(Unclear {
            folder,
            everything: is_playlist(descriptor),
            by: owner.to_path_buf(),
        });
    }

    fn add(&mut self, descriptor: &Path, map: &StorageMap) {
        // A descriptor on remote storage is not opened: see `descriptor_text`.
        let mut seen = BTreeSet::from([descriptor.to_path_buf()]);
        let mut waiting = vec![descriptor.to_path_buf()];
        while let Some(path) = waiting.pop() {
            for named in self.read_descriptor(&path, descriptor, map) {
                // A playlist of sheets needs what the sheets need.
                if is_descriptor(&named)
                    && map.class_of(&named).is_comparable()
                    && std::fs::symlink_metadata(&named).is_ok()
                    && seen.insert(named.clone())
                {
                    waiting.push(named);
                }
            }
        }
    }
}

fn latin1(text: &str) -> Option<Vec<u8>> {
    text.chars().map(|c| u8::try_from(c).ok()).collect()
}

/// Where a name really leads, through linked files and linked folders.
enum Reached {
    Nothing,
    Paths(Vec<PathBuf>),
    /// It is there, but where it leads is not known.
    Unknown,
}

fn resolved(candidate: &Path, map: &StorageMap) -> Reached {
    // The kernel resolves `..` after following links, so both readings count.
    if !map.class_of(&clean(candidate)).is_comparable() {
        return Reached::Nothing;
    }
    if std::fs::symlink_metadata(candidate).is_ok() {
        let mut paths = link_targets(candidate, map);
        if paths.iter().any(|path| !map.class_of(path).is_comparable()) {
            return Reached::Paths(paths);
        }
        return match std::fs::canonicalize(candidate) {
            Ok(real) => {
                paths.push(real);
                Reached::Paths(paths)
            }
            Err(_) => Reached::Unknown,
        };
    }
    // Not there (or spelled differently): where it would be.
    match (candidate.parent(), candidate.file_name()) {
        (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
            Ok(real) => Reached::Paths(vec![real.join(name)]),
            Err(_) => Reached::Nothing,
        },
        _ => Reached::Nothing,
    }
}

/// A descriptor's text, and whether it is certain. `None`: not readable here.
fn descriptor_text(path: &Path, map: &StorageMap) -> Option<(String, bool)> {
    if !map.class_of(path).is_comparable() {
        return None;
    }
    if std::fs::symlink_metadata(path).ok()?.is_symlink()
        && link_targets(path, map)
            .iter()
            .any(|target| !map.class_of(target).is_comparable())
    {
        return None;
    }
    // Never open a FIFO or device.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_DESCRIPTOR_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_DESCRIPTOR_BYTES || bytes.contains(&0) {
        return None;
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Some(match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), true),
        // Another encoding: read as Latin-1 for what it can name, and treat
        // the rest as not understood.
        Err(_) => (bytes.iter().map(|byte| char::from(*byte)).collect(), false),
    })
}

/// Everything found that depends on a file's place.
pub(super) struct Dependencies {
    pub(super) ownership: Ownership,
    links: BTreeMap<PathBuf, PathBuf>,
}

impl Dependencies {
    /// Reads the library's own descriptors and links, and those in the two
    /// folders around each of `subjects`. `None` when cancelled.
    pub(super) fn read<'a>(
        subjects: impl Iterator<Item = &'a Path>,
        library: &[PathBuf],
        map: &StorageMap,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        let mut descriptors = BTreeSet::new();
        let mut links = BTreeSet::new();
        for path in library {
            if stop() {
                return None;
            }
            if !map.class_of(path).is_comparable() {
                continue;
            }
            if is_descriptor(path) {
                descriptors.insert(path.clone());
            }
            if std::fs::symlink_metadata(path).is_ok_and(|facts| facts.is_symlink()) {
                links.insert(path.clone());
            }
        }
        let mut ownership = Ownership::default();
        let folders: BTreeSet<PathBuf> = subjects.flat_map(nearby_folders).collect();
        for folder in folders {
            if stop() {
                return None;
            }
            match folder_facts(&folder, map) {
                Some(facts) => {
                    descriptors.extend(facts.descriptors);
                    links.extend(facts.links);
                }
                None => ownership.unclear.push(Unclear {
                    everything: true,
                    by: folder.clone(),
                    folder,
                }),
            }
        }
        for descriptor in &descriptors {
            if stop() {
                return None;
            }
            ownership.add(descriptor, map);
        }
        let mut targets = BTreeMap::new();
        for link in &links {
            if stop() {
                return None;
            }
            for target in link_targets(link, map) {
                targets.entry(target).or_insert_with(|| link.clone());
            }
        }
        Some(Self {
            ownership,
            links: targets,
        })
    }

    /// A link that leads to this file.
    pub(super) fn linked_from(&self, path: &Path) -> Option<&PathBuf> {
        self.links.get(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn put(root: &Path, name: &[u8], body: &[u8]) -> PathBuf {
        let path = root.join(std::ffi::OsStr::from_bytes(name));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        path
    }

    fn read(subject: &Path, library: &[PathBuf]) -> Dependencies {
        Dependencies::read([subject].into_iter(), library, &StorageMap::load(), &|| {
            false
        })
        .unwrap()
    }

    fn covered(subject: &Path) -> bool {
        read(subject, &[]).ownership.covers(subject)
    }

    #[test]
    fn every_file_a_sheet_names_is_protected_even_when_the_sheet_is_broken() {
        for (sheet, body) in [
            // One track missing.
            (
                "g.cue",
                &b"FILE \"gone.bin\" BINARY\nFILE \"Track 2.bin\" BINARY\n"[..],
            ),
            // Case differs, and no quotes.
            ("g.cue", b"file TRACK 2.BIN BINARY\n"),
            // Traversal, absolute and Windows paths.
            ("g.cue", b"FILE \"../s/Track 2.bin\" BINARY\n"),
            ("g.cue", b"FILE \"C:\\roms\\Track 2.bin\" BINARY\n"),
            ("g.cue", b"FILE \"/somewhere/else/Track 2.bin\" BINARY\n"),
            (
                "g.gdi",
                b"2\n1 0 4 2352 gone.bin 0\n2 9 0 2352 \"Track 2.bin\" 0\n",
            ),
            ("g.gdi", b"1\n1 0 4 2352 Track 2.bin 0\n"),
            ("g.cue", b"FILE\"Track 2.bin\" BINARY\n"),
            ("g.toc", b"CD_ROM\nDATAFILE \"Track 2.bin\"\n"),
            // Not UTF-8, for another file: not understood, so nothing is free.
            ("g.cue", b"FILE \"Pok\xe9mon.iso\" BINARY\n"),
            // UTF-16, empty, oversized.
            ("g.cue", b"F\0I\0L\0E\0"),
            ("g.cue", b""),
            ("g.gdi", &[b'x'; 1024 * 1024 + 5]),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let track = put(temp.path(), b"s/Track 2.bin", b"x");
            put(temp.path(), format!("s/{sheet}").as_bytes(), body);
            let shown = String::from_utf8_lossy(&body[..body.len().min(60)]).into_owned();
            assert!(covered(&track), "{sheet}: {shown}");
        }
        // A whole, understood sheet leaves an unrelated image alone.
        let temp = tempfile::tempdir().unwrap();
        put(temp.path(), b"s/a.bin", b"x");
        put(temp.path(), b"s/a.cue", b"FILE \"a.bin\" BINARY\n");
        let other = put(temp.path(), b"s/b.bin", b"x");
        assert!(!covered(&other));
        assert!(!covered(&put(temp.path(), b"s/cart.z64", b"x")));
    }

    #[test]
    fn playlists_protect_discs_however_they_are_written() {
        let temp = tempfile::tempdir().unwrap();
        let disc = put(temp.path(), b"a/Disc 1.chd", b"x");
        let absolute = format!("{}\n", disc.display());
        for body in [
            absolute.as_bytes(),
            b"./a/../a/Disc 1.chd\r\n",
            b"a\\Disc 1.chd\n",
            b"a/disc 1.CHD|Side A\n",
            b"a/Disc 1.chd#x\n",
            b"\xef\xbb\xbfa/Disc 1.chd\n",
            b"caf\xe9.chd\n",
            b"file:///x/Disc%201.chd\n",
        ] {
            let list = put(temp.path(), b"Game.m3u", body);
            assert!(covered(&disc), "{}", String::from_utf8_lossy(body));
            std::fs::remove_file(list).unwrap();
        }
        put(temp.path(), b"Game.m3u", b"# only a comment\n");
        assert!(!covered(&disc));

        // A library playlist elsewhere, through its sheet.
        let far = put(temp.path(), b"lists/x/y/Set.m3u", b"../../../b/c/Set.cue\n");
        put(
            temp.path(),
            b"b/c/Set.cue",
            b"FILE \"d/e/f/T.bin\" BINARY\n",
        );
        let track = put(temp.path(), b"b/c/d/e/f/T.bin", b"x");
        assert!(!covered(&track));
        assert!(read(&track, &[far]).ownership.covers(&track));
    }

    #[test]
    fn a_name_through_a_linked_folder_protects_the_real_file() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let track = put(temp.path(), b"psx/store/t.iso", b"x");
        symlink("store", temp.path().join("psx/disc")).unwrap();
        put(
            temp.path(),
            b"psx/Game.cue",
            b"FILE \"disc/t.iso\" BINARY\n",
        );
        assert!(covered(&track));
        // Only the case of the file's own name differs.
        put(
            temp.path(),
            b"psx/Game.cue",
            b"FILE \"disc/T.ISO\" BINARY\n",
        );
        assert!(covered(&track));
        // `..` is taken after the link, as the kernel does.
        put(
            temp.path(),
            b"psx/Game.cue",
            b"FILE \"disc/../store/t.iso\" BINARY\n",
        );
        assert!(covered(&track));
        put(temp.path(), b"psx/Game.cue", b"FILE \"a.iso\" BINARY\n");
        assert!(!covered(&track));

        // A playlist written with another spelling of the library's own path.
        let disc = put(temp.path(), b"games/psx/.multi/Disc 1.chd", b"x");
        std::fs::create_dir(temp.path().join("home")).unwrap();
        symlink(temp.path().join("games"), temp.path().join("home/roms")).unwrap();
        let line = format!(
            "{}/home/roms/psx/.multi/Disc 1.chd\n",
            temp.path().display()
        );
        put(temp.path(), b"games/psx/Game.m3u", line.as_bytes());
        assert!(covered(&disc));
    }

    #[test]
    fn a_sheet_in_another_encoding_protects_files_outside_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        for name in [
            &b"other/deep/Pok\xe9.iso"[..],
            "other/deep/Poké.iso".as_bytes(),
        ] {
            let track = put(temp.path(), name, b"x");
            let sheet = put(
                temp.path(),
                b"s/x/g.cue",
                b"FILE \"../../other/deep/Pok\xe9.iso\" BINARY\n",
            );
            assert!(read(&track, &[sheet]).ownership.covers(&track));
        }
        let iso = put(temp.path(), b"m/Game.iso", b"x");
        put(temp.path(), b"m/Game.mds", b"MEDIA DESCRIPTOR");
        assert!(covered(&iso));
    }

    #[test]
    fn an_unlistable_folder_protects_what_is_in_it_and_links_are_followed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let file = put(temp.path(), b"top/in/g.z64", b"x");
        let top = temp.path().join("top");
        if std::fs::metadata("/proc/self").is_ok() && unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o300)).unwrap();
            assert!(covered(&file));
            std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(!covered(&file));

        // A link through a link, and one through a linked folder.
        symlink(&file, temp.path().join("one")).unwrap();
        symlink("one", temp.path().join("two")).unwrap();
        symlink(top.join("in"), temp.path().join("alias")).unwrap();
        symlink("alias/g.z64", temp.path().join("three")).unwrap();
        for link in ["two", "three"] {
            let link = temp.path().join(link);
            let found = Dependencies::read(
                std::iter::empty(),
                std::slice::from_ref(&link),
                &StorageMap::load(),
                &|| false,
            )
            .unwrap();
            assert_eq!(found.linked_from(&file), Some(&link));
        }
    }

    #[test]
    fn a_folder_or_sheet_on_remote_storage_is_never_opened_and_protects() {
        let temp = tempfile::tempdir().unwrap();
        let track = put(temp.path(), b"s/t.bin", b"x");
        let map = StorageMap::from_mountinfo(&format!(
            "1 0 0:5 / {} rw - fuse.rclone r: rw\n",
            temp.path().display()
        ));
        let found =
            Dependencies::read([track.as_path()].into_iter(), &[], &map, &|| false).unwrap();
        assert!(found.ownership.covers(&track));
        assert!(Dependencies::read([track.as_path()].into_iter(), &[], &map, &|| true).is_none());
    }
}
