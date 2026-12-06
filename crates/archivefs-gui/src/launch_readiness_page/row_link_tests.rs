use super::*;
use std::sync::Condvar;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How many times the stand-in reader was entered.
static STARTED: AtomicUsize = AtomicUsize::new(0);
/// Whether the stand-in reader may come back.
static RELEASED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// A reader that stalls like a target on storage that stopped answering,
/// until the test lets it go.
fn stalled(path: &Path) -> RowLink {
    STARTED.fetch_add(1, Ordering::SeqCst);
    let (released, signal) = &RELEASED;
    let mut released = released.lock().unwrap();
    while !*released {
        released = signal.wait(released).unwrap();
    }
    read(path)
}

/// Review B1 of #776: a row whose link target stalls never holds up the
/// drawing thread, and only one worker is ever out for it.
#[test]
fn a_stalled_link_target_never_blocks_drawing_and_starts_one_worker() {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().canonicalize().unwrap().join("Game.iso");
    std::fs::write(&game, b"game").unwrap();

    let until = Instant::now() + Duration::from_secs(10);
    while STARTED.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "the worker was never started");
        let asked = Instant::now();
        assert!(row_link_with(&game, stalled).is_none());
        assert!(
            asked.elapsed() < Duration::from_millis(500),
            "drawing waited"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // The worker is stuck: drawing still gets nothing at once, and no
    // second worker is started.
    for _ in 0..20 {
        let asked = Instant::now();
        assert!(row_link_with(&game, stalled).is_none());
        assert!(
            asked.elapsed() < Duration::from_millis(500),
            "drawing waited"
        );
    }
    assert_eq!(STARTED.load(Ordering::SeqCst), 1);

    // Once the storage answers, the answer is handed over.
    let (released, signal) = &RELEASED;
    *released.lock().unwrap() = true;
    signal.notify_all();
    let found = loop {
        assert!(Instant::now() < until, "the answer never arrived");
        if let Some(found) = row_link_with(&game, stalled) {
            break found;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(found.content.as_ref().unwrap().real, game);
    assert!(found.identity.is_some());
    assert_eq!(STARTED.load(Ordering::SeqCst), 1);
}
