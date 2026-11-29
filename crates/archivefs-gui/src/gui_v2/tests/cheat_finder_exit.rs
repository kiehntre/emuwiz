//! Closing EmuWiz closes a running Cheat Finder session: the real
//! `eframe::App::on_exit` path, with a lane over a fake session (no
//! RetroArch, no process, no bus).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::finder::Reply;
use archivefs_core::cheat_finder::lane::{FinderLane, LaneEvent, LaneSession};
use archivefs_core::cheat_finder::script::Command;
use serde_json::json;

use super::*;

struct Fake {
    closed: Arc<AtomicUsize>,
}

impl LaneSession for Fake {
    fn started(&self) -> Reply {
        Reply {
            text: "started".into(),
            json: json!({"event": "scan", "round": 0}),
        }
    }
    fn owned_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn run(&mut self, _cmd: &Command) -> Result<Reply, String> {
        Err("not used".into())
    }
    fn child_exited(&mut self) -> bool {
        false
    }
    fn close(self) -> Reply {
        self.closed.fetch_add(1, Ordering::SeqCst);
        Reply {
            text: "closed".into(),
            json: json!({"event": "closed", "scratch_removed": true}),
        }
    }
}

fn running_lane(closed: &Arc<AtomicUsize>) -> FinderLane {
    let fake = Fake {
        closed: Arc::clone(closed),
    };
    let mut lane = FinderLane::start_with(1, move || Ok(fake), || {});
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if lane
            .poll()
            .iter()
            .any(|e| matches!(e, LaneEvent::Started { .. }))
        {
            return lane;
        }
        assert!(Instant::now() < deadline, "the fake session did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn closing_emuwiz_closes_the_finder_session_once_and_clears_its_slot() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let closed = Arc::new(AtomicUsize::new(0));
    app.mods.set_finder_for_test(running_lane(&closed));
    assert!(app.mods.has_finder());

    eframe::App::on_exit(&mut app, None);

    // on_exit waits for the close, so it has happened by now.
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(!app.mods.has_finder());
    // Closing again (or dropping the app) closes nothing more.
    eframe::App::on_exit(&mut app, None);
    drop(app);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

#[test]
fn closing_emuwiz_after_the_session_ended_says_so_and_closes_nothing_more() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let closed = Arc::new(AtomicUsize::new(0));
    let mut lane = running_lane(&closed);
    lane.close();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !lane.ended() {
        lane.poll();
        assert!(Instant::now() < deadline, "the fake session did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.mods.set_finder_for_test(lane);

    let said = app.mods.shutdown_finder().unwrap();

    assert!(said.contains("had already closed"), "{said}");
    assert!(!said.contains("still closing"), "{said}");
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(!app.mods.has_finder());
}

#[test]
fn closing_emuwiz_without_a_finder_session_does_nothing() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(!app.mods.has_finder());
    eframe::App::on_exit(&mut app, None);
    assert!(!app.mods.has_finder());
}
