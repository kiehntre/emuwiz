//! An older EmuWiz meeting a library database made by a newer one. Every
//! database here is a temporary file built from the real migration chain.

use super::newer_schema::{DECLARED_FROM_VERSION, MIN_READER_TAG, declared_min_reader};
use super::*;
use std::time::SystemTime;

/// What must not change: the file's bytes, its modification time, and the
/// names in its folder (no journal or other sidecar appears).
fn state(path: &Path) -> (Vec<u8>, SystemTime, Vec<std::ffi::OsString>) {
    let mut names: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    (
        fs::read(path).unwrap(),
        fs::metadata(path).unwrap().modified().unwrap(),
        names,
    )
}

/// A database at this build's schema, then taken one step further the way
/// a newer EmuWiz would: one added table, its ledger row, the new version.
fn newer_database(description: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    Database::open_or_create(&path).unwrap().close().unwrap();
    let next = latest_schema_version() + 1;
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE future_things (id INTEGER PRIMARY KEY, note TEXT);")
        .unwrap();
    connection
        .execute(
            "INSERT INTO schema_migrations (version, description, applied_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![next, description, "2027-01-01T00:00:00Z"],
        )
        .unwrap();
    connection
        .pragma_update(None, "user_version", next)
        .unwrap();
    connection.close().unwrap();
    (dir, path)
}

fn readable_by_this_build() -> String {
    format!(
        "add future things{MIN_READER_TAG}{}]",
        latest_schema_version()
    )
}

#[test]
fn a_newer_database_that_allows_it_is_read_and_never_written() {
    let (_dir, path) = newer_database(&readable_by_this_build());
    // Let the modification time tick if anything wrote.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let before = state(&path);

    let mut database = Database::open_read_only(&path).unwrap();
    assert_eq!(
        database.schema_version().unwrap(),
        latest_schema_version() + 1
    );
    assert!(database.load_archives().unwrap().is_empty());
    // SQLite itself refuses a write, and so does every write method.
    let raw = database
        .connection
        .execute("DELETE FROM archives", [])
        .unwrap_err();
    assert!(raw.to_string().contains("readonly"), "{raw}");
    let error = database
        .register_source_folders(&[PathBuf::from("/nonexistent-source")])
        .unwrap_err()
        .to_string();
    assert!(error.contains("open read-only"), "{error}");
    database.close().unwrap();

    assert_eq!(state(&path), before);
}

#[test]
fn every_write_capable_open_refuses_a_newer_database() {
    let (_dir, path) = newer_database(&readable_by_this_build());
    std::thread::sleep(std::time::Duration::from_millis(20));
    let (bytes, modified, _) = state(&path);

    for error in [
        Database::open_or_create(&path).unwrap_err(),
        Database::open_existing(&path).unwrap_err(),
    ] {
        let words = error.to_string();
        assert!(words.contains("newer EmuWiz"), "{words}");
        assert!(words.contains("can show it but not change it"), "{words}");
    }
    let upgrade = upgrade_library_database(&path).unwrap_err().to_string();
    assert!(upgrade.contains("newer"), "{upgrade}");

    let (after_bytes, after_modified, _) = state(&path);
    assert_eq!(after_bytes, bytes);
    assert_eq!(after_modified, modified);
    assert_eq!(
        Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        latest_schema_version() + 1
    );
}

#[test]
fn a_newer_database_that_does_not_allow_it_is_refused_unchanged() {
    let latest = latest_schema_version();
    for (description, expected) in [
        // A migration written without the rule.
        ("add future things".to_string(), "does not say"),
        // A migration that changed what older builds read.
        (
            format!("rework archives{MIN_READER_TAG}{}]", latest + 1),
            "needs at least schema",
        ),
        (
            format!("add future things{MIN_READER_TAG}x]"),
            "does not say",
        ),
    ] {
        let (_dir, path) = newer_database(&description);
        let before = state(&path);
        let error = Database::open_read_only(&path).unwrap_err().to_string();
        assert!(error.contains(expected), "{description}: {error}");
        assert!(error.contains("Nothing was changed"), "{error}");
        let write = Database::open_or_create(&path).unwrap_err().to_string();
        assert!(write.contains(expected), "{description}: {write}");
        assert_eq!(state(&path).0, before.0);
        assert_eq!(state(&path).1, before.1);
    }
}

#[test]
fn a_newer_database_from_another_lineage_is_refused() {
    let (_dir, path) = newer_database(&readable_by_this_build());
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "UPDATE schema_migrations SET description = 'something else' WHERE version = ?1",
                [latest_schema_version()],
            )
            .unwrap();
    }
    let error = Database::open_read_only(&path).unwrap_err().to_string();
    assert!(error.contains("did not grow from"), "{error}");
}

#[test]
fn the_same_schema_still_opens_read_only_and_read_write_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    Database::open_or_create(&path).unwrap().close().unwrap();
    let read_only = Database::open_read_only(&path).unwrap();
    assert_eq!(read_only.schema_version().unwrap(), latest_schema_version());
    read_only.close().unwrap();
    let mut writable = Database::open_or_create(&path).unwrap();
    writable
        .register_source_folders(&[dir.path().join("games")])
        .unwrap();
    writable.close().unwrap();
}

#[test]
fn the_minimum_reader_is_read_exactly() {
    assert_eq!(
        declared_min_reader("add x [min reader schema 30]"),
        Some(30)
    );
    assert_eq!(
        declared_min_reader("add [min reader schema 1] then y [min reader schema 31]"),
        Some(31)
    );
    for missing in [
        "add x",
        "add x [min reader schema ]",
        "add x [min reader schema 30",
        "add x [min reader schema 30] ",
        "add x [min reader schema -1]",
        "add x [min reader schema 3 0]",
    ] {
        assert_eq!(declared_min_reader(missing), None, "{missing}");
    }
}

/// Every migration from schema 31 on says which older builds can still read
/// a database it produced, never claims a reader newer than itself, and
/// never lowers the bar an earlier migration set.
#[test]
fn every_new_migration_declares_its_minimum_reader() {
    let mut floor = DECLARED_FROM_VERSION - 1;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version >= DECLARED_FROM_VERSION)
    {
        let declared = declared_min_reader(migration.description).unwrap_or_else(|| {
            panic!(
                "migration {} must end its description with{MIN_READER_TAG}N]",
                migration.version
            )
        });
        assert!(
            declared <= migration.version,
            "migration {}",
            migration.version
        );
        assert!(
            declared >= floor,
            "migration {} lowers the minimum reader",
            migration.version
        );
        floor = declared;
    }
}
