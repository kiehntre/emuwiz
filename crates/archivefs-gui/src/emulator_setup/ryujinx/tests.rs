use super::*;
use crate::launch_readiness_page::{
    GamerBlockerKind, GamerPlayAction, LaunchReadinessInput, gamer_play_action,
};
use archivefs_core::launch::installation::LaunchInstallation;

fn installation() -> ryujinx::Installation {
    ryujinx::Installation {
        executable: "/usr/bin/flatpak".into(),
        installation: LaunchInstallation::Flatpak {
            app_id: ryujinx::FLATPAK_APP_ID.into(),
        },
        profile: "/home/p/.var/app/io.github.ryubing.Ryujinx/config/Ryujinx".into(),
    }
}

/// A real file in a scratch folder, checked by the core exactly as a launch
/// would check it.
fn game(dir: &tempfile::TempDir, linked: bool) -> (PathBuf, ryujinx::Game) {
    let root = dir.path().canonicalize().unwrap();
    let real = root.join("Real.xci");
    std::fs::write(&real, b"a Switch game EmuWiz never looks inside").unwrap();
    let row = if linked {
        let link = root.join("Linked.xci");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        link
    } else {
        real
    };
    let game = ryujinx::inspect_game(&row).unwrap();
    (row, game)
}

fn ready(dir: &tempfile::TempDir, linked: bool, verified: bool) -> Snapshot {
    let (row, game) = game(dir, linked);
    Snapshot::for_test(
        row,
        Ok(ryujinx::Offer {
            installation: installation(),
            game,
        }),
        verified,
    )
}

fn panel_text(snapshot: &Snapshot) -> String {
    use crate::launch_readiness_page::{StandaloneLaunchState, show_launch_readiness_panel};
    use crate::transaction_outcome::test_support::rendered_text;
    rendered_text(
        &egui::Context::default().run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_launch_readiness_panel(
                    ui,
                    &LaunchReadinessInput::Switch(snapshot.clone()),
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut StandaloneLaunchState::default(),
                    &mut Default::default(),
                    &Default::default(),
                );
            });
        }),
    )
}

fn has_line(text: &str, wanted: &str) -> bool {
    text.lines().any(|line| line == wanted)
}

#[test]
fn a_switch_game_with_ryujinx_set_up_offers_play() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = ready(&dir, false, false);
    assert!(snapshot.launch_request().is_some());
    assert!(snapshot.setup_request().is_none());
    let plan = snapshot.plan();
    assert_eq!(plan.summary.ready_with_warnings, 1);
    assert_eq!(plan.summary.blocked, 0);
    assert!(
        plan.candidates[0]
            .warnings
            .iter()
            .any(|w| w.detail.contains("Game not identified"))
    );
    assert!(matches!(
        gamer_play_action(&LaunchReadinessInput::Switch(snapshot.clone())),
        GamerPlayAction::Launch(_)
    ));
    let shown = panel_text(&snapshot);
    assert!(has_line(&shown, "Play in Ryujinx"), "{shown}");
    assert!(shown.contains("never written or copied"), "{shown}");
}

#[test]
fn a_linked_game_offers_play_and_names_the_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = ready(&dir, true, true);
    assert!(snapshot.launch_request().is_some());
    let details = snapshot.details().join("\n");
    assert!(details.contains("Linked game"), "{details}");
    assert!(details.contains("Real.xci"), "{details}");
    assert!(
        snapshot.plan().candidates[0]
            .warnings
            .iter()
            .any(|w| w.detail.contains("Verified by a catalogue"))
    );
}

#[test]
fn missing_keys_say_what_to_do_and_offer_to_open_ryujinx_not_play() {
    let dir = tempfile::tempdir().unwrap();
    let (row, _) = game(&dir, false);
    let snapshot = Snapshot::for_test(
        row,
        Err(ryujinx::Refusal::KeysMissing(installation())),
        false,
    );
    assert!(snapshot.launch_request().is_none());
    assert!(snapshot.setup_request().is_some());
    assert_eq!(snapshot.blocked(), Blocked::KeysMissing);
    assert_eq!(snapshot.plan().summary.blocked, 1);
    let GamerPlayAction::BlockedTyped(blocker) =
        gamer_play_action(&LaunchReadinessInput::Switch(snapshot.clone()))
    else {
        panic!("Play must not be offered without keys");
    };
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorSetupIncomplete);
    assert!(blocker.detail.contains("Actions > Install Keys"));
    let shown = panel_text(&snapshot);
    assert!(has_line(&shown, "Open Ryujinx to install keys"), "{shown}");
    assert!(!has_line(&shown, "Play in Ryujinx"), "{shown}");
    assert!(shown.contains("never reads your keys"), "{shown}");
}

#[test]
fn no_ryujinx_or_an_unusable_game_is_explained_and_nothing_is_offered() {
    let dir = tempfile::tempdir().unwrap();
    let (row, _) = game(&dir, false);
    for (refusal, kind, words) in [
        (
            ryujinx::Refusal::NotInstalled("Ryujinx is not installed. Install it.".into()),
            GamerBlockerKind::EmulatorNotInstalled,
            "not installed",
        ),
        (
            ryujinx::Refusal::Game("the link leads to a file that is not there".into()),
            GamerBlockerKind::NoSafeEmulator,
            "not there",
        ),
    ] {
        let snapshot = Snapshot::for_test(row.clone(), Err(refusal), false);
        assert!(snapshot.launch_request().is_none());
        assert!(snapshot.setup_request().is_none());
        let GamerPlayAction::BlockedTyped(blocker) =
            gamer_play_action(&LaunchReadinessInput::Switch(snapshot.clone()))
        else {
            panic!("nothing may be offered");
        };
        assert_eq!(blocker.kind, kind);
        assert!(blocker.detail.contains(words), "{}", blocker.detail);
        let shown = panel_text(&snapshot);
        assert!(shown.contains(words), "{shown}");
        assert!(!has_line(&shown, "Play in Ryujinx"), "{shown}");
        assert!(!has_line(&shown, "Open Ryujinx to install keys"), "{shown}");
    }
}

#[test]
fn another_selection_never_shows_the_previous_answer() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(Mutex::new(Controller::default()));
    let first = ready(&dir, false, false);
    state.lock().unwrap().path = first.path.clone();
    state.lock().unwrap().current = first;
    let snapshot = Controller::snapshot(&state, "/elsewhere/Other.nsp".into(), false);
    assert!(snapshot.is_checking());
    assert!(snapshot.launch_request().is_none());
}

#[test]
fn only_a_switch_game_file_in_the_switch_collection_takes_this_route() {
    let xci = std::path::Path::new("/games/switch/Game.xci");
    assert!(applies(xci, Some("Switch"), false));
    assert!(applies(xci, Some("Nintendo Switch"), false));
    assert!(applies(xci, None, true));
    // The name alone, in no system or another system's collection, is not enough.
    assert!(!applies(xci, None, false));
    assert!(!applies(xci, Some("PS3"), false));
    assert!(!applies(
        std::path::Path::new("/games/switch/Game.zip"),
        Some("Switch"),
        false
    ));
}
