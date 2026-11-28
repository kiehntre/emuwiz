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

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::cheat_store::{KIND_FREEZE, KIND_SET_ONCE, SavedCheat, Stage};
use super::write::write_allowlist;
use crate::emulator_environment::{EncodedPath, HostReadOnlyFilesystem};
use crate::patch_manager::{
    CheatAvailabilityEntry, CheatCatalogueFormat, CheatGameMatch, CheatGameRecord,
    CheatInstallOptions, CheatInstallRunOutcome, CheatInstalledState, CheatMatchConfidence,
    CheatMatchEvidence, CheatStagingAction, CheatStagingPlan, DestinationState, assess_destination,
    execute_cheat_install_run,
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
/// off. A cheat's name is its description (a `"` becomes `'`).
pub fn render_cht(cheats: &[SavedCheat]) -> String {
    let mut out = format!("cheats = {}\n\n", cheats.len());
    for (i, c) in cheats.iter().enumerate() {
        let desc: String = c
            .name
            .chars()
            .map(|ch| if ch == '"' { '\'' } else { ch })
            .collect();
        let rows: [(&str, String); 20] = [
            ("desc", desc),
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
        for (k, v) in rows {
            out.push_str(&format!("cheat{i}_{k} = \"{v}\"\n"));
        }
        out.push('\n');
    }
    out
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
    /// A file with exactly these bytes.
    Same,
    /// Another file: never replaced.
    Different,
}

/// One planned export, worked out fresh each time (preview and write).
#[derive(Debug, Clone)]
pub struct Plan {
    pub cheat_root: PathBuf,
    pub file_name: String,
    pub destination: PathBuf,
    pub chosen: Chosen,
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
    let text = render_cht(&chosen.included);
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
            let bytes = std::fs::read(&destination)
                .map_err(|e| format!("{} could not be read: {e}", destination.display()))?;
            if bytes == text.as_bytes() {
                Existing::Same
            } else {
                Existing::Different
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

/// The installer entry for one staged `.cht` (`source`, holding exactly
/// `plan.text`). The match is this game's own file identity: the cheats
/// were saved for it, never matched by name.
pub fn installer_entry(plan: &Plan, source: &Path, game_sha256: &str) -> CheatAvailabilityEntry {
    let stem = plan.file_name.trim_end_matches(".cht").to_string();
    let hash = sha_hex(plan.text.as_bytes());
    let (action, state, reason) = match plan.existing {
        Existing::Absent => (
            CheatStagingAction::InstallNew,
            CheatInstalledState::NotInstalled,
            "emuwiz_cheat_finder_export",
        ),
        Existing::Same => (
            CheatStagingAction::AlreadyInstalled,
            CheatInstalledState::ExactFilePresent,
            "emuwiz_cheat_finder_export_identical",
        ),
        Existing::Different => (
            CheatStagingAction::Conflict,
            CheatInstalledState::DestinationOccupiedDifferentContent,
            "existing_cheat_file_never_replaced",
        ),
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
            CheatStagingAction::InstallNew | CheatStagingAction::AlreadyInstalled
        ),
        destructive_if_applied: false,
        staging_plan: CheatStagingPlan {
            source_cheat_path: EncodedPath::from_path(source),
            proposed_destination_path: Some(EncodedPath::from_path(&plan.destination)),
            source_file_hash: Some(hash),
            existing_destination_hash: match plan.existing {
                Existing::Absent => None,
                Existing::Same => Some(sha_hex(plan.text.as_bytes())),
                Existing::Different => std::fs::read(&plan.destination).ok().map(|b| sha_hex(&b)),
            },
            planned_action: action,
            reason,
        },
    }
}

/// Writes the staged file through the installer: confirmed, never
/// replacing anything, into RetroArch's Gambatte folder, with a journal.
pub fn install(
    plan: &Plan,
    source: &Path,
    game_sha256: &str,
    data_dir: &Path,
    run_id: &str,
    now: u64,
) -> CheatInstallRunOutcome {
    use crate::patch_manager::{
        CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME,
    };
    let entry = installer_entry(plan, source, game_sha256);
    let options = CheatInstallOptions {
        destination_root: plan.cheat_root.clone(),
        allow_replace_different: false,
        dry_run: false,
        confirmed: true,
        journal_directory: data_dir.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        backup_directory: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
        run_id: run_id.to_string(),
        started_at_unix_seconds: now,
        catalogue_source: "emuwiz-cheat-finder".into(),
        destination_folder: Some(GAMBATTE_CHEAT_FOLDER.into()),
    };
    execute_cheat_install_run(std::slice::from_ref(&entry), &options)
}

#[cfg(test)]
mod tests;
