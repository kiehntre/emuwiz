//! ROSETTA pages: they render at every size and scale, and opening them (or pressing Start with
//! nothing chosen) never starts research. A fake bridge script records every command it receives.
use std::path::Path;

use archivefs_core::rosetta_bridge::RosettaBridge;
use eframe::egui;

use super::routes::{Route, Section, ToolPage};
use super::tests::{fixture, frame};

/// A fake bridge: logs each command to `calls.txt` and answers with canned JSON.
fn fake_bridge(dir: &Path) -> RosettaBridge {
    fake_bridge_with_status(dir, r#"{"state":"idle"}"#)
}

/// The same fake, but `job-status` answers with `status` (a JSON object).
fn fake_bridge_with_status(dir: &Path, status: &str) -> RosettaBridge {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.join("tools")).unwrap();
    let script = dir.join("tools/rosetta_bridge.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$1" >> "{log}"
in=$(cat)
case "$1" in
providers) echo '{{"profiles":[{{"name":"home","base_url":"http://127.0.0.1:8080/v1","model":"m","minutes_per_game":12,"max_turns":50,"tools_ok":true,"vision":false,"has_key":true}}]}}';;
systems) echo '{{"systems":{{"megadrive":{{"supported":true,"reason":""}},"snes":{{"supported":true,"reason":""}},"nes":{{"supported":false,"reason":"not yet"}}}}}}';;
job-start) echo "$in" > "{job}"; echo '{{"job_id":"J1","pid":1}}';;
compare) echo '{{"runs":[{{"job":"centre:home:independent:x","model":"m","file":"G.md","reproduced":1,"findings":2,"seconds":90,"tokens_in":1000,"tokens_out":200}}]}}';;
version) echo '{{"bridge_version":5}}';;
ask) echo "$in" > "{ask}"; case "$in" in *boldme*) echo '{{"answer":"A **sound test** exists in *Comix Zone*.","model":"m","seconds":1.0,"grounded":{{"exact":1,"same_game":0,"emulator":true,"verified":true}}}}';; *failme*) echo '{{"ask_error":"Could not reach the model server at http://127.0.0.1:8080/v1. Is it running?"}}';; *) echo '{{"answer":"The fake model answers.","model":"m","seconds":2.0,"grounded":{{"exact":1,"same_game":0,"emulator":true,"verified":true}}}}';; esac;;
job-status) echo '{status}';;
*) echo '{{"ok":true}}';;
esac
"#,
            log = dir.join("calls.txt").display(),
            job = dir.join("job.json").display(),
            ask = dir.join("ask.json").display(),
            status = status
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    RosettaBridge::locate(dir)
        .unwrap()
        .with_interpreter("/bin/sh")
}

fn calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("calls.txt")).unwrap_or_default()
}

fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(300));
}

#[test]
fn the_rosetta_pages_render_at_every_size_and_scale_and_start_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for route in [
        Route::Tool(ToolPage::ResearchCentre),
        Route::Tool(ToolPage::RosettaMuseum),
        Route::Section(Section::Settings),
    ] {
        for size in [[1920.0, 1080.0], [1024.0, 768.0], [620.0, 480.0]] {
            for scale in [1.0_f32, 1.5, 2.0] {
                let context = egui::Context::default();
                context.set_zoom_factor(scale);
                let mut app = fixture(&context);
                app.rosetta.bridge = Ok(fake_bridge(dir.path()));
                app.settings_expand_all = true;
                app.router.current = route.clone();
                frame(&context, &mut app, size);
                settle();
                frame(&context, &mut app, size);
            }
        }
    }
    let seen = calls(dir.path());
    assert!(
        seen.contains("providers") && seen.contains("systems"),
        "the pages read the profiles: {seen}"
    );
    for forbidden in ["job-start", "provider-save", "provider-delete", "job-stop"] {
        assert!(
            !seen.contains(forbidden),
            "opening a page must not run {forbidden}: {seen}"
        );
    }
}

#[test]
fn start_with_no_game_ticked_starts_nothing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    app.start_research(&context);
    settle();
    assert!(!calls(dir.path()).contains("job-start"));
    assert!(!app.rosetta.watching);
    assert!(
        app.rosetta
            .notes
            .back()
            .is_some_and(|n| n.contains("Tick at least one game"))
    );
}

#[test]
fn the_nav_labels_match_the_page_titles() {
    let entries = super::nav_groups::ENTRIES;
    for (id, page) in [
        ("rosetta-museum", ToolPage::RosettaMuseum),
        ("research-centre", ToolPage::ResearchCentre),
    ] {
        let entry = entries
            .iter()
            .find(|e| e.id == id)
            .expect("nav entry exists");
        assert_eq!(
            entry.label,
            page.title(),
            "label, page title and breadcrumb must be identical"
        );
    }
}

#[test]
fn a_missing_research_folder_is_explained_not_a_crash() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    assert!(app.rosetta.bridge.is_err());
    frame(&context, &mut app, [1024.0, 768.0]);
    assert!(app.rosetta.bridge.is_err());
}

#[test]
fn a_job_that_is_already_running_is_followed_and_shows_its_activity() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge_with_status(
        dir.path(),
        r#"{"job_id":"j1","state":"running","next_line":1,"lines":["disassembling 000200"],"results":[],"errors":[]}"#,
    ));
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert!(
        app.rosetta.running(),
        "a job started before this window opened must be followed"
    );
    assert!(
        app.rosetta
            .activity
            .iter()
            .any(|l| l.contains("disassembling 000200")),
        "its live lines must reach the page: {:?}",
        app.rosetta.activity
    );
    assert!(
        !calls(dir.path()).contains("job-start"),
        "following a job never starts one"
    );
}

#[test]
fn a_stale_research_helper_is_refused_with_an_explanation_and_nothing_starts() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    // Replace the fake's version answer with an old one.
    let script = dir.path().join("tools/rosetta_bridge.py");
    let text = std::fs::read_to_string(&script)
        .unwrap()
        .replace(r#""bridge_version":5"#, r#""bridge_version":1"#);
    std::fs::write(&script, text).unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let message = app
        .rosetta
        .bridge
        .as_ref()
        .err()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains("out of date"), "{message}");
    assert!(!calls(dir.path()).contains("job-start"));
}

#[test]
fn updating_the_research_tools_installs_the_shipped_helper_only_when_asked() {
    use archivefs_core::rosetta_bridge::HELPER_FILES;
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("rosetta_bridge.py"), "old helper").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.folder = dir.path().display().to_string();
    app.rosetta.relocate();
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    // Showing the page (even with a stale helper) writes nothing: only the button does.
    for _ in 0..3 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        "old helper"
    );
    app.rosetta.update_helper(&context);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        HELPER_FILES[0].1
    );
    assert!(
        app.rosetta
            .notes
            .iter()
            .any(|n| n.contains("Research tools updated"))
    );
}

#[test]
fn updating_never_replaces_a_newer_research_helper() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("rosetta_bridge.py"), "BRIDGE_VERSION = 99\n").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.folder = dir.path().display().to_string();
    app.rosetta.relocate();
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    app.rosetta.update_helper(&context);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        "BRIDGE_VERSION = 99\n"
    );
    assert!(
        app.rosetta
            .notes
            .iter()
            .any(|n| n.contains("newer than the ones in this EmuWiz"))
    );
}

fn library_archive(
    id: i64,
    platform: &str,
    kind: &str,
    path: &str,
) -> archivefs_core::PersistedArchive {
    let mut a = super::tests::archive(id, &format!("Disposable {id}"), Some(platform));
    a.absolute_path = path.into();
    a.archive_kind = kind.into();
    a
}

const SNES: &str = "SNES";
const MD: &str = "MegaDrive";

#[test]
fn a_game_is_matched_to_a_research_system_by_what_it_is() {
    use super::research_centre::research_system_of as of;
    let game = |a| super::library::Game::from_archive(a);
    assert_eq!(
        of(&game(library_archive(1, MD, "megadrive_rom", "/g/a.md"))),
        Some("megadrive")
    );
    assert_eq!(
        of(&game(library_archive(
            2,
            SNES,
            "direct_game_image",
            "/g/a.sfc"
        ))),
        Some("snes")
    );
    assert_eq!(
        of(&game(library_archive(
            3,
            SNES,
            "direct_game_image",
            "/g/a.SMC"
        ))),
        Some("snes")
    );
    // not a plain game file, another platform, or another extension: never offered
    assert_eq!(of(&game(library_archive(4, SNES, "zip", "/g/a.zip"))), None);
    assert_eq!(
        of(&game(library_archive(
            5,
            MD,
            "direct_game_image",
            "/g/a.sfc"
        ))),
        None
    );
    assert_eq!(
        of(&game(library_archive(
            6,
            SNES,
            "direct_game_image",
            "/g/a.nes"
        ))),
        None
    );
}

#[test]
fn start_sends_the_chosen_system_and_only_its_plain_game_files() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = std::sync::Arc::new(super::library::Library::new(vec![
        library_archive(1, SNES, "direct_game_image", "/library/Snes Game (USA).sfc"),
        library_archive(2, MD, "megadrive_rom", "/library/Mega Game (USA).md"),
        library_archive(3, SNES, "zip", "/library/Packed.zip"),
    ]));
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert!(app.rosetta.system_ready("snes") && !app.rosetta.system_ready("nes"));
    app.rosetta.research.system = "snes".into();
    app.rosetta.research.mode = "documented".into();
    // a Mega Drive game ticked earlier must not travel with an SNES run
    app.rosetta.research.chosen_games = [1, 2, 3].into_iter().collect();
    app.start_research(&context);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let job = std::fs::read_to_string(dir.path().join("job.json")).unwrap();
    assert!(job.contains("\"system\":\"snes\""), "{job}");
    assert!(job.contains("Snes Game (USA).sfc"), "{job}");
    assert!(
        !job.contains("Mega Game") && !job.contains("Packed.zip"),
        "{job}"
    );
}

fn ask_app(dir: &Path, context: &egui::Context) -> super::App {
    let mut app = fixture(context);
    app.library = std::sync::Arc::new(super::library::Library::new(vec![library_archive(
        1,
        MD,
        "megadrive_rom",
        "/library/Comix Zone (USA).md",
    )]));
    app.rosetta.bridge = Ok(fake_bridge(dir));
    app.rosetta.profiles = vec![archivefs_core::rosetta_bridge::Profile {
        name: "home".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        model: "m".into(),
        // the capability test has NOT been passed: asking must not need it
        tools_ok: None,
        ..Default::default()
    }];
    app.rosetta.profiles_loaded = true;
    app.rosetta.research.chosen_games.insert(1);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    app
}

#[test]
fn a_question_about_the_ticked_game_reaches_the_model_with_the_games_identity_and_the_answer_is_shown()
 {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.question = "Does it have a debug menu?".into();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(&context);
    for _ in 0..6 {
        settle();
        frame(&context, &mut app, [1280.0, 1400.0]);
    }
    let sent = std::fs::read_to_string(dir.path().join("ask.json")).unwrap();
    assert!(
        sent.contains("\"question\":\"Does it have a debug menu?\""),
        "{sent}"
    );
    assert!(
        sent.contains("\"file_name\":\"Comix Zone (USA).md\""),
        "{sent}"
    );
    assert!(sent.contains("\"system\":\"megadrive\""), "{sent}");
    assert!(
        sent.contains("\"verified\":false"),
        "an unverified game is not sent as verified: {sent}"
    );
    let text = answer_text(&frame(&context, &mut app, [1280.0, 1400.0]));
    assert!(text.contains("The fake model answers."), "{text}");
    assert!(
        text.contains("1 finding(s) matched to this exact file by its SHA-1"),
        "{text}"
    );
    assert!(text.contains("Nothing was changed"), "{text}");
}

#[test]
fn a_question_that_cannot_be_answered_says_why_in_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.question = "failme please".into();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(&context);
    for _ in 0..6 {
        settle();
        frame(&context, &mut app, [1280.0, 1400.0]);
    }
    let text = answer_text(&frame(&context, &mut app, [1280.0, 1400.0]));
    assert!(text.contains("Could not answer"), "{text}");
    assert!(text.contains("Could not reach the model server"), "{text}");
    assert!(!app.rosetta.asking, "the box is usable again");
}

#[test]
fn asking_needs_a_game_and_a_model_and_sends_nothing_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.question = "anything".into();
    app.rosetta.research.chosen_games.clear();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.send_question(&context);
    assert!(!app.rosetta.asking);
    app.rosetta.research.chosen_games.insert(1);
    app.rosetta.profiles[0].model.clear();
    app.send_question(&context);
    assert!(!app.rosetta.asking);
    settle();
    assert!(!dir.path().join("ask.json").exists());
}

#[test]
fn the_game_last_open_in_emuwiz_is_the_game_a_question_is_about() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.research.chosen_games.clear();
    // the person opens the game's page, then goes to the Research Centre: nothing ticked there
    app.router.current = Route::Game(1);
    app.router.go(Route::Tool(ToolPage::ResearchCentre));
    app.rosetta.question = "Does it have a debug menu?".into();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(&context);
    settle();
    settle();
    let sent = std::fs::read_to_string(dir.path().join("ask.json")).unwrap();
    assert!(sent.contains("Comix Zone (USA).md"), "{sent}");
}

#[test]
fn a_follow_up_carries_the_earlier_turns_and_a_new_game_starts_a_new_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.question = "Does it have a debug menu?".into();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(&context);
    for _ in 0..6 {
        settle();
        frame(&context, &mut app, [1280.0, 1400.0]);
    }
    assert_eq!(app.rosetta.thread.len(), 1);
    assert!(
        app.rosetta.question.is_empty(),
        "the box is ready for the follow-up"
    );
    app.rosetta.question = "Where is it?".into();
    app.send_question(&context);
    for _ in 0..6 {
        settle();
        frame(&context, &mut app, [1280.0, 1400.0]);
    }
    let sent = std::fs::read_to_string(dir.path().join("ask.json")).unwrap();
    assert!(sent.contains("\"question\":\"Where is it?\""), "{sent}");
    assert!(
        sent.contains("Does it have a debug menu?") && sent.contains("The fake model answers."),
        "the first question and its answer go along: {sent}"
    );
    assert_eq!(app.rosetta.thread.len(), 2);
    // another game: the conversation starts again
    app.rosetta.research.chosen_games.clear();
    app.router.last_game = Some(2);
    frame(&context, &mut app, [1280.0, 1400.0]);
    assert!(
        app.rosetta.thread.is_empty(),
        "a new game is a new conversation"
    );
}

#[test]
fn markdown_stars_in_an_answer_are_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    app.rosetta.question = "boldme".into();
    frame(&context, &mut app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(&context);
    for _ in 0..6 {
        settle();
        frame(&context, &mut app, [1280.0, 1400.0]);
    }
    let text = answer_text(&frame(&context, &mut app, [1280.0, 1400.0]));
    assert!(
        text.contains("A sound test exists in Comix Zone."),
        "{text}"
    );
    assert!(!text.contains('*'), "{text}");
}

fn answer_text(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(t) => {
                text.push_str(t.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
            _ => {}
        }
    }
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// Asks one question and returns the text the fake bridge received.
fn ask_and_read(app: &mut super::App, context: &egui::Context, dir: &Path) -> String {
    app.rosetta.question = "Does it have a hidden menu?".into();
    frame(context, app, [1280.0, 1400.0]);
    app.rosetta.ask_profile = "home".into();
    app.send_question(context);
    for _ in 0..6 {
        settle();
        frame(context, app, [1280.0, 1400.0]);
    }
    std::fs::read_to_string(dir.join("ask.json")).unwrap()
}

#[test]
fn the_games_saved_sha1_is_what_matches_museum_findings_and_is_said_to_come_from_its_catalogue_check()
 {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    let mut library = (*app.library).clone();
    library.games[0].saved_hashes = Some(
        archivefs_core::dat::library_identity_summary::LibraryItemHashes {
            sha1: Some("e8747eefdf61172be9da8787ba5be447ec73180f".into()),
            ..Default::default()
        },
    );
    app.library = std::sync::Arc::new(library);
    let sent = ask_and_read(&mut app, &context, dir.path());
    assert!(sent.contains("\"hash\":\"catalogue check\""), "{sent}");
}

#[test]
fn a_game_with_no_saved_hash_that_cannot_be_read_is_asked_about_without_claiming_an_exact_match() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = ask_app(dir.path(), &context);
    // /library/Comix Zone (USA).md does not exist: the shared reader refuses it, and the question still goes
    let sent = ask_and_read(&mut app, &context, dir.path());
    assert!(sent.contains("\"hash\":\"unavailable"), "{sent}");
    assert!(!sent.contains("\"fit\":\"exact\""), "{sent}");
}
