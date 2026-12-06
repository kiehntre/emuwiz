//! Plan-time Amstrad CPC identity from a TOSEC whole-file catalogue match.
//!
//! Identity comes only from core's catalogue check
//! (`launch::current_tosec_disk_launch_decision`); a `.dsk`/`.cdt` suffix,
//! a container header or a folder name never creates it. With no verified
//! match this module answers `None` and the game keeps whatever the other
//! lanes resolve (RetroArch's cap32 route through its own labelled,
//! launch-only content key). The answer is cached briefly because the check
//! reads the catalogue; it is never launch authority: native Caprice32
//! re-checks the catalogue at click time.
use archivefs_core::dat::tosec_disk_identity::TosecDiskPlatform;
use archivefs_core::launch::{
    CanonicalIdentityStatus, current_tosec_disk_launch_decision, default_tosec_identity_paths,
    tosec_disk_canonical_identity,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long a plan-time identity is reused for the same unchanged files.
const IDENTITY_REUSE: Duration = Duration::from_secs(10);

type Stamp = Vec<Option<(u64, SystemTime)>>;
type Cached = (PathBuf, Stamp, Instant, Option<CanonicalIdentityStatus>);

thread_local! {
    static IDENTITY: RefCell<Option<Cached>> = const { RefCell::new(None) };
}

fn stamp(paths: &[&Path]) -> Stamp {
    paths
        .iter()
        .map(|path| {
            std::fs::symlink_metadata(path)
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)))
        })
        .collect()
}

/// Whether `path` is a file the CPC catalogue check can be asked about: a
/// `.dsk`/`.cdt`, and a library platform that is unknown or Amstrad CPC.
fn is_candidate(path: &Path, platform: Option<&str>) -> bool {
    TosecDiskPlatform::AmstradCpc.accepts_path(path)
        && platform
            .is_none_or(|p| archivefs_core::canonical_platform_for_alias(p) == Some("Amstrad CPC"))
}

/// The catalogue-verified planner identity (`Resolved { "Amstrad CPC",
/// "tosec-cpc-…" }`) for `focused`, or `None` when there is no current
/// verified single-medium match or the catalogue cannot be read.
pub(crate) fn launch_identity(
    focused: &Path,
    platform: Option<&str>,
) -> Option<CanonicalIdentityStatus> {
    if !is_candidate(focused, platform) {
        return None;
    }
    let (database, config) = default_tosec_identity_paths()?;
    let now = stamp(&[focused, &database, &config]);
    IDENTITY.with(|cache| {
        if let Some((cached, at_stamp, at, identity)) = cache.borrow().as_ref()
            && cached == focused
            && *at_stamp == now
            && at.elapsed() < IDENTITY_REUSE
        {
            return identity.clone();
        }
        let identity =
            match current_tosec_disk_launch_decision(focused, TosecDiskPlatform::AmstradCpc) {
                Ok(Ok(identity)) if identity.platform == TosecDiskPlatform::AmstradCpc => {
                    match tosec_disk_canonical_identity(focused, &identity).0 {
                        resolved @ CanonicalIdentityStatus::Resolved(_) => Some(resolved),
                        _ => None,
                    }
                }
                _ => None,
            };
        if let Some(CanonicalIdentityStatus::Resolved(verified)) = &identity {
            remember_previous_key(focused, verified);
        }
        *cache.borrow_mut() = Some((focused.to_path_buf(), now, Instant::now(), identity.clone()));
        identity
    })
}

/// Before the catalogue verified it, this file was planned under the
/// unverified lane's content key (`platform_media_identity`, the same call
/// that lane makes). Telling the choice store keeps a per-game emulator
/// choice saved then applying, read-only, until one is saved under the
/// verified key. The key is derived from this same file's contents, so no
/// other game (even one with the same name) can match it.
fn remember_previous_key(focused: &Path, verified: &archivefs_core::launch::ResolvedIdentity) {
    if let Some(previous) = archivefs_core::launch::unverified_media::platform_media_identity(
        focused,
        &verified.platform_id,
    ) {
        archivefs_core::launch::launch_choice::remember_previous_game_key(
            &verified.platform_id,
            &verified.game_key,
            &previous.game_key,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_cpc_disk_and_tape_files_on_an_unknown_or_cpc_platform_are_asked() {
        assert!(is_candidate(Path::new("/g/Game.dsk"), None));
        assert!(is_candidate(Path::new("/g/Game.CDT"), Some("Amstrad CPC")));
        assert!(!is_candidate(Path::new("/g/Game.dsk"), Some("ZX Spectrum")));
        assert!(!is_candidate(Path::new("/g/Game.sna"), None));
        assert!(!is_candidate(Path::new("/g/Game.zip"), Some("Amstrad CPC")));
    }

    #[test]
    fn verification_keeps_the_choice_saved_under_the_lanes_own_key_for_that_file() {
        use archivefs_core::launch::launch_choice::{
            LaunchChoiceInputs, LaunchChoiceSource, LaunchPreference, effective_choice,
        };
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("Game.dsk");
        std::fs::write(&disk, b"MV - CPCEMU Disk-File registration").unwrap();
        // Exactly the key the unverified lane planned this file under.
        let lane =
            archivefs_core::launch::unverified_media::platform_media_identity(&disk, "Amstrad CPC")
                .unwrap();
        let saved = [LaunchPreference::game(
            "Amstrad CPC",
            &lane.game_key,
            "retroarch/cap32/p",
        )];
        let verified = archivefs_core::launch::ResolvedIdentity {
            platform_id: "Amstrad CPC".into(),
            game_key: "tosec-cpc-sha1:00000000000000000000000000000000000000c3".into(),
        };
        let chosen = || {
            effective_choice(
                "Amstrad CPC",
                Some(&verified.game_key),
                LaunchChoiceInputs {
                    once: None,
                    preferences: Ok(&saved),
                },
            )
            .unwrap()
            .map(|(source, option)| (source, option.to_string()))
        };
        assert_eq!(chosen(), None);
        remember_previous_key(&disk, &verified);
        assert_eq!(
            chosen(),
            Some((LaunchChoiceSource::Game, "retroarch/cap32/p".to_string()))
        );
    }
}
