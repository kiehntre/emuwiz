//! A game that gains a content hash keeps what was stored under its path
//! (Codex thread on #762; owner 2026-12-04).

use super::*;

const GAME: &str = "/games/Some Game (USA).sfc";

fn path_key() -> GameKey {
    GameKey::from_path(Path::new(GAME))
}

/// A SHA-1 whose record lands in a different shard folder from the path
/// record, so the two can be told apart on disk.
fn sha1() -> String {
    let path_key = path_key();
    let path_shard = &path_key.as_str()[5..7];
    let digit = if path_shard.starts_with('a') {
        "b"
    } else {
        "a"
    };
    digit.repeat(40)
}

fn hash_key() -> GameKey {
    GameKey::from_sha1(&sha1()).unwrap()
}

fn reviewed(state: RecordState, id: &str) -> ProviderRecord {
    ProviderRecord {
        provider_game_id: Some(id.to_string()),
        title: Some("Provider Title".to_string()),
        fetched_at_unix_seconds: 100,
        basis: MatchBasis::TitlePlatform,
        state,
        fields: BTreeMap::from([(MetadataField::Genre, "Platform".to_string())]),
        assets: Vec::new(),
    }
}

fn files_in(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                files.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn merging_another_record_twice_changes_nothing_the_second_time() {
    let mut other = GameRecord::new(path_key());
    other.set_manual_field(MetadataField::Title, "Path Title", 1);
    other.set_manual_asset(AssetKind::CoverFront, Path::new("/pictures/a.png"), 1);
    other.providers.insert(
        Provider::TheGamesDb,
        reviewed(RecordState::Confirmed { at_unix_seconds: 2 }, "1"),
    );
    let mut record = GameRecord::new(hash_key());
    record.set_manual_field(MetadataField::Title, "Hash Title", 3);
    record.providers.insert(
        Provider::TheGamesDb,
        reviewed(RecordState::Dismissed { at_unix_seconds: 4 }, "1"),
    );
    record.absorb(other.clone());
    let once = record.clone();
    record.absorb(other);
    assert_eq!(record, once);
    assert_eq!(record.key, hash_key(), "the record keeps its own key");
    assert_eq!(record.conflict_count(), 2);
}

#[test]
fn an_existing_hash_record_with_other_data_is_merged() {
    let root = tempfile::tempdir().unwrap();
    let store = MetadataStore::new(root.path());
    store
        .update(&path_key(), |record| {
            record.set_manual_field(MetadataField::Developer, "My Studio", 1);
            record.providers.insert(
                Provider::TheGamesDb,
                reviewed(RecordState::Confirmed { at_unix_seconds: 2 }, "10"),
            );
            record.not_found.insert(Provider::LibretroThumbnails, 3);
            Ok(())
        })
        .unwrap();
    store
        .update(&hash_key(), |record| {
            record.set_manual_field(MetadataField::Genre, "Shooter", 4);
            record
                .providers
                .insert(Provider::SteamGridDb, reviewed(RecordState::Accepted, "20"));
            record
                .provider_ids
                .insert(Provider::SteamGridDb, "20".to_string());
            Ok(())
        })
        .unwrap();

    let outcome = store.reconcile(Path::new(GAME), &hash_key()).unwrap();
    assert_eq!(
        outcome,
        Reconciled {
            merged: true,
            conflicts: 0
        }
    );
    let record = store.load(&hash_key()).unwrap();
    assert_eq!(
        record.manual_fields[&MetadataField::Developer].value,
        "My Studio"
    );
    assert_eq!(record.manual_fields[&MetadataField::Genre].value, "Shooter");
    assert!(matches!(
        record.providers[&Provider::TheGamesDb].state,
        RecordState::Confirmed { .. }
    ));
    assert_eq!(
        record.providers[&Provider::SteamGridDb].state,
        RecordState::Accepted
    );
    assert_eq!(record.not_found[&Provider::LibretroThumbnails], 3);
    assert_eq!(record.provider_ids[&Provider::SteamGridDb], "20");
    assert_eq!(record.conflict_count(), 0);
    assert!(
        !store.record_path(&path_key()).exists(),
        "the path record is retired"
    );
    // Readers that know only the path find the merged record.
    let found = store.find(None, Path::new(GAME)).unwrap().unwrap();
    assert_eq!(found, record);
}

#[test]
fn two_different_manual_titles_are_both_kept_and_shown_as_a_conflict() {
    let root = tempfile::tempdir().unwrap();
    let store = MetadataStore::new(root.path());
    store
        .update(&path_key(), |record| {
            record.set_manual_field(MetadataField::Title, "Path Title", 1);
            Ok(())
        })
        .unwrap();
    store
        .update(&hash_key(), |record| {
            record.set_manual_field(MetadataField::Title, "Hash Title", 2);
            Ok(())
        })
        .unwrap();

    // Before reconciling, a reader already sees both, and nothing is written.
    let before = files_in(root.path());
    let seen = store.find(Some(&sha1()), Path::new(GAME)).unwrap().unwrap();
    assert_eq!(
        seen.manual_fields[&MetadataField::Title].value,
        "Hash Title"
    );
    assert_eq!(
        seen.manual_field_conflicts[&MetadataField::Title][0].value,
        "Path Title"
    );
    assert_eq!(files_in(root.path()), before);

    let outcome = store.reconcile(Path::new(GAME), &hash_key()).unwrap();
    assert_eq!(outcome.conflicts, 1);
    let mut record = store.load(&hash_key()).unwrap();
    assert_eq!(
        record.manual_fields[&MetadataField::Title].value,
        "Hash Title"
    );
    let others: Vec<&str> = record.manual_field_conflicts[&MetadataField::Title]
        .iter()
        .map(|other| other.value.as_str())
        .collect();
    assert_eq!(others, vec!["Path Title"], "neither title was overwritten");
    // The conflict survives a scrape's save of the same record.
    let mut scraped = GameRecord::new(hash_key());
    scraped.keep_user_state_of(record.clone());
    assert_eq!(
        scraped.manual_field_conflicts,
        record.manual_field_conflicts
    );

    // Once the user picks a title the conflict is settled.
    record.set_manual_field(MetadataField::Title, "Path Title", 5);
    assert_eq!(record.conflict_count(), 0);
    assert_eq!(
        record.manual_fields[&MetadataField::Title].value,
        "Path Title"
    );
}

#[test]
fn a_failed_reconcile_leaves_the_old_record_intact_and_a_repeat_finishes_it() {
    // (a) The write cannot happen: nothing changes.
    let root = tempfile::tempdir().unwrap();
    let store = MetadataStore::new(root.path());
    store
        .update(&path_key(), |record| {
            record.set_manual_field(MetadataField::Title, "Mine", 1);
            Ok(())
        })
        .unwrap();
    let original = std::fs::read(store.record_path(&path_key())).unwrap();
    // A file where the hash record's folder would go.
    let blocked = store.record_path(&hash_key());
    std::fs::write(blocked.parent().unwrap(), b"not a folder").unwrap();
    assert!(store.reconcile(Path::new(GAME), &hash_key()).is_err());
    assert_eq!(
        std::fs::read(store.record_path(&path_key())).unwrap(),
        original
    );
    std::fs::remove_file(blocked.parent().unwrap()).unwrap();
    assert!(!blocked.exists());

    // (b) Stopped after the merged record was written but before the path
    // record was retired: both stay readable, and a repeat ends in the same
    // merged record.
    store.reconcile(Path::new(GAME), &hash_key()).unwrap();
    let merged = std::fs::read(store.record_path(&hash_key())).unwrap();
    std::fs::write(store.record_path(&path_key()), &original).unwrap();
    assert_eq!(
        store
            .find(Some(&sha1()), Path::new(GAME))
            .unwrap()
            .unwrap()
            .manual_fields[&MetadataField::Title]
            .value,
        "Mine"
    );
    let outcome = store.reconcile(Path::new(GAME), &hash_key()).unwrap();
    assert!(outcome.merged);
    assert_eq!(
        std::fs::read(store.record_path(&hash_key())).unwrap(),
        merged
    );
    assert!(!store.record_path(&path_key()).exists());
    // Both retired copies are kept; neither replaced the other.
    let path_record = store.record_path(&path_key());
    let name = path_record.file_name().unwrap().to_str().unwrap();
    for number in [1, 2] {
        let aside = path_record.with_file_name(format!("{name}.reconciled-{number}"));
        assert_eq!(std::fs::read(aside).unwrap(), original);
    }
    // Done: running it again changes nothing.
    let settled = files_in(root.path());
    assert_eq!(
        store.reconcile(Path::new(GAME), &hash_key()).unwrap(),
        Reconciled::default()
    );
    assert_eq!(files_in(root.path()), settled);
}

#[test]
fn a_game_already_keyed_by_its_path_has_nothing_to_reconcile() {
    let root = tempfile::tempdir().unwrap();
    let store = MetadataStore::new(root.path());
    store
        .update(&path_key(), |record| {
            record.set_manual_field(MetadataField::Title, "Mine", 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.reconcile(Path::new(GAME), &path_key()).unwrap(),
        Reconciled::default()
    );
    assert!(store.record_path(&path_key()).is_file());
}
