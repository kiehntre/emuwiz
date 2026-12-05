//! No tool that plans a change to files is ever handed an installed game.
//! Each test gives the tool one ordinary game and one installed game: the
//! ordinary one is taken (so the test would notice a tool that takes
//! nothing), the installed one never.

use std::collections::BTreeSet;

use super::library::{Game, Library};
use super::tests::archive;
use crate::rom_organisation_page::scope::OrganisationScope;
use archivefs_core::{INSTALLED_GAME_ARCHIVE_KIND, PersistedArchive};

const ORDINARY: i64 = 1;
const INSTALLED: i64 = 2;

fn installed_row(platform: Option<&str>) -> PersistedArchive {
    let mut row = archive(INSTALLED, "Installed Game", platform);
    row.archive_kind = INSTALLED_GAME_ARCHIVE_KIND.into();
    row.relative_path = "NPEB00747".into();
    row.absolute_path = "/profile/dev_hdd0/game/NPEB00747".into();
    row.size_bytes = None;
    row.modified_time_unix_seconds = None;
    row
}

fn library(platform: Option<&str>) -> Library {
    let library = Library::new(vec![
        archive(ORDINARY, "Ordinary Game", platform),
        installed_row(platform),
    ]);
    // Both are games of the Library.
    assert_eq!(library.games.len(), 2);
    assert!(library.game(INSTALLED).unwrap().is_installed_game());
    assert!(!library.game(ORDINARY).unwrap().is_installed_game());
    library
}

fn only_the_ordinary_game(taken: Vec<i64>, tool: &str) {
    assert_eq!(taken, [ORDINARY], "{tool}");
}

#[test]
fn installed_games_are_never_in_the_rows_given_to_file_tools() {
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        library
            .file_games()
            .iter()
            .map(|game| game.archive.id)
            .collect(),
        "the rows for duplicates and every other file tool",
    );
}

#[test]
fn rename_and_organise_scopes_never_hold_an_installed_game() {
    let library = library(Some("PS3"));
    // A hand-picked selection (Rename selected, Rename the shown games).
    let picked: Vec<&Game> = library.games.iter().collect();
    only_the_ordinary_game(
        super::rename_scope::scoped_games(picked.into_iter())
            .iter()
            .map(|game| game.archive_id)
            .collect(),
        "a selection",
    );
    // A whole system.
    let platform = library.game(INSTALLED).unwrap().platform.clone();
    let scope = super::rename_scope::platform_scope(&library, &BTreeSet::from([platform]));
    let OrganisationScope::Platforms { games, .. } = scope else {
        panic!("a platform scope");
    };
    only_the_ordinary_game(
        games.iter().map(|game| game.archive_id).collect(),
        "a system",
    );
}

#[test]
fn organise_my_games_never_offers_to_move_an_installed_game() {
    // Both have a system chosen by hand and sit outside that system's folder.
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        super::organise::chosen_games(&library.games)
            .iter()
            .map(|game| game.archive_id)
            .collect(),
        "Organise my games",
    );
}

#[test]
fn the_folder_check_never_reads_or_moves_an_installed_game() {
    let mut rows = vec![
        archive(ORDINARY, "Ordinary Game", None),
        installed_row(None),
    ];
    for row in &mut rows {
        row.platform_source = None;
    }
    let library = Library::new(rows);
    only_the_ordinary_game(
        super::folder_check::candidates_of(&library.games)
            .iter()
            .map(|candidate| candidate.archive_id)
            .collect(),
        "the folder check",
    );
}

#[test]
fn archive_and_loose_duplicate_cleanup_never_lists_an_installed_game() {
    let library = library(Some("PS3"));
    let ordinary = library
        .game(ORDINARY)
        .unwrap()
        .archive
        .absolute_path
        .clone();
    let listed: Vec<_> = super::zip_loose_duplicates::candidates(&library.games, None)
        .into_iter()
        .map(|candidate| candidate.path)
        .collect();
    assert_eq!(listed, [ordinary]);
}

#[test]
fn one_per_game_never_treats_an_installed_game_as_a_version_to_set_aside() {
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        super::one_per_game::version_candidates(&library)
            .map(|game| game.archive.id)
            .collect(),
        "One per Game",
    );
}
