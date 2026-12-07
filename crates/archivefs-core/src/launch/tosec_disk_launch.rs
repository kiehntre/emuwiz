//! Launch-facing API for the TOSEC whole-file identity of loose Atari ST and
//! Amstrad CPC disk/tape images (rules: `crate::dat::tosec_disk_identity`,
//! evidence: `Database::tosec_disk_launch_identity`).
//!
//! Callers (the Hatari route here, the Caprice32 route elsewhere) use three
//! steps, all read-only:
//! 1. plan time: [`current_tosec_disk_launch_decision`] - the identity, or the
//!    typed refusal (so a local, unverified route can tell "no catalogue
//!    evidence" from "the catalogue says this is part of a set");
//! 2. planner shapes: [`tosec_disk_canonical_identity`] - the resolved
//!    identity and verified facts, produced through the shared evidence
//!    bridge so the identity layer and the launch layer agree;
//! 3. click time: [`recheck_tosec_disk_identity`] - re-derives the identity
//!    and refuses unless it is still exactly the planned key.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::Database;
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::tosec_disk_identity::{
    TosecDiskIdentityRefusal, TosecDiskLaunchIdentity, TosecDiskPlatform,
};
use crate::game_identity::{GameIdentityReport, IdentityImageFormat, IdentityPlatform};
use crate::launch::input_projection::VerifiedIdentityFact;
use crate::launch::planning::CanonicalIdentityStatus;

/// The identity, or why there is none.
pub type TosecDiskDecision = Result<TosecDiskLaunchIdentity, TosecDiskIdentityRefusal>;

/// The catalogue database and DAT-source configuration this process uses.
pub fn default_tosec_identity_paths() -> Option<(PathBuf, PathBuf)> {
    crate::launch::fsuae_adf::default_adf_identity_paths()
}

/// Reads the identity from an already open catalogue database.
pub fn tosec_disk_launch_decision(
    database: &Database,
    path: &Path,
    platform: TosecDiskPlatform,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<TosecDiskDecision, String> {
    // With no configured catalogue, saved evidence from an earlier audit
    // still refuses (`CatalogueStale`): an unloadable configuration never
    // reads as "no evidence against". Only a file with no saved catalogue
    // evidence at all comes back as `NoCurrentMatch`.
    database
        .tosec_disk_launch_identity(path, platform, catalogues)
        .map_err(|error| format!("The library catalogue could not be read: {error}"))
}

/// Opens `database_path` read-only, loads `dat_sources_config`, and reads the
/// identity of `path` as `platform`.
pub fn tosec_disk_launch_decision_at(
    database_path: &Path,
    dat_sources_config: &Path,
    path: &Path,
    platform: TosecDiskPlatform,
) -> Result<TosecDiskDecision, String> {
    let database = Database::open_read_only(database_path)
        .map_err(|error| format!("The library catalogue could not be read: {error}"))?;
    let catalogues =
        crate::dat::configured_catalogues::load_configured_catalogues(dat_sources_config);
    tosec_disk_launch_decision(&database, path, platform, &catalogues)
}

/// Like [`tosec_disk_launch_decision_at`] with this process's own catalogue
/// database and DAT configuration. `Err` means the catalogue could not be
/// read at all (never "no evidence against").
pub fn current_tosec_disk_launch_decision(
    path: &Path,
    platform: TosecDiskPlatform,
) -> Result<TosecDiskDecision, String> {
    let (database, config) = default_tosec_identity_paths()
        .ok_or_else(|| "The library catalogue location is unknown.".to_string())?;
    tosec_disk_launch_decision_at(&database, &config, path, platform)
}

/// The planner identity and verified facts for a DAT-verified image, built
/// through [`crate::launch::evidence_bridge::canonical_identity_from_game_report`]:
/// Atari ST yields `Resolved("AtariST", key)` plus
/// [`VerifiedIdentityFact::AtariStTitle`]; Amstrad CPC yields
/// `Resolved("Amstrad CPC", key)` with no adapter fact.
pub fn tosec_disk_canonical_identity(
    path: &Path,
    identity: &TosecDiskLaunchIdentity,
) -> (CanonicalIdentityStatus, Vec<VerifiedIdentityFact>) {
    let mut report = GameIdentityReport {
        archive_path: path.to_path_buf(),
        platform: IdentityPlatform::Other,
        format: IdentityImageFormat::Unsupported,
        evidence: Vec::new(),
        warnings: Vec::new(),
        bytes_read: 0,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    };
    if !report.apply_tosec_disk_identity(path, identity) {
        return (CanonicalIdentityStatus::Unknown, Vec::new());
    }
    crate::launch::evidence_bridge::canonical_identity_from_game_report(&report)
}

/// Click-time recheck: the identity must still verify, for the same
/// platform, with exactly `expected_game_key`.
///
/// This answers from SAVED catalogue evidence (bound to the file's size and
/// modification second), not from the bytes: a caller that launches bytes
/// must still compare `matched_algorithm`/`matched_value` with them.
pub fn recheck_tosec_disk_identity(
    database_path: &Path,
    dat_sources_config: &Path,
    path: &Path,
    platform: TosecDiskPlatform,
    expected_game_key: &str,
) -> Result<TosecDiskLaunchIdentity, String> {
    let database = Database::open_read_only(database_path)
        .map_err(|error| format!("The library catalogue could not be read: {error}"))?;
    let catalogues =
        crate::dat::configured_catalogues::load_configured_catalogues(dat_sources_config);
    recheck_tosec_disk_identity_in(&database, &catalogues, path, platform, expected_game_key)
}

/// [`recheck_tosec_disk_identity`] with an already open catalogue database.
pub fn recheck_tosec_disk_identity_in(
    database: &Database,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    path: &Path,
    platform: TosecDiskPlatform,
    expected_game_key: &str,
) -> Result<TosecDiskLaunchIdentity, String> {
    let identity = tosec_disk_launch_decision(database, path, platform, catalogues)?
        .map_err(|refusal| refusal.reason())?;
    if identity.game_key != expected_game_key {
        return Err("This file now verifies as a different catalogue entry than the one planned; recheck it.".into());
    }
    Ok(identity)
}
