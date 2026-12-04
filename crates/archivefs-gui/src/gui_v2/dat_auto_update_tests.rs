use super::*;
use archivefs_core::dat::updates::{ManagedDatUpdateFailureKind, RedumpBiosSystem};

fn id() -> ManagedDatSourceId {
    ManagedDatSourceId::redump_bios(RedumpBiosSystem::PlayStation)
}

#[test]
fn an_updated_catalogue_is_reported_and_reloads_the_library() {
    let (text, technical, changed) = summary(&Ok(vec![
        (
            id(),
            ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            },
        ),
        (
            ManagedDatSourceId::redump_bios(RedumpBiosSystem::Xbox),
            ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: None,
            },
        ),
    ]));
    assert_eq!(text, "1 DAT catalogues updated, 1 already up to date.");
    assert!(technical.is_none());
    assert!(changed);
}

#[test]
fn failures_are_explained_and_change_nothing() {
    let (text, technical, changed) = summary(&Ok(vec![(
        id(),
        ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::Network,
            detail: "no route".into(),
        },
    )]));
    assert!(text.contains("1 could not be updated now"), "{text}");
    assert!(technical.unwrap().contains("no route"));
    assert!(!changed);
    let (text, _, changed) = summary(&Ok(Vec::new()));
    assert_eq!(text, "No DAT catalogue was due an update.");
    assert!(!changed);
}

/// The run starts once per session when the library is ready, shows in
/// Activity while it runs, and a changed catalogue asks for a reload.
#[test]
fn it_runs_once_per_session_and_a_changed_catalogue_reloads() {
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.start_dat_auto_update(move || {
        Ok(vec![(
            id(),
            ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            },
        )])
    });
    let job = app.dat_auto_update.job.expect("shown in Activity");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut changed = false;
    while app.dat_auto_update.receiver.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the run never finished"
        );
        changed |= app.poll_dat_auto_update();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(changed);
    assert!(!app.activity.jobs[&job].active());
}
