//! Phase 2 W2: the custom cheat store (design rev 3 §9.2, D1 journaled file
//! store). Saved cheats are records only: nothing here writes to a game, and
//! nothing applies a saved cheat by itself (owner 2026-11-27).
//!
//! Layout, under `<EmuWiz data dir>/cheat-workshop/` (0700, real folders,
//! links never followed):
//! - `games/<content-sha256>.json`: one versioned file per game, with a
//!   SHA-256 over its canonical form (keys sorted, no whitespace, the
//!   `checksum` field left out). At most [`MAX_CHEATS`] cheats and
//!   [`MAX_FILE_BYTES`] bytes. A file failing its checks is never used and
//!   is reported, never repaired.
//! - `journal/<time>-<id>-<op>.json` and its `…-done` / `…-abandoned`
//!   marker: every update writes the journal first (old and new content and
//!   hashes, fsynced), then a `create_new` temp file, then renames it over
//!   the target, then marks the entry done.
//! - `.lock`: one writer at a time (`flock(LOCK_EX | LOCK_NB)`), released
//!   by the kernel when the holder exits.
//!
//! The recovery pass runs under the lock when the store opens: an
//! incomplete entry whose new hash is the current file is marked done; one
//! whose old hash is the current file is marked abandoned; its temp file
//! (named in the entry) is removed only then. Anything else opens the store
//! read-only, with the reason.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "emuwiz-cheat-workshop";
pub const VERSION: u64 = 1;
/// O3: at most 64 cheats per game.
pub const MAX_CHEATS: usize = 64;
/// O3: at most 256 KiB per game file.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// The longest cheat name, in bytes.
pub const MAX_NAME_BYTES: usize = 48;

/// What a saved cheat belongs to: the content file's identity, never a
/// path or database row (a basename is kept only as a hint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameKey {
    pub sha256: [u8; 32],
    pub crc32: u32,
    pub size: u64,
    pub basename_hint: String,
}

impl GameKey {
    /// Reads `content` once (read only) for its SHA-256, CRC32 and size.
    pub fn of_file(content: &Path) -> Result<Self, String> {
        let mut f =
            File::open(content).map_err(|e| format!("the game file could not be read: {e}"))?;
        let mut sha = Sha256::new();
        let mut crc = flate2::Crc::new();
        let mut size = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("the game file could not be read: {e}"))?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            crc.update(&buf[..n]);
            size += n as u64;
        }
        Ok(Self {
            sha256: sha.finalize().into(),
            crc32: crc.sum(),
            size,
            basename_hint: content
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
    }

    pub fn sha_hex(&self) -> String {
        hex(&self.sha256)
    }

    fn to_json(&self) -> Json {
        json!({
            "sha256": self.sha_hex(),
            "crc32": format!("{:08x}", self.crc32),
            "size": self.size,
            "basename_hint": self.basename_hint,
        })
    }
}

/// How far a cheat was proved (design §8). A memory write that read back is
/// stage 2 and is labelled by what it does in memory; only the person's
/// explicit "yes, the game changed" makes it stage 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    WriteTested = 2,
    BehaviourVerified = 3,
}

/// A cheat written once when applied (W2).
pub const KIND_SET_ONCE: &str = "set-once";
/// A cheat held while the session runs, once applied (W3).
pub const KIND_FREEZE: &str = "freeze";

/// One saved cheat. `enabled` is always false: saved cheats are never
/// applied by themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCheat {
    /// Random 128-bit id, as 32 hex digits.
    pub id: String,
    pub name: String,
    pub stage: Stage,
    /// What was seen, in words (for people).
    pub evidence: String,
    pub profile: String,
    pub region: String,
    pub address: u32,
    /// `u8` or `u16le`.
    pub ty: String,
    pub value: u32,
    /// [`KIND_SET_ONCE`] or [`KIND_FREEZE`].
    pub kind: String,
    pub enabled: bool,
    /// The core file's SHA-256 when it was saved, hex.
    pub core_sha256: String,
    pub saved_at: u64,
}

impl SavedCheat {
    pub fn new_id() -> Result<String, String> {
        let mut b = [0u8; 16];
        // SAFETY: getrandom(2) into a buffer we own, of its length.
        let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), b.len(), 0) };
        if n != b.len() as isize {
            return Err("no random id could be made".into());
        }
        Ok(hex(&b))
    }

    /// "Sets 0x85cc to 2" for stage 2; the name only becomes a behaviour
    /// label once the person confirmed it.
    pub fn memory_label(&self) -> String {
        if self.kind == KIND_FREEZE {
            format!("Holds {:#06x} at {}", self.address, self.value)
        } else {
            format!("Sets {:#06x} to {}", self.address, self.value)
        }
    }

    fn to_json(&self) -> Json {
        json!({
            "id": self.id,
            "name": self.name,
            "stage": self.stage as u8,
            "evidence": self.evidence,
            "profile": self.profile,
            "region": self.region,
            "address": self.address,
            "type": self.ty,
            "value": self.value,
            "kind": self.kind,
            "enabled": self.enabled,
            "core_sha256": self.core_sha256,
            "saved_at": self.saved_at,
        })
    }

    fn from_json(v: &Json) -> Result<Self, String> {
        let s = |k: &str| {
            v[k].as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("cheat field {k} is missing"))
        };
        let n = |k: &str| {
            v[k].as_u64()
                .ok_or_else(|| format!("cheat field {k} is missing"))
        };
        let id = s("id")?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("a cheat id is not 32 hex digits".into());
        }
        let name = s("name")?;
        check_name(&name)?;
        let stage = match n("stage")? {
            2 => Stage::WriteTested,
            3 => Stage::BehaviourVerified,
            other => return Err(format!("cheat stage {other} is not known")),
        };
        let ty = s("type")?;
        let value = n("value")?;
        let max = match ty.as_str() {
            "u8" => 0xff,
            "u16le" => 0xffff,
            _ => return Err(format!("cheat type {ty} is not known")),
        };
        if value > max {
            return Err("a cheat value does not fit its type".into());
        }
        let address = n("address")?;
        if address > 0xffff {
            return Err("a cheat address is out of range".into());
        }
        let kind = s("kind")?;
        if kind != KIND_SET_ONCE && kind != KIND_FREEZE {
            return Err(format!("cheat kind {kind} is not known"));
        }
        let enabled = v["enabled"]
            .as_bool()
            .ok_or("cheat field enabled is missing")?;
        Ok(Self {
            id,
            name,
            stage,
            evidence: s("evidence")?,
            profile: s("profile")?,
            region: s("region")?,
            address: address as u32,
            ty,
            value: value as u32,
            kind,
            enabled,
            core_sha256: s("core_sha256")?,
            saved_at: n("saved_at")?,
        })
    }
}

/// A name people can read: 1 to [`MAX_NAME_BYTES`] bytes, no control
/// characters.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("give the cheat a name".into());
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!("a cheat name is at most {MAX_NAME_BYTES} bytes"));
    }
    if name.chars().any(char::is_control) {
        return Err("a cheat name cannot hold control characters".into());
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Canonical JSON: object keys sorted, no insignificant whitespace.
pub fn canonical(v: &Json) -> String {
    match v {
        Json::Object(map) => {
            let sorted: BTreeMap<&String, &Json> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{}", Json::String(k.clone()), canonical(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Json::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(canonical).collect::<Vec<_>>().join(",")
            )
        }
        other => other.to_string(),
    }
}

/// The file text for a game's cheats, with its checksum.
fn render(key: &GameKey, cheats: &[SavedCheat]) -> String {
    let mut v = json!({
        "format": FORMAT,
        "version": VERSION,
        "game": key.to_json(),
        "cheats": cheats.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
    });
    let sum = sha_hex(canonical(&v).as_bytes());
    v["checksum"] = json!(sum);
    canonical(&v)
}

/// Checks a game file's text: format, version, checksum, bounds, game and
/// every field. Never repairs.
fn parse(key: &GameKey, text: &[u8]) -> Result<Vec<SavedCheat>, String> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err("the saved cheats file is larger than allowed".into());
    }
    let mut v: Json = serde_json::from_slice(text)
        .map_err(|_| "the saved cheats file is not valid JSON".to_string())?;
    let Some(map) = v.as_object_mut() else {
        return Err("the saved cheats file is not an object".into());
    };
    let Some(Json::String(sum)) = map.remove("checksum") else {
        return Err("the saved cheats file has no checksum".into());
    };
    if sha_hex(canonical(&v).as_bytes()) != sum {
        return Err("the saved cheats file failed its checksum".into());
    }
    if v["format"] != FORMAT || v["version"] != VERSION {
        return Err("the saved cheats file is of another format or version".into());
    }
    if v["game"]["sha256"] != key.sha_hex() {
        return Err("the saved cheats file belongs to another game".into());
    }
    let cheats = v["cheats"]
        .as_array()
        .ok_or("the saved cheats file has no cheat list")?;
    if cheats.len() > MAX_CHEATS {
        return Err("the saved cheats file holds more cheats than allowed".into());
    }
    cheats.iter().map(SavedCheat::from_json).collect()
}

/// The store. Opening it creates the folders and runs the recovery pass.
#[derive(Debug)]
pub struct CheatStore {
    root: PathBuf,
    /// `Some(reason)`: recovery found something it could not explain;
    /// nothing is written until a person has looked.
    read_only: Option<String>,
}

/// The writer lock; released when dropped (and by the kernel on exit).
struct Lock(#[allow(dead_code)] File);

fn real_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is not a real folder", path.display())),
        Err(_) => fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| format!("{} could not be created: {e}", path.display())),
    }
}

fn open_nofollow(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match open_nofollow(path) {
        Ok(f) => {
            let mut out = Vec::new();
            f.take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
            Ok(Some(out))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} could not be read: {e}", path.display())),
    }
}

fn write_new_synced(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    f.write_all(text)?;
    f.sync_all()
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub fn now_secs() -> u64 {
    (now_nanos() / 1_000_000_000) as u64
}

impl CheatStore {
    /// `<EmuWiz data dir>/cheat-workshop`.
    pub fn default_root() -> Result<PathBuf, String> {
        crate::app_dirs::data_dir()
            .map(|d| d.join("cheat-workshop"))
            .map_err(|e| format!("no EmuWiz data folder: {e}"))
    }

    pub fn open(root: &Path) -> Result<Self, String> {
        real_dir(root)?;
        real_dir(&root.join("games"))?;
        real_dir(&root.join("journal"))?;
        let store = Self {
            root: root.to_path_buf(),
            read_only: None,
        };
        let lock = store.lock()?;
        let read_only = store.recover();
        drop(lock);
        Ok(Self { read_only, ..store })
    }

    /// Why the store refuses to write, if it does.
    pub fn read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    fn lock(&self) -> Result<Lock, String> {
        let path = self.root.join(".lock");
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("the cheat store lock could not be opened: {e}"))?;
        // A child process being started elsewhere in EmuWiz holds a copy of
        // every descriptor until it runs its program, so a lock just
        // released can look held for a moment: retry briefly (200 ms).
        for _ in 0..20 {
            // SAFETY: flock on a descriptor we own.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Lock(f));
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK)
                && e.kind() != std::io::ErrorKind::Interrupted
            {
                return Err(format!("the cheat store lock could not be taken: {e}"));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err("another EmuWiz window is saving cheats, so nothing was saved".into())
    }

    fn game_path(&self, key: &GameKey) -> PathBuf {
        self.root
            .join("games")
            .join(format!("{}.json", key.sha_hex()))
    }

    /// The cheats saved for this game (none if there is no file yet).
    pub fn list(&self, key: &GameKey) -> Result<Vec<SavedCheat>, String> {
        match read_bounded(&self.game_path(key))? {
            None => Ok(Vec::new()),
            Some(text) => parse(key, &text),
        }
    }

    /// Adds one cheat through the journaled update.
    pub fn add(&self, key: &GameKey, cheat: SavedCheat) -> Result<(), String> {
        if let Some(why) = &self.read_only {
            return Err(format!("the cheat store is read-only: {why}"));
        }
        check_name(&cheat.name)?;
        // Design rev 3: only a cheat the person saw change the game is saved.
        if cheat.stage != Stage::BehaviourVerified {
            return Err("only a cheat you saw change the game can be saved".into());
        }
        let _lock = self.lock()?;
        let target = self.game_path(key);
        let old = read_bounded(&target)?;
        let mut cheats = match &old {
            None => Vec::new(),
            Some(text) => parse(key, text)?,
        };
        if cheats.len() >= MAX_CHEATS {
            return Err(format!("this game already has {MAX_CHEATS} saved cheats"));
        }
        if cheats.iter().any(|c| c.id == cheat.id) {
            return Err("a cheat with this id is already saved".into());
        }
        cheats.push(cheat);
        let new = render(key, &cheats);
        if new.len() as u64 > MAX_FILE_BYTES {
            return Err("this game's saved cheats would be larger than allowed".into());
        }
        self.update(&target, old.as_deref(), new.as_bytes(), "add")
    }

    /// Journal, temp file, rename, done (§9.2 B5).
    fn update(
        &self,
        target: &Path,
        old: Option<&[u8]>,
        new: &[u8],
        op: &str,
    ) -> Result<(), String> {
        let journal_dir = self.root.join("journal");
        let games = self.root.join("games");
        let id = SavedCheat::new_id()?;
        let stem = format!("{}-{}-{op}", now_nanos(), &id[..8]);
        let temp_name = loop {
            let t = format!(
                "{}.tmp-{}",
                target.file_name().unwrap_or_default().to_string_lossy(),
                &SavedCheat::new_id()?[..12]
            );
            if fs::symlink_metadata(games.join(&t)).is_err() {
                break t;
            }
        };
        let entry = json!({
            "target": target.file_name().unwrap_or_default().to_string_lossy(),
            "temp": temp_name,
            "old_hash": old.map(sha_hex),
            "old": old.map(|o| String::from_utf8_lossy(o).into_owned()),
            "new_hash": sha_hex(new),
            "new": String::from_utf8_lossy(new),
        });
        let io = |what: &str, e: std::io::Error| format!("the cheat store could not {what}: {e}");
        let entry_path = journal_dir.join(format!("{stem}.json"));
        write_new_synced(&entry_path, canonical(&entry).as_bytes())
            .map_err(|e| io("write its journal", e))?;
        sync_dir(&journal_dir).map_err(|e| io("sync its journal", e))?;
        let temp = games.join(&temp_name);
        write_new_synced(&temp, new).map_err(|e| io("write the new file", e))?;
        fs::rename(&temp, target).map_err(|e| io("replace the file", e))?;
        sync_dir(&games).map_err(|e| io("sync its folder", e))?;
        write_new_synced(&journal_dir.join(format!("{stem}.json-done")), b"done\n")
            .map_err(|e| io("mark its journal done", e))?;
        sync_dir(&journal_dir).map_err(|e| io("sync its journal", e))?;
        Ok(())
    }

    /// The recovery pass; `Some(reason)` makes the store read-only.
    fn recover(&self) -> Option<String> {
        let journal = self.root.join("journal");
        let games = self.root.join("games");
        let entries = match fs::read_dir(&journal) {
            Ok(e) => e,
            Err(e) => return Some(format!("the journal could not be read: {e}")),
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        let mut problems = Vec::new();
        for name in names.iter().filter(|n| n.ends_with(".json")) {
            if names.contains(&format!("{name}-done"))
                || names.contains(&format!("{name}-abandoned"))
            {
                continue;
            }
            let entry: Json = match read_bounded(&journal.join(name))
                .ok()
                .flatten()
                .and_then(|t| serde_json::from_slice(&t).ok())
            {
                Some(e) => e,
                None => {
                    problems.push(format!("journal entry {name} cannot be read"));
                    continue;
                }
            };
            let (Some(target), Some(temp)) = (entry["target"].as_str(), entry["temp"].as_str())
            else {
                problems.push(format!("journal entry {name} is incomplete"));
                continue;
            };
            if target.contains('/') || temp.contains('/') {
                problems.push(format!(
                    "journal entry {name} names a path outside the store"
                ));
                continue;
            }
            let current = match read_bounded(&games.join(target)) {
                Ok(c) => c.map(|c| sha_hex(&c)),
                Err(e) => {
                    problems.push(e);
                    continue;
                }
            };
            let marker = if current.as_deref() == entry["new_hash"].as_str() {
                "done"
            } else if current.as_deref() == entry["old_hash"].as_str() {
                "abandoned"
            } else {
                problems.push(format!(
                    "{target} matches neither side of journal entry {name}"
                ));
                continue;
            };
            let temp_path = games.join(temp);
            if fs::symlink_metadata(&temp_path).is_ok_and(|m| m.file_type().is_file()) {
                // Named by this entry, which is now settled: its leftover.
                if let Err(e) = fs::remove_file(&temp_path) {
                    problems.push(format!("{temp} could not be removed: {e}"));
                    continue;
                }
            }
            if let Err(e) =
                write_new_synced(&journal.join(format!("{name}-{marker}")), b"recovered\n")
            {
                problems.push(format!("journal entry {name} could not be marked: {e}"));
            }
        }
        // A temp file no entry names is reported, not removed.
        if let Ok(files) = fs::read_dir(&games) {
            for f in files.flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                if n.contains(".tmp-") {
                    let named = names.iter().any(|j| {
                        j.ends_with(".json")
                            && read_bounded(&journal.join(j))
                                .ok()
                                .flatten()
                                .is_some_and(|t| String::from_utf8_lossy(&t).contains(&n))
                    });
                    if !named {
                        problems.push(format!("{n} is a leftover no journal entry names"));
                    }
                }
            }
        }
        (!problems.is_empty()).then(|| problems.join("; "))
    }
}

#[cfg(test)]
#[path = "cheat_store/tests.rs"]
mod tests;
