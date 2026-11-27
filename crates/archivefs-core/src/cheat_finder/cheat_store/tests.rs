use super::*;

fn key() -> GameKey {
    GameKey {
        sha256: [7; 32],
        crc32: 0x43f7_5371,
        size: 26198,
        basename_hint: "Jet Set Willy.z80".into(),
    }
}

fn cheat(name: &str) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        stage: Stage::BehaviourVerified,
        evidence: "Set 0x85cc to 2, read back 2; you said the game changed".into(),
        profile: "spectrum-48k-fuse".into(),
        region: "RAM".into(),
        address: 0x85cc,
        ty: "u8".into(),
        value: 2,
        kind: "set-once".into(),
        enabled: false,
        core_sha256: "5d07fc75358a76be".into(),
        saved_at: 1,
    }
}

fn names(store: &CheatStore) -> Vec<String> {
    store
        .list(&key())
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect()
}

#[test]
fn a_saved_cheat_is_listed_again_and_its_file_is_checked() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    assert!(store.list(&key()).unwrap().is_empty());
    store.add(&key(), cheat("Lives")).unwrap();
    store.add(&key(), cheat("Items")).unwrap();
    // A fresh open (another session) reads the same.
    let again = CheatStore::open(&root).unwrap();
    assert_eq!(again.read_only(), None);
    assert_eq!(names(&again), vec!["Lives", "Items"]);
    let listed = again.list(&key()).unwrap();
    assert!(listed.iter().all(|c| !c.enabled), "never enabled by itself");
    // Folders are private; every journal entry is marked done.
    use std::os::unix::fs::PermissionsExt;
    for sub in ["", "games", "journal"] {
        let mode = fs::metadata(root.join(sub)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{sub}");
    }
    let journal: Vec<String> = fs::read_dir(root.join("journal"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(journal.iter().filter(|n| n.ends_with(".json")).count(), 2);
    assert_eq!(journal.iter().filter(|n| n.ends_with("-done")).count(), 2);
}

#[test]
fn a_changed_file_is_never_used_or_repaired() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    store.add(&key(), cheat("Lives")).unwrap();
    let path = store.game_path(&key());
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("\"value\":2", "\"value\":9");
    fs::write(&path, &text).unwrap();
    let e = store.list(&key()).unwrap_err();
    assert!(e.contains("checksum"), "{e}");
    assert!(store.add(&key(), cheat("More")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "not repaired");
    // Another game's file under this game's name is refused too.
    let mut other = key();
    other.sha256 = [8; 32];
    assert!(parse(&other, render(&key(), &[cheat("x")]).as_bytes()).is_err());
}

#[test]
fn limits_names_and_a_held_lock_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    for bad in ["", "   ", "a\nb", &"x".repeat(MAX_NAME_BYTES + 1)] {
        assert!(store.add(&key(), cheat(bad)).is_err(), "{bad:?}");
    }
    for i in 0..MAX_CHEATS {
        store.add(&key(), cheat(&format!("c{i}"))).unwrap();
    }
    let e = store.add(&key(), cheat("one more")).unwrap_err();
    assert!(e.contains("64"), "{e}");
    let held = store.lock().unwrap();
    let e = CheatStore::open(d.path()).unwrap_err();
    assert!(e.contains("another EmuWiz window"), "{e}");
    drop(held);
    assert!(CheatStore::open(d.path()).is_ok());
}

/// Writes a journal entry for an update that stopped part way.
fn interrupted(store: &CheatStore, old: Option<&[u8]>, new: &[u8], temp: &str, stem: &str) {
    let target = store.game_path(&key());
    let entry = json!({
        "target": target.file_name().unwrap().to_string_lossy(),
        "temp": temp,
        "old_hash": old.map(sha_hex),
        "old": old.map(|o| String::from_utf8_lossy(o).into_owned()),
        "new_hash": sha_hex(new),
        "new": String::from_utf8_lossy(new),
    });
    fs::write(
        store.root.join("journal").join(format!("{stem}.json")),
        canonical(&entry),
    )
    .unwrap();
}

#[test]
fn recovery_settles_interrupted_updates_and_refuses_the_unexplained() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    store.add(&key(), cheat("Lives")).unwrap();
    let path = store.game_path(&key());
    let current = fs::read(&path).unwrap();
    let next = render(&key(), &[cheat("Lives"), cheat("Items")]);
    // 1. Stopped after the rename: the file is the new side -> done.
    interrupted(&store, Some(b"older"), &current, "x.tmp-1", "1-a-add");
    // 2. Stopped before the rename: the file is the old side -> abandoned,
    //    and its named temp file is removed.
    let temp = format!("{}.tmp-2", path.file_name().unwrap().to_string_lossy());
    fs::write(store.root.join("games").join(&temp), next.as_bytes()).unwrap();
    interrupted(&store, Some(&current), next.as_bytes(), &temp, "2-b-add");
    let reopened = CheatStore::open(d.path()).unwrap();
    assert_eq!(reopened.read_only(), None);
    let j = store.root.join("journal");
    assert!(j.join("1-a-add.json-done").exists());
    assert!(j.join("2-b-add.json-abandoned").exists());
    assert!(!store.root.join("games").join(&temp).exists());
    assert_eq!(names(&reopened), vec!["Lives"]);
    // 3. Neither side, and a temp file no entry names: read-only, reported,
    //    nothing removed.
    interrupted(&store, Some(b"a"), b"b", "y.tmp-3", "3-c-add");
    let stray = store.root.join("games").join("z.json.tmp-9");
    fs::write(&stray, b"?").unwrap();
    let ro = CheatStore::open(d.path()).unwrap();
    let why = ro.read_only().unwrap();
    assert!(
        why.contains("neither side") && why.contains("leftover"),
        "{why}"
    );
    assert!(stray.exists());
    assert!(
        ro.add(&key(), cheat("No"))
            .unwrap_err()
            .contains("read-only")
    );
    assert_eq!(names(&ro), vec!["Lives"], "still readable");
}

#[test]
fn a_linked_folder_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let real = d.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(
        CheatStore::open(&link)
            .unwrap_err()
            .contains("not a real folder")
    );
}

#[test]
fn the_checksum_is_over_the_canonical_form() {
    let a = json!({"b": 1, "a": {"d": [1, 2], "c": "x"}});
    assert_eq!(canonical(&a), r#"{"a":{"c":"x","d":[1,2]},"b":1}"#);
    let text = render(&key(), &[cheat("Lives")]);
    assert_eq!(parse(&key(), text.as_bytes()).unwrap().len(), 1);
}

#[test]
fn only_a_cheat_seen_to_change_the_game_is_saved() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(&d.path().join("cheat-workshop")).unwrap();
    let mut c = cheat("Seven lives");
    c.stage = Stage::WriteTested;
    let err = store.add(&key(), c).unwrap_err();
    assert!(err.contains("saw change the game"), "{err}");
    assert!(store.list(&key()).unwrap().is_empty());
}

#[test]
fn a_freeze_cheat_is_kept_as_one_and_an_unknown_kind_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    let mut c = cheat("Infinite lives");
    c.kind = KIND_FREEZE.into();
    c.value = 7;
    store.add(&key(), c).unwrap();
    let listed = CheatStore::open(&root).unwrap().list(&key()).unwrap();
    assert_eq!(listed[0].kind, KIND_FREEZE);
    assert_eq!(listed[0].memory_label(), "Holds 0x85cc at 7");
    assert_eq!(cheat("x").memory_label(), "Sets 0x85cc to 2");
    let mut bad = cheat("Other");
    bad.kind = "poke-forever".into();
    assert!(SavedCheat::from_json(&bad.to_json()).is_err());
}
