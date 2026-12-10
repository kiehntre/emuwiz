//! Launch-time handoff of a verified multi-disc set as an EmuWiz-managed M3U.
//!
//! One decision, [`plan_multidisc_launch`], is used by both Preview and
//! Launch, so they cannot disagree. A playlist is used only when ALL hold:
//! the selected file belongs to a media set, the selected emulator has
//! verified playlist input (DuckStation; or a RetroArch core whose own
//! installed `.info` lists `m3u`), and the existing reviewed composer in
//! [`super::media_handoff`] verifies the complete set for that emulator's
//! profile (state, explicit ordinals, duplicates, conflicts, missing members,
//! regular non-symlink files). Everything else keeps the ordinary single-disc
//! launch and says why.
//!
//! A playlist only lets the emulator offer its own disc-change controls.
//! EmuWiz does not change discs in a running emulator.
//!
//! Launch re-captures every disc and refuses if anything changed since
//! Preview, stages the playlist through the existing managed writer (never
//! replacing a non-managed file), and re-checks every disc and the exact
//! playlist bytes immediately before spawn.
use super::media_handoff::{
    MediaLaunchAdapter, duckstation_multimedia_profile, managed_playlist_body,
    managed_playlist_path, retroarch_multimedia_profile, stage_managed_playlist, verified_media,
};
use super::planning::LaunchTarget;
use super::process_spawn::{CapturedFileIdentity, capture_file_identity};
use crate::media_set::{MediaProfile, MediaSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The verified playlist a launch will use, with the disc identities Preview saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiDiscPlaylist {
    pub set_id: String,
    pub emulator: String,
    /// Verified order, start disc first.
    pub discs: Vec<PathBuf>,
    pub disc_identities: Vec<CapturedFileIdentity>,
    /// Every file a CUE disc references, as captured at Preview. Launch
    /// refuses if any of them changed, moved or disappeared since.
    pub companion_identities: Vec<(PathBuf, CapturedFileIdentity)>,
    /// The fingerprints each CUE disc's files had when the catalogue verified
    /// them, attached by the caller that knows the saved identities. Staging
    /// refuses if any file is no longer that object. Empty when the order
    /// does not rest on whole-disc verification.
    pub audited_members: Vec<crate::identity_source::hashing::FileFingerprint>,
    /// Deterministic managed path under the playlist root; nothing is written
    /// until [`stage_multidisc_playlist`].
    pub playlist_path: PathBuf,
    /// Names this game's playlist (and so its save) had before, newest first
    /// (see [`super::media_handoff::PlaylistNames`]); a save under one of
    /// them is offered to the player, never moved.
    pub earlier_names: Vec<String>,
    pub playlist_root: PathBuf,
    /// The order is the player's own confirmation, not a verified one.
    pub player_confirmed: bool,
    profile: MediaProfile,
}

// The playlist variant carries the verified disc list Preview captured; it is
// built once per decision and moved, so boxing it would only add indirection.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiDiscLaunch {
    /// The selected file is not part of a multi-member media set.
    NotMultiDisc,
    /// Launch hands the emulator the managed playlist.
    Playlist(MultiDiscPlaylist),
    /// Ordinary single-disc launch of the selected file, with the reason a
    /// playlist is not used. Shown in Preview and Game Details.
    SingleDisc { reason: String },
    /// A playlist should be used but cannot be prepared safely; Launch refuses
    /// rather than silently starting one disc.
    Refused { reason: String },
}

fn member_of<'a>(sets: &'a [MediaSet], selected: &Path) -> Option<&'a MediaSet> {
    sets.iter().find(|set| {
        set.members.len() > 1
            && set.members.iter().any(|member| {
                member.representations.iter().any(|r| {
                    r.record.source.archive_member.is_none() && r.record.source.path == selected
                })
            })
    })
}

/// Verified playlist capability of the selected launch target. `Err` is the
/// user-facing reason the ordinary single-disc launch is kept. `sandboxed` is
/// true for a Flatpak DuckStation: its sandbox is granted only the selected
/// disc's folder, so it could read neither the managed playlist nor discs kept
/// elsewhere, and no wider grant is made here.
///
/// A Flatpak RetroArch is not `sandboxed` in this sense: its `flatpak run`
/// command is shown the managed playlist file and every disc's folder,
/// read-only, for that one launch ([`flatpak_playlist_grants`]).
pub fn playlist_capability(
    target: &LaunchTarget,
    retroarch_core_extensions: Option<&[String]>,
    sandboxed: bool,
) -> Result<(MediaLaunchAdapter, MediaProfile, String), String> {
    if sandboxed {
        return Err(
            "this emulator runs in a Flatpak sandbox that can only see the selected disc's folder, so no playlist is handed over"
                .into(),
        );
    }
    match target {
        LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "duckstation" => Ok((
            MediaLaunchAdapter::DuckStation,
            duckstation_multimedia_profile(),
            "DuckStation".into(),
        )),
        LaunchTarget::Standalone { adapter_id, .. } => Err(format!(
            "EmuWiz has no verified playlist launch for {adapter_id}"
        )),
        LaunchTarget::RetroArchCore { core_stem, .. } => {
            let lists_m3u = retroarch_core_extensions.is_some_and(|extensions| {
                extensions
                    .iter()
                    .any(|extension| extension.trim().eq_ignore_ascii_case("m3u"))
            });
            if lists_m3u {
                Ok((
                    MediaLaunchAdapter::RetroArch,
                    retroarch_multimedia_profile(core_stem.clone()),
                    format!("RetroArch ({core_stem})"),
                ))
            } else {
                Err(format!(
                    "the installed RetroArch core {core_stem} does not list m3u playlists in its own core information"
                ))
            }
        }
    }
}

/// The single decision shared by Preview and Launch. Read-only: captures file
/// identities and computes the managed playlist path, writes nothing.
pub fn plan_multidisc_launch(
    sets: &[MediaSet],
    selected: &Path,
    target: &LaunchTarget,
    retroarch_core_extensions: Option<&[String]>,
    sandboxed: bool,
    playlist_root: &Path,
) -> MultiDiscLaunch {
    let Some(set) = member_of(sets, selected) else {
        return MultiDiscLaunch::NotMultiDisc;
    };
    let (_adapter, profile, emulator) =
        match playlist_capability(target, retroarch_core_extensions, sandboxed) {
            Ok(capability) => capability,
            Err(reason) => {
                return MultiDiscLaunch::SingleDisc { reason };
            }
        };
    let (_plan, discs, _family) = match verified_media(set, &profile) {
        Ok(verified) => verified,
        Err(error) => {
            // A catalogue-ordered set names its own gap. Any other unverified
            // set rests on file names; other refusals keep the composer's reason.
            let reason = if let Some(gap) = crate::media_set::dat_disc_order::dat_order_gap(set) {
                gap
            } else if set.state == crate::media_set::MediaSetState::UnverifiedSet
                && !crate::media_set::player_confirmed::is_player_confirmed_set(set)
            {
                "the disc order is not verified: it rests only on file names, not on verified disc evidence"
                    .to_string()
            } else {
                format!(
                    "the disc set is not verified for a playlist ({})",
                    error.detail
                )
            };
            return MultiDiscLaunch::SingleDisc { reason };
        }
    };
    if discs.len() < 2 {
        return MultiDiscLaunch::NotMultiDisc;
    }
    // Every disc, not just the selected one, must be readable by the target:
    // a RetroArch core must list each disc's own format, and every CUE's
    // referenced files must be present and safe.
    if let LaunchTarget::RetroArchCore { core_stem, .. } = target {
        let listed = |extension: &str| {
            retroarch_core_extensions.is_some_and(|all| {
                all.iter()
                    .any(|listed| listed.trim().eq_ignore_ascii_case(extension))
            })
        };
        if let Some(disc) = discs.iter().find(|disc| {
            disc.extension()
                .and_then(|extension| extension.to_str())
                .is_none_or(|extension| !listed(extension))
        }) {
            return MultiDiscLaunch::SingleDisc {
                reason: format!(
                    "the installed RetroArch core {core_stem} does not list the format of {}",
                    disc.display()
                ),
            };
        }
    }
    if let Err(reason) = cue_companions_ok(&discs) {
        return MultiDiscLaunch::SingleDisc { reason };
    }
    if !discs.iter().any(|disc| disc == selected) {
        return MultiDiscLaunch::SingleDisc {
            reason: "the selected file is not one of the verified discs for this emulator".into(),
        };
    }
    let mut disc_identities = Vec::with_capacity(discs.len());
    for disc in &discs {
        match capture_file_identity(disc) {
            Ok((metadata, identity)) if metadata.is_file() => disc_identities.push(identity),
            _ => {
                return MultiDiscLaunch::SingleDisc {
                    reason: format!("{} could not be read", disc.display()),
                };
            }
        }
    }
    let companion_identities = match capture_companions(&discs) {
        Ok(captured) => captured,
        Err(reason) => return MultiDiscLaunch::SingleDisc { reason },
    };
    let playlist_path = match managed_playlist_path(playlist_root, set, &discs) {
        Ok(path) => path,
        Err(error) => {
            return MultiDiscLaunch::Refused {
                reason: format!("the managed playlist location is unsafe: {}", error.detail),
            };
        }
    };
    let earlier_names = super::media_handoff::playlist_names(set, &discs).earlier;
    let playlist = MultiDiscPlaylist {
        set_id: set.identity.key.value.clone(),
        emulator,
        discs,
        disc_identities,
        companion_identities,
        audited_members: Vec::new(),
        earlier_names,
        playlist_path,
        playlist_root: playlist_root.to_path_buf(),
        player_confirmed: crate::media_set::player_confirmed::is_player_confirmed_set(set),
        profile,
    };
    // A Flatpak RetroArch sees only what its command shows it. Preview says
    // now, not at Launch, when that cannot be done narrowly.
    if is_flatpak_retroarch(target) {
        let mut visibility = super::installation::VisibilityPlan::new();
        for grant in flatpak_playlist_grants(&playlist) {
            visibility.read_only(&grant.path, grant.reason);
        }
        if let Err(error) = visibility.flatpak_options() {
            return MultiDiscLaunch::SingleDisc {
                reason: format!(
                    "the Flatpak RetroArch's sandbox cannot be shown the playlist and every disc safely ({error}); keep all discs of the game in one folder of their own, or use a native RetroArch to change discs"
                ),
            };
        }
    }
    MultiDiscLaunch::Playlist(playlist)
}

fn is_flatpak_retroarch(target: &LaunchTarget) -> bool {
    matches!(target, LaunchTarget::RetroArchCore { profile, .. }
        if profile.profile_kind == crate::emulator_environment::retroarch::ProfileKind::Flatpak)
}

/// What a Flatpak RetroArch must additionally be shown to play `playlist`,
/// all read-only: the managed playlist file itself (not its folder, which
/// holds other games' playlists), and the folder of every disc and of every
/// file a CUE disc names that is not already inside one of those folders.
///
/// The playlist names each disc by its absolute host path. Flatpak shows a
/// granted host path at the same path inside the sandbox, so those entries
/// resolve unchanged there; nothing is rewritten.
pub fn flatpak_playlist_grants(
    playlist: &MultiDiscPlaylist,
) -> Vec<super::installation::VisibilityGrant> {
    use super::installation::{Access, VisibilityGrant};
    let mut grants = vec![VisibilityGrant {
        path: playlist.playlist_path.clone(),
        access: Access::ReadOnly,
        reason: "EmuWiz's playlist of this game's discs",
    }];
    let mut folders: Vec<PathBuf> = Vec::new();
    let files = playlist
        .discs
        .iter()
        .chain(playlist.companion_identities.iter().map(|(path, _)| path));
    for file in files {
        let Some(folder) = file.parent() else {
            continue;
        };
        if folders.iter().any(|shown| folder.starts_with(shown)) {
            continue;
        }
        folders.retain(|shown| !shown.starts_with(folder));
        folders.push(folder.to_path_buf());
    }
    grants.extend(folders.into_iter().map(|path| VisibilityGrant {
        path,
        access: Access::ReadOnly,
        reason: "this game's discs",
    }));
    grants
}

pub(crate) fn cue_companions_ok(discs: &[PathBuf]) -> Result<(), String> {
    for disc in discs {
        let is_cue = disc
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
            });
        if is_cue {
            if let Some(reason) = crate::ingestion::disc_sheet::launch_withheld(disc) {
                return Err(format!("{}: {reason}", disc.display()));
            }
            crate::ingestion::disc_sheet::inspect_listed_sheet(disc)
                .map_err(|error| format!("{} is incomplete or unsafe ({error})", disc.display()))?;
        }
    }
    Ok(())
}

/// The identity of every file the CUE discs reference, in disc order.
fn capture_companions(discs: &[PathBuf]) -> Result<Vec<(PathBuf, CapturedFileIdentity)>, String> {
    let mut captured = Vec::new();
    for disc in discs {
        let is_cue = disc
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
            });
        if !is_cue {
            continue;
        }
        let companions = crate::ingestion::disc_sheet::inspect_listed_sheet(disc)
            .map_err(|error| format!("{} is incomplete or unsafe ({error})", disc.display()))?;
        for companion in companions {
            match capture_file_identity(&companion) {
                Ok((metadata, identity)) if metadata.is_file() => {
                    captured.push((companion, identity))
                }
                _ => return Err(format!("{} could not be read", companion.display())),
            }
        }
    }
    Ok(captured)
}

fn find_set<'a>(
    sets: &'a [MediaSet],
    playlist: &MultiDiscPlaylist,
) -> Result<&'a MediaSet, String> {
    sets.iter()
        .find(|set| set.identity.key.value == playlist.set_id)
        .ok_or_else(|| "the disc set is no longer known; review Game Details again".to_string())
}

fn recheck_discs(playlist: &MultiDiscPlaylist) -> Result<(), String> {
    if let Some(reason) = playlist.audited_members.iter().find_map(|recorded| {
        crate::dat::library_identity_summary::DiscFileState::of(recorded).reason()
    }) {
        return Err(reason);
    }
    for (companion, expected) in &playlist.companion_identities {
        match capture_file_identity(companion) {
            Ok((metadata, current)) if metadata.is_file() && &current == expected => (),
            _ => {
                return Err(format!(
                    "{} changed or disappeared after Preview; review Game Details again",
                    companion.display()
                ));
            }
        }
    }
    if capture_companions(&playlist.discs)?
        .iter()
        .map(|(path, _)| path)
        .ne(playlist.companion_identities.iter().map(|(path, _)| path))
    {
        return Err(
            "a disc now references different files than at Preview; review Game Details again"
                .into(),
        );
    }
    for (disc, expected) in playlist.discs.iter().zip(&playlist.disc_identities) {
        match capture_file_identity(disc) {
            Ok((metadata, current)) if metadata.is_file() && &current == expected => (),
            _ => {
                return Err(format!(
                    "{} changed or disappeared after Preview; review Game Details again",
                    disc.display()
                ));
            }
        }
    }
    Ok(())
}

/// The step both launchers take after their own preflight passed: the
/// selected disc must belong to the playlist planned at Preview, the playlist
/// is staged after re-verifying every disc, exactly one content argument is
/// replaced by it, and the staged file is checked once more.
pub fn hand_over_playlist(
    arguments: &mut [std::ffi::OsString],
    selected: &Path,
    sets: &[MediaSet],
    playlist: &MultiDiscPlaylist,
) -> Result<PathBuf, String> {
    if !playlist.discs.iter().any(|disc| disc == selected) {
        return Err("the selected disc is not part of the playlist planned at Preview".into());
    }
    let staged = stage_multidisc_playlist(sets, playlist)?;
    substitute_content_argument(arguments, selected, &staged)?;
    recheck_multidisc_playlist(sets, playlist)?;
    Ok(staged)
}

/// Launch time: re-verifies the set with the same composer, refuses any disc
/// change since Preview, then stages the managed playlist. Returns its path.
pub fn stage_multidisc_playlist(
    sets: &[MediaSet],
    playlist: &MultiDiscPlaylist,
) -> Result<PathBuf, String> {
    let set = find_set(sets, playlist)?;
    recheck_discs(playlist)?;
    let (plan, discs, _family) = verified_media(set, &playlist.profile)
        .map_err(|error| format!("the disc set is no longer verified: {}", error.detail))?;
    cue_companions_ok(&discs)?;
    if discs != playlist.discs {
        return Err(
            "the verified disc order changed after Preview; review Game Details again".into(),
        );
    }
    let named = managed_playlist_path(&playlist.playlist_root, set, &discs)
        .map_err(|error| format!("the playlist could not be prepared: {}", error.detail))?;
    if named != playlist.playlist_path {
        return Err(
            "the staged playlist path differs from Preview; review Game Details again".into(),
        );
    }
    let staged = stage_managed_playlist(
        &playlist.playlist_root,
        &playlist.playlist_path,
        &plan,
        &discs,
    )
    .map_err(|error| format!("the playlist could not be prepared: {}", error.detail))?;
    if staged != playlist.playlist_path {
        return Err(
            "the staged playlist path differs from Preview; review Game Details again".into(),
        );
    }
    recheck_discs(playlist)?;
    Ok(staged)
}

/// Immediately before spawn: every disc is unchanged and the playlist is a
/// regular non-symlink file holding exactly the expected bytes.
pub fn recheck_multidisc_playlist(
    sets: &[MediaSet],
    playlist: &MultiDiscPlaylist,
) -> Result<(), String> {
    recheck_discs(playlist)?;
    let set = find_set(sets, playlist)?;
    let (plan, discs, _family) = verified_media(set, &playlist.profile)
        .map_err(|error| format!("the disc set is no longer verified: {}", error.detail))?;
    let metadata = std::fs::symlink_metadata(&playlist.playlist_path)
        .map_err(|error| format!("the staged playlist is missing: {error}"))?;
    if !metadata.is_file() {
        return Err("the staged playlist is not a regular file".into());
    }
    let actual = std::fs::read(&playlist.playlist_path)
        .map_err(|error| format!("the staged playlist cannot be read: {error}"))?;
    if actual != managed_playlist_body(&plan, &discs).into_bytes() {
        return Err("the staged playlist changed before launch".into());
    }
    Ok(())
}

/// Replaces the content argument with the playlist. Exactly one argument must
/// equal the verified content path; anything else refuses.
pub fn substitute_content_argument(
    arguments: &mut [OsString],
    content: &Path,
    playlist: &Path,
) -> Result<(), String> {
    let wanted = content.as_os_str();
    let positions: Vec<usize> = arguments
        .iter()
        .enumerate()
        .filter(|(_, argument)| argument.as_os_str() == wanted)
        .map(|(index, _)| index)
        .collect();
    let [index] = positions.as_slice() else {
        return Err(format!(
            "the launch command contains the selected disc {} times, not exactly once; refusing to substitute the playlist",
            positions.len()
        ));
    };
    arguments[*index] = playlist.as_os_str().to_os_string();
    Ok(())
}

#[cfg(test)]
#[path = "multidisc_launch_tests.rs"]
pub(crate) mod tests;
