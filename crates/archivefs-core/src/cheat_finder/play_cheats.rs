//! Stage B: Play with the cheats a person turned on for a game, from EmuWiz's
//! own cheat library, through the existing RetroArch cheat launch
//! (`launch::cheat_runtime_retroarch`: a disposable profile seeded from the
//! person's settings, real saves, a launch-owned cheat file that RetroArch
//! applies on load). Nothing here launches anything or touches RetroArch's
//! own cheat folders, saves or settings.
//!
//! What goes in, checked again at every Play (never trusted from the page):
//! - the game file is the one the cheats were saved for (its SHA-256, read
//!   now, names the store file);
//! - each cheat is on, was seen working, and is a freeze (RetroArch writes a
//!   cheat every frame while it is on, so a set-once cheat would become an
//!   untested freeze: it is left out and the page says why);
//! - its machine's rule is for the core being launched, the game passes that
//!   machine's content rule (a game with a save chip is never changed), the
//!   place is in writable work RAM, and the cheat was verified on this exact
//!   core file (or re-verified on it).
//!
//! The cheats that pass are written to one private source file in the store
//! (`play/<game sha256>.cht`, 0600, replaced whole). The launch fingerprints
//! that file, copies only the chosen cheats into its own profile, and removes
//! that profile afterwards; the source stays as a record of what was played.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::cheat_store::{CheatStore, GameKey, KIND_FREEZE, SavedCheat, real_dir};
use super::native_export::{self, ExportRule};

/// What Play will do with this game's cheats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayCheats {
    /// The game file's SHA-256, hex: the identity the cheats belong to.
    pub game_sha256: String,
    /// The private source file holding exactly `included`.
    pub source: Option<PathBuf>,
    /// Turned on and usable with this core: RetroArch applies them on load.
    pub included: Vec<SavedCheat>,
    /// Turned on but not used in this launch, with the reason in words.
    pub left_out: Vec<(SavedCheat, String)>,
    /// The `.cht` (handler-1) addresses of `included` cheats in an original
    /// Game Boy game's work RAM bank 1: the launch writes them turned off and
    /// turns them on only after its own memory-map check (owner 2026-12-03).
    pub gb_bank1_wires: Vec<u32>,
}

impl PlayCheats {
    /// One line for the Play button's caption.
    pub fn summary(&self) -> String {
        match (self.included.len(), self.left_out.len()) {
            (0, 0) => "No cheats are on for this game.".into(),
            (0, n) => format!(
                "{n} cheat{} on, but none can be used with this emulator.",
                s(n)
            ),
            (n, 0) => format!("Plays with {n} cheat{} on.", s(n)),
            (n, m) => format!(
                "Plays with {n} cheat{} on; {m} cannot be used with this emulator.",
                s(n)
            ),
        }
    }
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Why a set-once cheat is not part of a Play launch yet.
pub const SET_ONCE_IN_PLAY: &str = "it changes the value once; during Play RetroArch can only \
     hold a value, so use it from Cheat Finder for now";

/// A file's SHA-256, hex (read only).
pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut f =
        fs::File::open(path).map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Decides one turned-on cheat for this launch: `None` uses it.
fn reason_left_out(
    c: &SavedCheat,
    core_stem: &str,
    core_sha256: &str,
    content: &Path,
    rule: Option<&ExportRule>,
) -> Option<String> {
    let Some(rule) = rule else {
        return Some("cheats for this machine cannot be used during Play yet".into());
    };
    if rule.core_stem != core_stem {
        return Some(format!(
            "it was made with the {} core, and this game starts with {core_stem}",
            rule.folder
        ));
    }
    if c.kind != KIND_FREEZE {
        return Some(SET_ONCE_IN_PLAY.into());
    }
    if !rule.allows(content) {
        return Some(
            "this game file is one EmuWiz may only search (for example, it has a save chip)".into(),
        );
    }
    let chosen = native_export::choose_in(
        rule,
        std::slice::from_ref(c),
        Some(core_sha256),
        native_export::Use::Play,
    );
    chosen.left_out.into_iter().next().map(|(_, why)| why)
}

/// Reads this game's turned-on cheats and decides which RetroArch applies
/// when `content` is started with `core_file` (stem `core_stem`). Writes the
/// private source file only when at least one cheat is used. `Ok(None)`: no
/// cheat is on (plain Play).
pub fn prepare(
    store: &CheatStore,
    store_root: &Path,
    content: &Path,
    core_stem: &str,
    core_file: &Path,
) -> Result<Option<PlayCheats>, String> {
    let key = GameKey::of_file(content)?;
    let on: Vec<SavedCheat> = store
        .list(&key)?
        .into_iter()
        .filter(|c| c.enabled)
        .collect();
    if on.is_empty() {
        return Ok(None);
    }
    let core_sha256 = file_sha256(core_file)?;
    let mut play = PlayCheats {
        game_sha256: key.sha_hex(),
        source: None,
        included: Vec::new(),
        left_out: Vec::new(),
        gb_bank1_wires: Vec::new(),
    };
    let mut rule_used: Option<&'static ExportRule> = None;
    for c in on {
        let rule = native_export::rule_for(&c.profile);
        match reason_left_out(&c, core_stem, &core_sha256, content, rule) {
            None => {
                // One machine per launch: a Genesis Plus GX launch is one of
                // Mega Drive, Master System or Game Gear, never two.
                match rule_used {
                    Some(r) if Some(r) != rule => play
                        .left_out
                        .push((c, "it was made for another machine on the same core".into())),
                    _ => {
                        rule_used = rule;
                        play.included.push(c);
                    }
                }
            }
            Some(why) => play.left_out.push((c, why)),
        }
    }
    if let Some(rule) = rule_used {
        for c in &play.included {
            let writes = native_export::cht_writes_in(rule, c, native_export::Use::Play)?;
            // A cheat is turned on whole: all its writes wait for the check
            // when any of them is in bank 1.
            if !native_export::gb_bank1_wires(rule, &writes).is_empty() {
                play.gb_bank1_wires.extend(writes.iter().map(|w| w.address));
            }
        }
        play.source = Some(write_source(store_root, &key, rule, &play.included)?);
    }
    Ok(Some(play))
}

/// `<store>/play/<game sha256>.cht`, replaced whole (temp file, rename).
fn write_source(
    store_root: &Path,
    key: &GameKey,
    rule: &ExportRule,
    cheats: &[SavedCheat],
) -> Result<PathBuf, String> {
    let dir = store_root.join("play");
    real_dir(&dir)?;
    let target = dir.join(format!("{}.cht", key.sha_hex()));
    let temp = dir.join(format!(".{}.cht.tmp-{}", key.sha_hex(), std::process::id()));
    let text = native_export::render_cht_in(rule, cheats, native_export::Use::Play);
    let io = |e: std::io::Error| format!("the cheats for Play could not be written: {e}");
    let _ = fs::remove_file(&temp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .map_err(io)?;
    f.write_all(text.as_bytes()).map_err(io)?;
    f.sync_all().map_err(io)?;
    fs::rename(&temp, &target).map_err(io)?;
    Ok(target)
}

#[cfg(test)]
#[path = "play_cheats/tests.rs"]
mod tests;
