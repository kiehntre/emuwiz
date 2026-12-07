//! The player's confirmed disc orders: the store on disposable temp files,
//! and what a confirmation does and does not become.
use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn discs(root: &Path, names: &[&str]) -> Vec<PathBuf> {
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let path = root.join(name);
            fs::write(&path, vec![index as u8 + 1; 64]).unwrap();
            path
        })
        .collect()
}

fn records(paths: &[PathBuf]) -> Vec<MediaRecord> {
    paths
        .iter()
        .map(|path| MediaRecord {
            source: MediaSource {
                path: path.clone(),
                archive_member: None,
            },
            platform: Some("PSX".into()),
            family: Some(MediaFamily::Optical),
            format: "chd".into(),
            availability: MediaAvailability::Observed,
            evidence: Vec::new(),
            warnings: Vec::new(),
        })
        .collect()
}

#[test]
fn a_confirmation_is_saved_owner_only_read_back_and_removed_again() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["b.chd", "a.chd", "c.chd"]);
    let store = PlayerConfirmedStore::beside_database(&root.path().join("library.sqlite3"));
    assert!(store.load().unwrap().is_empty());
    assert!(!store.path().exists(), "reading creates nothing");

    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    store.confirm(order.clone()).unwrap();
    assert_eq!(
        fs::metadata(store.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved = store.load().unwrap();
    assert_eq!(saved, [order.clone()]);
    assert_eq!(saved[0].disc_paths(), paths, "the player's order is kept");
    assert_eq!(saved[0].changed_file(), None);

    // Confirming a different order of the same discs replaces the first.
    let reordered = [paths[1].clone(), paths[0].clone(), paths[2].clone()];
    store
        .confirm(PlayerConfirmedOrder::capture(&reordered).unwrap())
        .unwrap();
    let saved = store.load().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].disc_paths(), reordered);
    assert_eq!(
        fs::metadata(store.path()).unwrap().permissions().mode() & 0o777,
        0o600,
        "still owner-only after a second save"
    );

    assert!(store.remove(&[paths[2].clone()]).unwrap());
    assert!(store.load().unwrap().is_empty());
    assert!(!store.remove(&[paths[2].clone()]).unwrap());
}

#[test]
fn a_confirmed_set_is_launchable_but_never_verified_or_complete() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["second.chd", "first.chd"]);
    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    let set = player_confirmed_set(&order, &records(&paths)).unwrap();
    assert!(is_player_confirmed_set(&set));
    assert!(player_confirmed_launchable(&set));
    assert!(!set.identity.verified);
    assert_eq!(set.state, MediaSetState::UnverifiedSet);
    assert_eq!(set.confidence, MediaSetConfidence::Unverified);
    assert!(set.identity.provenance.iter().all(|p| !p.trusted()));
    let plan = super::super::media_swap_plan(&set, None);
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    let ordered: Vec<_> = plan
        .ordered_media
        .iter()
        .map(|step| step.preferred_representation.clone().unwrap().path)
        .collect();
    assert_eq!(ordered, paths, "the player's order, not the names'");

    // The same shape under any other name is an ordinary unverified set.
    let mut other = set.clone();
    other.identity.key.namespace = "provisional-title".into();
    assert!(!player_confirmed_launchable(&other));
    assert!(
        !super::super::media_swap_plan(&other, None)
            .blockers
            .is_empty()
    );
    // And a confirmation claiming to be verified is not accepted as one.
    let mut forged = set.clone();
    forged.identity.verified = true;
    assert!(!player_confirmed_launchable(&forged));

    // Records that are not exactly the confirmed files give no set.
    let mut wrong = records(&paths);
    wrong.reverse();
    assert!(player_confirmed_set(&order, &wrong).is_none());
    let mut mixed = records(&paths);
    mixed[1].platform = Some("Saturn".into());
    assert!(player_confirmed_set(&order, &mixed).is_none());
}

#[test]
fn a_changed_replaced_or_missing_file_stops_the_confirmation_counting() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["one.chd", "two.chd"]);
    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    assert_eq!(order.changed_file(), None);

    fs::write(&paths[1], vec![9u8; 65]).unwrap();
    assert_eq!(order.changed_file(), Some(paths[1].as_path()));

    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    fs::remove_file(&paths[0]).unwrap();
    assert_eq!(order.changed_file(), Some(paths[0].as_path()));

    // A link where the disc was is not the confirmed file either.
    std::os::unix::fs::symlink(&paths[1], &paths[0]).unwrap();
    assert_eq!(order.changed_file(), Some(paths[0].as_path()));
    assert!(PlayerConfirmedOrder::capture(&paths).is_err());
}

#[test]
fn a_cue_disc_is_bound_to_its_track_files_too() {
    let root = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for number in 1..=2u8 {
        let bin = root.path().join(format!("track{number}.bin"));
        fs::write(&bin, vec![number; 2352]).unwrap();
        let cue = root.path().join(format!("disc{number}.cue"));
        fs::write(
            &cue,
            format!(
                "FILE \"track{number}.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
            ),
        )
        .unwrap();
        paths.push(cue);
    }
    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    assert_eq!(order.companions.len(), 2);
    assert_eq!(order.changed_file(), None);
    let track = root.path().join("track2.bin");
    fs::write(&track, vec![7u8; 4704]).unwrap();
    assert_eq!(order.changed_file(), Some(track.as_path()));
}

#[test]
fn an_order_needs_two_different_ordinary_files() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["one.chd", "two.chd"]);
    assert!(PlayerConfirmedOrder::capture(&paths[..1]).is_err());
    let twice = [paths[0].clone(), paths[0].clone()];
    let error = PlayerConfirmedOrder::capture(&twice).unwrap_err();
    assert!(error.contains("listed twice"), "{error}");
    let folder = [paths[0].clone(), root.path().to_path_buf()];
    assert!(PlayerConfirmedOrder::capture(&folder).is_err());
}

#[test]
fn two_windows_confirming_at_once_both_keep_their_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("library.sqlite3");
    let mut workers = Vec::new();
    for worker in 0..8u8 {
        let paths = discs(
            root.path(),
            &[
                format!("game{worker}-a.chd").as_str(),
                format!("game{worker}-b.chd").as_str(),
            ],
        );
        let database = database.clone();
        workers.push(std::thread::spawn(move || {
            // Each worker opens its own store, as a second EmuWiz would.
            let store = PlayerConfirmedStore::beside_database(&database);
            store
                .confirm(PlayerConfirmedOrder::capture(&paths).unwrap())
                .unwrap();
            paths
        }));
    }
    let mut expected: Vec<Vec<PathBuf>> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    expected.sort();
    let mut saved: Vec<Vec<PathBuf>> = PlayerConfirmedStore::beside_database(&database)
        .load()
        .unwrap()
        .iter()
        .map(PlayerConfirmedOrder::disc_paths)
        .collect();
    saved.sort();
    assert_eq!(saved, expected);
}

#[test]
fn a_damaged_newer_or_linked_file_is_reported_and_never_overwritten() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["one.chd", "two.chd"]);
    let order = PlayerConfirmedOrder::capture(&paths).unwrap();
    let store = PlayerConfirmedStore::beside_database(&root.path().join("library.sqlite3"));
    let cases: [(&str, &str); 4] = [
        ("{ this is not json", "damaged"),
        (r#"{"version":2,"orders":[]}"#, "newer EmuWiz"),
        (r#"{"version":1,"orders":[{"discs":[]}]}"#, "damaged"),
        (r#"{"orders":[]}"#, "damaged"),
    ];
    for (contents, word) in cases {
        fs::write(store.path(), contents).unwrap();
        let error = store.load().unwrap_err();
        assert!(error.contains(word), "{contents}: {error}");
        assert!(error.contains("unavailable"), "{error}");
        let refused = store.confirm(order.clone()).unwrap_err();
        assert!(refused.contains(word), "{refused}");
        assert!(store.remove(&paths).is_err());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), contents);
    }
    // No stray staging or renamed copy was left beside it.
    let mut names: Vec<_> = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("player-confirmed"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "player-confirmed-disc-orders.json",
            "player-confirmed-disc-orders.lock"
        ]
    );

    // A link at the store's path is refused, and what it points at is kept.
    fs::remove_file(store.path()).unwrap();
    let elsewhere = root.path().join("elsewhere.json");
    fs::write(&elsewhere, r#"{"version":1,"orders":[]}"#).unwrap();
    std::os::unix::fs::symlink(&elsewhere, store.path()).unwrap();
    let error = store.load().unwrap_err();
    assert!(error.contains("link"), "{error}");
    assert!(store.confirm(order).is_err());
    assert_eq!(
        fs::read_to_string(&elsewhere).unwrap(),
        r#"{"version":1,"orders":[]}"#
    );
    assert!(
        fs::symlink_metadata(store.path())
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn the_dialog_warns_about_different_releases_and_repeated_disc_numbers() {
    let family = Some(MediaFamily::Optical);
    let same = [
        "Quest (Europe) (Disc 1)".to_string(),
        "Quest (Europe) (Disc 2)".to_string(),
    ];
    assert!(confirm_warnings(&same, family).is_empty());
    let unnamed = ["first".to_string(), "second".to_string()];
    assert!(confirm_warnings(&unnamed, family).is_empty());

    let regions = [
        "Quest (Europe) (Disc 1)".to_string(),
        "Quest (USA) (Disc 2)".to_string(),
    ];
    let warnings = confirm_warnings(&regions, family);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("These files look like different releases:"),
        "{warnings:?}"
    );

    let repeated = [
        "Quest (Europe) (Disc 1)".to_string(),
        "Quest (Europe) (Disc 1) (Alt)".to_string(),
    ];
    let warnings = confirm_warnings(&repeated, family);
    assert!(
        warnings.iter().any(|w| w.contains("named as disc 1")),
        "{warnings:?}"
    );
}

#[test]
fn a_confirmed_set_is_named_from_what_its_file_names_share() {
    let name =
        |stems: &[&str]| shared_title(&stems.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(
        name(&["Quest (Europe) (Disc 1)", "Quest (Europe) (Disc 2)"]),
        "Quest (Europe)"
    );
    assert_eq!(name(&["Quest CD1", "Quest CD2"]), "Quest");
    // A disc word inside the region bracket: the title is never cut at the
    // open bracket (GAME ID, #774 screenshots).
    assert_eq!(
        name(&[
            "Atlantis - The Lost Tales (EU - Disc 1)",
            "Atlantis - The Lost Tales (EU - Disc 2)",
            "Atlantis - The Lost Tales (EU - Disc 3)"
        ]),
        "Atlantis - The Lost Tales (EU)"
    );
    assert_eq!(name(&["Quest (Disc 1)", "Quest (Disc 2)"]), "Quest");
    assert_eq!(name(&["Quest - Disk A", "Quest - Disk B"]), "Quest");
    // Nothing shared: the first disc's own name.
    assert_eq!(name(&["first", "second"]), "first");
}

/// A library with two confirmed orders, backed up through the ordinary
/// verified backup, after which the player has lost both confirmations.
struct BackedUp {
    root: tempfile::TempDir,
    live: PathBuf,
    backup: PathBuf,
    store: PlayerConfirmedStore,
    first: Vec<PathBuf>,
    second: Vec<PathBuf>,
}

const RESTORE: &str = "RESTORE DATABASE";

fn backed_up() -> BackedUp {
    let root = tempfile::tempdir().unwrap();
    let live = root.path().join("library.sqlite3");
    drop(crate::Database::open_or_create(&live).unwrap());
    let store = PlayerConfirmedStore::beside_database(&live);
    let first = discs(root.path(), &["a1.chd", "a2.chd"]);
    let second = discs(root.path(), &["b1.chd", "b2.chd"]);
    for order in [&first, &second] {
        store
            .confirm(PlayerConfirmedOrder::capture(order).unwrap())
            .unwrap();
    }
    let backup = crate::create_verified_library_backup(&live, "manual")
        .unwrap()
        .backup_path;
    assert!(store.remove(&first).unwrap());
    assert!(store.remove(&second).unwrap());
    assert!(store.load().unwrap().is_empty());
    BackedUp {
        root,
        live,
        backup,
        store,
        first,
        second,
    }
}

fn restored(case: &BackedUp) -> crate::database::DatabaseRestoreReceipt {
    let plan = crate::database::prepare_database_restore(&case.live, &case.backup).unwrap();
    crate::database::restore_database(&plan, RESTORE)
        .unwrap()
        .receipt
}

fn saved(store: &PlayerConfirmedStore) -> Vec<Vec<PathBuf>> {
    let mut saved: Vec<_> = store
        .load()
        .unwrap()
        .iter()
        .map(PlayerConfirmedOrder::disc_paths)
        .collect();
    saved.sort();
    saved
}

#[test]
fn a_library_backup_carries_the_confirmations_and_a_restore_brings_them_back() {
    let case = backed_up();
    // Beside the backup, owner-only, and never itself taken for a backup.
    let sidecar = backup_sidecar_of(&case.backup);
    assert_eq!(
        fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(PlayerConfirmedStore::at(&sidecar).load().unwrap().len(), 2);
    let upgrade_sidecar = backup_sidecar_of(
        &case
            .root
            .path()
            .join("library.sqlite3.schema-3-before-9.backup"),
    );
    fs::copy(&sidecar, &upgrade_sidecar).unwrap();
    assert!(
        crate::inspect_upgrade_backups(&case.live)
            .unwrap()
            .is_empty()
    );
    fs::remove_file(&upgrade_sidecar).unwrap();

    let receipt = restored(&case);
    assert!(
        receipt
            .message
            .contains("2 confirmed disc orders restored."),
        "{}",
        receipt.message
    );
    assert_eq!(receipt.confirmations_added.len(), 2);
    assert_eq!(
        saved(&case.store),
        [case.first.clone(), case.second.clone()]
    );
    // The restored confirmations are the same as were backed up, and count.
    assert!(
        case.store
            .load()
            .unwrap()
            .iter()
            .all(|order| order.changed_file().is_none())
    );
    // The backup's copy is still there, unchanged.
    assert_eq!(PlayerConfirmedStore::at(&sidecar).load().unwrap().len(), 2);
}

#[test]
fn a_restore_never_replaces_a_confirmation_the_player_has_now() {
    let case = backed_up();
    // Since the backup the player confirmed the first game the other way.
    let mine: Vec<PathBuf> = case.first.iter().rev().cloned().collect();
    case.store
        .confirm(PlayerConfirmedOrder::capture(&mine).unwrap())
        .unwrap();
    let receipt = restored(&case);
    assert!(
        receipt.message.contains(
            "1 confirmed disc order restored; 1 more were already in place and left as they are."
        ),
        "{}",
        receipt.message
    );
    assert_eq!(saved(&case.store), [mine, case.second.clone()]);
}

#[test]
fn a_restore_leaves_an_unreadable_confirmations_file_alone_and_says_so() {
    let case = backed_up();
    fs::write(case.store.path(), "not what EmuWiz wrote").unwrap();
    let receipt = restored(&case);
    assert!(
        receipt
            .message
            .contains("The backup's confirmed disc orders were not restored"),
        "{}",
        receipt.message
    );
    assert!(receipt.message.contains("has not changed that file"));
    assert!(receipt.confirmations_added.is_empty());
    assert_eq!(
        fs::read_to_string(case.store.path()).unwrap(),
        "not what EmuWiz wrote"
    );
}

#[test]
fn rolling_a_restore_back_removes_the_confirmations_it_added() {
    let case = backed_up();
    let receipt = restored(&case);
    let rolled = crate::database::rollback_database_restore(&receipt, RESTORE).unwrap();
    assert!(
        rolled
            .message
            .contains("2 confirmed disc orders that the restore had added were removed again."),
        "{}",
        rolled.message
    );
    assert!(rolled.confirmations_added.is_empty());
    assert!(saved(&case.store).is_empty());
}

#[test]
fn a_rollback_keeps_what_the_player_changed_or_added_since_the_restore() {
    let case = backed_up();
    let receipt = restored(&case);
    // The player confirms the second game again in another order, and
    // groups a third game the restore never knew.
    let changed: Vec<PathBuf> = case.second.iter().rev().cloned().collect();
    case.store
        .confirm(PlayerConfirmedOrder::capture(&changed).unwrap())
        .unwrap();
    let later = discs(case.root.path(), &["c1.chd", "c2.chd"]);
    case.store
        .confirm(PlayerConfirmedOrder::capture(&later).unwrap())
        .unwrap();

    let rolled = crate::database::rollback_database_restore(&receipt, RESTORE).unwrap();
    assert!(
        rolled.message.contains(
            "1 confirmed disc order that the restore had added was removed again; 1 was kept because it changed since."
        ),
        "{}",
        rolled.message
    );
    let mut expected = vec![changed, later];
    expected.sort();
    assert_eq!(saved(&case.store), expected);
}

#[test]
fn a_rollback_leaves_an_unreadable_confirmations_file_alone_and_says_so() {
    let case = backed_up();
    let receipt = restored(&case);
    fs::write(case.store.path(), "not what EmuWiz wrote").unwrap();
    let rolled = crate::database::rollback_database_restore(&receipt, RESTORE).unwrap();
    assert_eq!(
        rolled.state,
        crate::database::DatabaseRestoreState::RolledBack
    );
    assert!(
        rolled
            .message
            .contains("that the restore had added were left in place"),
        "{}",
        rolled.message
    );
    assert!(rolled.message.contains("has not changed that file"));
    assert_eq!(
        fs::read_to_string(case.store.path()).unwrap(),
        "not what EmuWiz wrote"
    );
    // Still recorded, so nothing about them is forgotten.
    assert_eq!(rolled.confirmations_added.len(), 2);
}

/// ORACLE condition 1 (#774): a confirmed set's id, which names its playlist
/// and save, is its own, never a path. It survives a rename, a move, a file
/// changed in place and Remove confirmation, once the player confirms the
/// discs again; a different copy elsewhere gets its own id.
#[test]
fn a_confirmed_set_keeps_its_id_through_rename_move_change_and_remove() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["q1.chd", "q2.chd"]);
    let store = PlayerConfirmedStore::beside_database(&root.path().join("library.sqlite3"));
    let first = PlayerConfirmedOrder::capture(&paths).unwrap();
    let id = first.key();
    assert_eq!(id.len(), 32, "a random id, not a path digest");
    store.confirm(first).unwrap();
    let key_now = |store: &PlayerConfirmedStore| store.load().unwrap()[0].key();

    // Renamed in place (as `mv` does: same size and modification time).
    let renamed = root.path().join("Quest (Disc 2).chd");
    fs::rename(&paths[1], &renamed).unwrap();
    let again = [paths[0].clone(), renamed.clone()];
    store
        .confirm(PlayerConfirmedOrder::capture(&again).unwrap())
        .unwrap();
    assert_eq!(key_now(&store), id);
    assert_eq!(store.load().unwrap().len(), 1);

    // Moved to another folder.
    let elsewhere = root.path().join("moved");
    fs::create_dir(&elsewhere).unwrap();
    let moved: Vec<PathBuf> = again
        .iter()
        .map(|path| {
            let to = elsewhere.join(path.file_name().unwrap());
            fs::rename(path, &to).unwrap();
            to
        })
        .collect();
    store
        .confirm(PlayerConfirmedOrder::capture(&moved).unwrap())
        .unwrap();
    assert_eq!(key_now(&store), id);
    // The confirmation of the old place is replaced, not kept beside it.
    assert_eq!(store.load().unwrap().len(), 1);

    // Touched in place: the confirmation stops counting, confirming again keeps the id.
    let file = fs::OpenOptions::new().write(true).open(&moved[0]).unwrap();
    file.set_modified(
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
    )
    .unwrap();
    drop(file);
    assert!(store.load().unwrap()[0].changed_file().is_some());
    store
        .confirm(PlayerConfirmedOrder::capture(&moved).unwrap())
        .unwrap();
    assert_eq!(key_now(&store), id);

    // Remove confirmation, then confirm again.
    assert!(store.remove(&moved).unwrap());
    store
        .confirm(PlayerConfirmedOrder::capture(&moved).unwrap())
        .unwrap();
    assert_eq!(key_now(&store), id);

    // A copy kept beside the original is another set with its own id.
    let copies = discs(root.path(), &["c1.chd", "c2.chd"]);
    store
        .confirm(PlayerConfirmedOrder::capture(&copies).unwrap())
        .unwrap();
    let keys: Vec<String> = store
        .load()
        .unwrap()
        .iter()
        .map(PlayerConfirmedOrder::key)
        .collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

/// Review #774: correcting the order of a confirmed set keeps its id, so its
/// playlist and save keep their names; it replaces the earlier order.
#[test]
fn putting_a_confirmed_sets_discs_in_another_order_keeps_its_id() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["r1.chd", "r2.chd", "r3.chd"]);
    let store = PlayerConfirmedStore::beside_database(&root.path().join("library.sqlite3"));
    let first = PlayerConfirmedOrder::capture(&paths).unwrap();
    let id = first.key();
    store.confirm(first).unwrap();
    let reordered = [paths[1].clone(), paths[0].clone(), paths[2].clone()];
    store
        .confirm(PlayerConfirmedOrder::capture(&reordered).unwrap())
        .unwrap();
    let saved = store.load().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].key(), id);
    let order: Vec<&PathBuf> = saved[0].discs.iter().map(|disc| &disc.path).collect();
    assert_eq!(order, reordered.iter().collect::<Vec<_>>());

    // Reordered and one disc renamed at the same time: still the same set.
    let renamed = root.path().join("Quest (Disc 3).chd");
    fs::rename(&paths[2], &renamed).unwrap();
    let again = [renamed, paths[0].clone(), paths[1].clone()];
    store
        .confirm(PlayerConfirmedOrder::capture(&again).unwrap())
        .unwrap();
    assert_eq!(store.load().unwrap()[0].key(), id);
    assert_eq!(store.load().unwrap().len(), 1);
}

/// A confirmation written before ids existed keeps the id its paths gave
/// it, and passes it on when its discs are renamed and confirmed again.
#[test]
fn an_older_confirmation_keeps_its_path_id_and_passes_it_on() {
    let root = tempfile::tempdir().unwrap();
    let paths = discs(root.path(), &["o1.chd", "o2.chd"]);
    let store = PlayerConfirmedStore::beside_database(&root.path().join("library.sqlite3"));
    let mut old = PlayerConfirmedOrder::capture(&paths).unwrap();
    old.set_id = None;
    let legacy = old.key();
    assert_eq!(legacy.len(), 16, "the earlier path-derived id");
    let text = serde_json::to_string(&serde_json::json!({
        "version": 1,
        "orders": [old],
    }))
    .unwrap();
    assert!(!text.contains("set_id"));
    fs::write(store.path(), text).unwrap();
    assert_eq!(store.load().unwrap()[0].key(), legacy);

    let renamed = root.path().join("o2 renamed.chd");
    fs::rename(&paths[1], &renamed).unwrap();
    store
        .confirm(PlayerConfirmedOrder::capture(&[paths[0].clone(), renamed]).unwrap())
        .unwrap();
    assert_eq!(store.load().unwrap()[0].key(), legacy);
}
