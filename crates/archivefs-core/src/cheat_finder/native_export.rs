//! EXCALIBUR W8 (design rev 3 §10): saved Game Boy cheats as a native
//! RetroArch cheat file (`.cht`, handler 1, "set to value", one byte),
//! written only through the existing cheat installer
//! ([`crate::patch_manager::execute_cheat_install_run`]: destination
//! safety, never replacing a file, journal, backup, rollback).
//!
//! Measured on the installed RetroArch and gambatte (2026-11-28, scratch):
//! - RetroArch loads `<cheat_database_path>/Gambatte/<content name>.cht`
//!   by itself when the game starts;
//! - a handler-1 address is an offset from 0xC000 (0x0FE1 changed 0xCFE1,
//!   0x00FE changed 0xC0FE; an absolute 0xCFD0 changed nothing);
//! - a cheat marked enabled in the file was applied even with
//!   `apply_cheats_after_load` off. So every exported cheat is written
//!   turned off; the person turns it on in RetroArch (Quick Menu > Cheats).
//!
//! Owner 2026-11-28: only verified freeze cheats are exported. A RetroArch
//! "set to value" cheat writes its value every frame while it is on, so a
//! set-once cheat would silently become a freeze nobody tested; it is
//! listed as not exported, with the reason, and stays usable in EmuWiz.
//!
//! W8.1 (owner 2026-11-28): an existing file can be added to. The merged
//! text is the existing bytes with only the `cheats` count changed and the
//! new cheats (off) appended, so every cheat already there keeps its
//! settings; anything that cannot be read with certainty is refused. The
//! write is the installer's own replace path (exact backup, atomic
//! exchange, journal, hash re-check). RetroArch rewrites the file when it
//! closes (measured), so it is read in RetroArch's layout too.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::cheat_store::{KIND_FREEZE, KIND_SET_ONCE, SavedCheat, Stage};
use super::write::write_allowlist;
use crate::emulator_environment::{EncodedPath, HostReadOnlyFilesystem};
use crate::patch_manager::{
    CheatAvailabilityEntry, CheatCatalogueFormat, CheatGameMatch, CheatGameRecord,
    CheatInstallOptions, CheatInstallRunOutcome, CheatInstalledState, CheatMatchConfidence,
    CheatMatchEvidence, CheatStagingAction, CheatStagingPlan, ChtDocument, ChtEntry,
    ChtEntryWarningKind, DestinationState, MAX_CHT_FILE_BYTES, assess_destination,
    execute_cheat_install_run, parse_cht_bytes,
};

/// The only profile exported for now.
pub const GAME_BOY_PROFILE: &str = "game-boy-gambatte";
/// RetroArch's per-core cheat folder for gambatte (its library name),
/// measured to be loaded by itself.
pub const GAMBATTE_CHEAT_FOLDER: &str = "Gambatte";
/// RetroArch core file stem of gambatte.
pub const GAMBATTE_CORE_STEM: &str = "gambatte";
/// Handler-1 addresses on gambatte count from here (measured).
pub const GAME_BOY_CHEAT_BASE: u32 = 0xC000;

/// How the install records name these exports (History & Undo).
pub const CATALOGUE_SOURCE: &str = "emuwiz-cheat-finder";

/// Why a set-once cheat is not exported (shown on the page and the CLI).
pub const SET_ONCE_REASON: &str = "it changes the value once. RetroArch's cheat files have no \
     \"once\": a RetroArch cheat writes its value every frame while it is on, so it would \
     become a freeze that was never tested. It stays usable here in EmuWiz";

/// Where RetroArch keeps cheat files and which gambatte it loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchTarget {
    /// The profile's `cheat_database_path`.
    pub cheat_root: PathBuf,
    /// RetroArch's own gambatte core file, when found.
    pub core_file: Option<PathBuf>,
}

/// The one RetroArch setup EmuWiz can use (the same discovery and choice as
/// the RetroArch cheat setup); refused when there is none or more than one.
pub fn discover_target() -> Result<RetroArchTarget, String> {
    use crate::emulator_environment::retroarch::DiscoveryEnvironment;
    use crate::patch_manager::{
        discover_retroarch_cheat_setup_profiles, resolve_retroarch_cheat_setup_profile,
    };
    let environment = DiscoveryEnvironment::from_process_environment();
    let discovery =
        discover_retroarch_cheat_setup_profiles(&HostReadOnlyFilesystem, &environment, None)
            .map_err(|e| format!("RetroArch could not be found: {}", e.detail))?;
    let profile = resolve_retroarch_cheat_setup_profile(&discovery, None)
        .map_err(|e| format!("no single RetroArch setup to use: {}", e.detail))?;
    let root = profile
        .cheat_destination_root
        .as_ref()
        .filter(|p| !p.lossy)
        .ok_or("RetroArch's cheat folder is not known")?;
    let index = discovery
        .profiles
        .iter()
        .position(|p| p.profile_id == profile.profile_id)
        .ok_or("RetroArch's setup could not be matched to its cores")?;
    let core_file = discovery
        .environment
        .profiles
        .get(index)
        .and_then(|p| p.cores.iter().find(|c| c.core_stem == GAMBATTE_CORE_STEM))
        .filter(|c| !c.full_path.lossy)
        .map(|c| PathBuf::from(&c.full_path.display));
    Ok(RetroArchTarget {
        cheat_root: PathBuf::from(&root.display),
        core_file,
    })
}

/// Which saved cheats go into the file, and why each other one does not.
#[derive(Debug, Clone, Default)]
pub struct Chosen {
    pub included: Vec<SavedCheat>,
    pub left_out: Vec<(SavedCheat, String)>,
}

/// Picks the cheats a RetroArch file may hold: Game Boy, verified freeze,
/// one byte in fixed work RAM, verified for RetroArch's own gambatte build
/// (`target_core`, its SHA-256). Order is kept.
pub fn choose(cheats: &[SavedCheat], target_core: Option<&str>) -> Chosen {
    let mut chosen = Chosen::default();
    for c in cheats {
        let why = if c.profile != GAME_BOY_PROFILE {
            Some("it is not for the original Game Boy (gambatte)".to_string())
        } else if c.kind == KIND_SET_ONCE {
            Some(SET_ONCE_REASON.to_string())
        } else if c.kind != KIND_FREEZE {
            Some("its kind is not known".to_string())
        } else if c.stage != Stage::BehaviourVerified {
            Some("it is not verified here yet (try it, then answer)".to_string())
        } else if c.ty != "u8" || c.value > 0xff {
            Some("it is not a single byte".to_string())
        } else if !write_allowlist(GAME_BOY_PROFILE)
            .iter()
            .any(|s| s.start <= c.address && u64::from(c.address) < s.end)
        {
            Some("its place is outside fixed work RAM (c000-cfff)".to_string())
        } else if !c.verified_for(target_core) {
            Some(
                "it was verified on a different emulator version than RetroArch's Gambatte core"
                    .to_string(),
            )
        } else {
            None
        };
        match why {
            None => chosen.included.push(c.clone()),
            Some(w) => chosen.left_out.push((c.clone(), w)),
        }
    }
    chosen
}

/// The `.cht` text: handler 1, set to value, one byte, every cheat turned
/// off.
pub fn render_cht(cheats: &[SavedCheat]) -> String {
    let mut out = format!("cheats = {}\n\n", cheats.len());
    for (i, c) in cheats.iter().enumerate() {
        out.push_str(&render_entry(i, c));
        out.push('\n');
    }
    out
}

/// A cheat's name as its description in the file (a `"` becomes `'`).
fn description(c: &SavedCheat) -> String {
    c.name
        .chars()
        .map(|ch| if ch == '"' { '\'' } else { ch })
        .collect()
}

/// One cheat's lines at index `i`, turned off.
fn render_entry(i: usize, c: &SavedCheat) -> String {
    let rows: [(&str, String); 20] = [
        ("desc", description(c)),
        ("code", String::new()),
        ("enable", "false".into()),
        ("handler", "1".into()),
        ("memory_search_size", "3".into()),
        ("cheat_type", "1".into()),
        ("value", c.value.to_string()),
        ("address", (c.address - GAME_BOY_CHEAT_BASE).to_string()),
        ("address_bit_position", "0".into()),
        ("big_endian", "false".into()),
        ("repeat_count", "1".into()),
        ("repeat_add_to_value", "0".into()),
        ("repeat_add_to_address", "1".into()),
        ("rumble_type", "0".into()),
        ("rumble_value", "0".into()),
        ("rumble_port", "0".into()),
        ("rumble_primary_strength", "0".into()),
        ("rumble_primary_duration", "0".into()),
        ("rumble_secondary_strength", "0".into()),
        ("rumble_secondary_duration", "0".into()),
    ];
    rows.iter()
        .map(|(k, v)| format!("cheat{i}_{k} = \"{v}\"\n"))
        .collect()
}

/// RetroArch's file name for this game: the content file's name without
/// its extension, plus `.cht`. Refused when that name is not plain.
pub fn cht_file_name(content: &Path) -> Result<String, String> {
    let stem = content
        .file_stem()
        .and_then(OsStr::to_str)
        .ok_or("the game file's name cannot be used for a RetroArch cheat file")?;
    if stem.is_empty()
        || stem.trim() != stem
        || stem.contains(['/', '\\'])
        || stem.chars().any(char::is_control)
    {
        return Err("the game file's name cannot be used for a RetroArch cheat file".into());
    }
    Ok(format!("{stem}.cht"))
}

/// What is at the destination now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existing {
    Absent,
    /// A cheat file EmuWiz can read with certainty, and what would be added.
    Present(Merge),
    /// A file that cannot be read with certainty: never changed. The reason.
    Unreadable(String),
}

/// One cheat that stays out of an update, and why.
pub type Skipped = (SavedCheat, String);

/// An existing file and what an update would do to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    /// SHA-256 of the existing file as previewed.
    pub previous_sha256: String,
    /// The cheats already there: name and whether on. All kept as they are.
    pub kept: Vec<(String, bool)>,
    /// New cheats, appended turned off.
    pub additions: Vec<SavedCheat>,
    /// Already there (same place, same value).
    pub duplicates: Vec<Skipped>,
    /// Would fight with a cheat already there, or share its name.
    pub conflicts: Vec<Skipped>,
    /// Kept cheats whose effect cannot be compared (codes and the like).
    pub not_compared: usize,
}

/// One planned export, worked out fresh each time (preview and write).
#[derive(Debug, Clone)]
pub struct Plan {
    pub cheat_root: PathBuf,
    pub file_name: String,
    pub destination: PathBuf,
    pub chosen: Chosen,
    /// What the file would hold.
    pub text: String,
    pub existing: Existing,
}

pub fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Works out the export: which cheats, the text and what is there now
/// (through the installer's own destination safety check).
pub fn plan(
    cheats: &[SavedCheat],
    content: &Path,
    target: &RetroArchTarget,
    target_core: Option<&str>,
) -> Result<Plan, String> {
    let file_name = cht_file_name(content)?;
    let chosen = choose(cheats, target_core);
    let mut text = render_cht(&chosen.included);
    let assessment = assess_destination(
        &target.cheat_root,
        OsStr::new(GAMBATTE_CHEAT_FOLDER),
        OsStr::new(&file_name),
    )
    .map_err(|e| format!("RetroArch's cheat folder is not safe to write: {e}"))?;
    let destination = assessment.proposed_destination.path().to_path_buf();
    let existing = match assessment.destination_state {
        DestinationState::Absent => Existing::Absent,
        DestinationState::RegularFile => {
            let bytes = read_cht(&destination)
                .map_err(|e| format!("{} could not be read: {e}", destination.display()))?;
            match merge(&bytes, &chosen.included) {
                Ok((m, merged)) => {
                    text = merged;
                    Existing::Present(m)
                }
                Err(why) => Existing::Unreadable(why),
            }
        }
        other => {
            return Err(format!(
                "{} is not a plain file ({other:?})",
                destination.display()
            ));
        }
    };
    Ok(Plan {
        cheat_root: target.cheat_root.clone(),
        file_name,
        destination,
        chosen,
        text,
        existing,
    })
}

/// At most the parser's own bound is ever read.
pub(super) fn read_cht(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take(MAX_CHT_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_CHT_FILE_BYTES {
        return Err("it is too large for a cheat file".into());
    }
    Ok(bytes)
}

/// Reads a cheat file only when nothing in it is uncertain. A cheat without
/// a code is normal (memory cheats have none).
fn read_certain(bytes: &[u8]) -> Result<ChtDocument, String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("it starts with a byte-order mark".into());
    }
    let doc = parse_cht_bytes(bytes).map_err(|e| e.detail)?;
    if let Some(w) = doc.warnings.first() {
        return Err(w.detail.clone());
    }
    if doc.declared_count.is_none() {
        return Err("it does not say how many cheats it holds".into());
    }
    // `#include` and `#reference` pull in other files in RetroArch.
    if let Some(line) = std::str::from_utf8(bytes)
        .unwrap_or_default()
        .lines()
        .map(str::trim_start)
        .find(|l| l.starts_with("#include") || l.starts_with("#reference"))
    {
        return Err(format!("it pulls in another file ({line})"));
    }
    for e in &doc.entries {
        if let Some(w) = e.blocking_warnings().find(|w| {
            !matches!(
                w.kind,
                ChtEntryWarningKind::MissingCode | ChtEntryWarningKind::EmptyCode
            )
        }) {
            return Err(format!("cheat {}: {}", e.index, w.detail));
        }
    }
    Ok(doc)
}

fn field(e: &ChtEntry, name: &str) -> Option<u32> {
    let v = &e.extra_fields.iter().find(|(k, _)| k == name)?.1;
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

/// How an existing cheat relates to one of ours.
enum Relation {
    Apart,
    Duplicate,
    Conflict,
    NotComparable,
}

fn relation(e: &ChtEntry, c: &SavedCheat) -> Relation {
    let ours = u64::from(c.address - GAME_BOY_CHEAT_BASE);
    let (Some(1), Some(size), Some(kind), Some(value), Some(address), Some(count), Some(step)) = (
        field(e, "handler"),
        field(e, "memory_search_size"),
        field(e, "cheat_type"),
        field(e, "value"),
        field(e, "address"),
        field(e, "repeat_count"),
        field(e, "repeat_add_to_address"),
    ) else {
        return Relation::NotComparable;
    };
    let address = u64::from(address);
    if address == ours && size == 3 && kind == 1 && value == c.value && count <= 1 {
        return Relation::Duplicate;
    }
    // Every byte it may touch, counted generously.
    let width = match size {
        0..=3 => 1u64,
        4 => 2,
        _ => 4,
    };
    let repeats = u64::from(count.max(1)) - 1;
    let end = repeats
        .saturating_mul(u64::from(step.max(1)))
        .saturating_mul(width)
        .saturating_add(address + width);
    if (address..end).contains(&ours) {
        Relation::Conflict
    } else {
        Relation::Apart
    }
}

fn fold(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Adds `wanted` (turned off) to an existing file. Returns what happens to
/// each and the new text: the existing bytes with only the `cheats` count
/// changed, and the additions after them. Refused when the file cannot be
/// read with certainty.
pub fn merge(existing: &[u8], wanted: &[SavedCheat]) -> Result<(Merge, String), String> {
    let doc = read_certain(existing)?;
    let old = std::str::from_utf8(existing).map_err(|e| e.to_string())?;
    let mut m = Merge {
        previous_sha256: sha_hex(existing),
        kept: doc
            .entries
            .iter()
            .map(|e| (e.effective_description(), e.enabled_by_default))
            .collect(),
        additions: Vec::new(),
        duplicates: Vec::new(),
        conflicts: Vec::new(),
        not_compared: doc
            .entries
            .iter()
            .filter(|e| {
                wanted
                    .first()
                    .is_some_and(|c| matches!(relation(e, c), Relation::NotComparable))
            })
            .count(),
    };
    'wanted: for c in wanted {
        let name = fold(&description(c));
        let mut clash = None;
        for e in &doc.entries {
            match relation(e, c) {
                Relation::Duplicate => {
                    m.duplicates.push((
                        c.clone(),
                        format!(
                            "already there as \"{}\" ({})",
                            e.effective_description(),
                            if e.enabled_by_default { "on" } else { "off" }
                        ),
                    ));
                    continue 'wanted;
                }
                Relation::Conflict => {
                    clash.get_or_insert(format!(
                        "\"{}\" in the file already changes the same place",
                        e.effective_description()
                    ));
                }
                _ if e.description.as_deref().map(fold).as_deref() == Some(name.as_str()) => {
                    clash.get_or_insert(
                        "the file already has a different cheat with this name".to_string(),
                    );
                }
                _ => {}
            }
        }
        for a in &m.additions {
            if a.address == c.address && a.value == c.value {
                m.duplicates.push((
                    c.clone(),
                    format!("the same as \"{}\", which is being added", a.name),
                ));
                continue 'wanted;
            }
            if a.address == c.address || fold(&description(a)) == name {
                clash.get_or_insert(format!(
                    "\"{}\", which is being added, has the same place or name",
                    a.name
                ));
            }
        }
        match clash {
            Some(why) => m.conflicts.push((c.clone(), why)),
            None => m.additions.push(c.clone()),
        }
    }
    if m.additions.is_empty() {
        return Ok((m, old.to_string()));
    }
    let text = append(old, doc.entries.len(), &m.additions)?;
    check_merged(&doc, &m, &text)?;
    Ok((m, text))
}

/// `old` with its `cheats` count raised and `add` after it, in its own line
/// endings. Nothing else changes.
fn append(old: &str, count: usize, add: &[SavedCheat]) -> Result<String, String> {
    let eol = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(old.len() + add.len() * 700);
    let mut counted = false;
    for line in old.split_inclusive('\n') {
        match line.split_once('=') {
            Some((key, value)) if !counted && key.trim() == "cheats" => {
                let start = value
                    .find(|ch: char| ch.is_ascii_digit())
                    .ok_or("its cheat count could not be found")?;
                let digits = value[start..]
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count();
                out.push_str(key);
                out.push('=');
                out.push_str(&value[..start]);
                out.push_str(&(count + add.len()).to_string());
                out.push_str(&value[start + digits..]);
                counted = true;
            }
            _ => out.push_str(line),
        }
    }
    if !counted {
        return Err("its cheat count could not be found".into());
    }
    if !out.ends_with('\n') {
        out.push_str(eol);
    }
    for (i, c) in add.iter().enumerate() {
        out.push_str(eol);
        out.push_str(&render_entry(count + i, c).replace('\n', eol));
    }
    Ok(out)
}

/// The merged text must read back as every old cheat unchanged, then the
/// additions, each turned off.
fn check_merged(old: &ChtDocument, m: &Merge, text: &str) -> Result<(), String> {
    let bad = || "the updated file could not be checked, so it is not offered".to_string();
    let new = read_certain(text.as_bytes()).map_err(|_| bad())?;
    let n = old.entries.len();
    if new.entries.len() != n + m.additions.len()
        || new.global_fields != old.global_fields
        || new.preserved_comments != old.preserved_comments
    {
        return Err(bad());
    }
    let values = |e: &ChtEntry| {
        e.source_fields
            .iter()
            .map(|f| (f.field.clone(), f.raw_source.clone(), f.full_value_sha256))
            .collect::<Vec<_>>()
    };
    let same = old
        .entries
        .iter()
        .zip(&new.entries)
        .all(|(a, b)| a.index == b.index && values(a) == values(b));
    let added = m.additions.iter().zip(&new.entries[n..]).all(|(c, e)| {
        !e.enabled_by_default
            && e.description.as_deref() == Some(description(c).as_str())
            && matches!(relation(e, c), Relation::Duplicate)
    });
    if same && added { Ok(()) } else { Err(bad()) }
}

/// What differs between the file EmuWiz wrote (`recorded`) and the file now
/// (`current`), in words. Comparing cheats, not bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Only what RetroArch itself does when it closes: layout, and on/off.
    pub retroarch_like: bool,
    pub lines: Vec<String>,
}

pub fn describe_change(recorded: &[u8], current: &[u8]) -> Change {
    let unreadable = |what: &str, why: String| Change {
        retroarch_like: false,
        lines: vec![format!("{what} cannot be read with certainty ({why}).")],
    };
    let a = match read_certain(recorded) {
        Ok(d) => d,
        Err(why) => return unreadable("The file EmuWiz wrote", why),
    };
    let b = match read_certain(current) {
        Ok(d) => d,
        Err(why) => return unreadable("The file there now", why),
    };
    // Everything but on/off and order.
    let body = |e: &ChtEntry| {
        let mut f = e.extra_fields.clone();
        f.sort();
        (e.description.clone(), e.code.clone().unwrap_or_default(), f)
    };
    let name = ChtEntry::effective_description;
    let mut rest: Vec<&ChtEntry> = b.entries.iter().collect();
    let mut lines = Vec::new();
    let mut gone: Vec<&ChtEntry> = Vec::new();
    let mut retroarch_like = true;
    for e in &a.entries {
        // Prefer the same on/off state when a cheat is there twice.
        let found = rest
            .iter()
            .position(|o| body(o) == body(e) && o.enabled_by_default == e.enabled_by_default)
            .or_else(|| rest.iter().position(|o| body(o) == body(e)));
        match found {
            Some(i) => {
                let o = rest.remove(i);
                if o.enabled_by_default != e.enabled_by_default {
                    lines.push(format!(
                        "\"{}\" was turned {}.",
                        name(e),
                        if o.enabled_by_default { "on" } else { "off" }
                    ));
                }
            }
            None => gone.push(e),
        }
    }
    for e in gone {
        retroarch_like = false;
        match rest.iter().position(|o| name(o) == name(e)) {
            Some(i) => {
                rest.remove(i);
                lines.push(format!("\"{}\" was changed.", name(e)));
            }
            None => lines.push(format!("\"{}\" was removed.", name(e))),
        }
    }
    for e in rest {
        retroarch_like = false;
        lines.push(format!("\"{}\" was added.", name(e)));
    }
    if a.global_fields != b.global_fields || a.preserved_comments != b.preserved_comments {
        retroarch_like = false;
        lines.push("Other lines in the file were changed.".into());
    }
    if lines.is_empty() {
        lines.push(
            "The cheats and their on/off states are the same; only the layout differs.".into(),
        );
    }
    Change {
        retroarch_like,
        lines,
    }
}

/// The installer entry for one staged `.cht` (`source`, holding exactly
/// `plan.text`). The match is this game's own file identity: the cheats
/// were saved for it, never matched by name.
pub fn installer_entry(plan: &Plan, source: &Path, game_sha256: &str) -> CheatAvailabilityEntry {
    let stem = plan.file_name.trim_end_matches(".cht").to_string();
    let hash = sha_hex(plan.text.as_bytes());
    let (action, state, reason) = match &plan.existing {
        Existing::Absent => (
            CheatStagingAction::InstallNew,
            CheatInstalledState::NotInstalled,
            "emuwiz_cheat_finder_export",
        ),
        Existing::Present(m) if m.additions.is_empty() => (
            CheatStagingAction::AlreadyInstalled,
            CheatInstalledState::ExactFilePresent,
            "emuwiz_cheat_finder_nothing_to_add",
        ),
        Existing::Present(_) => (
            CheatStagingAction::ReplaceDifferent,
            CheatInstalledState::DestinationOccupiedDifferentContent,
            "emuwiz_cheat_finder_update",
        ),
        Existing::Unreadable(_) => (
            CheatStagingAction::Conflict,
            CheatInstalledState::DestinationOccupiedDifferentContent,
            "existing_cheat_file_not_readable",
        ),
    };
    let previous = match &plan.existing {
        Existing::Present(m) => Some(m.previous_sha256.clone()),
        _ => None,
    };
    let record = CheatGameRecord {
        source_game_name: stem,
        source_platform: Some("gb".into()),
        source_region: None,
        source_revision: None,
        source_identifier: None,
        source_content_hash: Some(game_sha256.to_string()),
        target_emulator: Some("retroarch-gambatte".into()),
        cheat_count: plan.chosen.included.len(),
        cheats: Vec::new(),
        enabled_by_default_count: 0,
        source_file_path: EncodedPath::from_path(source),
        source_file_hash: Some(hash.clone()),
        format: CheatCatalogueFormat::RetroarchChtDirectory,
        parsing_complete: true,
        parsing_diagnostics: Vec::new(),
    };
    CheatAvailabilityEntry {
        game: record,
        game_match: CheatGameMatch {
            confidence: CheatMatchConfidence::Exact,
            evidence: vec![CheatMatchEvidence {
                tier: "exact_content_hash",
                detail: format!(
                    "EmuWiz Cheat Finder cheats saved for game file sha256 {game_sha256}"
                ),
            }],
            candidates: Vec::new(),
        },
        installed_state: state,
        installed_state_detail: Vec::new(),
        staging_candidate: matches!(
            action,
            CheatStagingAction::InstallNew
                | CheatStagingAction::AlreadyInstalled
                | CheatStagingAction::ReplaceDifferent
        ),
        destructive_if_applied: matches!(action, CheatStagingAction::ReplaceDifferent),
        staging_plan: CheatStagingPlan {
            source_cheat_path: EncodedPath::from_path(source),
            proposed_destination_path: Some(EncodedPath::from_path(&plan.destination)),
            source_file_hash: Some(hash),
            existing_destination_hash: previous,
            planned_action: action,
            reason,
        },
    }
}

/// Writes the staged file through the installer: confirmed, into
/// RetroArch's Gambatte folder, with a journal. A new file never replaces
/// anything; an update (only with `update`) goes through the installer's
/// replace path: exact backup, atomic exchange, refused when the file is no
/// longer the previewed one. `Err`: RetroArch is running (`idle`, asked right
/// before the installer), nothing was touched.
#[allow(clippy::too_many_arguments)]
pub fn install(
    plan: &Plan,
    source: &Path,
    game_sha256: &str,
    data_dir: &Path,
    run_id: &str,
    now: u64,
    update: bool,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<CheatInstallRunOutcome, String> {
    use crate::patch_manager::{
        CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME,
    };
    let entry = installer_entry(plan, source, game_sha256);
    let options = CheatInstallOptions {
        destination_root: plan.cheat_root.clone(),
        allow_replace_different: update,
        dry_run: false,
        confirmed: true,
        journal_directory: data_dir.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        backup_directory: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
        run_id: run_id.to_string(),
        started_at_unix_seconds: now,
        catalogue_source: CATALOGUE_SOURCE.into(),
        destination_folder: Some(GAMBATTE_CHEAT_FOLDER.into()),
    };
    idle(&plan.cheat_root)?;
    Ok(execute_cheat_install_run(
        std::slice::from_ref(&entry),
        &options,
    ))
}

#[cfg(test)]
mod tests;
