//! Synthetic two-, three- and four-disc sets on disposable temp files.
use super::*;
use crate::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
use crate::media_set::{
    ConflictKind, EvidenceKind, ExpectedCount, IdentityKey, MediaAvailability, MediaEvidence,
    MediaFamily, MediaOrdinal, MediaRecord, MediaRole, MediaSetConflict, MediaSetState,
    MediaSource, OrdinalUnit, SideLayout, index_media, resolve_index,
};
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

fn root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let root = std::env::temp_dir().join(format!(
        "emuwiz-multidisc-launch-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}
fn set(root: &Path, count: u16) -> MediaSet {
    let paths: Vec<PathBuf> = (1..=count)
        .map(|number| {
            let path = root.join(format!("Game (Disc {number}).cue"));
            write_disc(&path, number);
            path
        })
        .collect();
    verified_set_with(&paths)
}
/// A verified PS1 set whose discs are exactly `paths`, in order (files must exist).
pub(crate) fn verified_set_with(paths: &[PathBuf]) -> MediaSet {
    let count = paths.len() as u16;
    let mut records = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let number = index as u16 + 1;
        let path = path.clone();
        let mut evidence = MediaEvidence::new(EvidenceKind::TrustedDat, "verified manifest");
        evidence.release = Some(IdentityKey::new("release", "game"));
        evidence.medium = Some(IdentityKey::new("medium", number.to_string()));
        evidence.ordinal = Some(MediaOrdinal {
            number,
            unit: OrdinalUnit::Medium,
        });
        evidence.expected_count = Some(ExpectedCount {
            count,
            unit: OrdinalUnit::Medium,
        });
        evidence.role = Some(MediaRole::GameMedia);
        evidence.side_layout = Some(SideLayout::WholeMedium);
        records.push(MediaRecord {
            source: MediaSource {
                path,
                archive_member: None,
            },
            platform: Some("PSX".into()),
            family: Some(MediaFamily::Optical),
            format: "cue".into(),
            availability: MediaAvailability::Observed,
            evidence: vec![evidence],
            warnings: Vec::new(),
        });
    }
    let set = resolve_index(index_media(records))
        .sets
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(set.state, MediaSetState::CompleteSet, "{:?}", set.conflicts);
    set
}
fn write_disc(path: &Path, number: u16) {
    let bin = path.with_extension("bin");
    fs::write(&bin, vec![number as u8; 2352]).unwrap();
    fs::write(
        path,
        format!(
            "FILE \"{}\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
            bin.file_name().unwrap().to_str().unwrap()
        ),
    )
    .unwrap();
}
fn disc(root: &Path, n: u16) -> PathBuf {
    root.join(format!("Game (Disc {n}).cue"))
}
fn duckstation() -> LaunchTarget {
    LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "duck".into(),
        profile_path: None,
    }
}
fn retroarch(kind: ProfileKind) -> LaunchTarget {
    LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: kind,
            scope: ProfileScope::User,
        },
        core_stem: "mednafen_psx_libretro".into(),
        platform_id: "psx",
    }
}
fn playlist(decision: MultiDiscLaunch) -> MultiDiscPlaylist {
    match decision {
        MultiDiscLaunch::Playlist(p) => p,
        other => panic!("expected a playlist, got {other:?}"),
    }
}
fn single(decision: MultiDiscLaunch) -> String {
    match decision {
        MultiDiscLaunch::SingleDisc { reason } => reason,
        other => panic!("expected single-disc, got {other:?}"),
    }
}

#[test]
fn verified_two_three_and_four_disc_sets_stage_ordered_playlists() {
    for count in [2u16, 3, 4] {
        let r = root("ordered");
        let sets = vec![set(&r, count)];
        let cache = r.join("playlists");
        let p = playlist(plan_multidisc_launch(
            &sets,
            &disc(&r, 1),
            &duckstation(),
            None,
            false,
            &cache,
        ));
        assert_eq!(
            p.discs,
            (1..=count).map(|n| disc(&r, n)).collect::<Vec<_>>()
        );
        assert!(!p.playlist_path.exists(), "Preview must not write anything");
        let staged = stage_multidisc_playlist(&sets, &p).unwrap();
        assert_eq!(
            staged, p.playlist_path,
            "Preview and Launch name the same playlist"
        );
        let body = fs::read_to_string(&staged).unwrap();
        let listed: Vec<_> = body.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            listed,
            p.discs
                .iter()
                .map(|d| d.to_str().unwrap())
                .collect::<Vec<_>>(),
            "{count} discs in verified order"
        );
        recheck_multidisc_playlist(&sets, &p).unwrap();
        // Staging twice is idempotent: same managed file, same bytes.
        assert_eq!(stage_multidisc_playlist(&sets, &p).unwrap(), staged);
        assert_eq!(fs::read_to_string(&staged).unwrap(), body);
    }
}

#[test]
fn selecting_a_later_disc_still_starts_from_the_verified_first_disc() {
    let r = root("later");
    let sets = vec![set(&r, 3)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 2),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    assert_eq!(p.discs[0], disc(&r, 1));
}

#[test]
fn preview_and_launch_decisions_are_identical() {
    let r = root("consistent");
    let sets = vec![set(&r, 2)];
    let a = plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    );
    let b = plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    );
    assert_eq!(a, b);
}

#[test]
fn missing_intermediate_disc_keeps_single_disc_launch_with_reason() {
    let r = root("missing");
    let mut s = set(&r, 3);
    s.members.remove(1);
    s.state = MediaSetState::IncompleteSet;
    let reason = single(plan_multidisc_launch(
        &[s],
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    assert!(reason.contains("not verified"), "{reason}");
}

#[test]
fn duplicate_ordinals_and_conflicting_identities_keep_single_disc() {
    let r = root("duplicate");
    let mut s = set(&r, 2);
    s.members[1].ordinal = s.members[0].ordinal.clone();
    s.members[1].representations[0].ordinal = s.members[0].ordinal.clone();
    single(plan_multidisc_launch(
        &[s],
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    let r = root("conflict");
    let mut s = set(&r, 2);
    s.conflicts.push(MediaSetConflict {
        kind: ConflictKind::IdentityConflict,
        detail: "discs claim different regions".into(),
        blocking: true,
    });
    let reason = single(plan_multidisc_launch(
        &[s],
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    assert!(reason.contains("regions"), "{reason}");
}

#[test]
fn changed_or_removed_disc_between_preview_and_launch_is_refused() {
    let r = root("changed");
    let sets = vec![set(&r, 3)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    fs::write(disc(&r, 2), b"replaced bytes of a different length").unwrap();
    let error = stage_multidisc_playlist(&sets, &p).unwrap_err();
    assert!(error.contains("changed"), "{error}");
    assert!(!p.playlist_path.exists());
    let r = root("removed");
    let sets = vec![set(&r, 2)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    fs::remove_file(disc(&r, 2)).unwrap();
    assert!(stage_multidisc_playlist(&sets, &p).is_err());
}

#[test]
fn only_verified_playlist_emulators_receive_a_playlist() {
    let r = root("capability");
    let sets = vec![set(&r, 2)];
    let c = r.join("c");
    let pcsx2 = LaunchTarget::Standalone {
        adapter_id: "pcsx2",
        profile_id: "p".into(),
        profile_path: None,
    };
    assert!(
        single(plan_multidisc_launch(
            &sets,
            &disc(&r, 1),
            &pcsx2,
            None,
            false,
            &c
        ))
        .contains("no verified playlist")
    );
    // RetroArch depends on the installed core's own .info, never on the name.
    let no_info = single(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Native),
        None,
        false,
        &c,
    ));
    assert!(no_info.contains("does not list m3u"), "{no_info}");
    let without: Vec<String> = ["cue", "chd", "pbp"].map(String::from).to_vec();
    single(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Native),
        Some(&without),
        false,
        &c,
    ));
    let with: Vec<String> = ["cue", "M3U", "chd"].map(String::from).to_vec();
    playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::AppImage),
        Some(&with),
        false,
        &c,
    ));
    // Sandboxed installations only see the selected disc's folder.
    assert!(
        single(plan_multidisc_launch(
            &sets,
            &disc(&r, 1),
            &duckstation(),
            None,
            true,
            &c
        ))
        .contains("Flatpak")
    );
    // A Flatpak RetroArch gets the playlist too: its command is shown the
    // playlist file and the discs' folder (see the test below).
    playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Flatpak),
        Some(&with),
        false,
        &c,
    ));
}

#[test]
fn a_flatpak_retroarch_is_shown_the_playlist_file_and_each_disc_folder_read_only() {
    use crate::launch::installation::Access;
    let with: Vec<String> = ["cue", "m3u"].map(String::from).to_vec();
    // Three discs in one folder: the playlist file itself and that one folder.
    let r = root("flatpak-grants");
    let sets = vec![set(&r, 3)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 2),
        &retroarch(ProfileKind::Flatpak),
        Some(&with),
        false,
        &r.join("playlists"),
    ));
    assert_eq!(p.discs.len(), 3);
    let grants = flatpak_playlist_grants(&p);
    let shown: Vec<(&Path, Access)> = grants
        .iter()
        .map(|grant| (grant.path.as_path(), grant.access))
        .collect();
    assert_eq!(
        shown,
        vec![
            (p.playlist_path.as_path(), Access::ReadOnly),
            (r.as_path(), Access::ReadOnly),
        ],
        "only the playlist file (never its folder of other playlists) and the discs' folder, read-only"
    );
    // The playlist names each disc by its absolute host path, which Flatpak
    // shows at the same path inside the sandbox.
    let staged = stage_multidisc_playlist(&sets, &p).unwrap();
    let body = fs::read_to_string(staged).unwrap();
    for n in 1..=3 {
        assert!(body.contains(&disc(&r, n).display().to_string()), "{body}");
    }

    // Discs in two folders: both folders, still read-only, nothing wider.
    let r = root("flatpak-two-folders");
    fs::create_dir_all(r.join("a")).unwrap();
    fs::create_dir_all(r.join("b")).unwrap();
    let paths = vec![r.join("a/Game (Disc 1).cue"), r.join("b/Game (Disc 2).cue")];
    write_disc(&paths[0], 1);
    write_disc(&paths[1], 2);
    let sets = vec![verified_set_with(&paths)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &paths[0],
        &retroarch(ProfileKind::Flatpak),
        Some(&with),
        false,
        &r.join("playlists"),
    ));
    let grants = flatpak_playlist_grants(&p);
    assert_eq!(grants.len(), 3);
    assert_eq!(grants[1].path, r.join("a"));
    assert_eq!(grants[2].path, r.join("b"));
    assert!(grants.iter().all(|grant| grant.access == Access::ReadOnly));

    // A playlist folder Flatpak would misparse is refused at Preview with
    // the reason and what works instead, never handed over at Launch.
    let r = root("flatpak-unsafe");
    let sets = vec![set(&r, 2)];
    let reason = single(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Flatpak),
        Some(&with),
        false,
        &r.join("play:lists"),
    ));
    assert!(
        reason.contains("Flatpak") && reason.contains("native RetroArch"),
        "{reason}"
    );
    // The same folder is fine for a native RetroArch, which sees the host.
    playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Native),
        Some(&with),
        false,
        &r.join("play:lists"),
    ));
}

#[test]
fn single_disc_games_are_not_multidisc() {
    let r = root("single");
    let lone = r.join("Lone.cue");
    fs::write(&lone, b"x").unwrap();
    let sets = vec![set(&r, 2)];
    assert_eq!(
        plan_multidisc_launch(&sets, &lone, &duckstation(), None, false, &r.join("c")),
        MultiDiscLaunch::NotMultiDisc
    );
    assert_eq!(
        plan_multidisc_launch(&[], &disc(&r, 1), &duckstation(), None, false, &r.join("c")),
        MultiDiscLaunch::NotMultiDisc
    );
}

#[test]
fn failed_or_unsafe_staging_never_overwrites_and_refuses() {
    // A user's own file at the managed path is never replaced.
    let r = root("occupied");
    let sets = vec![set(&r, 2)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    fs::create_dir_all(p.playlist_path.parent().unwrap()).unwrap();
    fs::write(&p.playlist_path, b"my own playlist").unwrap();
    assert!(
        stage_multidisc_playlist(&sets, &p)
            .unwrap_err()
            .contains("could not be prepared")
    );
    assert_eq!(fs::read(&p.playlist_path).unwrap(), b"my own playlist");
    // A symlinked playlist root is refused before anything is planned to run.
    let r = root("symlink-root");
    let sets = vec![set(&r, 2)];
    let real = r.join("real");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, r.join("link")).unwrap();
    match plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("link").join("c"),
    ) {
        MultiDiscLaunch::Refused { reason } => assert!(reason.contains("unsafe"), "{reason}"),
        other => panic!("{other:?}"),
    }
    // Relative roots are refused too.
    assert!(matches!(
        plan_multidisc_launch(
            &sets,
            &disc(&r, 1),
            &duckstation(),
            None,
            false,
            Path::new("relative")
        ),
        MultiDiscLaunch::Refused { .. }
    ));
}

#[test]
fn tampered_playlist_is_refused_before_spawn() {
    let r = root("tamper");
    let sets = vec![set(&r, 2)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    let staged = stage_multidisc_playlist(&sets, &p).unwrap();
    let mut body = fs::read_to_string(&staged).unwrap();
    body.push_str("/somewhere/else.cue\n");
    fs::write(&staged, body).unwrap();
    assert!(
        recheck_multidisc_playlist(&sets, &p)
            .unwrap_err()
            .contains("changed")
    );
}

#[test]
fn content_argument_is_substituted_exactly_once_or_refused() {
    let content = Path::new("/games/Game (Disc 1).cue");
    let list = Path::new("/data/playlists/x.m3u");
    let mut args: Vec<OsString> = ["-batch", "--", "/games/Game (Disc 1).cue"]
        .map(OsString::from)
        .to_vec();
    substitute_content_argument(&mut args, content, list).unwrap();
    assert_eq!(args.last().unwrap(), list.as_os_str());
    let mut none: Vec<OsString> = ["-batch"].map(OsString::from).to_vec();
    assert!(substitute_content_argument(&mut none, content, list).is_err());
    let mut twice: Vec<OsString> = [content, content]
        .map(|p| p.as_os_str().to_os_string())
        .to_vec();
    assert!(substitute_content_argument(&mut twice, content, list).is_err());
}

#[test]
fn every_disc_format_must_be_listed_by_the_retroarch_core() {
    let r = root("format");
    let sets = vec![set(&r, 2)];
    // The core lists m3u but not cue: no playlist of discs it cannot open.
    let m3u_only: Vec<String> = ["m3u", "chd"].map(String::from).to_vec();
    let reason = single(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &retroarch(ProfileKind::Native),
        Some(&m3u_only),
        false,
        &r.join("c"),
    ));
    assert!(reason.contains("does not list the format"), "{reason}");
}

#[test]
fn an_incomplete_cue_on_any_disc_keeps_single_disc_and_is_refused_at_launch() {
    let r = root("cue");
    let sets = vec![set(&r, 3)];
    fs::remove_file(disc(&r, 2).with_extension("bin")).unwrap();
    let reason = single(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    assert!(reason.contains("incomplete or unsafe"), "{reason}");
    // A companion removed after Preview is caught at staging.
    let r = root("cue-late");
    let sets = vec![set(&r, 2)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    fs::remove_file(disc(&r, 2).with_extension("bin")).unwrap();
    // Preview captured every referenced file, so the missing one is named.
    assert!(
        stage_multidisc_playlist(&sets, &p)
            .unwrap_err()
            .contains("disappeared after Preview")
    );
    assert!(!p.playlist_path.exists());
}

#[test]
fn leftover_temp_files_are_cleaned_only_when_they_are_ours() {
    let r = root("temp");
    let sets = vec![set(&r, 2)];
    let p = playlist(plan_multidisc_launch(
        &sets,
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    let temp = p.playlist_path.with_extension("m3u.tmp");
    fs::create_dir_all(temp.parent().unwrap()).unwrap();
    // An interrupted earlier managed write: removed and the launch proceeds.
    fs::write(&temp, "# EmuWiz managed multi-media playlist v1\npartial").unwrap();
    assert_eq!(
        stage_multidisc_playlist(&sets, &p).unwrap(),
        p.playlist_path
    );
    assert!(!temp.exists());
    // Someone else's file at the temp path: refused and left untouched.
    fs::remove_file(&p.playlist_path).unwrap();
    fs::write(&temp, b"not ours").unwrap();
    assert!(stage_multidisc_playlist(&sets, &p).is_err());
    assert_eq!(fs::read(&temp).unwrap(), b"not ours");
}

#[test]
fn filename_only_sets_are_explained_as_such() {
    let r = root("filename");
    let mut s = set(&r, 2);
    s.state = MediaSetState::UnverifiedSet;
    let reason = single(plan_multidisc_launch(
        &[s],
        &disc(&r, 1),
        &duckstation(),
        None,
        false,
        &r.join("c"),
    ));
    assert!(reason.contains("rests only on file names"), "{reason}");
    assert!(!reason.contains("out of date"), "{reason}");
}

/// The discs of `paths` as the player confirmed them, in that order.
fn confirmed_set_with(paths: &[PathBuf]) -> MediaSet {
    use crate::media_set::player_confirmed::{PlayerConfirmedOrder, player_confirmed_set};
    let order = PlayerConfirmedOrder::capture(paths).unwrap();
    let records: Vec<MediaRecord> = paths
        .iter()
        .map(|path| MediaRecord {
            source: MediaSource {
                path: path.clone(),
                archive_member: None,
            },
            platform: Some("PSX".into()),
            family: Some(MediaFamily::Optical),
            format: "cue".into(),
            availability: MediaAvailability::Observed,
            evidence: Vec::new(),
            warnings: Vec::new(),
        })
        .collect();
    player_confirmed_set(&order, &records).unwrap()
}

#[test]
fn a_player_confirmed_order_gets_the_same_playlist_without_being_verified() {
    let r = root("confirmed");
    // Named so that nothing in the names gives the order the player chose.
    let paths: Vec<PathBuf> = ["zeta.cue", "alpha.cue", "midway.cue"]
        .iter()
        .zip(1u16..)
        .map(|(name, number)| {
            let path = r.join(name);
            write_disc(&path, number);
            path
        })
        .collect();
    let sets = vec![confirmed_set_with(&paths)];
    assert_eq!(sets[0].state, MediaSetState::UnverifiedSet);
    assert!(!sets[0].identity.verified);
    let cache = r.join("playlists");
    let extensions = ["cue".to_string(), "m3u".to_string()];
    for (target, listed) in [
        (duckstation(), None),
        (retroarch(ProfileKind::Native), Some(&extensions[..])),
        (retroarch(ProfileKind::Flatpak), Some(&extensions[..])),
    ] {
        // Whichever disc is selected, the playlist is the player's order.
        let p = playlist(plan_multidisc_launch(
            &sets, &paths[1], &target, listed, false, &cache,
        ));
        assert!(p.player_confirmed);
        assert_eq!(p.discs, paths);
        let staged = stage_multidisc_playlist(&sets, &p).unwrap();
        let body = fs::read_to_string(&staged).unwrap();
        let listed_discs: Vec<_> = body.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            listed_discs,
            paths
                .iter()
                .map(|d| d.to_str().unwrap())
                .collect::<Vec<_>>()
        );
        recheck_multidisc_playlist(&sets, &p).unwrap();
    }
    // A verified set says so; a confirmed one never does.
    let v = root("confirmed-vs-verified");
    let verified = vec![set(&v, 2)];
    let p = playlist(plan_multidisc_launch(
        &verified,
        &disc(&v, 1),
        &duckstation(),
        None,
        false,
        &cache,
    ));
    assert!(!p.player_confirmed);

    // A disc changed after Preview is refused at Launch, as for any set.
    let p = playlist(plan_multidisc_launch(
        &sets,
        &paths[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    fs::write(paths[2].with_extension("bin"), vec![9u8; 4704]).unwrap();
    let error = stage_multidisc_playlist(&sets, &p).unwrap_err();
    assert!(error.contains("changed or disappeared"), "{error}");
}

#[test]
fn an_unconfirmed_set_of_the_same_files_still_gets_no_playlist() {
    let r = root("unconfirmed");
    let paths: Vec<PathBuf> = (1..=2u16)
        .map(|number| {
            let path = disc(&r, number);
            write_disc(&path, number);
            path
        })
        .collect();
    let mut plain = confirmed_set_with(&paths);
    plain.identity.key.namespace = "provisional-title".into();
    let reason = single(plan_multidisc_launch(
        &[plain],
        &paths[0],
        &duckstation(),
        None,
        false,
        &r.join("playlists"),
    ));
    assert!(reason.contains("not verified"), "{reason}");
}

/// The set of `paths` with the catalogue's exact content hash on each disc.
fn hashed_set_with(paths: &[PathBuf]) -> MediaSet {
    let mut set = verified_set_with(paths);
    for member in &mut set.members {
        for representation in &mut member.representations {
            let name = representation.record.source.path.file_name().unwrap();
            let number = name
                .to_string_lossy()
                .chars()
                .filter(char::is_ascii_digit)
                .collect::<String>();
            for evidence in &mut representation.record.evidence {
                evidence.content_hash = Some(format!("sha1:{number:0>40}"));
            }
        }
    }
    set
}

/// ORACLE 2026-12-06 (b): the playlist, and so the save, is named by content.
/// A disc touched, moved or renamed between two launches keeps the name.
#[test]
fn the_playlist_name_follows_content_not_path_size_or_time() {
    let r = root("stable-name");
    let cache = r.join("playlists");
    let first: Vec<PathBuf> = (1..=2).map(|n| disc(&r, n)).collect();
    for (n, path) in first.iter().enumerate() {
        write_disc(path, n as u16 + 1);
    }
    let before = playlist(plan_multidisc_launch(
        &[hashed_set_with(&first)],
        &first[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    // Modification time changes.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&first[0])
        .unwrap()
        .set_modified(later)
        .unwrap();
    let touched = playlist(plan_multidisc_launch(
        &[hashed_set_with(&first)],
        &first[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    assert_eq!(touched.playlist_path, before.playlist_path);
    // Moved to another folder under another name.
    let moved_root = r.join("renamed");
    fs::create_dir_all(&moved_root).unwrap();
    let moved: Vec<PathBuf> = (1..=2)
        .map(|n| moved_root.join(format!("Renamed Game (Disc {n}).cue")))
        .collect();
    for (n, path) in moved.iter().enumerate() {
        write_disc(path, n as u16 + 1);
    }
    let after = playlist(plan_multidisc_launch(
        &[hashed_set_with(&moved)],
        &moved[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    assert_eq!(after.playlist_path, before.playlist_path);
    // The playlist itself lists the discs where they are now.
    let staged = stage_multidisc_playlist(&[hashed_set_with(&moved)], &after).unwrap();
    assert!(
        fs::read_to_string(staged)
            .unwrap()
            .contains("Renamed Game (Disc 1).cue")
    );
}

/// ORACLE condition 2: when a set gains catalogue hashes its name changes
/// once (set id to content); the earlier names are kept for the carry-over.
#[test]
fn a_set_that_gains_hashes_remembers_its_set_id_and_old_path_names() {
    let r = root("earlier-names");
    let paths: Vec<PathBuf> = (1..=2).map(|n| disc(&r, n)).collect();
    for (n, path) in paths.iter().enumerate() {
        write_disc(path, n as u16 + 1);
    }
    let unhashed = super::super::media_handoff::playlist_names(&verified_set_with(&paths), &paths);
    let hashed = super::super::media_handoff::playlist_names(&hashed_set_with(&paths), &paths);
    assert_ne!(unhashed.current, hashed.current);
    assert_eq!(
        hashed.earlier.first(),
        Some(&unhashed.current),
        "set-id name first"
    );
    assert_eq!(
        hashed.earlier.len(),
        2,
        "and the old path digest: {hashed:?}"
    );
    assert_eq!(
        unhashed.earlier.len(),
        1,
        "an unhashed set has only the old path name"
    );
    assert_eq!(unhashed.earlier[0], hashed.earlier[1]);
}

/// Review of #774 (R2): a set the player confirmed, later covered by a
/// catalogue set (its discs gained hashes), is named by content from then
/// on; the save under its confirmed name is still offered to carry over.
#[test]
fn a_confirmed_set_covered_by_a_catalogue_set_keeps_its_earlier_save_offered() {
    use crate::media_set::player_confirmed::{
        PlayerConfirmedOrder, PlayerConfirmedStore, player_confirmed_set,
    };
    let r = root("confirmed-then-catalogue");
    let paths: Vec<PathBuf> = (1..=2).map(|n| disc(&r, n)).collect();
    for (n, path) in paths.iter().enumerate() {
        write_disc(path, n as u16 + 1);
    }
    let store = PlayerConfirmedStore::at(r.join("player-confirmed-disc-orders.json"));
    store
        .confirm(PlayerConfirmedOrder::capture(&paths).unwrap())
        .unwrap();
    let order = store.load().unwrap().remove(0);
    let records: Vec<MediaRecord> = paths
        .iter()
        .map(|path| MediaRecord {
            source: MediaSource {
                path: path.clone(),
                archive_member: None,
            },
            platform: Some("PSX".into()),
            family: Some(MediaFamily::Optical),
            format: "cue".into(),
            availability: MediaAvailability::Observed,
            evidence: Vec::new(),
            warnings: Vec::new(),
        })
        .collect();
    let cache = r.join("playlists");
    let confirmed = playlist(plan_multidisc_launch(
        &[player_confirmed_set(&order, &records).unwrap()],
        &paths[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    let catalogue = playlist(plan_multidisc_launch(
        &[hashed_set_with(&paths)],
        &paths[0],
        &duckstation(),
        None,
        false,
        &cache,
    ));
    let confirmed_name = confirmed
        .playlist_path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_ne!(catalogue.playlist_path, confirmed.playlist_path);
    // The catalogue set alone does not know the confirmed name.
    assert!(!catalogue.earlier_names.contains(&confirmed_name));

    let saves = r.join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(
        saves.join(format!("{confirmed_name}.srm")),
        b"confirmed progress",
    )
    .unwrap();
    let answers = r.join("answers.json");
    let without = super::super::multidisc_saves::check_playlist_saves(&saves, &catalogue, &answers);
    assert!(without.offered.is_empty());
    let with = super::super::multidisc_saves::check_playlist_saves_with_confirmations(
        &saves, &catalogue, &answers, &store,
    );
    assert_eq!(with.offered.len(), 1, "{with:?}");
    assert_eq!(
        with.offered[0].path,
        saves.join(format!("{confirmed_name}.srm"))
    );
}
