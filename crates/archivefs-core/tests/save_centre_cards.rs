//! The Save Centre must list the memory cards the Memory cards page finds.
archivefs_core::install_test_environment!();

use archivefs_core::memory_card_manager::discovery::{card_state_roots, find_cards_in};
use archivefs_core::persistent_state_inventory::{
    PersistentStateRoot, PersistentStateType, StateEmulator, inventory_persistent_state,
};
use std::fs;

/// A raw PS1 card image: 128 KiB, "MC" at the start.
fn write_ps1_card(path: &std::path::Path) {
    let mut bytes = vec![0u8; 128 * 1024];
    bytes[0] = b'M';
    bytes[1] = b'C';
    fs::write(path, bytes).unwrap();
}

fn card_records(roots: &[PersistentStateRoot]) -> Vec<std::path::PathBuf> {
    inventory_persistent_state(roots)
        .records
        .into_iter()
        .filter(|record| record.state_type == PersistentStateType::MemoryCard)
        .map(|record| record.path)
        .collect()
}

#[test]
fn every_card_the_memory_cards_page_finds_is_a_card_in_the_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    write_ps1_card(&saves.join("Game One.srm"));
    write_ps1_card(&saves.join("Game Two.srm"));
    fs::write(saves.join("notes.txt"), b"not a card").unwrap();

    let found = find_cards_in(&saves, Some("RetroArch"));
    assert_eq!(
        found.len(),
        2,
        "the Memory cards page lists both: {found:?}"
    );
    assert!(
        card_records(&[]).is_empty(),
        "with no roots the inventory lists no card (the defect)"
    );

    let roots = card_state_roots(&found, &[]);
    assert_eq!(roots.len(), 2);
    assert!(
        roots
            .iter()
            .all(|root| root.emulator == StateEmulator::RetroArch)
    );
    let mut listed = card_records(&roots);
    listed.sort();
    let mut expected: Vec<_> = found.iter().map(|card| card.path.clone()).collect();
    expected.sort();
    assert_eq!(listed, expected, "the same cards, no more, no fewer");
}

#[test]
fn a_card_an_existing_root_already_covers_is_not_listed_twice() {
    let temp = tempfile::tempdir().unwrap();
    let saves = temp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    write_ps1_card(&saves.join("Covered.srm"));
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    write_ps1_card(&elsewhere.join("Loose.srm"));

    let mut found = find_cards_in(&saves, Some("RetroArch"));
    found.extend(find_cards_in(&elsewhere, Some("RetroArch")));
    let existing = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        &saves,
        None,
    )];
    let added = card_state_roots(&found, &existing);
    assert_eq!(added.len(), 1, "only the card no root covers is added");
    assert!(added[0].path.ends_with("Loose.srm"));

    let mut all = existing;
    all.extend(added);
    let listed = card_records(&all);
    assert_eq!(listed.len(), 2, "each card once: {listed:?}");
}
