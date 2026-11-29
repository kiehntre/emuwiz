use super::preferences::{EditionRef, Pin, clear_at, load_at, pin_for, set_at};
use super::tokens::{EditionClass, edition_tokens, tosec_key};
use super::*;
use crate::dat::model::{DatGameEntry, DatRomEntry};

fn entry(name: &str, parent: Option<&str>) -> DatGameEntry {
    DatGameEntry {
        name: name.into(),
        clone_of: parent.map(str::to_string),
        roms: vec![DatRomEntry {
            name: format!("{name}.bin"),
            ..DatRomEntry::default()
        }],
        ..DatGameEntry::default()
    }
}

fn file(id: i64, platform: &str, stem: &str) -> GameInput {
    GameInput {
        id,
        file_stem: stem.into(),
        path: format!("/games/{id}-{stem}.zip").into(),
        platform: Some(platform.into()),
        missing: false,
        verified: Vec::new(),
    }
}

/// A file verified against `name` in catalogue `source`, with its own content.
fn verified(id: i64, platform: &str, source: &str, name: &str) -> GameInput {
    let mut file = file(id, platform, name);
    file.verified = vec![VerifiedEntry {
        source_id: source.into(),
        game_name: name.into(),
        rom_name: Some(format!("{name}.bin")),
        sha1: Some(format!("{:040x}", crc(name))),
    }];
    file
}

fn crc(text: &str) -> u64 {
    text.bytes().fold(7u64, |hash, byte| {
        hash.wrapping_mul(1_000_003) ^ u64::from(byte)
    })
}

fn evidence(catalogues: &[(&str, Vec<DatGameEntry>)]) -> Evidence {
    Evidence {
        catalogues: catalogues
            .iter()
            .map(|(id, games)| {
                (
                    id.to_string(),
                    Catalogue::from_games(format!("Catalogue {id}"), games),
                )
            })
            .collect(),
        ..Evidence::default()
    }
}

/// One family: the first name is the parent.
fn family(names: &[&str]) -> Evidence {
    evidence(&[(
        "c",
        names
            .iter()
            .enumerate()
            .map(|(at, name)| entry(name, (at > 0).then_some(names[0])))
            .collect(),
    )])
}

fn all_verified(names: &[&str]) -> Vec<GameInput> {
    names
        .iter()
        .enumerate()
        .map(|(at, name)| verified(at as i64 + 1, "Game Boy", "c", name))
        .collect()
}

fn index_with(games: &[GameInput], evidence: &Evidence, options: Options) -> EditionIndex {
    build_index(games, evidence, options, &[])
}

fn only_work(names: &[&str], options: Options) -> Work {
    let index = index_with(&all_verified(names), &family(names), options);
    assert_eq!(index.works.len(), 1, "{names:?}");
    index.works[0].clone()
}

fn shown_names(work: &Work) -> Vec<&str> {
    work.shown()
        .into_iter()
        .map(|at| work.editions[at].name.as_str())
        .collect()
}

fn winner(names: &[&str]) -> String {
    let work = only_work(names, Options::default());
    assert_eq!(work.shown().len(), 1, "{:?}", shown_names(&work));
    shown_names(&work)[0].to_string()
}

#[test]
fn every_disc_shape_without_a_total_is_read_as_specified() {
    // M1-PLAN 5.1: the 339 files, one invented title per shape.
    let cases: &[(&str, u32, Option<char>, Option<&str>)] = &[
        ("Zed (Disk 2)", 2, None, None),
        ("Zed (Disc 2)", 2, None, None),
        ("Zed (Disk 1 Side A)", 1, Some('A'), None),
        ("Zed (Disk 1 Side B)", 1, Some('B'), None),
        ("Zed (Disk 1, Game Disk)", 1, None, Some("Game Disk")),
        ("Zed (Disk 2, Maps Disk)", 2, None, Some("Maps Disk")),
        ("Zed (Disk 3, Misson Addon)", 3, None, Some("Misson Addon")),
        (
            "Zed (Disk 1 - Installation Disc One)",
            1,
            None,
            Some("Installation Disc One"),
        ),
        (
            "Zed (Disk 2 - Installation Disc Two)",
            2,
            None,
            Some("Installation Disc Two"),
        ),
        (
            "Zed (Disk 3 - Installation Disc Three)",
            3,
            None,
            Some("Installation Disc Three"),
        ),
        (
            "Zed (Disk 1 - Mad Person - BUZZ Version)",
            1,
            None,
            Some("Mad Person - BUZZ Version"),
        ),
        ("Zed (Disk 2 - Pipe Work)", 2, None, Some("Pipe Work")),
        (
            "Zed (Disk 3 - Shout! - BUZZ Version)",
            3,
            None,
            Some("Shout! - BUZZ Version"),
        ),
        ("Zed (Disk 4 - Terraform)", 4, None, Some("Terraform")),
        (
            "Zed (Disk 1 - Introduction Disk)",
            1,
            None,
            Some("Introduction Disk"),
        ),
        ("Zed (Disk 2 - Courses)", 2, None, Some("Courses")),
        (
            "Zed (Disk 3 - Mirror Picture)",
            3,
            None,
            Some("Mirror Picture"),
        ),
        ("Zed (Disk 4 - Murp)", 4, None, Some("Murp")),
        (
            "Zed (Disc 1 - English Translated by Alpha)",
            1,
            None,
            Some("English Translated by Alpha"),
        ),
        (
            "Zed (Disc 1 - English Translated by Beta)",
            1,
            None,
            Some("English Translated by Beta"),
        ),
        (
            "Zed (Disc 1 - English Translated by Gamma)",
            1,
            None,
            Some("English Translated by Gamma"),
        ),
        ("Zed (Disc 1 - EU)", 1, None, Some("EU")),
    ];
    for (name, number, side, label) in cases {
        let tokens = edition_tokens(name);
        let disc = tokens.disc.as_ref().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(disc.number, *number, "{name}");
        assert_eq!(disc.total, None, "{name}");
        assert_eq!(disc.side, *side, "{name}");
        assert_eq!(disc.label.as_deref(), *label, "{name}");
        assert_eq!(tokens.title, "Zed", "{name}");
        match *label {
            Some(text) if text.starts_with("English Translated by ") => {
                assert_eq!(tokens.class, EditionClass::Translation, "{name}");
                assert_eq!(tokens.translation_language.as_deref(), Some("en"));
                assert!(tokens.edition_key.contains(&text[22..]), "{name}");
            }
            Some("EU") => assert_eq!(tokens.regions, ["Europe"], "{name}"),
            // A label is for display and never changes the edition.
            _ => assert_eq!(tokens.edition_key, "Zed", "{name}"),
        }
    }
    let of = edition_tokens("Zed (USA) (Disc 2 of 4)").disc.unwrap();
    assert_eq!((of.number, of.total), (2, Some(4)));
    for not_a_disc in [
        "Zed (Disk 1a)",
        "Zed (Disc)",
        "Zed (Disc 0)",
        "Zed (Disc 3 of 2)",
    ] {
        assert_eq!(edition_tokens(not_a_disc).disc, None, "{not_a_disc}");
    }
}

#[test]
fn release_facts_are_read_and_nothing_is_invented() {
    let tokens = edition_tokens("Zed (Europe)");
    assert!(tokens.languages.is_empty() && tokens.usually_english());
    assert_eq!(language_text(&tokens), "Language not stated");
    let tokens = edition_tokens("Zed (Europe) (En,Fr,De) (Rev 1)");
    assert!(tokens.states_language("en") && !tokens.usually_english());
    assert_eq!(tokens.revision.unwrap().major, 1);
    assert!(!edition_tokens("Zen Garden Token (Japan)").states_language("en"));
    assert!(edition_tokens("Zed (Germany)").languages.is_empty());
    assert_eq!(
        edition_tokens("Zed (Beta 2)").class,
        EditionClass::PreRelease
    );
    assert_eq!(
        edition_tokens("Zed (USA) (Proto 1)").class,
        EditionClass::PreRelease
    );
    assert_eq!(edition_tokens("Zed (Unl)").class, EditionClass::Unlicensed);
    assert_eq!(
        edition_tokens("Zed (Taiwan) (Pirate)").class,
        EditionClass::Pirate
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)[h Foo]").class,
        EditionClass::Hack
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)[cr]").class,
        EditionClass::Hack
    );
    assert_eq!(
        edition_tokens("Zed (J) [T+Eng1.0]").class,
        EditionClass::Translation
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)(JP)[tr en]")
            .translation_language
            .as_deref(),
        Some("en")
    );
    assert!(edition_tokens("Zed (1986)(Pub)[a2]").alternate);
    assert!(edition_tokens("Zed (1986)(Pub)[b]").bad_dump);
    assert!(edition_tokens("Zed (USA) (Virtual Console)").rerelease);
    // TOSEC: countries in capitals, languages in lower case.
    let tokens = edition_tokens("Zed (1986)(Pub)(DE)(de)");
    assert_eq!(tokens.regions, ["Germany"]);
    assert!(tokens.states_language("de"));
    assert!(edition_tokens("Zed (Rev 1) (Rev 2)").contradictory_revision);
}

#[test]
fn odd_names_never_panic() {
    for name in [
        "",
        "(",
        ")",
        "[",
        "((",
        "Zed (",
        "é (Disc 1é)",
        "(Disk 1 Side é)",
        "Zed (Disc 999999)",
        "Zed ()",
        "([)]",
    ] {
        let _ = edition_tokens(name);
        let _ = tosec_key(name);
    }
}

#[test]
fn families_come_from_catalogue_links_only() {
    let games = all_verified(&["Zed (Europe)", "Zed (USA)", "Zed II (Europe)"]);
    let linked = family(&["Zed (Europe)", "Zed (USA)"]);
    let index = index_with(&games, &linked, Options::default());
    assert_eq!(index.works.len(), 1);
    assert_eq!(index.works[0].file_count(), 2);
    assert_eq!(index.alone_reason(3), Some(Alone::NoLinks));
    // The same names without a link stay apart.
    let unlinked = evidence(&[(
        "c",
        vec![entry("Zed (Europe)", None), entry("Zed (USA)", None)],
    )]);
    let index = index_with(&games[..2], &unlinked, Options::default());
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(1), Some(Alone::OnlyEdition));
    // A link the catalogue cannot resolve stays apart too.
    let broken = evidence(&[(
        "c",
        vec![
            entry("Zed (Europe)", None),
            entry("Zed (USA)", Some("Gone")),
        ],
    )]);
    assert!(
        index_with(&games[..2], &broken, Options::default())
            .works
            .is_empty()
    );
}

#[test]
fn families_never_cross_catalogues_systems_or_missing_systems() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let one = vec![entry(names[0], None), entry(names[1], Some(names[0]))];
    let both = evidence(&[("a", one.clone()), ("b", one)]);
    let mut games = vec![
        verified(1, "Game Boy", "a", names[0]),
        verified(2, "Game Boy", "b", names[1]),
    ];
    assert!(
        index_with(&games, &both, Options::default())
            .works
            .is_empty()
    );
    games[1].verified[0].source_id = "a".into();
    games[1].platform = Some("NES".into());
    assert!(
        index_with(&games, &both, Options::default())
            .works
            .is_empty()
    );
    games[1].platform = None;
    let index = index_with(
        &games,
        &both,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(2), Some(Alone::NoPlatform));
    // Verified by two catalogues that both link games: not settled.
    games[1].platform = Some("Game Boy".into());
    let other = VerifiedEntry {
        source_id: "b".into(),
        ..games[1].verified[0].clone()
    };
    games[1].verified.push(other);
    let index = index_with(&games, &both, Options::default());
    assert_eq!(index.alone_reason(2), Some(Alone::SeveralCatalogues));
}

#[test]
fn the_approved_order_decides() {
    // Language before region; unstated Europe is level with stated English.
    assert_eq!(
        winner(&["Zed (Japan) (Ja)", "Zed (USA) (En)"]),
        "Zed (USA) (En)"
    );
    assert_eq!(winner(&["Zed (USA) (En)", "Zed (Europe)"]), "Zed (Europe)");
    assert_eq!(winner(&["Zed (USA)", "Zed (World)"]), "Zed (World)");
    assert_eq!(winner(&["Zed (Germany)", "Zed (USA)"]), "Zed (USA)");
    assert_eq!(
        winner(&["Zed (Germany) (De)", "Zed (Korea)"]),
        "Zed (Korea)"
    );
    // Official before anything else a name can offer.
    for other in [
        "Zed (USA) (Beta)",
        "Zed (USA) (En) (Pirate)",
        "Zed (USA) (En) (Unl)",
        "Zed (USA) (En) [h Foo]",
        "Zed (USA) (En) [T+Eng]",
    ] {
        assert_eq!(
            winner(&[other, "Zed (Japan) (Ja)"]),
            "Zed (Japan) (Ja)",
            "{other}"
        );
    }
    assert_eq!(
        winner(&["Zed (Europe) (Virtual Console)", "Zed (USA)"]),
        "Zed (USA)"
    );
    assert_eq!(
        winner(&["Zed (Europe)", "Zed (Europe) (Rev 1)"]),
        "Zed (Europe) (Rev 1)"
    );
    assert_eq!(
        winner(&["Zed (Europe)", "Zed (Europe) (Foo)"]),
        "Zed (Europe)",
        "catalogue parent"
    );
}

#[test]
fn an_unstated_language_is_never_called_english() {
    let work = only_work(&["Zed (Europe)", "Zed (Japan) (Ja)"], Options::default());
    assert_eq!(shown_names(&work), ["Zed (Europe)"]);
    assert_eq!(
        work.reason(),
        "Shown first because of its region. Its language is not stated."
    );
    assert!(!work.reason().contains("English"));
    let stated = only_work(
        &["Zed (Europe) (En)", "Zed (Japan) (Ja)"],
        Options::default(),
    );
    assert_eq!(stated.reason(), "Shown first because it is in English.");
}

#[test]
fn ties_show_every_tied_edition() {
    let names = ["Zed (Japan)", "Zed (USA) (Foo)", "Zed (USA) (Bar)"];
    let work = only_work(&names, Options::default());
    assert!(work.is_tie());
    let mut tied = shown_names(&work);
    tied.sort();
    assert_eq!(tied, ["Zed (USA) (Bar)", "Zed (USA) (Foo)"]);
}

#[test]
fn english_translations_win_only_when_asked_verified_whole_and_no_official_english() {
    let names = ["Zed (Japan) (Ja)", "Zed (Japan) [T+Eng]"];
    let on = Options {
        election: ElectionPreferences {
            prefer_english_translations: true,
        },
        ..Options::default()
    };
    assert_eq!(
        shown_names(&only_work(&names, Options::default())),
        [names[0]]
    );
    assert_eq!(shown_names(&only_work(&names, on)), [names[1]]);
    let official = ["Zed (Japan) (Ja)", "Zed (Japan) [T+Eng]", "Zed (USA)"];
    assert_eq!(shown_names(&only_work(&official, on)), ["Zed (USA)"]);
    let mut games = all_verified(&names);
    games[1].missing = true;
    let index = index_with(&games, &family(&names), on);
    assert_eq!(shown_names(&index.works[0]), [names[0]]);
    // Unverified: never, whatever the setting.
    games[1] = file(2, "Game Boy", names[1]);
    let index = index_with(
        &games,
        &family(&names),
        Options {
            suggested: true,
            ..on
        },
    );
    assert_eq!(shown_names(&index.works[0]), [names[0]]);
    assert_eq!(
        index.works[0].not_chosen(1),
        Some("Not shown first: grouped by name only")
    );
}

#[test]
fn copies_are_not_editions_and_nothing_is_dropped() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = all_verified(&names);
    games.push(verified(9, "Game Boy", "c", names[0]));
    let index = index_with(&games, &family(&names), Options::default());
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 2);
    assert_eq!(work.file_count(), 3);
    let europe = work.edition_of(9).unwrap();
    assert_eq!(work.edition_of(1), Some(europe));
    assert_eq!(work.editions[europe].extra_copies(), 1);
    assert_eq!(work.editions[europe].content.len(), 1);
    // One edition with two copies is still one row.
    let alone = index_with(
        &[games[0].clone(), games[2].clone()],
        &family(&names),
        Options::default(),
    );
    assert_eq!(alone.works[0].shown().len(), 1);
    assert_eq!(alone.works[0].editions.len(), 1);
    // A missing copy never leads a present one.
    games[0].missing = true;
    let index = index_with(&games, &family(&names), Options::default());
    assert_eq!(index.works[0].editions[europe].first_game(), 9);
    assert_eq!(
        index.works[0].editions[europe].playability,
        Playability::Present
    );
}

#[test]
fn discs_stay_with_their_edition_and_incomplete_never_displaces_complete() {
    let names = [
        "Zed (Europe) (Disc 1)",
        "Zed (Europe) (Disc 2)",
        "Zed (USA) (Disc 1)",
        "Zed (USA) (Disc 2)",
    ];
    let dat = evidence(&[(
        "c",
        vec![
            entry(names[0], None),
            entry(names[1], None),
            entry(names[2], Some(names[0])),
            entry(names[3], Some(names[1])),
        ],
    )]);
    let games = all_verified(&names);
    let index = index_with(&games, &dat, Options::default());
    assert_eq!(index.works.len(), 1);
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 2);
    assert_eq!(shown_names(work), ["Zed (Europe)"]);
    for edition in &work.editions {
        let discs: Vec<u32> = edition
            .files
            .iter()
            .map(|f| f.disc.as_ref().unwrap().number)
            .collect();
        assert_eq!(discs, [1, 2]);
        assert_eq!(edition.playability, Playability::Present);
        assert_eq!(edition.content.len(), 2);
    }
    // Europe without disc 2: the catalogue says there are two.
    let without = [games[0].clone(), games[2].clone(), games[3].clone()];
    let index = index_with(&without, &dat, Options::default());
    let work = &index.works[0];
    assert_eq!(shown_names(work), ["Zed (USA)"]);
    assert_eq!(
        work.not_chosen(work.edition_of(1).unwrap()),
        Some("Not shown first: files are missing")
    );
    // Two different files for one name-only disc: said, never picked.
    let twice = [
        file(1, "PSX", "Zed (Japan) (Disc 1)"),
        file(2, "PSX", "Zed (Japan) (Disc 1)"),
        file(3, "PSX", "Zed (Japan) (Disc 2)"),
    ];
    let mut twice = twice;
    twice[1].path = "/other/Zed (Japan) (Disc 1).chd".into();
    let index = index_with(
        &twice,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert!(index.works[0].editions[0].duplicate_disc);
    assert_eq!(
        index.works[0].editions[0].playability,
        Playability::Incomplete
    );
}

#[test]
fn both_sides_of_a_disk_are_needed() {
    let names = ["Zed (Disk 1 Side A)", "Zed (Disk 1 Side B)"];
    let dat = evidence(&[("c", vec![entry(names[0], None), entry(names[1], None)])]);
    let games = all_verified(&names);
    let index = index_with(&games, &dat, Options::default());
    let edition = &index.works[0].editions[0];
    assert!(!edition.duplicate_disc);
    assert_eq!(edition.playability, Playability::Present);
}

fn arcade_evidence() -> Evidence {
    let mut evidence = Evidence::default();
    for (id, set, parent, game, complete) in [
        (1, "zed", None, true, true),
        (2, "zedu", Some("zed"), true, true),
        (3, "zedbios", None, false, true),
        (4, "other", None, true, true),
        (5, "zedj", Some("zed"), true, false),
    ] {
        evidence.arcade_files.insert(
            id,
            ArcadeSetFile {
                set_name: set.into(),
                complete,
                dependencies: true,
            },
        );
        evidence.arcade_sets.insert(
            set.into(),
            ArcadeSet {
                description: Some(format!("Zed ({set})")),
                manufacturer: None,
                clone_of: parent.map(str::to_string),
                is_game: game,
                mame_version: "0.174".into(),
                content: Some(format!("digest-{set}")),
            },
        );
    }
    evidence
}

#[test]
fn arcade_uses_mame_data_only() {
    let games: Vec<GameInput> = (1..=6)
        .map(|id| file(id, "Arcade", "zed (Europe)"))
        .collect();
    for suggested in [false, true] {
        let index = index_with(
            &games,
            &arcade_evidence(),
            Options {
                suggested,
                ..Options::default()
            },
        );
        assert_eq!(index.works.len(), 1);
        let work = &index.works[0];
        assert_eq!(work.kind, WorkKind::Arcade);
        assert_eq!(work.editions.len(), 3);
        assert_eq!(shown_names(work), ["Zed (zed) [zed]"]);
        assert!(
            work.editions
                .iter()
                .all(|e| e.evidence == FileEvidence::ArcadeSet)
        );
        assert_eq!(index.alone_reason(3), Some(Alone::ArcadeNotAGame));
        assert_eq!(index.alone_reason(6), Some(Alone::ArcadeNotAudited));
    }
    // An incomplete parent gives way; two equal clones tie.
    let mut evidence = arcade_evidence();
    evidence.arcade_files.get_mut(&1).unwrap().complete = false;
    let index = index_with(&games, &evidence, Options::default());
    assert_eq!(shown_names(&index.works[0]), ["Zed (zedu) [zedu]"]);
    evidence.arcade_files.get_mut(&5).unwrap().complete = true;
    let index = index_with(&games, &evidence, Options::default());
    assert!(index.works[0].is_tie());
    // A loop in the data groups nothing.
    evidence.arcade_sets.get_mut("zed").unwrap().clone_of = Some("zedu".into());
    assert!(
        index_with(&games, &evidence, Options::default())
            .works
            .is_empty()
    );
}

#[test]
fn suggested_groups_are_separate_labelled_and_change_nothing_else() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = all_verified(&names);
    games.push(file(10, "Game Boy", "Zed (Japan)"));
    games.push(file(11, "Game Boy", "Zed (USA)"));
    games.push(file(12, "Game Boy", "Yak (USA)"));
    games.push(file(13, "Game Boy", "Yak (Europe)"));
    games.push(file(14, "Game Boy", "Just A Name"));
    let dat = family(&names);
    let off = index_with(&games, &dat, Options::default());
    assert_eq!(off.works.len(), 1);
    let on = index_with(
        &games,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert_eq!(on.works.len(), 2);
    let again = index_with(&games, &dat, Options::default());
    assert_eq!(again.systems, off.systems);
    let work = on.work(1).unwrap();
    assert_eq!(work.kind, WorkKind::Catalogue);
    // Name-only members never change the catalogue family's choice.
    assert_eq!(shown_names(work), shown_names(off.work(1).unwrap()));
    let japan = &work.editions[work.edition_of(10).unwrap()];
    assert_eq!(japan.evidence, FileEvidence::SuggestedName);
    let copy = work.edition_of(11).unwrap();
    assert_eq!(work.edition_of(2), Some(copy));
    let copy_file = work.editions[copy]
        .files
        .iter()
        .find(|f| f.game == 11)
        .unwrap();
    assert_eq!(copy_file.evidence, FileEvidence::SuspectedCopy);
    assert_eq!(work.editions[copy].evidence, FileEvidence::Verified);
    assert_eq!(
        work.editions[copy].content.len(),
        1,
        "a suspected copy anchors nothing"
    );
    assert_eq!(work.by_name(), 2);
    assert!(work.work_ref.is_some());
    let yak = on.work(12).unwrap();
    assert_eq!(yak.kind, WorkKind::Suggested);
    assert!(yak.work_ref.is_none());
    assert!(pin_for(yak, 0).is_err());
    assert_eq!(on.alone_reason(14), Some(Alone::UnclearName));
    let counts = &on.systems["Game Boy"];
    assert_eq!(counts.grouped[&FileEvidence::Verified], 2);
    assert_eq!(counts.grouped[&FileEvidence::SuspectedCopy], 1);
    assert_eq!(
        counts.files,
        counts.grouped.values().sum::<usize>() + counts.alone.values().sum::<usize>()
    );
}

#[test]
fn suggestions_respect_publishers_issues_spectrum_and_ambiguity() {
    let on = Options {
        suggested: true,
        ..Options::default()
    };
    let none = Evidence::default();
    let works = |names: &[&str], platform: &str| {
        let games: Vec<GameInput> = names
            .iter()
            .enumerate()
            .map(|(at, name)| file(at as i64, platform, name))
            .collect();
        index_with(&games, &none, on).works.len()
    };
    assert_eq!(
        works(
            &[
                "Zed (1986)(Pub)",
                "Zed (1986)(Pub)[a2]",
                "Zed (1986)(Pub)[cr]"
            ],
            "Amiga"
        ),
        1
    );
    assert_eq!(works(&["Zed (1986)(Pub)", "Zed (1986)(Other)"], "Amiga"), 0);
    assert_eq!(
        works(&["Mag (1987-05)(Pub)", "Mag (1987-06)(Pub)"], "Amiga"),
        0
    );
    assert_eq!(
        works(&["Zed (1986)(Pub)", "Zed (1986)(Pub)[a2]"], "ZX Spectrum"),
        0
    );
    assert_eq!(works(&["Zed", "Zed v2"], "Amiga"), 0);
    // A name that could mean two catalogue families joins neither.
    let dat = evidence(&[(
        "c",
        vec![entry("Zed (Europe)", None), entry("Zed (USA)", None)],
    )]);
    let mut games = all_verified(&["Zed (Europe)", "Zed (USA)"]);
    games.push(file(9, "Game Boy", "Zed (Japan)"));
    let index = index_with(&games, &dat, on);
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(9), Some(Alone::Ambiguous));
}

fn pinned(work: &Work, name: &str) -> Pin {
    let at = work.editions.iter().position(|e| e.name == name).unwrap();
    let (work, edition) = pin_for(work, at).unwrap();
    Pin {
        id: "p".into(),
        work,
        edition,
        created_at: String::new(),
    }
}

#[test]
fn a_choice_applies_only_to_the_same_content_in_the_same_game() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let dat = family(&names);
    let games = all_verified(&names);
    let automatic = index_with(&games, &dat, Options::default());
    let pin = pinned(&automatic.works[0], names[1]);
    let index = build_index(&games, &dat, Options::default(), std::slice::from_ref(&pin));
    assert_eq!(shown_names(&index.works[0]), [names[1]]);
    assert_eq!(index.works[0].reason(), "You chose this version.");
    assert!(index.pin_problems.is_empty());

    let problem = |games: &[GameInput], dat: &Evidence, pins: &[Pin]| {
        let index = build_index(games, dat, Options::default(), pins);
        assert!(index.works.iter().all(|work| work.chosen.is_none()));
        assert!(!index.pin_problems.is_empty());
        index.pin_problems[0].reason
    };
    // The same name with other content.
    let mut changed = games.clone();
    changed[1].verified[0].sha1 = Some("f".repeat(40));
    assert!(problem(&changed, &dat, std::slice::from_ref(&pin)).contains("has changed"));
    // Gone from the library.
    assert!(problem(&games[..1], &dat, std::slice::from_ref(&pin)).contains("not in your library"));
    // The same content, now linked to another game.
    let mut moved_games = all_verified(&["Yak (Europe)", names[1]]);
    moved_games[1].verified[0] = games[1].verified[0].clone();
    let moved = family(&["Yak (Europe)", names[1]]);
    assert!(problem(&moved_games, &moved, std::slice::from_ref(&pin)).contains("different game"));
    // Two editions with the same content.
    let twins = ["Zed (Europe)", "Zed (USA)", "Zed (USA) (Alt)"];
    let mut twin_games = all_verified(&twins);
    twin_games[2].verified[0].sha1 = games[1].verified[0].sha1.clone();
    assert!(
        problem(&twin_games, &family(&twins), std::slice::from_ref(&pin)).contains("Two versions")
    );
    // Two choices for one game.
    let mut second = pinned(&automatic.works[0], names[0]);
    second.id = "q".into();
    assert!(problem(&games, &dat, &[pin.clone(), second]).contains("More than one"));
    // The one allowed follow: same content, same game, new catalogue name.
    let renamed = ["Zed (Europe)", "Zed (North America)"];
    let mut renamed_games = all_verified(&renamed);
    renamed_games[1].verified[0].sha1 = games[1].verified[0].sha1.clone();
    let index = build_index(
        &renamed_games,
        &family(&renamed),
        Options::default(),
        &[pin],
    );
    assert_eq!(shown_names(&index.works[0]), [renamed[1]]);
    assert_eq!(index.renamed_pins.len(), 1);
}

#[test]
fn an_arcade_choice_is_anchored_to_the_sets_members() {
    let games: Vec<GameInput> = (1..=5).map(|id| file(id, "Arcade", "x")).collect();
    let mut evidence = arcade_evidence();
    let automatic = index_with(&games, &evidence, Options::default());
    let pin = pinned(&automatic.works[0], "Zed (zedu) [zedu]");
    let index = build_index(
        &games,
        &evidence,
        Options::default(),
        std::slice::from_ref(&pin),
    );
    assert_eq!(shown_names(&index.works[0]), ["Zed (zedu) [zedu]"]);
    evidence.arcade_sets.get_mut("zedu").unwrap().content = Some("another".into());
    let index = build_index(&games, &evidence, Options::default(), &[pin]);
    assert_eq!(index.works[0].chosen, None);
    assert_eq!(index.pin_problems.len(), 1);
}

fn refs(root: &str, name: &str) -> (WorkRef, EditionRef) {
    (
        WorkRef {
            platform: "Game Boy".into(),
            kind: "catalogue".into(),
            catalogue: "C".into(),
            root: root.into(),
            root_id: None,
        },
        EditionRef {
            name: name.into(),
            content: vec![format!("sha1:{name}")],
        },
    )
}

#[test]
fn choices_are_saved_backed_up_private_and_forgotten_one_at_a_time() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    assert_eq!(load_at(&path).unwrap(), preferences::Saved::default());
    let (zed, usa) = refs("Zed", "Zed (USA)");
    let (yak, yak_usa) = refs("Yak", "Yak (USA)");
    set_at(&path, &zed, &usa).unwrap();
    set_at(&path, &yak, &yak_usa).unwrap();
    let (_, japan) = refs("Zed", "Zed (Japan)");
    let saved = set_at(&path, &zed, &japan).unwrap();
    assert_eq!(saved.pins.len(), 2);
    assert_eq!(load_at(&path).unwrap(), saved);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let backups = std::fs::read_dir(path.with_extension("backups"))
        .unwrap()
        .count();
    assert_eq!(backups, 2, "each replaced file is kept");
    let saved = clear_at(&path, &zed).unwrap();
    assert_eq!(saved.pins.len(), 1);
    assert_eq!(saved.pins[0].work, yak);
    // Nothing to forget: nothing written.
    let before = std::fs::read(&path).unwrap();
    clear_at(&path, &zed).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    for turn in 0..30 {
        set_at(&path, &zed, &refs("Zed", &format!("Zed {turn}")).1).unwrap();
    }
    let backups = std::fs::read_dir(path.with_extension("backups"))
        .unwrap()
        .count();
    assert_eq!(backups, 20);
}

#[test]
fn unknown_fields_survive_and_unreadable_or_newer_files_are_never_written() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    let (zed, usa) = refs("Zed", "Zed (USA)");
    set_at(&path, &zed, &usa).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["profiles"] = serde_json::json!({"global": {"later": true}});
    value["pins"][0]["note"] = "kept".into();
    std::fs::write(&path, value.to_string()).unwrap();
    let (yak, yak_usa) = refs("Yak", "Yak (USA)");
    set_at(&path, &yak, &yak_usa).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(after["profiles"], value["profiles"]);
    assert_eq!(after["pins"][0]["note"], "kept");

    value["version"] = 2.into();
    for contents in [
        value.to_string(),
        "{".into(),
        "[]".into(),
        r#"{"format":"other","version":1}"#.into(),
        r#"{"format":"emuwiz-edition-preferences","version":1,"pins":[{"id":3}]}"#.into(),
    ] {
        std::fs::write(&path, &contents).unwrap();
        assert!(set_at(&path, &zed, &usa).is_err(), "{contents}");
        assert!(clear_at(&path, &zed).is_err(), "{contents}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }
    std::fs::write(&path, value.to_string()).unwrap();
    let newer = load_at(&path).unwrap();
    assert!(newer.read_only && newer.pins.len() == 1);
    // A link is never followed.
    std::fs::remove_file(&path).unwrap();
    let target = folder.path().join("target");
    std::fs::write(&target, "x").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(set_at(&path, &zed, &usa).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
}

#[test]
fn bad_dumps_rank_below_good_ones() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = vec![entry(names[0], None), entry(names[1], Some(names[0]))];
    games[0].roms = vec![DatRomEntry {
        status: Some("baddump".into()),
        ..games[0].roms[0].clone()
    }];
    let index = index_with(
        &all_verified(&names),
        &evidence(&[("c", games)]),
        Options::default(),
    );
    assert_eq!(shown_names(&index.works[0]), [names[1]]);
}

#[test]
fn arcade_descriptions_state_only_what_they_say() {
    use super::arcade::arcade_tokens;
    let facts = |text: &str, maker: &str| arcade_tokens(text, Some(maker));
    assert_eq!(facts("Zed (Japan set 1)", "X").regions, ["Japan"]);
    assert_eq!(facts("Zed (US set 1)", "X").regions, ["USA"]);
    assert_eq!(facts("Zed (Euro 930914)", "X").regions, ["Europe"]);
    let world = facts("Zed: The Return (World 910522)", "X");
    assert_eq!(world.regions, ["World"]);
    assert!(world.languages.is_empty(), "not stated");
    assert!(world.revision > facts("Zed (World 910318)", "X").revision);
    assert_eq!(facts("Zed (English, set 2)", "X").languages, ["En"]);
    assert_eq!(facts("Zed (German)", "X").languages, ["De"]);
    assert_eq!(
        facts("Zed (bootleg)", "bootleg").class,
        EditionClass::Pirate
    );
    assert_eq!(
        facts("Zed (set 2)", "bootleg (Who)").class,
        EditionClass::Pirate
    );
    assert_eq!(facts("Zed (hack)", "X").class, EditionClass::Hack);
    assert_eq!(
        facts("Zed (prototype)", "X").class,
        EditionClass::PreRelease
    );
    assert_eq!(
        facts("Zed (Midway)", "Namco (Midway license)").class,
        EditionClass::Official
    );
    assert_eq!(facts("Zed (ver EAA)", "Konami").regions, ["Europe"]);
    assert!(facts("Zed (ver EAA)", "Other").regions.is_empty());
    assert!(
        facts("Zed Usability World", "X").regions.is_empty(),
        "titles are not facts"
    );
    for odd in ["", "(", "Zed (", "Zed )(", "Zed (é ver é)"] {
        let _ = facts(odd, "");
    }
}

/// A family with the given sets: (set, description, maker). The first is the parent.
fn arcade_family(sets: &[(&str, &str, &str)]) -> (Vec<GameInput>, Evidence) {
    let mut evidence = Evidence::default();
    let mut games = Vec::new();
    for (at, (set, description, maker)) in sets.iter().enumerate() {
        let id = at as i64 + 1;
        games.push(file(id, "Arcade", set));
        evidence.arcade_files.insert(
            id,
            ArcadeSetFile {
                set_name: set.to_string(),
                complete: true,
                dependencies: true,
            },
        );
        evidence.arcade_sets.insert(
            set.to_string(),
            ArcadeSet {
                description: Some(description.to_string()),
                manufacturer: Some(maker.to_string()),
                clone_of: (at > 0).then(|| sets[0].0.to_string()),
                is_game: true,
                mame_version: "0.174".into(),
                content: Some(format!("digest-{set}")),
            },
        );
    }
    (games, evidence)
}

fn arcade_winner(sets: &[(&str, &str, &str)]) -> String {
    let (games, evidence) = arcade_family(sets);
    let index = index_with(&games, &evidence, Options::default());
    let names = shown_names(&index.works[0]).join(" + ");
    assert!(!names.contains(" + "), "{names}");
    names
}

#[test]
fn an_arcade_parent_is_a_tie_breaker_only() {
    const JAPAN: (&str, &str, &str) = ("zed", "Zed (Japan)", "X");
    // A Japanese parent gives way to an English or European clone.
    for clone in [
        "Zed (World)",
        "Zed (Euro)",
        "Zed (US)",
        "Zed (English)",
        "Zed (Export, UK)",
    ] {
        assert_eq!(
            arcade_winner(&[JAPAN, ("zedc", clone, "X")]),
            format!("{clone} [zedc]")
        );
    }
    // Europe, World, USA in that order.
    assert_eq!(
        arcade_winner(&[
            JAPAN,
            ("a", "Zed (US)", "X"),
            ("b", "Zed (World)", "X"),
            ("c", "Zed (Euro)", "X")
        ]),
        "Zed (Euro) [c]"
    );
    // Never to a bootleg, hack or prototype of a better region.
    for (clone, maker) in [
        ("Zed (Euro, bootleg)", "bootleg"),
        ("Zed (World, hack)", "X"),
        ("Zed (US, prototype)", "X"),
    ] {
        assert_eq!(
            arcade_winner(&[JAPAN, ("zedc", clone, maker)]),
            "Zed (Japan) [zed]"
        );
    }
    // Equal by every preference: the parent, whatever its place.
    assert_eq!(
        arcade_winner(&[
            ("zed", "Zed (World, set 1)", "X"),
            ("z2", "Zed (World, set 2)", "X")
        ]),
        "Zed (World, set 1) [zed]"
    );
    // An unmarked general release is not displaced by a Japanese clone.
    assert_eq!(
        arcade_winner(&[("zed", "Zed", "X"), ("zedj", "Zed (Japan)", "X")]),
        "Zed [zed]"
    );
    assert_eq!(
        arcade_winner(&[
            JAPAN,
            ("a", "Zed (World 910318)", "X"),
            ("b", "Zed (World 910522)", "X")
        ]),
        "Zed (World 910522) [b]"
    );
    // Two clones nothing separates: both shown, not the Japanese parent.
    let (games, evidence) = arcade_family(&[
        JAPAN,
        ("a", "Zed (US set 1)", "X"),
        ("b", "Zed (US set 2)", "X"),
    ]);
    let index = index_with(&games, &evidence, Options::default());
    assert_eq!(
        shown_names(&index.works[0]),
        ["Zed (US set 1) [a]", "Zed (US set 2) [b]"]
    );
}

const LISTXML: &str = r#"<?xml version="1.0"?>
<!DOCTYPE mame [<!ELEMENT mame (machine+)>]>
<mame build="0.264 (test)" debug="no">
<machine name="zed"><description>Zed</description>
 <rom name="a" sha1="0000000000000000000000000000000000000001"/>
 <driver status="good" emulation="good"/></machine>
<machine name="zedw" cloneof="zed" romof="zed"><description>Zed</description>
 <rom name="a" merge="a" sha1="0000000000000000000000000000000000000001"/>
 <rom name="b" sha1="0000000000000000000000000000000000000002"/>
 <rom name="lost" status="nodump"/>
 <rom name="maybe" optional="yes" sha1="0000000000000000000000000000000000000009"/>
 <device_ref name="chip"/><driver status="imperfect" emulation="good"/></machine>
<machine name="zedu" cloneof="zed" romof="zed"><rom name="c" sha1="0000000000000000000000000000000000000003"/>
 <disk name="zeddisk" sha1="0000000000000000000000000000000000000004"/><driver status="good"/></machine>
<machine name="zedbad" cloneof="zed"><driver status="preliminary"/></machine>
<machine name="neo" isbios="yes"><biosset name="eu" default="yes"/><biosset name="jp"/>
 <rom name="e" bios="eu" sha1="0000000000000000000000000000000000000005"/>
 <rom name="j" bios="jp" sha1="0000000000000000000000000000000000000006"/></machine>
<machine name="neogame" romof="neo"><biosset name="eu" default="yes"/><biosset name="jp"/>
 <rom name="e" bios="eu" sha1="0000000000000000000000000000000000000005"/>
 <rom name="j" bios="jp" sha1="0000000000000000000000000000000000000006"/><driver status="good"/></machine>
<machine name="chip" isdevice="yes" runnable="no"><rom name="d" sha1="0000000000000000000000000000000000000007"/></machine>
</mame>"#;

fn sha(last: u8) -> arcade::Sha1 {
    let mut sha1 = [0; 20];
    sha1[19] = last;
    sha1
}

fn held(sets: &[(&str, &[u8])]) -> HashMap<String, arcade::SetFiles> {
    const NAMES: [&str; 8] = ["", "a", "b", "c", "", "e", "j", "d"];
    sets.iter()
        .map(|(set, roms)| {
            let files = roms
                .iter()
                .map(|rom| (NAMES[*rom as usize].to_string(), Some(sha(*rom))))
                .collect();
            (set.to_string(), files)
        })
        .collect()
}

#[test]
fn the_installed_mame_decides_what_a_set_needs() {
    use super::arcade::{Holdings, InstalledMame};
    let mame = InstalledMame::parse(LISTXML.as_bytes()).unwrap();
    assert_eq!(mame.version, "0.264");
    assert!(
        InstalledMame::parse(&LISTXML.as_bytes()[..900]).is_err(),
        "truncated"
    );
    assert!(InstalledMame::parse(&b"<mame build='x'></mame>"[..]).is_err());
    let folder = tempfile::tempdir().unwrap();
    let roots = [folder.path().to_path_buf()];
    let check = |set: &str, held: &HashMap<_, _>| mame.check_set(set, &Holdings::new(held, &roots));

    let parent_and_clone = held(&[("zed", &[1]), ("zedw", &[2]), ("chip", &[7])]);
    let clone = check("zedw", &parent_and_clone);
    assert!(clone.can_play() && clone.imperfect, "{clone:?}");
    // The parent and device it takes files from are named.
    assert_eq!(clone.uses.iter().collect::<Vec<_>>(), ["chip", "zed"]);
    // Without its parent it cannot play, however complete it is by itself.
    let alone = check("zedw", &held(&[("zedw", &[2]), ("chip", &[7])]));
    assert_eq!((alone.missing_roms, alone.can_play()), (1, false));
    // Without the device's ROM either.
    assert_eq!(
        check("zedw", &held(&[("zed", &[1]), ("zedw", &[2])])).missing_roms,
        1
    );
    // A folder that is there but was never checksummed is said to be unchecked.
    std::fs::create_dir(folder.path().join("chip")).unwrap();
    let files = held(&[("zed", &[1]), ("zedw", &[2])]);
    assert_eq!(check("zedw", &files).missing_roms, 1, "an empty folder");
    std::fs::write(folder.path().join("chip/d"), "x").unwrap();
    let unchecked = check("zedw", &files);
    assert!(unchecked.can_play());
    assert_eq!(unchecked.unchecked.iter().collect::<Vec<_>>(), ["chip"]);
    // A CHD must be there.
    let disk = check("zedu", &held(&[("zedu", &[3])]));
    assert_eq!(disk.missing_disks, ["zeddisk"]);
    assert!(!disk.can_play());
    std::fs::create_dir(folder.path().join("zedu")).unwrap();
    std::fs::write(folder.path().join("zedu/zeddisk.chd"), "x").unwrap();
    let disk = check("zedu", &held(&[("zedu", &[3])]));
    assert!(disk.can_play() && disk.disks_present == 1);
    // A zip's own file list answers by CRC, then by name.
    let zipped = |crc: &str, inside: &str| {
        let path = folder.path().join("bios.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(inside, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, b"x").unwrap();
        zip.finish().unwrap();
        let xml = format!(
            r#"<mame build="1"><machine name="g" romof="bios"><rom name="r" crc="{crc}" sha1="0000000000000000000000000000000000000001"/></machine></mame>"#
        );
        InstalledMame::parse(xml.as_bytes())
            .unwrap()
            .check_set("g", &Holdings::new(&HashMap::new(), &roots))
    };
    let right = zipped("8cdc1683", "other"); // the CRC of "x"
    assert!(right.can_play() && right.unchecked.is_empty());
    assert!(right.uses.contains("bios"));
    assert_eq!(zipped("00000001", "R").differing_roms, 1);
    assert_eq!(zipped("00000001", "other").missing_roms, 1);
    std::fs::write(folder.path().join("bios.zip"), "not a zip").unwrap();
    // Only the default BIOS version's files are needed.
    assert!(check("neogame", &held(&[("neogame", &[]), ("neo", &[5])])).can_play());
    assert!(!check("neogame", &held(&[("neogame", &[]), ("neo", &[6])])).can_play());
    // A file with other contents is not a missing one: MAME warns and starts.
    let mut other = held(&[("zed", &[1]), ("zedw", &[2])]);
    other
        .get_mut("zed")
        .unwrap()
        .insert("a".into(), Some(sha(99)));
    let differs = check("zed", &other);
    assert!(differs.can_play());
    assert_eq!((differs.differing_roms, differs.missing_roms), (1, 0));
    // Never checksummed: unchecked, neither right nor wrong.
    other.get_mut("zed").unwrap().insert("a".into(), None);
    let unknown = check("zed", &other);
    assert_eq!((unknown.differing_roms, unknown.unchecked.len()), (0, 1));
    // The right contents under another name are not found by MAME.
    other.insert("zed".into(), [("renamed".to_string(), Some(sha(1)))].into());
    assert_eq!(check("zed", &other).missing_roms, 1);
    // Logic-chip data is told apart.
    let chip = InstalledMame::parse(
        &br#"<mame build="1"><machine name="p"><rom name="x" region="bplds" sha1="0000000000000000000000000000000000000001"/></machine></mame>"#[..],
    )
    .unwrap();
    let files = HashMap::from([("p".to_string(), [("x".to_string(), Some(sha(2)))].into())]);
    let pld = chip.check_set("p", &Holdings::new(&files, &roots));
    assert_eq!((pld.differing_chips, pld.differing_roms), (1, 0));
    // Unknown, not working, not a game.
    assert!(!check("gone", &held(&[("gone", &[1])])).known);
    assert!(check("zedbad", &held(&[("zedbad", &[])])).not_working);
    assert!(!check("neo", &held(&[("neo", &[5])])).can_play());
}

#[test]
fn arcade_playability_comes_before_every_preference() {
    use super::arcade::ArcadeCheck;
    let (games, mut evidence) = arcade_family(&[
        ("zed", "Zed (Japan)", "X"),
        ("zede", "Zed (Euro)", "X"),
        ("zedu", "Zed (US)", "X"),
    ]);
    let plays = ArcadeCheck {
        known: true,
        runnable: true,
        ..ArcadeCheck::default()
    };
    let shown = |evidence: &Evidence| {
        let index = index_with(&games, evidence, Options::default());
        let names: Vec<String> = shown_names(&index.works[0])
            .into_iter()
            .map(str::to_string)
            .collect();
        (names.join(" + "), index.works[0].clone())
    };
    // The catalogue audits all three complete; the installed MAME disagrees.
    evidence.installed_mame = Some("0.264".into());
    for set in ["zed", "zede", "zedu"] {
        evidence.arcade_checks.insert(set.into(), plays.clone());
    }
    assert_eq!(shown(&evidence).0, "Zed (Euro) [zede]");
    for broken in [
        ArcadeCheck {
            differing_roms: 1,
            ..plays.clone()
        },
        ArcadeCheck {
            missing_roms: 1,
            ..plays.clone()
        },
        ArcadeCheck {
            missing_disks: vec!["d".into()],
            ..plays.clone()
        },
        ArcadeCheck {
            not_working: true,
            ..plays.clone()
        },
        ArcadeCheck {
            seen_failing: true,
            ..plays.clone()
        },
        ArcadeCheck::default(),
    ] {
        evidence.arcade_checks.insert("zede".into(), broken);
        let (names, work) = shown(&evidence);
        assert_eq!(names, "Zed (US) [zedu]");
        // Still there, with a reason.
        let europe = work.edition_of(2).unwrap();
        assert!(work.not_chosen(europe).is_some());
    }
    // Files that were never checked are not proof either.
    evidence.arcade_checks.insert(
        "zede".into(),
        ArcadeCheck {
            unchecked: ["neo".to_string()].into(),
            ..plays.clone()
        },
    );
    assert_eq!(shown(&evidence).0, "Zed (US) [zedu]");
    // Different logic-chip data alone does not demote an original.
    evidence.arcade_checks.insert(
        "zede".into(),
        ArcadeCheck {
            differing_chips: 1,
            ..plays.clone()
        },
    );
    assert_eq!(shown(&evidence).0, "Zed (Euro) [zede]");
    evidence
        .arcade_checks
        .insert("zede".into(), ArcadeCheck::default());
    // Nothing else plays: the Japanese parent does.
    evidence
        .arcade_checks
        .insert("zedu".into(), ArcadeCheck::default());
    assert_eq!(shown(&evidence).0, "Zed (Japan) [zed]");
    // MAME not asked: the catalogue audit's own dependencies count instead.
    evidence.installed_mame = None;
    evidence.arcade_checks.clear();
    evidence.arcade_files.get_mut(&2).unwrap().dependencies = false;
    assert_eq!(shown(&evidence).0, "Zed (US) [zedu]");
}

#[cfg(unix)]
#[test]
fn the_installed_mame_is_only_asked_for_machine_data() {
    use super::arcade::InstalledMame;
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let xml = folder.path().join("data.xml");
    std::fs::write(&xml, LISTXML).unwrap();
    let log = folder.path().join("args");
    let fake = folder.path().join("mame");
    let script = |tail: &str| {
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n{tail}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(&format!("cat '{}'", xml.display()));
    let mame = InstalledMame::query(&fake, &|| false).unwrap();
    assert_eq!(mame.version, "0.264");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "-noreadconfig -nowriteconfig -listxml"
    );
    script(&format!("cat '{}'; exit 3", xml.display()));
    assert!(InstalledMame::query(&fake, &|| false).is_err());
    // A process left holding the output never holds the answer up for good.
    script("setsid sleep 30 & exit 0");
    let started = std::time::Instant::now();
    let calls = std::cell::Cell::new(0);
    let after_a_while = || {
        calls.set(calls.get() + 1);
        calls.get() > 20
    };
    assert!(InstalledMame::query(&fake, &after_a_while).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    script("sleep 30");
    let started = std::time::Instant::now();
    assert!(InstalledMame::query(&fake, &|| true).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(InstalledMame::query(&folder.path().join("absent"), &|| false).is_err());
}

#[cfg(unix)]
#[test]
fn a_moment_of_lock_contention_never_loses_a_choice() {
    use std::os::fd::AsRawFd;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    let (zed, usa) = refs("Zed", "Zed (USA)");
    let hold = || {
        let file = std::fs::File::create(path.with_extension("lock")).unwrap();
        // SAFETY: the descriptor is open.
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
        file
    };
    // What a process being started does: holds the lock briefly.
    let held = hold();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(held);
    });
    set_at(&path, &zed, &usa).unwrap();
    release.join().unwrap();
    assert_eq!(load_at(&path).unwrap().pins.len(), 1);
    // Another window that keeps it is said so, and nothing is written.
    let _held = hold();
    let before = std::fs::read(&path).unwrap();
    let error = clear_at(&path, &zed).unwrap_err();
    assert!(error.contains("Try again"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_group_only_names_make_is_suggested_even_around_a_verified_file() {
    let names = ["Zed (Europe)"];
    let games = [
        verified(1, "Game Boy", "c", "Zed (Europe)"),
        file(2, "Game Boy", "Zed (Japan)"),
    ];
    let dat = family(&names);
    let off = index_with(&games, &dat, Options::default());
    assert!(off.works.is_empty());
    let on = index_with(
        &games,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    let work = on.work(1).unwrap();
    assert_eq!(work.kind, WorkKind::Suggested);
    assert!(work.work_ref.is_none() && work.by_name() == 1);
    assert_eq!(on.systems["Game Boy"].catalogue_families, 0);
    assert_eq!(on.systems["Game Boy"].suggested_groups, 1);
    assert_eq!(shown_names(work), ["Zed (Europe)"]);
    assert!(work.reason().contains("only version verified"));
}

#[test]
fn file_lookups_stop_when_asked_or_late_and_never_give_half_an_answer() {
    use super::load::{Unfinished, check_sets};
    use std::time::{Duration, Instant};
    let sets = || ["a", "b", "c"].into_iter();
    let later = Instant::now() + Duration::from_secs(60);
    let done = std::cell::Cell::new(0);
    let look = |_: &str| done.set(done.get() + 1);
    assert_eq!(check_sets(sets(), later, &|| false, look).unwrap().len(), 3);
    done.set(0);
    let stopped = check_sets(sets(), later, &|| done.get() == 1, look);
    assert_eq!((stopped, done.get()), (Err(Unfinished::Stopped), 1));
    done.set(0);
    let late = check_sets(sets(), Instant::now(), &|| false, look);
    assert_eq!((late, done.get()), (Err(Unfinished::Late), 0));
}
