//! The Mods page's Cheat Finder slot (Tier A): start, finish by itself,
//! replace, leaving the page, closing the window, and reopening EmuWiz.
//! Lanes over a fake session: no RetroArch, no process, no bus.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::finder::Reply;
use archivefs_core::cheat_finder::lane::{FinderLane, LaneSession};
use archivefs_core::cheat_finder::profiles::by_id;
use archivefs_core::cheat_finder::script::Command;
use serde_json::json;

use super::*;
use crate::gui_v2::activity::visible_jobs;
use crate::gui_v2::cheat_finder_page::{Action, Availability, GameState, Scratch, Screen};

#[derive(Default)]
struct Seen {
    closed: AtomicUsize,
    exited: AtomicBool,
    /// Requests the fake actually ran.
    ran: AtomicUsize,
    /// The fake's close reports its folder kept.
    keep: AtomicBool,
}

struct Fake {
    seen: Arc<Seen>,
}

impl LaneSession for Fake {
    fn started(&self) -> Reply {
        Reply {
            text: "started".into(),
            json: json!({"event": "started"}),
        }
    }
    fn owned_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn run(&mut self, _cmd: &Command) -> Result<Reply, String> {
        self.seen.ran.fetch_add(1, Ordering::SeqCst);
        // Slow enough that Stop can be pressed while it is out.
        std::thread::sleep(Duration::from_millis(200));
        Ok(Reply {
            text: "10 places".into(),
            json: json!({"event": "scan", "round": 0, "survivors": 10, "rounds": []}),
        })
    }
    fn child_exited(&mut self) -> bool {
        self.seen.exited.load(Ordering::SeqCst)
    }
    fn close(self) -> Reply {
        self.seen.closed.fetch_add(1, Ordering::SeqCst);
        if self.seen.keep.load(Ordering::SeqCst) {
            return Reply {
                text:
                    "Scratch data was kept in /s/session-kept (the session may still be running)."
                        .into(),
                json: json!({"event": "closed", "scratch_removed": false}),
            };
        }
        Reply {
            text: "closed".into(),
            json: json!({"event": "closed", "scratch_removed": true}),
        }
    }
}

const GAME: i64 = 7;

fn spectrum() -> Availability {
    Availability::Search {
        profile: by_id("spectrum-48k-fuse").unwrap(),
        limits: None,
        other: None,
    }
}

/// Opens the page and starts a session over a fake into the slot.
fn start(app: &mut App, seen: &Arc<Seen>) -> u64 {
    app.mods.open_finder_page(GAME, spectrum).unwrap();
    let fake = Fake {
        seen: Arc::clone(seen),
    };
    app.mods
        .start_finder_for_test(move |session| {
            FinderLane::start_with(session, move || Ok(fake), || {})
        })
        .unwrap()
}

/// Polls the slot (as every frame does) until `done`, at most 10 s.
fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        app.poll_finder_and_report();
        assert!(Instant::now() < deadline, "the slot did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_slot_never_holds_two_sessions() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let first = Arc::new(Seen::default());
    let session = start(&mut app, &first);
    assert!(app.mods.finder_running());
    // A second start while the first runs (or is closing) is refused.
    let second = Arc::new(Seen::default());
    let fake = Fake {
        seen: Arc::clone(&second),
    };
    let refused = app
        .mods
        .start_finder_for_test(move |s| FinderLane::start_with(s, move || Ok(fake), || {}));
    assert!(refused.is_err());
    app.mods.stop_finder();
    // Still closing (its end not read yet): refused too.
    assert!(app.mods.start_finder_for_test(|_| unreachable!()).is_err());
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(first.closed.load(Ordering::SeqCst), 1);
    assert_eq!(second.closed.load(Ordering::SeqCst), 0);
    assert!(session >= 1);
}

#[test]
fn a_session_that_ends_by_itself_is_closed_once_and_leaves_the_slot() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    poll_until(&mut app, |app| {
        app.mods
            .finder_page()
            .is_some_and(|p| p.screen == Screen::Setup)
    });
    // The person closes the game window.
    seen.exited.store(true, Ordering::SeqCst);
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    let page = app.mods.finder_page().unwrap();
    assert!(
        matches!(&page.screen, Screen::Closed { notice, .. } if notice.starts_with("The game window was closed.")),
        "{:?}",
        page.screen
    );
}

#[test]
fn replacing_a_session_needs_the_first_closed_and_never_reuses_its_number() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let first = Arc::new(Seen::default());
    let one = start(&mut app, &first);
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
    app.mods.forget_finder_page();
    let second = Arc::new(Seen::default());
    let two = start(&mut app, &second);
    assert!(two > one);
    assert_eq!(first.closed.load(Ordering::SeqCst), 1);
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(second.closed.load(Ordering::SeqCst), 1);
    assert_eq!(first.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn leaving_the_page_while_the_game_runs_asks_first() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    // Leaving is held back and asked.
    app.go(Route::Section(Section::Home));
    assert_eq!(app.router.current, Route::CheatFinder(GAME));
    assert!(app.finder_leave.is_some());
    // "Stay": nothing changes, nothing is closed.
    app.answer_finder_leave(false);
    assert_eq!(app.router.current, Route::CheatFinder(GAME));
    assert!(app.mods.finder_running());
    // "Close the game": closed through the normal quit path, then gone.
    app.go(Route::Section(Section::Home));
    app.answer_finder_leave(true);
    assert_eq!(app.router.current, Route::Section(Section::Home));
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn back_while_the_game_runs_asks_first_too() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    app.back();
    assert_eq!(app.router.current, Route::CheatFinder(GAME));
    assert!(matches!(app.finder_leave, Some(FinderLeave::Back)));
    app.answer_finder_leave(true);
    assert_ne!(app.router.current, Route::CheatFinder(GAME));
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn closing_the_window_with_the_page_open_closes_the_session_once() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    eframe::App::on_exit(&mut app, None);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert!(!app.mods.finder_running());
}

#[test]
fn reopening_emuwiz_on_the_finder_page_starts_nothing() {
    assert_eq!(
        routes::migrate_route(Route::CheatFinder(GAME)),
        Route::Task {
            section: Section::Mods,
            game: GAME,
        }
    );
}

#[test]
fn opening_the_page_for_another_game_never_replaces_a_running_search() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    assert_eq!(app.mods.finder_game(), Some(GAME));
    // Another game's page (from its "Find a value myself") is refused while
    // this session is open; the running search keeps its page.
    assert_eq!(app.mods.open_finder_page(GAME + 1, spectrum), Err(GAME));
    assert_eq!(app.mods.finder_page().map(|p| p.game), Some(GAME));
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
    // Once it has closed, the other game's page opens.
    assert_eq!(app.mods.open_finder_page(GAME + 1, spectrum), Ok(()));
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn the_find_a_value_check_runs_once_per_game_and_only_on_the_cheats_tab() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let now = Instant::now();
    app.mods.select_texture_packs();
    assert!(!app.mods.finder_offer_needed(GAME, now));
    app.mods.select_cheats();
    assert!(app.mods.finder_offer_needed(GAME, now));
    app.mods.set_finder_offer(GAME, Some(true), now);
    assert!(!app.mods.finder_offer_needed(GAME, now));
    // Another game is checked again.
    assert!(app.mods.finder_offer_needed(GAME + 1, now));
}

#[test]
fn stop_while_a_request_is_out_keeps_the_slot_until_the_session_has_ended() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    // Setup, with the automatic resume after the start answered (the fake
    // answers every request), so the first snapshot can be sent.
    poll_until(&mut app, |app| {
        app.mods.finder_page().is_some_and(|p| {
            p.screen == Screen::Setup && !p.waiting && p.game_state == GameState::Running
        })
    });
    let no_start = |_: &'static archivefs_core::cheat_finder::profiles::Profile, _| {
        Err::<archivefs_core::cheat_finder::finder::FinderArgs, String>("no start".into())
    };
    // The first snapshot is out (200 ms) when Stop is pressed.
    app.mods.finder_act(Action::FirstSnapshot, no_start, || {});
    assert!(
        app.mods.finder_page().unwrap().waiting,
        "the snapshot was sent"
    );
    app.mods.finder_act(Action::Close, no_start, || {});
    let page = app.mods.finder_page().unwrap();
    assert!(page.closing && page.waiting);
    // Until the session reports its end: the slot is held, no second start,
    // and the late answer brings no screen or button back.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.mods.finder_running() {
        assert!(Instant::now() < deadline, "the session did not end");
        assert!(app.mods.start_finder_for_test(|_| unreachable!()).is_err());
        app.poll_finder_and_report();
        let page = app.mods.finder_page().unwrap();
        if app.mods.finder_running() {
            assert_eq!(page.screen, Screen::Setup);
            assert!(page.closing && page.waiting);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    // The snapshot really was out (its answer arrived late and was ignored:
    // no round reached the page). Two requests: the resume, then it.
    assert_eq!(seen.ran.load(Ordering::SeqCst), 2);
    let page = app.mods.finder_page().unwrap();
    assert!(page.rounds.is_empty());
    assert!(
        matches!(
            page.screen,
            Screen::Closed {
                scratch: Scratch::Removed,
                ..
            }
        ),
        "{:?}",
        page.screen
    );
    assert!(!page.closing && !page.waiting);
}

#[test]
fn close_the_game_on_leaving_reports_the_closing_in_activity() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    app.go(Route::Section(Section::Home));
    app.answer_finder_leave(true);
    let job = |app: &App| {
        visible_jobs(&app.activity, false)
            .into_iter()
            .find(|(_, job)| job.title == "Closing the Cheat Finder game")
            .map(|(_, job)| (job.active(), job.summary.clone()))
    };
    assert_eq!(job(&app).map(|j| j.0), Some(true));
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(job(&app), Some((false, "closed".to_string())));
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

fn kept_jobs(app: &App) -> Vec<(bool, String, String)> {
    visible_jobs(&app.activity, true)
        .into_iter()
        .map(|(_, job)| (job.active(), job.title.clone(), job.technical.clone()))
        .collect()
}

fn no_start(
    _: &'static archivefs_core::cheat_finder::profiles::Profile,
    _: archivefs_core::cheat_finder::finder::Mode,
) -> Result<archivefs_core::cheat_finder::finder::FinderArgs, String> {
    Err("no start".into())
}

#[test]
fn a_could_not_tell_yet_offer_is_asked_again_after_a_short_wait() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.select_cheats();
    let now = Instant::now();
    app.mods.set_finder_offer(GAME, None, now);
    assert!(!app.mods.finder_offer_needed(GAME, now));
    let later = now + crate::gui_v2::mods::FINDER_OFFER_RETRY;
    assert!(app.mods.finder_offer_needed(GAME, later));
    // A real answer is kept.
    app.mods.set_finder_offer(GAME, Some(false), later);
    assert!(
        !app.mods
            .finder_offer_needed(GAME, later + Duration::from_secs(3600))
    );
}

#[test]
fn close_the_game_on_leaving_while_a_request_is_out_keeps_the_page_closing() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    // Setup, with the automatic resume after the start answered (the fake
    // answers every request), so the first snapshot can be sent.
    poll_until(&mut app, |app| {
        app.mods.finder_page().is_some_and(|p| {
            p.screen == Screen::Setup && !p.waiting && p.game_state == GameState::Running
        })
    });
    app.mods.finder_act(Action::FirstSnapshot, no_start, || {});
    assert!(
        app.mods.finder_page().unwrap().waiting,
        "the snapshot was sent"
    );
    app.go(Route::Section(Section::Home));
    app.answer_finder_leave(true);
    let page = app.mods.finder_page().unwrap();
    assert!(page.closing && page.waiting);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.mods.finder_running() {
        assert!(Instant::now() < deadline, "the session did not end");
        app.poll_finder_and_report();
        let page = app.mods.finder_page().unwrap();
        if app.mods.finder_running() {
            // No button back, no automatic play, no refusal shown.
            assert_eq!(page.screen, Screen::Setup);
            assert!(page.closing && page.waiting && page.error.is_none());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // The resume after the start, then the snapshot.
    assert_eq!(seen.ran.load(Ordering::SeqCst), 2);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert!(app.mods.finder_page().unwrap().error.is_none());
}

#[test]
fn stop_it_from_elsewhere_also_puts_the_page_in_its_closing_state() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    poll_until(&mut app, |app| {
        app.mods
            .finder_page()
            .is_some_and(|p| p.screen == Screen::Setup)
    });
    // "Stop it" on another game's page and "Close the game" for a game
    // that left the library both call stop_finder.
    app.mods.stop_finder();
    let page = app.mods.finder_page().unwrap();
    assert!(page.closing && page.waiting);
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn a_kept_folder_always_reaches_activity_with_its_path() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    seen.keep.store(true, Ordering::SeqCst);
    start(&mut app, &seen);
    // Stopped with no leave question, so no Activity entry was made first.
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
    let kept = kept_jobs(&app);
    assert_eq!(kept.len(), 1, "{kept:?}");
    let (active, title, technical) = &kept[0];
    assert!(!active);
    assert_eq!(title, "Cheat Finder: temporary folder kept");
    assert!(technical.contains("/s/session-kept"), "{technical}");
}

#[test]
fn a_kept_folder_after_close_the_game_needs_attention_in_its_entry() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    seen.keep.store(true, Ordering::SeqCst);
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    app.go(Route::Section(Section::Home));
    app.answer_finder_leave(true);
    poll_until(&mut app, |app| !app.mods.finder_running());
    let kept = kept_jobs(&app);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].1, "Closing the Cheat Finder game");
    assert!(kept[0].2.contains("/s/session-kept"), "{}", kept[0].2);
}

#[test]
fn closing_the_window_while_a_close_is_under_way_closes_once() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    app.mods.stop_finder();
    eframe::App::on_exit(&mut app, None);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
    assert!(!app.mods.finder_running());
}

#[test]
fn a_failed_start_through_the_slot_ends_the_page_and_empties_the_slot() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.open_finder_page(GAME, spectrum).unwrap();
    app.mods
        .start_finder_for_test(|session| {
            FinderLane::start_with(
                session,
                || -> Result<Fake, _> {
                    Err(archivefs_core::cheat_finder::finder::StartFailure {
                        reason: "The core could not be loaded.".into(),
                        closing: None,
                        diagnostics: None,
                        kept_log: None,
                    })
                },
                || {},
            )
        })
        .unwrap();
    poll_until(&mut app, |app| !app.mods.finder_running());
    let page = app.mods.finder_page().unwrap();
    assert!(
        matches!(
            page.screen,
            Screen::Closed {
                scratch: Scratch::NothingStarted,
                ..
            }
        ),
        "{:?}",
        page.screen
    );
    assert!(kept_jobs(&app).is_empty());
}

/// An Amiga game may only be probed, and a setup file that can name a prepared
/// copy is refused there too: the real start, from the page's own button, with
/// the reason drawn in full.
#[test]
fn probing_an_amiga_setup_file_is_refused_on_the_page() {
    use archivefs_core::cheat_finder::finder::{FinderArgs, Mode};
    use archivefs_core::cheat_finder::retroarch_stdin::FinderEnvironment;
    let root = tempfile::tempdir().unwrap();
    for core_name in ["puae_libretro.so", "puae_libretro.so.1"] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.library = Arc::new(Library::new(vec![archive(
            GAME,
            "Disc Game",
            Some("Amiga"),
        )]));
        app.router.go(Route::CheatFinder(GAME));
        // The launched core is a link; the real file may be versioned.
        let folder = root.path().join(core_name);
        std::fs::create_dir_all(&folder).unwrap();
        let real = folder.join(core_name);
        std::fs::write(&real, b"core").unwrap();
        let core = folder.join("link/puae_libretro.so");
        std::fs::create_dir(folder.join("link")).unwrap();
        std::os::unix::fs::symlink(&real, &core).unwrap();
        let content = folder.join("game.uae");
        std::fs::write(&content, b"cdimage0=/prepared/game.cue\n").unwrap();
        let scratch_parent = folder.join("finder");
        std::fs::create_dir(&scratch_parent).unwrap();
        // Private whatever the umask, as the scratch folder check requires.
        std::fs::set_permissions(
            &scratch_parent,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        app.mods
            .open_finder_page(GAME, || Availability::for_launch(&core, &[]))
            .unwrap();
        let parent = scratch_parent.clone();
        app.mods.finder_act(
            Action::Start,
            move |profile, mode| {
                assert_eq!((profile.id, mode), ("amiga-puae", Mode::Probe));
                Ok(FinderArgs {
                    profile,
                    mode,
                    retroarch: PathBuf::from("/nonexistent/retroarch"),
                    core,
                    content,
                    seed_config: None,
                    firmware: Vec::new(),
                    scratch_parent: parent,
                    environment: FinderEnvironment {
                        display: None,
                        xauthority: None,
                        wayland_display: None,
                        xdg_runtime_dir: None,
                        path: "/usr/bin".into(),
                    },
                    blind: false,
                    diagnostics: true,
                    kept_logs: Err("not used by this test".into()),
                    play_saves: None,
                })
            },
            || {},
        );
        poll_until(&mut app, |app| !app.mods.finder_running());
        let Screen::Closed { notice, probe, .. } = &app.mods.finder_page().unwrap().screen else {
            panic!("{core_name}: {:?}", app.mods.finder_page().unwrap().screen);
        };
        assert!(probe.is_none());
        assert!(
            notice.contains("game.uae can refer to other files"),
            "{notice}"
        );
        assert!(!notice.contains("scratch folder:"), "{notice}");
        let wanted = notice.clone();
        let size = [1280.0, 800.0];
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        assert!(
            super::page_reachability::visible_text(&output, &wanted),
            "{:?}",
            text(&output)
        );
        assert!(text(&output).iter().any(|t| t == "Start again"));
    }
}

#[test]
fn stop_while_the_start_is_still_out_waits_for_the_end() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.mods.open_finder_page(GAME, spectrum).unwrap();
    let fake = Fake {
        seen: Arc::clone(&seen),
    };
    app.mods
        .start_finder_for_test(move |session| {
            FinderLane::start_with(
                session,
                move || {
                    std::thread::sleep(Duration::from_millis(200));
                    Ok(fake)
                },
                || {},
            )
        })
        .unwrap();
    app.mods.finder_act(Action::Close, no_start, || {});
    assert!(app.mods.finder_page().unwrap().closing);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.mods.finder_running() {
        assert!(Instant::now() < deadline, "the session did not end");
        assert!(app.mods.start_finder_for_test(|_| unreachable!()).is_err());
        app.poll_finder_and_report();
        if app.mods.finder_running() {
            assert_eq!(app.mods.finder_page().unwrap().screen, Screen::Starting);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn leaving_after_stop_asks_nothing_and_clears_any_held_question() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    app.mods.stop_finder();
    app.go(Route::Section(Section::Home));
    assert_eq!(app.router.current, Route::Section(Section::Home));
    assert!(app.finder_leave.is_none());
    poll_until(&mut app, |app| !app.mods.finder_running());
}

#[test]
fn a_finished_platform_check_never_leaves_a_running_game_without_asking() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    app.router.go(Route::CheatFinder(GAME));
    start(&mut app, &seen);
    app.show_check_results();
    assert_eq!(app.router.current, Route::CheatFinder(GAME));
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
    app.show_check_results();
    assert_eq!(app.router.current, Route::Section(Section::Check));
}

#[test]
fn a_library_reload_keeps_the_running_search_with_its_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    app.mods
        .remap_finder_game(|id| if id == GAME { GAME + 100 } else { id });
    assert_eq!(app.mods.finder_game(), Some(GAME + 100));
    app.mods.stop_finder();
    poll_until(&mut app, |app| !app.mods.finder_running());
}

#[test]
fn the_offer_check_never_blocks_the_gui_thread() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.select_cheats();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    // A check that does not answer until released (at most 10 s): if
    // starting it waited for the answer, the start would take 10 s.
    let started = Instant::now();
    app.mods.start_finder_offer_check(GAME, move || {
        let _ = wait.recv_timeout(Duration::from_secs(10));
        Some(true)
    });
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "starting the check waited for it"
    );
    // While it runs: polling returns at once, nothing is decided, and no
    // second check is started for the same game.
    let polled = Instant::now();
    assert!(app.mods.poll_finder_offer(Instant::now()));
    assert!(polled.elapsed() < Duration::from_secs(5));
    assert!(!app.mods.finder_offer_needed(GAME, Instant::now()));
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.mods.poll_finder_offer(Instant::now()) {
        assert!(Instant::now() < deadline, "the check did not answer");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.mods.finder_offer_needed(GAME, Instant::now()));
}

#[test]
fn a_check_that_ends_without_an_answer_is_asked_again_later() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.select_cheats();
    app.mods
        .start_finder_offer_check(GAME, || panic!("check failed"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let now = Instant::now();
    while app.mods.poll_finder_offer(now) {
        assert!(Instant::now() < deadline, "the check did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!app.mods.finder_offer_needed(GAME, now));
    assert!(
        app.mods
            .finder_offer_needed(GAME, now + crate::gui_v2::mods::FINDER_OFFER_RETRY)
    );
}

#[test]
fn the_offer_path_rechecks_the_retroarch_install_once_per_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(app.mods.take_finder_offer_revalidate(GAME));
    assert!(!app.mods.take_finder_offer_revalidate(GAME));
    assert!(app.mods.take_finder_offer_revalidate(GAME + 1));
}

#[test]
fn a_crash_during_start_shows_kept_and_reaches_activity() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.open_finder_page(GAME, spectrum).unwrap();
    app.mods
        .start_finder_for_test(|session| {
            FinderLane::start_with(
                session,
                || -> Result<Fake, _> { panic!("crash while starting") },
                || {},
            )
        })
        .unwrap();
    poll_until(&mut app, |app| !app.mods.finder_running());
    let page = app.mods.finder_page().unwrap();
    assert!(
        matches!(
            page.screen,
            Screen::Closed {
                scratch: Scratch::Kept,
                ..
            }
        ),
        "{:?}",
        page.screen
    );
    let kept = kept_jobs(&app);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].1, "Cheat Finder: temporary folder kept");
    assert!(kept[0].2.contains("may still be running"), "{}", kept[0].2);
}

#[test]
fn the_banner_shows_a_running_session_on_every_other_page_until_it_ends() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // No session: no banner.
    assert_eq!(app.finder_banner(), None);
    let seen = Arc::new(Seen::default());
    start(&mut app, &seen);
    app.router.go(Route::Section(Section::Home));
    let banner = app.finder_banner().expect("shown while the session runs");
    assert_eq!(banner.game, GAME);
    assert!(
        banner.text.starts_with("Cheat Finder is running for"),
        "{}",
        banner.text
    );
    assert!(!banner.stopping);
    // Its own page has its own Stop: no banner there.
    app.router.go(Route::CheatFinder(GAME));
    assert_eq!(app.finder_banner(), None);
    // Stop from elsewhere: still shown, closing, with no second Stop.
    app.router.go(Route::Section(Section::Home));
    app.mods.stop_finder();
    let closing = app.finder_banner().expect("shown while it closes");
    assert!(closing.stopping);
    assert!(closing.text.contains("closing"), "{}", closing.text);
    poll_until(&mut app, |app| !app.mods.finder_running());
    assert_eq!(app.finder_banner(), None);
    assert_eq!(seen.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn mr_wiz_explains_the_read_only_search_on_the_cheat_finder_page() {
    let context = egui::Context::default();
    let app = fixture(&context);
    let guidance = app
        .guidance_context(&Route::CheatFinder(GAME))
        .expect("the page has guidance");
    assert_eq!(
        guidance.page,
        crate::gui_v2::guidance::GuidancePage::CheatFinder
    );
    assert!(!guidance.evidence.facts.is_empty());
}
