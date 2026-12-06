//! Every save here is synthetic: noise with a few values put in place.

use super::discovery::{self, Clue, Sample, Shape};
use super::store::TemplateStore;
use super::*;
use crate::save_continuity::discover::DiscoveryRoots;
use crate::save_editor::{EditError, OpenError, SaveDocument, commit};
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::fs;

const SIZE: usize = 8192;
const LIVES: usize = 0x123;
const COINS: usize = 0x200;
const FLAGS: usize = 0x300;

/// Deterministic noise, so a value is never found only because the rest of
/// the file is zero.
fn noise(seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..SIZE)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

/// A save holding `lives` (1 byte), `coins` (2 bytes, lowest first) and a
/// flag in bit 3 of one byte.
fn save(lives: u8, coins: u16, flag: bool) -> Vec<u8> {
    let mut bytes = noise(7);
    bytes[LIVES] = lives;
    bytes[COINS..COINS + 2].copy_from_slice(&coins.to_le_bytes());
    bytes[FLAGS] = (bytes[FLAGS] & !0b1000) | (u8::from(flag) << 3);
    bytes
}

fn number_field(id: &str, at: usize, size: u8, max: u64) -> TemplateField {
    TemplateField {
        id: id.into(),
        label: id.to_uppercase(),
        group: String::new(),
        at: at as u64,
        size,
        order: ByteOrder::Little,
        encoding: Encoding::Binary,
        bits: None,
        kind: Kind::Number { min: 0, max },
    }
}

fn quest() -> Template {
    let mut template = Template::new("Quest values", SIZE as u64);
    template.game = "Quest".into();
    template.fields = vec![
        number_field("lives", LIVES, 1, 99),
        number_field("coins", COINS, 2, 9999),
        TemplateField {
            bits: Some(Bits { shift: 3, count: 1 }),
            kind: Kind::Toggle,
            ..number_field("flag", FLAGS, 1, 1)
        },
    ];
    template
}

fn value(document: &SaveDocument, id: &str) -> Value {
    document
        .fields()
        .into_iter()
        .find(|field| field.id == id)
        .unwrap()
        .value
}

#[test]
fn a_template_round_trips_as_json_and_refuses_anything_else() {
    let template = quest();
    let text = template.to_json();
    assert_eq!(Template::from_json(&text).unwrap(), template);
    // Data only: an unknown key, kind or newer version is refused, not ignored.
    for (from, to) in [
        ("\"name\"", "\"script\": \"rm -rf\", \"name\""),
        ("\"toggle\"", "\"run\""),
        ("\"version\": 1", "\"version\": 3"),
        ("\"emuwiz-save-template\"", "\"other\""),
    ] {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text);
        assert!(Template::from_json(&changed).is_err(), "{to}");
    }
}

#[test]
fn a_template_that_could_misread_or_overwrite_bytes_is_refused() {
    let refused = |change: &dyn Fn(&mut Template)| {
        let mut template = quest();
        change(&mut template);
        template.check().unwrap_err().0
    };
    assert!(refused(&|t| t.fields[1].at = SIZE as u64 - 1).contains("past the end"));
    assert!(refused(&|t| t.fields[1].at = LIVES as u64).contains("overlaps"));
    assert!(refused(&|t| t.fields[0].kind = Kind::Number { min: 0, max: 256 }).contains("256"));
    assert!(refused(&|t| t.fields[0].size = 5).contains("1 to 4"));
    assert!(refused(&|t| t.fields[2].bits = Some(Bits { shift: 3, count: 2 })).contains("one bit"));
    assert!(refused(&|t| t.fields[2].bits = Some(Bits { shift: 7, count: 2 })).contains("inside"));
    assert!(refused(&|t| t.fields[1].id = "lives".into()).contains("both called"));
    assert!(refused(&|t| t.fields.clear()).contains("no values"));
    assert!(refused(&|t| t.recognise.size = 0).contains("bytes"));
    assert!(refused(&|t| t.name = " ".into()).contains("empty"));
    // Two one-bit values may share a byte; the same bit may not.
    let mut shared = quest();
    shared.fields.push(TemplateField {
        bits: Some(Bits { shift: 4, count: 1 }),
        kind: Kind::Toggle,
        ..number_field("other", FLAGS, 1, 1)
    });
    shared.check().unwrap();
    shared.fields[3].bits = Some(Bits { shift: 3, count: 1 });
    assert!(shared.check().is_err());
}

#[test]
fn only_a_change_to_what_is_read_or_written_needs_accepting_again() {
    let template = quest();
    let mut renamed = template.clone();
    renamed.name = "Renamed".into();
    renamed.fields[0].label = "Lives left".into();
    renamed.fields.reverse();
    assert_eq!(renamed.material_digest(), template.material_digest());
    let mut moved = template.clone();
    moved.fields[0].at += 1;
    assert_ne!(moved.material_digest(), template.material_digest());
    let mut widened = template.clone();
    widened.fields[0].kind = Kind::Number { min: 0, max: 255 };
    assert_ne!(widened.material_digest(), template.material_digest());
}

#[test]
fn a_template_reads_values_and_an_accepted_one_changes_only_their_bytes() {
    let original = save(3, 135, false);
    let viewer = SaveDocument::open_with_template(original.clone(), &quest(), false).unwrap();
    assert_eq!(value(&viewer, "lives"), Value::Number(3));
    assert_eq!(value(&viewer, "coins"), Value::Number(135));
    assert_eq!(value(&viewer, "flag"), Value::Toggle(false));
    assert_eq!(viewer.info().game, "User-defined template");
    assert!(!viewer.standing().can_edit && viewer.standing().text.contains("accept"));
    let mut unaccepted = viewer.clone();
    assert!(matches!(
        unaccepted.set("lives", &Value::Number(9)),
        Err(EditError::NotEditable(_))
    ));

    let mut document = SaveDocument::open_with_template(original.clone(), &quest(), true).unwrap();
    assert!(document.standing().can_edit);
    assert!(
        !document.untried(),
        "accepted once, not again for every edit"
    );
    document.set("lives", &Value::Number(42)).unwrap();
    document.set("coins", &Value::Number(4321)).unwrap();
    document.set("flag", &Value::Toggle(true)).unwrap();
    assert!(matches!(
        document.set("lives", &Value::Number(100)),
        Err(EditError::OutOfRange { max: 99, .. })
    ));
    let edited = document.finished().unwrap().to_vec();
    let changed: Vec<usize> = (0..SIZE).filter(|&i| edited[i] != original[i]).collect();
    assert_eq!(changed, vec![LIVES, COINS, COINS + 1, FLAGS]);
    assert_eq!(edited[LIVES], 42);
    assert_eq!(u16::from_le_bytes([edited[COINS], edited[COINS + 1]]), 4321);
    assert_eq!(
        edited[FLAGS],
        original[FLAGS] | 0b1000,
        "the other bits stay"
    );
    let changes = document.changes();
    assert!(
        changes
            .iter()
            .any(|c| c.label == "COINS" && c.after == "4321")
    );
    // No byte can be typed in, not even one inside a value: a raw byte
    // could pass the value's limit or flip bits of a shared flags byte the
    // value does not own, and still pass the template's checks.
    let before = document.finished().unwrap().to_vec();
    for (offset, value) in [(0x10, 1), (LIVES, 100), (FLAGS, 0xFF)] {
        assert!(
            matches!(
                document.set_byte(offset, value),
                Err(EditError::NotEditable(_))
            ),
            "byte {offset:#x} refused"
        );
    }
    assert_eq!(document.finished().unwrap(), &before[..], "nothing kept");
}

#[test]
fn a_value_outside_its_range_or_not_decimal_is_shown_but_not_edited() {
    let mut template = quest();
    template.fields.push(TemplateField {
        encoding: Encoding::Bcd,
        order: ByteOrder::Big,
        ..number_field("score", 0x400, 2, 9999)
    });
    let mut bytes = save(150, 1, false);
    bytes[0x400..0x402].copy_from_slice(&[0x12, 0x34]);
    let mut document = SaveDocument::open_with_template(bytes.clone(), &template, true).unwrap();
    let field = |document: &SaveDocument, id: &str| {
        document.fields().into_iter().find(|f| f.id == id).unwrap()
    };
    assert_eq!(field(&document, "lives").kind, FieldKind::ReadOnly);
    assert_eq!(field(&document, "score").value, Value::Number(1234));
    document.set("score", &Value::Number(9870)).unwrap();
    assert_eq!(&document.working()[0x400..0x402], &[0x98, 0x70]);
    bytes[0x400] = 0xAB;
    let document = SaveDocument::open_with_template(bytes, &template, true).unwrap();
    assert_eq!(field(&document, "score").kind, FieldKind::ReadOnly);
}

#[test]
fn templates_never_take_part_in_recognition_or_replace_a_built_in_format() {
    let bytes = save(3, 135, false);
    assert_eq!(
        SaveDocument::open(bytes.clone()).unwrap_err(),
        OpenError::Unsupported,
        "a template is used only when the person picks it"
    );
    // A save a built-in format knows keeps that format and its checks.
    let red = crate::save_editor::tests::red();
    let mut template = quest();
    template.recognise.size = red.len() as u64;
    assert!(matches!(
        SaveDocument::open_with_template(red, &template, true),
        Err(OpenError::BuiltIn(_))
    ));
    // Wrong size or missing required bytes.
    let mut short = quest();
    short.recognise.size = 4096;
    assert!(matches!(
        SaveDocument::open_with_template(bytes.clone(), &short, true),
        Err(OpenError::Template(why)) if why.contains("4096")
    ));
    let mut marked = quest();
    marked.recognise.markers = vec![Marker {
        at: 0,
        hex: "51554553".into(),
    }];
    assert!(SaveDocument::open_with_template(bytes.clone(), &marked, true).is_err());
    let mut with_marker = bytes;
    with_marker[..4].copy_from_slice(b"QUES");
    SaveDocument::open_with_template(with_marker, &marked, true).unwrap();
}

#[test]
fn discovery_finds_a_value_from_what_the_game_showed_and_narrows_with_more_copies() {
    let samples: Vec<Sample> = [(5, 300), (4, 315), (4, 320)]
        .iter()
        .enumerate()
        .map(|(i, &(lives, coins))| Sample {
            name: format!("copy {i}"),
            bytes: save(lives, coins, false),
        })
        .collect();
    // Coins: seen as 300, then 315, then "went up".
    let found = discovery::search(
        &samples,
        &[Clue::Is(300), Clue::Is(315), Clue::Increased],
        &Shape::ALL,
        50,
    )
    .unwrap();
    assert_eq!(found.total, 1, "{found:?}");
    let coins = &found.candidates[0];
    assert_eq!(
        (coins.at, coins.shape),
        (COINS, Shape::new(2, ByteOrder::Little))
    );
    assert_eq!(coins.values, vec![300, 315, 320]);
    assert_eq!(found.skipped.len(), 1, "300 does not fit in one byte");
    // Lives without a single number: went down, then stayed.
    let only_moves = discovery::search(
        &samples,
        &[Clue::Unknown, Clue::Decreased, Clue::Unchanged],
        &[Shape::new(1, ByteOrder::Little)],
        5000,
    )
    .unwrap();
    // Nothing else in these copies went down and then stayed.
    assert_eq!(
        only_moves
            .candidates
            .iter()
            .map(|c| c.at)
            .collect::<Vec<_>>(),
        vec![LIVES]
    );
    // One value seen narrows it to one place.
    let seen = discovery::search(
        &samples,
        &[Clue::Is(5), Clue::Decreased, Clue::Is(4)],
        &[Shape::new(1, ByteOrder::Little)],
        50,
    )
    .unwrap();
    assert_eq!(
        seen.candidates.iter().map(|c| c.at).collect::<Vec<_>>(),
        vec![LIVES]
    );
    // The candidate becomes a value of the template, which reads it back.
    let mut template = Template::new("Found", SIZE as u64);
    template.fields.push(coins.field("coins", "Coins"));
    let document =
        SaveDocument::open_with_template(samples[2].bytes.clone(), &template, false).unwrap();
    assert_eq!(value(&document, "coins"), Value::Number(320));
}

#[test]
fn discovery_refuses_what_it_cannot_compare_and_skips_shapes_too_small() {
    let a = Sample {
        name: "a".into(),
        bytes: save(1, 300, false),
    };
    let mut b = a.clone();
    b.bytes.truncate(100);
    assert!(
        discovery::search(
            &[a.clone(), b],
            &[Clue::Is(1), Clue::Changed],
            &Shape::ALL,
            9
        )
        .is_err()
    );
    assert!(discovery::search(std::slice::from_ref(&a), &[Clue::Is(1)], &Shape::ALL, 9).is_err());
    let c = Sample {
        name: "c".into(),
        bytes: save(1, 301, false),
    };
    assert!(
        discovery::search(
            &[a.clone(), c.clone()],
            &[Clue::Changed, Clue::Changed],
            &Shape::ALL,
            9
        )
        .is_err(),
        "the first copy has nothing to compare with"
    );
    let found =
        discovery::search(&[a, c], &[Clue::Is(300), Clue::Is(301)], &Shape::ALL, 9).unwrap();
    assert_eq!(found.skipped.len(), 1, "300 does not fit in one byte");
    assert!(found.candidates.iter().any(|c| c.at == COINS));
}

/// Copies holding `gold` as two bytes at 200 in the given order, with
/// `beside` in the two bytes a four-byte reading of the place would add.
fn gold_copies(order: ByteOrder, gold: &[u16], beside: &[u16]) -> Vec<Sample> {
    gold.iter()
        .zip(beside)
        .map(|(gold, beside)| {
            let mut bytes = vec![0x5Au8; 512];
            let (value, extra) = match order {
                ByteOrder::Little => (200, 202),
                ByteOrder::Big => (200, 198),
            };
            let put = |n: u16| match order {
                ByteOrder::Little => n.to_le_bytes(),
                ByteOrder::Big => n.to_be_bytes(),
            };
            bytes[value..value + 2].copy_from_slice(&put(*gold));
            bytes[extra..extra + 2].copy_from_slice(&put(*beside));
            Sample {
                name: gold.to_string(),
                bytes,
            }
        })
        .collect()
}

fn plain_shapes() -> Vec<Shape> {
    Shape::every()
        .into_iter()
        .filter(|shape| !shape.digits)
        .collect()
}

#[test]
fn one_place_that_fits_two_widths_recommends_the_narrower_and_asks_for_no_copy() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let gold = [0u16, 122, 403];
        let clues = gold.map(|n| Clue::Is(u64::from(n)));
        let samples = gold_copies(order, &gold, &[0, 0, 0]);
        let found = discovery::search(&samples, &clues, &plain_shapes(), 50).unwrap();
        assert_eq!(found.total, 2, "{order:?} {found:#?}");
        let (narrow, wide) = (&found.candidates[0], &found.candidates[1]);
        assert_eq!((narrow.shape.size, wide.shape.size), (2, 4));
        assert_eq!(
            (narrow.at, wide.at),
            match order {
                ByteOrder::Little => (200, 200),
                ByteOrder::Big => (200, 198),
            }
        );
        assert!(
            narrow.narrowest && narrow.wider_than.is_none(),
            "{narrow:#?}"
        );
        assert!(!wide.narrowest && wide.wider_than == Some(2), "{wide:#?}");
        // The narrower one is recommended, said to be unproven; the wider
        // one says what an edit through it could write over.
        assert_eq!(found.one_place_several_widths(), Some(narrow));
        let note = narrow.width_note().unwrap();
        assert!(
            note.contains("Recommended") && note.contains("Not proven"),
            "{note}"
        );
        assert!(note.contains("65535"), "{note}");
        let note = wide.width_note().unwrap();
        assert!(
            note.contains("write over") && note.contains("65535"),
            "{note}"
        );
        // An edit through the narrower one stays inside its two bytes.
        let field = narrow.field("gold", "Gold");
        assert_eq!((field.at, field.size), (200, 2));
        // Another copy in the same range changes nothing: asking for one
        // would be no help.
        let gold = [0u16, 122, 403, 60000];
        let clues = gold.map(|n| Clue::Is(u64::from(n)));
        let samples = gold_copies(order, &gold, &[0, 0, 0, 0]);
        let more = discovery::search(&samples, &clues, &plain_shapes(), 50).unwrap();
        assert_eq!(more.total, 2, "{order:?} {more:#?}");
        assert!(more.one_place_several_widths().is_some());
    }
}

#[test]
fn a_neighbouring_value_settles_the_width_without_asking() {
    // The bytes beside the value hold something else that is not 0: the
    // wider reading no longer shows the numbers given, and one place is left.
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let gold = [0u16, 122, 403];
        let clues = gold.map(|n| Clue::Is(u64::from(n)));
        let samples = gold_copies(order, &gold, &[7, 7, 9]);
        let found = discovery::search(&samples, &clues, &plain_shapes(), 50).unwrap();
        assert_eq!(found.total, 1, "{order:?} {found:#?}");
        let only = &found.candidates[0];
        assert_eq!((only.at, only.shape.size), (200, 2));
        assert!(!only.narrowest && only.wider_than.is_none());
        assert!(only.width_note().is_none());
        assert!(found.one_place_several_widths().is_none());
    }
}

#[test]
fn two_different_places_still_ask_for_another_copy() {
    // The same numbers at two places is not a question of width.
    let mut samples = gold_copies(ByteOrder::Little, &[5, 300], &[1, 1]);
    for (sample, gold) in samples.iter_mut().zip([5u16, 300]) {
        sample.bytes[400..402].copy_from_slice(&gold.to_le_bytes());
        sample.bytes[402] = 1;
    }
    let clues = [Clue::Is(5), Clue::Is(300)];
    let found = discovery::search(&samples, &clues, &plain_shapes(), 50).unwrap();
    assert_eq!(found.total, 2, "{found:#?}");
    assert!(found.one_place_several_widths().is_none());
    assert!(found.candidates.iter().all(|c| c.width_note().is_none()));
}

#[test]
fn discovery_offers_a_single_digit_counter_once_as_format_uncertain() {
    // 5 then 4 reads the same as plain bytes and as digits: one result,
    // marked "number format uncertain", not two.
    let with = |lives: u8| {
        let mut bytes = vec![0x5Au8; 512];
        bytes[100] = lives;
        Sample {
            name: lives.to_string(),
            bytes,
        }
    };
    let samples = [with(5), with(4)];
    let clues = [Clue::Is(5), Clue::Is(4)];
    let small = |shapes: &[Shape]| {
        shapes
            .iter()
            .copied()
            .filter(|shape| shape.size == 1)
            .collect::<Vec<_>>()
    };
    let found = discovery::search(&samples, &clues, &small(&Shape::every()), 50).unwrap();
    assert_eq!(found.total, 1, "{found:?}");
    let lives = &found.candidates[0];
    assert_eq!(
        (lives.at, lives.shape, lives.uncertain),
        (100, Shape::new(1, ByteOrder::Little), true)
    );
    assert!(lives.describe().contains("Number format uncertain"));
    // Until the format is chosen, 0 to 9 only: written the same either way.
    let unsure = lives.field("lives", "Lives");
    assert_eq!(unsure.kind, Kind::Number { min: 0, max: 9 });
    let mut template = Template::new("Lives", 512);
    template.fields.push(unsure);
    template.check().unwrap();
    let mut document =
        SaveDocument::open_with_template(samples[1].bytes.clone(), &template, true).unwrap();
    document.set("lives", &Value::Number(9)).unwrap();
    assert!(matches!(
        document.set("lives", &Value::Number(10)),
        Err(EditError::OutOfRange { max: 9, .. })
    ));
    assert_eq!(document.finished().unwrap()[100], 9);
    // Once chosen, the full range of that format, written its own way.
    let digits = lives.with_format(true).field("lives", "Lives");
    assert_eq!(
        (digits.encoding, digits.kind.clone()),
        (Encoding::Bcd, Kind::Number { min: 0, max: 99 })
    );
    let plain = lives.with_format(false).field("lives", "Lives");
    assert_eq!(
        (plain.encoding, plain.kind),
        (Encoding::Binary, Kind::Number { min: 0, max: 255 })
    );
    // Searched for digits alone, it is still found.
    let digits = discovery::search(&samples, &clues, &small(&Shape::DIGITS), 50).unwrap();
    assert_eq!(digits.total, 1, "{digits:?}");
    assert!(digits.candidates[0].shape.digits);
    assert!(!digits.candidates[0].uncertain);
}

#[test]
fn discovery_finds_a_score_kept_as_decimal_digits() {
    const SCORE: usize = 0x400;
    // 4 bytes of digits, highest first: 12345 is kept as 00 01 23 45.
    let with = |score: u32| {
        let mut bytes = save(3, 300, false);
        let digits = u32::from_str_radix(&score.to_string(), 16).unwrap();
        bytes[SCORE..SCORE + 4].copy_from_slice(&digits.to_be_bytes());
        Sample {
            name: score.to_string(),
            bytes,
        }
    };
    let samples = [with(12345), with(12350), with(12990)];
    let found = discovery::search(
        &samples,
        &[Clue::Is(12345), Clue::IncreasedBy(5), Clue::Increased],
        &Shape::every(),
        50,
    )
    .unwrap();
    assert_eq!(found.total, 1, "{found:?}");
    let score = &found.candidates[0];
    assert_eq!(
        (score.at, score.shape),
        (SCORE, Shape::digits(4, ByteOrder::Big))
    );
    assert_eq!(score.values, vec![12345, 12350, 12990]);
    // The exact amount is checked on the numbers, not the stored digits.
    let wrong = discovery::search(
        &samples,
        &[Clue::Is(12345), Clue::IncreasedBy(6), Clue::Increased],
        &Shape::DIGITS,
        50,
    )
    .unwrap();
    assert_eq!(wrong.total, 0, "{wrong:?}");
    // A half-byte above 9 is not a digit.
    assert_eq!(Shape::digits(1, ByteOrder::Little).read(&[0x4A], 0), None);
    assert_eq!(
        Shape::digits(1, ByteOrder::Little).read(&[0x42], 0),
        Some(42)
    );
    // The candidate becomes a decimal-digit value the template reads back.
    let field = score.field("score", "Score");
    assert_eq!(field.encoding, Encoding::Bcd);
    let mut template = Template::new("Found", SIZE as u64);
    template.fields.push(field);
    template.check().unwrap();
    let document =
        SaveDocument::open_with_template(samples[2].bytes.clone(), &template, false).unwrap();
    assert_eq!(value(&document, "score"), Value::Number(12990));
}

#[test]
fn the_store_keeps_templates_and_acceptances_by_layout() {
    let dir = tempfile::tempdir().unwrap();
    let store = TemplateStore::at(dir.path().join("save-templates"));
    assert!(store.list().templates.is_empty());
    let template = quest();
    assert!(!store.accepted(&template));
    let stored = store.save(&template, None).unwrap();
    assert_eq!(stored.key, "quest-values");
    let second = store.save(&template, None).unwrap();
    assert_eq!(second.key, "quest-values-2", "never overwrites another");
    let mut renamed = template.clone();
    renamed.fields[0].label = "Lives left".into();
    store.save(&renamed, Some(&stored.key)).unwrap();
    store.accept(&template).unwrap();
    assert!(store.accepted(&renamed), "a new label is not a new layout");
    let mut moved = template.clone();
    moved.fields[0].at += 1;
    assert!(!store.accepted(&moved));
    // A broken file is reported, not used; a link is not followed.
    fs::write(store.dir().join("broken.json"), "{}").unwrap();
    std::os::unix::fs::symlink(&stored.path, store.dir().join("linked.json")).unwrap();
    let listing = store.list();
    assert_eq!(listing.templates.len(), 2);
    assert_eq!(listing.problems.len(), 2, "{:?}", listing.problems);
    assert_eq!(store.fitting(&save(1, 2, false)).len(), 2);
    assert!(store.fitting(&[0; 10]).is_empty());
    assert!(store.save(&template, Some("../escape")).is_err());
}

struct Closed;

impl QuiescenceProvider for Closed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

#[test]
fn a_saves_game_key_comes_from_its_existing_identity_never_its_name_alone() {
    use crate::save_continuity::model::{AssociationStrength, SaveIdentity};
    let mut identity = SaveIdentity::none("test");
    assert_eq!(commit::game_key(&identity), None);
    identity.strength = AssociationStrength::NameOnly;
    assert_eq!(commit::game_key(&identity), None, "a name is only a hint");
    identity.strength = AssociationStrength::ContentProven;
    identity.product_code = Some("SLUS-20827".into());
    assert_eq!(
        commit::game_key(&identity).as_deref(),
        Some("product code SLUS-20827")
    );
}

#[test]
fn a_template_edit_is_replaced_with_backup_and_undone_like_any_other() {
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let path = saves.join("Quest.srm");
    let original = save(3, 135, false);
    fs::write(&path, &original).unwrap();
    let data = home.path().join("emuwiz");
    let dirs = commit::Dirs {
        staging: data.join("staging"),
        backups: data.join("backups"),
        receipts: data.join("receipts"),
    };
    let roots = DiscoveryRoots::under_home(home.path());
    assert!(
        commit::find(&roots).saves.is_empty(),
        "no built-in format knows it"
    );
    // RetroArch's history ties Quest.srm to one game file, and Other.srm (a
    // different game, the same size) to another.
    let other = saves.join("Other.srm");
    fs::write(&other, &original).unwrap();
    let item = |path: &str| {
        format!(
            r#"{{"path":"{path}","label":"","core_path":"/cores/x_libretro.so","core_name":"X","crc32":"","db_name":""}}"#
        )
    };
    let history = home.path().join(".config/retroarch/content_history.lpl");
    fs::write(
        home.path().join(".config/retroarch/retroarch.cfg"),
        format!("content_history_path = \"{}\"\n", history.display()),
    )
    .unwrap();
    fs::write(
        &history,
        format!(
            r#"{{"version":"1.5","items":[{},{}]}}"#,
            item("/roms/quest/Quest.gb"),
            item("/roms/other/Other.gb")
        ),
    )
    .unwrap();
    let store = TemplateStore::at(data.join("save-templates"));
    let unlinked = store.save(&quest(), None).unwrap();
    store.accept(&unlinked.template).unwrap();
    // Fitting the size is not enough: listed, but no template is chosen.
    let found = commit::find_with(&roots, &store.list().templates);
    assert_eq!(found.saves.len(), 2);
    for save in &found.saves {
        assert_eq!(save.template, None, "{save:?}");
        assert!(
            save.game.starts_with("Not linked to a template"),
            "{save:?}"
        );
    }
    let quest_key = found.saves.iter().find(|s| s.path == path).unwrap();
    assert_eq!(quest_key.game_key.as_deref(), Some("game file Quest.gb"));
    // Linked to Quest's game file, it is offered for Quest only.
    let mut linked = unlinked.template.clone();
    linked.recognise.games.push("game file Quest.gb".into());
    let stored = store.save(&linked, Some(&unlinked.key)).unwrap();
    assert!(
        store.accepted(&stored.template),
        "linking a game changes no byte it reads or writes: not asked again"
    );
    let found = commit::find_with(&roots, &store.list().templates);
    let offered = |p: &std::path::Path| found.saves.iter().find(|s| s.path == p).unwrap().clone();
    assert_eq!(
        offered(&path).template.as_deref(),
        Some(stored.key.as_str())
    );
    assert_eq!(offered(&path).game, "Quest (user template)");
    assert_eq!(
        offered(&other).template,
        None,
        "another game of the same size"
    );
    fs::remove_file(&other).unwrap();
    let found = commit::find_with(&roots, &store.list().templates);

    let mut opened = commit::read_with_template(&path, &stored.template, true).unwrap();
    opened.document.set("lives", &Value::Number(42)).unwrap();
    let prepared = commit::prepare(&opened, &found, &dirs, &Closed).unwrap();
    assert!(!prepared.needs_acceptance() && prepared.refusals().is_empty());
    assert_eq!(
        fs::read(&path).unwrap(),
        original,
        "a preview writes nothing"
    );
    commit::apply(&prepared, &dirs, 1000, &Closed).unwrap();
    let written = fs::read(&path).unwrap();
    assert_eq!(written[LIVES], 42);
    let receipt = commit::undoable(&path, &dirs).unwrap();
    commit::undo(&receipt, &Closed).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn a_template_remembered_for_one_unidentified_save_stays_with_that_file_only() {
    use std::path::Path;
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    // No play history: EmuWiz cannot tell which game either save is.
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let mine = saves.join("Mine.srm");
    let other = saves.join("Other.srm");
    fs::write(&mine, save(3, 135, false)).unwrap();
    fs::write(&other, save(3, 135, false)).unwrap();
    let roots = DiscoveryRoots::under_home(home.path());
    let store = TemplateStore::at(home.path().join("emuwiz/save-templates"));
    let stored = store.save(&quest(), None).unwrap();
    let keep = |context: &super::store::SaveContext| super::store::Remembered {
        template: stored.key.clone(),
        context: context.clone(),
    };
    assert!(
        store
            .remember(
                Path::new("relative.srm"),
                &keep(&super::store::SaveContext::default())
            )
            .is_err()
    );

    let listed = |store: &TemplateStore| commit::find_listed(&roots, &store.list());
    let entry = |found: &commit::Found, path: &Path| {
        found.saves.iter().find(|s| s.path == path).unwrap().clone()
    };
    let found = listed(&store);
    assert_eq!(entry(&found, &mine).game_key, None, "unidentified");
    assert_eq!(entry(&found, &mine).template, None, "asked, not assumed");

    // Kept with what discovery knows about the file.
    let context = entry(&found, &mine).context;
    assert_eq!(context.emulator, "RetroArch");
    assert_eq!(context.size, SIZE as u64);
    assert_eq!(context.game, None);
    store.remember(&mine, &keep(&context)).unwrap();
    assert_eq!(store.remembered(&mine), Some(keep(&context)));
    assert!(
        store.list().problems.is_empty(),
        "the record is not a template"
    );
    let found = listed(&store);
    let kept = entry(&found, &mine);
    assert_eq!(kept.template.as_deref(), Some(stored.key.as_str()));
    assert!(
        kept.game.contains("remembered for this save, not verified"),
        "{kept:?}"
    );
    assert_eq!(kept.note, None);
    assert_eq!(entry(&found, &other).template, None, "never another file");

    // The save's contents change as it is played: still remembered.
    fs::write(&mine, save(7, 999, true)).unwrap();
    let found = listed(&store);
    assert_eq!(
        entry(&found, &mine).template.as_deref(),
        Some(stored.key.as_str())
    );

    // Known context no longer matches (kept by another profile): asked
    // again, saying why; the contents changing alone never did that.
    let elsewhere = super::store::SaveContext {
        profile: "flatpak".into(),
        ..context.clone()
    };
    store.remember(&mine, &keep(&elsewhere)).unwrap();
    let found = listed(&store);
    let moved = entry(&found, &mine);
    assert_eq!(moved.template, None);
    let note = moved.note.clone().unwrap();
    assert!(note.contains("now kept by RetroArch (native)"), "{note}");
    store.remember(&mine, &keep(&context)).unwrap();

    // The save's size changed: no template fits, still listed with why.
    // (Not uniform bytes: a blank file is no save and is not listed.)
    fs::write(&mine, &noise(3)[..4000]).unwrap();
    let found = listed(&store);
    let note = entry(&found, &mine).note.unwrap();
    assert!(note.contains("now 4000 bytes, not 8192"), "{note}");
    fs::write(&mine, save(7, 999, true)).unwrap();

    // The template no longer fits the save: asked again.
    let mut resized = stored.template.clone();
    resized.recognise.size = 4096;
    let mut field = resized.fields[0].clone();
    field.at = 0;
    resized.fields = vec![field];
    store.save(&resized, Some(&stored.key)).unwrap();
    let mut another = quest();
    another.name = "Another".into();
    store.save(&another, None).unwrap();
    let found = listed(&store);
    let lapsed = entry(&found, &mine);
    assert_eq!(lapsed.template, None);
    assert!(lapsed.game.contains("no longer matches"), "{lapsed:?}");
    let note = lapsed.note.unwrap();
    assert!(note.contains("“Quest values” no longer fits it"), "{note}");

    store.forget(&mine).unwrap();
    assert_eq!(store.remembered(&mine), None);
}

/// The quest save with a 16-bit sum of bytes 0..8190 kept, lowest byte
/// first, in its last two bytes.
fn summed(mut bytes: Vec<u8>) -> Vec<u8> {
    quest_sum().put(&mut bytes);
    bytes
}

fn quest_sum() -> checksum::TemplateChecksum {
    checksum::TemplateChecksum {
        name: "Main".into(),
        at: (SIZE - 2) as u64,
        start: 0,
        end: (SIZE - 2) as u64,
        gap: None,
        algorithm: checksum::Algorithm::Sum16,
        order: ByteOrder::Little,
        finish: checksum::Finish::None,
        repeat: None,
    }
}

fn quest_with_sum() -> Template {
    let mut template = quest();
    template.version = 2;
    template.checksums = vec![quest_sum()];
    template
}

#[test]
fn checksum_algorithms_match_published_check_values() {
    use checksum::Algorithm;
    let text = b"123456789";
    // The catalogue's published check values.
    assert_eq!(Algorithm::Crc16Ccitt.of(text, ByteOrder::Little), 0x29B1);
    assert_eq!(Algorithm::Crc16Arc.of(text, ByteOrder::Little), 0xBB3D);
    assert_eq!(Algorithm::Crc16Xmodem.of(text, ByteOrder::Big), 0x31C3);
    assert_eq!(Algorithm::Crc32.of(text, ByteOrder::Little), 0xCBF4_3926);
    let bytes = [0x01, 0x02, 0x03, 0x04, 0xFF, 0xFF];
    assert_eq!(Algorithm::Sum8.of(&bytes, ByteOrder::Little), 0x08);
    assert_eq!(Algorithm::Sum16.of(&bytes, ByteOrder::Little), 0x0208);
    assert_eq!(
        Algorithm::Words16.of(&bytes, ByteOrder::Little),
        (0x0201 + 0x0403 + 0xFFFF) & 0xFFFF
    );
    assert_eq!(
        Algorithm::Words16.of(&bytes, ByteOrder::Big),
        (0x0102 + 0x0304 + 0xFFFF) & 0xFFFF
    );
    assert_eq!(
        Algorithm::AddXor32.of(&bytes, ByteOrder::Big),
        ((0x0102 + 0x0304 + 0xFFFF) & 0xFFFF) << 16 | (0x0102 ^ 0x0304 ^ 0xFFFF)
    );
    assert_eq!(
        Algorithm::Words32.of(&bytes[..4], ByteOrder::Big),
        0x0102_0304
    );
}

#[test]
fn a_template_checksum_is_recomputed_on_edit_and_described_without_hexadecimal() {
    let template = quest_with_sum();
    template.check().unwrap();
    assert!(template.to_json().contains("\"checksums\""));
    assert_eq!(Template::from_json(&template.to_json()).unwrap(), template);
    let description = template.checksums[0].describe();
    assert!(
        description.contains("16-bit sum of the bytes, covering bytes 0 to 8189"),
        "{description}"
    );
    assert!(!description.contains("0x"), "{description}");

    let original = summed(save(3, 135, false));
    let mut document = SaveDocument::open_with_template(original.clone(), &template, true).unwrap();
    assert!(document.standing().can_edit, "{}", document.standing().text);
    assert!(document.checksums().iter().all(|sum| sum.ok()));
    document.set("lives", &Value::Number(42)).unwrap();
    let edited = document.finished().unwrap().to_vec();
    assert_eq!(
        edited,
        summed(save(42, 135, false)),
        "value and checksum only"
    );
    let changed: Vec<usize> = (0..SIZE).filter(|&i| edited[i] != original[i]).collect();
    assert!(
        changed.iter().all(|&i| i == LIVES || i >= SIZE - 2),
        "{changed:?}"
    );
}

#[test]
fn a_template_whose_checksum_does_not_match_the_save_never_writes() {
    let template = quest_with_sum();
    // The game keeps no such sum here: the description is wrong for it.
    let mut wrong = summed(save(3, 135, false));
    wrong[SIZE - 1] ^= 1;
    assert!(!quest_sum().ok(&wrong));
    let mut document = SaveDocument::open_with_template(wrong.clone(), &template, true).unwrap();
    let standing = document.standing();
    assert!(!standing.can_edit);
    assert!(standing.text.contains("“Main”"), "{}", standing.text);
    assert!(document.set("lives", &Value::Number(9)).is_err());
    assert!(
        !document.is_changed(),
        "nothing written by a wrong description"
    );
}

#[test]
fn checksums_are_material_need_version_2_and_cannot_overlap_values() {
    let plain = quest();
    let with = quest_with_sum();
    assert_ne!(plain.material_digest(), with.material_digest());
    let mut renamed = with.clone();
    renamed.checksums[0].name = "Other".into();
    assert_eq!(renamed.material_digest(), with.material_digest());
    let mut old = with.clone();
    old.version = 1;
    assert!(
        old.check().is_err(),
        "a version 1 template has no checksums"
    );
    let mut over = with.clone();
    over.checksums[0].at = LIVES as u64;
    over.checksums[0].start = (LIVES + 2) as u64;
    assert!(over.check().is_err(), "a checksum on a value");
    let mut covers = with.clone();
    covers.checksums[0].end = SIZE as u64;
    assert!(covers.check().is_err(), "covers itself without a gap");
    covers.checksums[0].gap = Some(checksum::Span {
        start: (SIZE - 2) as u64,
        end: SIZE as u64,
    });
    covers.check().unwrap();
    let mut words = with;
    words.checksums[0].algorithm = checksum::Algorithm::Words32;
    words.checksums[0].at = (SIZE - 4) as u64;
    words.checksums[0].end = (SIZE - 6) as u64;
    assert!(words.check().is_err(), "not a whole number of words");
}

#[test]
fn a_stopped_checksum_search_answers_stopped_and_never_a_partial_list() {
    let copies: Vec<Vec<u8>> = [(3u8, 135u16), (2, 400), (7, 9)]
        .into_iter()
        .map(|(lives, coins)| summed(save(lives, coins, false)))
        .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let stop = std::sync::atomic::AtomicBool::new(true);
    assert_eq!(
        checksum::find_until(&views, &stop).unwrap_err(),
        checksum::FIND_STOPPED
    );
    let go = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(
        checksum::find_until(&views, &go).unwrap().found.len(),
        checksum::find(&views).unwrap().found.len()
    );
}

#[test]
fn the_checksum_finder_finds_sums_and_crcs_in_a_persons_copies() {
    let copies: Vec<Vec<u8>> = [(3u8, 135u16), (2, 400), (7, 9)]
        .into_iter()
        .map(|(lives, coins)| summed(save(lives, coins, false)))
        .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let found = checksum::find(&views).unwrap().found;
    assert!(
        found.iter().any(|f| !f.weak
            && !f.ambiguous
            && f.checksum.at == (SIZE - 2) as u64
            && f.checksum.algorithm == checksum::Algorithm::Sum16
            && f.checksum.start == 0
            && f.checksum.end == (SIZE - 2) as u64),
        "{found:?}"
    );
    assert!(found.iter().all(|f| {
        views
            .iter()
            .all(|copy| f.checksum.in_use(copy).iter().all(|s| s.ok(copy)))
    }));

    // A CRC-32 of everything after it, kept highest byte first at the start.
    let crc = checksum::TemplateChecksum {
        name: "Header".into(),
        at: 0,
        start: 4,
        end: SIZE as u64,
        gap: None,
        algorithm: checksum::Algorithm::Crc32,
        order: ByteOrder::Big,
        finish: checksum::Finish::None,
        repeat: None,
    };
    let crcs: Vec<Vec<u8>> = [1u8, 2]
        .into_iter()
        .map(|lives| {
            let mut bytes = save(lives, 135, false);
            crc.put(&mut bytes);
            bytes
        })
        .collect();
    let views: Vec<&[u8]> = crcs.iter().map(Vec::as_slice).collect();
    let found = checksum::find(&views).unwrap().found;
    assert!(
        found
            .iter()
            .any(|f| f.checksum == TemplateChecksumNamed::named(&crc)),
        "{found:?}"
    );

    assert!(
        checksum::find(&views[..1]).is_err(),
        "one copy proves nothing"
    );
    let blank = [vec![0u8; 64], vec![0u8; 64]];
    let views: Vec<&[u8]> = blank.iter().map(Vec::as_slice).collect();
    assert!(
        checksum::find(&views).unwrap().found.is_empty(),
        "nothing changes, nothing found"
    );
}

/// The finder names what it finds "Checksum".
struct TemplateChecksumNamed;
impl TemplateChecksumNamed {
    fn named(sum: &checksum::TemplateChecksum) -> checksum::TemplateChecksum {
        checksum::TemplateChecksum {
            name: "Checksum".into(),
            ..sum.clone()
        }
    }
}

#[test]
fn templates_are_shared_as_files_never_overwriting_and_never_accepted_for_the_person() {
    let home = tempfile::tempdir().unwrap();
    let mine = TemplateStore::at(home.path().join("mine"));
    let theirs = TemplateStore::at(home.path().join("theirs"));
    let mut template = quest_with_sum();
    template.recognise.games = vec!["product code QST-01".into()];
    let stored = mine.save(&template, None).unwrap();
    mine.accept(&template).unwrap();

    let shared = home.path().join("shared.json");
    mine.export(&stored, &shared).unwrap();
    let why = mine.export(&stored, &shared).unwrap_err();
    assert!(why.0.contains("already exists"), "{why}");
    assert_eq!(
        Template::from_json(&fs::read_to_string(&shared).unwrap()).unwrap(),
        template
    );

    // Someone else imports it: same template, not accepted for them.
    let imported = theirs.import(&shared).unwrap();
    assert_eq!(imported.template, template);
    assert!(!theirs.accepted(&imported.template));
    // Imported again: kept beside, never replacing the first.
    let again = theirs.import(&shared).unwrap();
    assert_ne!(again.key, imported.key);
    assert_eq!(theirs.list().templates.len(), 2);

    // A file that is not a valid template, or a link to one, is refused.
    fs::write(home.path().join("bad.json"), "{\"script\": 1}").unwrap();
    assert!(theirs.import(&home.path().join("bad.json")).is_err());
    std::os::unix::fs::symlink(&shared, home.path().join("link.json")).unwrap();
    assert!(theirs.import(&home.path().join("link.json")).is_err());
    assert_eq!(theirs.list().templates.len(), 2);

    // Unlinking a game keeps the person's acceptance: it reads and writes
    // the same bytes.
    let unlinked = mine.unlink(&stored, "product code QST-01").unwrap();
    assert_eq!(unlinked.key, stored.key);
    assert!(unlinked.template.recognise.games.is_empty());
    assert!(mine.accepted(&unlinked.template));
}

/// A save of three slots, each with a 16-bit sum of 2-byte words over the
/// slot after it and a marker the game writes when a slot is used, like the
/// Oracle games. An unused slot holds leftover bytes (no marker, wrong sum).
const SLOT_BASE: usize = 0x10;
const SLOT_STRIDE: usize = 0x550;
// Made up: a real game's marker would make a built-in format claim the file.
const SLOT_MARK: &[u8] = b"QSAVE-07";

fn slot_rule() -> checksum::TemplateChecksum {
    checksum::TemplateChecksum {
        name: "Checksum".into(),
        at: SLOT_BASE as u64,
        start: (SLOT_BASE + 2) as u64,
        end: (SLOT_BASE + SLOT_STRIDE) as u64,
        gap: None,
        algorithm: checksum::Algorithm::Words16,
        order: ByteOrder::Little,
        finish: checksum::Finish::None,
        repeat: None,
    }
}

/// `used[i]` = Some(level) writes slot i in use with that level.
fn slotted(used: [Option<u8>; 3]) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x2000];
    for (index, level) in used.into_iter().enumerate() {
        let base = SLOT_BASE + index * SLOT_STRIDE;
        let fill = noise(100 + index as u32);
        bytes[base..base + SLOT_STRIDE].copy_from_slice(&fill[..SLOT_STRIDE]);
        if let Some(level) = level {
            bytes[base + 2..base + 2 + SLOT_MARK.len()].copy_from_slice(SLOT_MARK);
            bytes[base + 0x40] = level;
            let mut rule = slot_rule();
            rule.at += (index * SLOT_STRIDE) as u64;
            rule.start += (index * SLOT_STRIDE) as u64;
            rule.end += (index * SLOT_STRIDE) as u64;
            rule.put(&mut bytes);
        }
    }
    bytes
}

#[test]
fn per_slot_checksums_are_found_as_one_rule_with_the_slots_marker() {
    // Slot 3 is in use only in the last copy (made, then erased, say).
    let copies = [
        slotted([Some(1), Some(5), None]),
        slotted([Some(2), Some(5), None]),
        slotted([Some(3), Some(6), Some(9)]),
    ];
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let rule = findings
        .found
        .iter()
        .find(|f| f.checksum.repeat.is_some())
        .unwrap_or_else(|| panic!("{findings:?}"));
    assert!(
        !rule.ambiguous && !rule.weak && rule.uncertain.is_none(),
        "{rule:?}"
    );
    let checksum = &rule.checksum;
    assert_eq!(
        (checksum.at, checksum.start, checksum.end),
        (0x10, 0x12, 0x560),
        "{checksum:?}"
    );
    assert_eq!(checksum.algorithm, checksum::Algorithm::Words16);
    let repeat = checksum.repeat.as_ref().unwrap();
    assert_eq!((repeat.count, repeat.stride), (3, SLOT_STRIDE as u64));
    let marker = repeat
        .marker
        .as_ref()
        .expect("the unused slot is told apart");
    assert_eq!(marker.at, 0x12);
    assert!(marker.hex.starts_with("5153415645"), "{marker:?}");
    assert!(checksum.summary().contains("each of 3 save slots"));

    // As a template: an edit in slot 1 fixes slot 1's checksum only; slot 2
    // and the unused slot 3 stay byte for byte.
    let mut template = Template::new("Slots", 0x2000);
    template.version = 2;
    template.fields = vec![number_field("level", SLOT_BASE + 0x40, 1, 99)];
    template.checksums = vec![checksum::TemplateChecksum {
        name: "Slot".into(),
        ..checksum.clone()
    }];
    template.check().unwrap();
    let original = copies[1].clone();
    let mut document = SaveDocument::open_with_template(original.clone(), &template, true).unwrap();
    assert!(document.standing().can_edit, "{}", document.standing().text);
    assert_eq!(document.checksums().len(), 2, "slots in use only");
    document.set("level", &Value::Number(42)).unwrap();
    let edited = document.finished().unwrap().to_vec();
    assert_eq!(edited, slotted([Some(42), Some(5), None]));
    let first_slot = SLOT_BASE..SLOT_BASE + SLOT_STRIDE;
    assert!(
        (0..edited.len())
            .filter(|i| !first_slot.contains(i))
            .all(|i| edited[i] == original[i]),
        "other slots untouched"
    );
    assert!(slot_rule().ok(&edited));
}

#[test]
fn a_checksum_whose_range_edge_lies_in_blank_bytes_says_so() {
    // A 16-bit sum of the bytes before it, after blank padding: where the
    // range starts cannot be told, and the finder says so.
    let make = |value: u8| {
        let mut bytes = vec![0u8; 256];
        bytes[64..120].copy_from_slice(&noise(9)[..56]);
        bytes[70] = value;
        let sum: u16 = bytes[..128].iter().map(|b| u16::from(*b)).sum();
        bytes[128..130].copy_from_slice(&sum.to_le_bytes());
        bytes
    };
    let copies = [make(1), make(2), make(3)];
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let found = checksum::find(&views).unwrap().found;
    let sum = found
        .iter()
        .find(|f| f.checksum.at == 128 && f.checksum.algorithm == checksum::Algorithm::Sum16)
        .unwrap_or_else(|| panic!("{found:?}"));
    assert_eq!(sum.checksum.start, 0, "widest range");
    assert_eq!(sum.uncertain, Some(checksum::Span { start: 0, end: 64 }));
}

#[test]
fn a_repeated_checksum_with_an_unused_slot_round_trips_and_its_slots_are_checked() {
    let mut rule = slot_rule();
    rule.repeat = Some(checksum::Repeat {
        count: 3,
        stride: SLOT_STRIDE as u64,
        marker: Some(Marker {
            at: 0x12,
            hex: "5153415645".into(),
        }),
    });
    rule.check(0x2000).unwrap();
    let save = slotted([Some(1), None, Some(4)]);
    let names: Vec<String> = rule.in_use(&save).into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["Checksum, slot 1", "Checksum, slot 3"]);
    assert!(rule.in_use(&save).iter().all(|slot| slot.ok(&save)));
    let mut overlapping = rule.clone();
    overlapping.repeat.as_mut().unwrap().stride = 0x100;
    assert!(overlapping.check(0x2000).is_err(), "slots may not overlap");
    let mut huge = rule.clone();
    huge.repeat.as_mut().unwrap().stride = u64::MAX / 2;
    assert!(
        huge.check(0x2000).is_err(),
        "a slot past u64 is refused, not wrapped"
    );
    let mut past_end = rule;
    past_end.repeat.as_mut().unwrap().count = 7;
    assert!(past_end.check(0x2000).is_err());
}

#[test]
fn slots_no_copy_shows_in_use_are_not_counted() {
    // The unused third slot holds leftover bytes in every copy: nothing
    // shows it is a slot, so the rule covers the two slots in use.
    let copies = [
        slotted([Some(1), Some(5), None]),
        slotted([Some(2), Some(6), None]),
    ];
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let repeat = findings
        .found
        .iter()
        .find_map(|f| f.checksum.repeat.clone())
        .unwrap_or_else(|| panic!("{findings:?}"));
    assert_eq!(repeat.count, 2, "{repeat:?}");
}

/// Real copies of one save, made by the game in a scratch profile, checked
/// against EmuWiz's verified built-in format for the same game: the found
/// rule must match every copy, and an edit fixed up by it must be one the
/// built-in format accepts, with every other slot unchanged. Not run by
/// default: no game data is kept in the repository.
#[test]
#[ignore = "needs EMUWIZ_REAL_SAVE_COPIES: a folder of copies of one real multi-slot save"]
fn real_multi_slot_save_copies_validate_against_the_built_in_format() {
    let dir = std::env::var_os("EMUWIZ_REAL_SAVE_COPIES").expect("EMUWIZ_REAL_SAVE_COPIES");
    let mut paths: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let copies: Vec<Vec<u8>> = paths.iter().map(|path| fs::read(path).unwrap()).collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    for copy in &views {
        let built_in = SaveDocument::open(copy.to_vec()).expect("a save the built-in format reads");
        assert!(built_in.checksums().iter().all(|sum| sum.ok()));
    }
    let findings = checksum::find(&views).unwrap();
    for f in &findings.found {
        eprintln!(
            "found: {} | ambiguous {} weak {} uncertain {:?} | {}",
            f.checksum.summary(),
            f.ambiguous,
            f.weak,
            f.uncertain,
            f.checksum.describe()
        );
    }
    for limit in &findings.limits {
        eprintln!("limit: {limit}");
    }
    let rule = findings
        .found
        .iter()
        .filter(|f| !f.ambiguous && f.checksum.repeat.is_some())
        .max_by_key(|f| f.checksum.repeat.as_ref().unwrap().count)
        .expect("a repeated rule")
        .checksum
        .clone();
    for copy in &views {
        assert!(rule.in_use(copy).iter().all(|slot| slot.ok(copy)));
    }
    // An edit inside the first slot in use, fixed up by the found rule.
    let original = copies.last().unwrap().clone();
    let slot = rule.in_use(&original)[0].clone();
    let at = (slot.start as usize + slot.end as usize) / 2;
    let mut edited = original.clone();
    edited[at] = edited[at].wrapping_add(1);
    for slot in rule.in_use(&original) {
        slot.put(&mut edited);
    }
    let built_in = SaveDocument::open(edited.clone()).expect("still the same game's save");
    assert!(
        built_in.checksums().iter().all(|sum| sum.ok()),
        "the built-in format accepts the edit: {:?}",
        built_in.checksums()
    );
    let changed: Vec<usize> = (0..edited.len())
        .filter(|&i| edited[i] != original[i])
        .collect();
    let span = slot.start.min(slot.at) as usize..slot.end as usize;
    assert!(
        changed.iter().all(|i| span.contains(i)),
        "only the edited slot: {changed:?}"
    );
    eprintln!("edit at {at} changed {changed:?}; built-in checksums all correct");

    // For trying in the game: file 1 renamed, fixed up by the found rule.
    if let Some(out) = std::env::var_os("EMUWIZ_REAL_SAVE_OUT") {
        let name = slot.at as usize + 0x52;
        assert_eq!(&original[name..name + 3], b"AAA", "file 1's name");
        let mut renamed = original.clone();
        renamed[name..name + 3].copy_from_slice(b"ZED");
        for slot in rule.in_use(&original) {
            slot.put(&mut renamed);
        }
        let built_in = SaveDocument::open(renamed.clone()).expect("the same game's save");
        assert!(built_in.checksums().iter().all(|sum| sum.ok()));
        let changed: Vec<usize> = (0..renamed.len())
            .filter(|&i| renamed[i] != original[i])
            .collect();
        assert!(changed.iter().all(|i| span.contains(i)), "{changed:?}");
        fs::write(&out, &renamed).unwrap();
        eprintln!("renamed copy written; changed {changed:?}");
    }
}

#[test]
fn a_slot_still_empty_in_the_first_copy_is_found_once_it_is_used() {
    // As in the real Oracle saves: an unused slot is all zero, and a later
    // copy has it in use.
    let blank_second = {
        let mut bytes = slotted([Some(1), None, None]);
        let base = SLOT_BASE + SLOT_STRIDE;
        bytes[base..base + 2 * SLOT_STRIDE].fill(0);
        bytes
    };
    let mut blank_third = slotted([Some(1), Some(5), None]);
    let base = SLOT_BASE + 2 * SLOT_STRIDE;
    blank_third[base..base + SLOT_STRIDE].fill(0);
    let copies = [
        blank_second,
        blank_third,
        slotted([Some(1), Some(5), Some(7)]),
    ];
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let rule = findings
        .found
        .iter()
        .find(|f| f.checksum.repeat.is_some())
        .unwrap_or_else(|| panic!("{findings:?}"));
    let repeat = rule.checksum.repeat.as_ref().unwrap();
    assert_eq!(
        (
            rule.checksum.at,
            rule.checksum.end,
            repeat.count,
            repeat.stride
        ),
        (0x10, 0x560, 3, SLOT_STRIDE as u64),
        "{rule:?}"
    );
}

/// Three slots of a made-up game protected by `rule` (positions in slot
/// one), `stride` apart, from 0x40. An unused slot holds `filler` bytes (or
/// leftover noise when None) and no marker.
fn designed(
    rule: &checksum::TemplateChecksum,
    stride: usize,
    used: [Option<u8>; 3],
    filler: Option<u8>,
) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x2000];
    for (index, level) in used.into_iter().enumerate() {
        let by = index * stride;
        let base = 0x40 + by;
        match (level, filler) {
            (None, Some(byte)) => bytes[base..base + stride].fill(byte),
            _ => {
                let fill = noise(300 + index as u32);
                bytes[base..base + stride].copy_from_slice(&fill[..stride]);
            }
        }
        if let Some(level) = level {
            bytes[base + 0x30..base + 0x30 + SLOT_MARK.len()].copy_from_slice(SLOT_MARK);
            bytes[base + 0x60] = level;
            bytes[base + 0x61] = level.wrapping_mul(7);
            let mut slot = rule.clone();
            slot.at += by as u64;
            slot.start += by as u64;
            slot.end += by as u64;
            slot.put(&mut bytes);
        }
    }
    bytes
}

fn design(
    algorithm: checksum::Algorithm,
    order: ByteOrder,
    finish: checksum::Finish,
    at: u64,
    covered: std::ops::Range<u64>,
) -> checksum::TemplateChecksum {
    checksum::TemplateChecksum {
        name: "Checksum".into(),
        at,
        start: covered.start,
        end: covered.end,
        gap: None,
        algorithm,
        order,
        finish,
        repeat: None,
    }
}

#[test]
fn checksum_variants_match_published_check_values() {
    use checksum::Algorithm;
    let text = b"123456789";
    assert_eq!(Algorithm::Crc16Kermit.of(text, ByteOrder::Little), 0x2189);
    assert_eq!(Algorithm::Crc16X25.of(text, ByteOrder::Little), 0x906E);
    assert_eq!(Algorithm::Crc16Modbus.of(text, ByteOrder::Little), 0x4B37);
    assert_eq!(Algorithm::Crc16Umts.of(text, ByteOrder::Little), 0xFEE8);
    assert_eq!(
        Algorithm::Crc32Bzip2.of(text, ByteOrder::Little),
        0xFC89_1918
    );
    assert_eq!(Algorithm::Crc32c.of(text, ByteOrder::Little), 0xE306_9283);
    let bytes = [0x01, 0x02, 0x03, 0x04, 0xFF, 0xFF];
    assert_eq!(Algorithm::Xor8.of(&bytes, ByteOrder::Little), 0x04);
    assert_eq!(
        Algorithm::Xor16.of(&bytes, ByteOrder::Big),
        0x0102 ^ 0x0304 ^ 0xFFFF
    );
    assert_eq!(Algorithm::Sum32.of(&bytes, ByteOrder::Little), 0x0208);
}

/// Designs real games use whose constant is their own (documented for
/// Super Mario World, A Link to the Past, Dragon Warrior Monsters, Illusion
/// of Gaia and others) and CRCs of any start value: each is found from three
/// copies as one rule for every slot, named when it is a catalogue variant.
#[test]
fn checksums_with_a_constant_of_the_games_own_are_found_per_slot() {
    use checksum::{Algorithm, Finish};
    let stride = 0x200usize;
    let cases: Vec<(&str, checksum::TemplateChecksum, Option<u8>)> = vec![
        (
            "sum that must reach 0x5A5A, checksum after the slot data",
            design(
                Algorithm::Sum16,
                ByteOrder::Little,
                Finish::Total(0x5A5A),
                0x40 + 0x1FE,
                0x40..0x40 + 0x1FE,
            ),
            None,
        ),
        (
            "sum started from 0x4638, checksum first, unused slots blank",
            design(
                Algorithm::Sum16,
                ByteOrder::Little,
                Finish::Offset(0x4638),
                0x40,
                0x42..0x40 + 0x200,
            ),
            Some(0xFF),
        ),
        (
            "word sum started from 0x3652, highest byte first, in a header",
            design(
                Algorithm::Words16,
                ByteOrder::Big,
                Finish::Offset(0x3652),
                0x40,
                0x48..0x40 + 0x200,
            ),
            Some(0),
        ),
        (
            "exclusive-or of words started from a value",
            design(
                Algorithm::Xor16,
                ByteOrder::Little,
                Finish::Xor(0x3652),
                0x40 + 0x1FE,
                0x40..0x40 + 0x1FE,
            ),
            None,
        ),
        (
            "CRC-16/X-25 per slot",
            design(
                Algorithm::Crc16X25,
                ByteOrder::Little,
                Finish::None,
                0x40 + 0x1FE,
                0x40..0x40 + 0x1FE,
            ),
            None,
        ),
        (
            "CRC-32 with a start value of the game's own",
            design(
                Algorithm::Crc32,
                ByteOrder::Big,
                Finish::Xor(0x1234_5678),
                0x40,
                0x44..0x40 + 0x200,
            ),
            Some(0xFF),
        ),
    ];
    for (what, rule, filler) in cases {
        let copies = [
            designed(&rule, stride, [Some(1), Some(5), None], filler),
            designed(&rule, stride, [Some(2), Some(6), None], filler),
            designed(&rule, stride, [Some(3), Some(6), Some(9)], filler),
        ];
        // Found whatever order the copies are given in.
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let views: Vec<&[u8]> = order.iter().map(|&i| copies[i].as_slice()).collect();
            let findings = checksum::find(&views).unwrap();
            assert!(
                findings.found.iter().any(|f| f.checksum.repeat.is_some()
                    && !f.ambiguous
                    && f.checksum.at == rule.at),
                "{what}, order {order:?}: {findings:#?}"
            );
        }
        let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
        let findings = checksum::find(&views).unwrap();
        let found = findings
            .found
            .iter()
            .find(|f| f.checksum.repeat.is_some() && !f.ambiguous)
            .unwrap_or_else(|| panic!("{what}: {findings:#?}"));
        let checksum = &found.checksum;
        assert_eq!(checksum.at, rule.at, "{what}: {checksum:?}");
        assert_eq!(checksum.algorithm, rule.algorithm, "{what}: {checksum:?}");
        assert_eq!(checksum.order, rule.order, "{what}: {checksum:?}");
        let repeat = checksum.repeat.as_ref().unwrap();
        assert_eq!((repeat.count, repeat.stride), (3, stride as u64), "{what}");
        // Whatever edges and constant it settled on, it is the game's rule
        // for every slot in use, in every copy, and for an edit.
        for copy in &copies {
            for slot in checksum.in_use(copy) {
                assert!(slot.ok(copy), "{what}: {slot:?}");
            }
        }
        let mut edited = copies[2].clone();
        edited[0x40 + stride + 0x61] ^= 0x5A;
        for slot in checksum.in_use(&edited) {
            slot.put(&mut edited);
        }
        let mut truth = rule.clone();
        truth.at += stride as u64;
        truth.start += stride as u64;
        truth.end += stride as u64;
        assert!(truth.ok(&edited), "{what}: the fix-up is the game's own");
        assert!(checksum.describe().contains("slots"), "{what}");
    }
}

/// Copies whose changes follow a regular pattern (every changed byte
/// differing by the same amount) fit tens of thousands of rules by chance.
/// The search still ends and says that it left some out. Known limit: the
/// real rule may not be among those listed; what matters is that no rule
/// fitting by chance is offered for use.
#[test]
fn a_regular_change_pattern_stays_bounded() {
    use checksum::{Algorithm, Finish};
    let stride = 0x200;
    let rule = design(
        Algorithm::Sum16,
        ByteOrder::Little,
        Finish::Offset(0x4638),
        0x40,
        0x42..0x40 + 0x200,
    );
    let played = |used: [Option<u8>; 3], save: u8| {
        let mut bytes = designed(&rule, stride, used, Some(0xFF));
        for (index, level) in used.into_iter().enumerate() {
            if level.is_none() {
                continue;
            }
            let base = 0x40 + index * stride;
            for (i, byte) in bytes[base + 0x80..base + 0xC0].iter_mut().enumerate() {
                *byte = (i as u8).wrapping_mul(31) ^ save.wrapping_mul(97) ^ index as u8;
            }
            let mut slot = rule.clone();
            slot.at += (index * stride) as u64;
            slot.start += (index * stride) as u64;
            slot.end += (index * stride) as u64;
            slot.put(&mut bytes);
        }
        bytes
    };
    let copies = [
        played([Some(1), None, None], 1),
        played([Some(2), Some(5), None], 2),
        played([Some(3), Some(6), None], 3),
        played([Some(4), Some(8), None], 4),
    ];
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    assert!(
        findings
            .limits
            .iter()
            .any(|limit| limit.contains("very large number of possible rules")),
        "{:?}",
        findings.limits
    );
    assert!(findings.found.len() <= checksum::MAX_FOUND);
    for f in &findings.found {
        assert!(
            f.ambiguous || (f.checksum.at == rule.at && f.checksum.start == rule.start),
            "offered for use: {}",
            f.checksum.describe()
        );
    }
}

/// A total the game keeps of a few of its own bytes looks like a small
/// checksum. Its bytes lie inside the range of the save's real checksum, so it
/// is listed after it, with a caution (found with real Dragon Warrior saves,
/// where such a rule was offered first and an edit left the real checksum
/// stale).
#[test]
fn a_rule_inside_a_larger_checksum_is_cautioned_and_listed_after_it() {
    use checksum::{Algorithm, Finish};
    let rule = design(
        Algorithm::Sum16,
        ByteOrder::Little,
        Finish::Offset(0x4638),
        0x40,
        0x42..0x40 + 0x200,
    );
    let copies: Vec<Vec<u8>> = [(1u8, 0u8), (2, 122), (3, 126), (4, 131)]
        .into_iter()
        .map(|(save, gold)| {
            let mut bytes = designed(&rule, 0x200, [Some(save), None, None], Some(0xFF));
            let fresh = noise(700 + save as u32);
            bytes[0x40 + 0x100..0x40 + 0x140].copy_from_slice(&fresh[..0x40]);
            // Sixteen bytes of the game's own, and its 16-bit total of
            // them kept just before, alone among blank bytes.
            bytes[0x40 + 0x80..0x40 + 0xC0].fill(0);
            let block = noise(900 + gold as u32);
            bytes[0x40 + 0x90..0x40 + 0xA0].copy_from_slice(&block[..16]);
            let total: u16 = block[..16].iter().map(|b| *b as u16).sum();
            bytes[0x40 + 0x80..0x40 + 0x82].copy_from_slice(&total.to_le_bytes());
            rule.put(&mut bytes);
            bytes
        })
        .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let listed: Vec<String> = findings
        .found
        .iter()
        .map(|f| {
            format!(
                "weak {} ambiguous {} {}",
                f.weak,
                f.ambiguous,
                f.checksum.describe()
            )
        })
        .collect();
    let first = &findings.found[0];
    assert!(
        first.checksum.at == rule.at && !first.weak && !first.ambiguous,
        "{listed:#?}"
    );
    let inside: Vec<&checksum::FoundChecksum> = findings
        .found
        .iter()
        .filter(|f| (0x42..0x240).contains(&f.checksum.at) && !f.ambiguous)
        .collect();
    assert!(!inside.is_empty(), "{listed:#?}");
    for f in inside {
        assert!(
            f.weak && f.notes.iter().any(|note| note.contains("larger checksum")),
            "{listed:#?}"
        );
    }
}

/// The three real Dragon Warrior saves holding 0, 122 and 126 gold (ignored
/// by default; EMUWIZ_REAL_DW_GOLD_COPIES names their folder): the journal's
/// checksum is listed first, and every rule inside its range is cautioned.
#[test]
#[ignore = "needs real save copies: set EMUWIZ_REAL_DW_GOLD_COPIES"]
fn real_gold_copies_list_the_journal_checksum_first() {
    let Ok(dir) = std::env::var("EMUWIZ_REAL_DW_GOLD_COPIES") else {
        return;
    };
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "srm"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 3, "{names:?}");
    let copies: Vec<Vec<u8>> = names.iter().map(|name| fs::read(name).unwrap()).collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let listed: Vec<String> = findings
        .found
        .iter()
        .map(|f| {
            format!(
                "weak {} ambiguous {} {}",
                f.weak,
                f.ambiguous,
                f.checksum.describe()
            )
        })
        .collect();
    eprintln!("{listed:#?}");
    let first = &findings.found[0];
    assert!(
        first.checksum.at == 0 && first.checksum.start == 2 && !first.weak && !first.ambiguous,
        "{listed:#?}"
    );
    // An edit of the gold fixed up by it is a save the game's own rule
    // (0x4638 plus the bytes of the journal) accepts.
    let mut edited = copies[2].clone();
    edited[446] = 0xF4;
    edited[447] = 0x01;
    first.checksum.put(&mut edited);
    let expected = 0x4638u32 + edited[2..0x400].iter().map(|b| *b as u32).sum::<u32>();
    assert_eq!(
        u16::from_le_bytes([edited[0], edited[1]]),
        expected as u16,
        "{listed:#?}"
    );
    for f in &findings.found[1..] {
        if !f.ambiguous && f.checksum.at >= 2 {
            assert!(f.weak, "{listed:#?}");
        }
    }
}

/// Erased (0xFF) bytes after the slots in use fit an exclusive-or rule
/// whatever the game does: they are no evidence of a third slot (found with
/// real Dragon Warrior saves, where one slot and erased bytes at a distance
/// were offered as a rule for six slots).
#[test]
fn erased_bytes_after_the_used_slots_are_not_counted_as_slots() {
    use checksum::{Algorithm, Finish};
    let rule = design(
        Algorithm::Xor16,
        ByteOrder::Little,
        Finish::None,
        0x40,
        0x42..0x40 + 0x200,
    );
    let copies: Vec<Vec<u8>> = (1u8..=4)
        .map(|save| designed(&rule, 0x200, [Some(save), Some(save + 9), None], Some(0xFF)))
        .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let found = findings
        .found
        .iter()
        .find(|f| f.checksum.at == rule.at && f.checksum.algorithm == Algorithm::Xor16)
        .unwrap_or_else(|| panic!("{findings:#?}"));
    let repeat = found.checksum.repeat.as_ref().expect("a repeated rule");
    assert_eq!((repeat.count, repeat.stride), (2, 0x200), "{found:#?}");
}

/// Copies of a save whose bytes 0x40..0x100 change at every save and are
/// protected by `rule`, kept inside that range.
fn embedded(rule: &checksum::TemplateChecksum) -> Vec<Vec<u8>> {
    (1u32..=5)
        .map(|save| {
            let mut bytes = vec![0u8; 0x400];
            let fresh = noise(500 + save);
            bytes[0x40..0x100].copy_from_slice(&fresh[..0xC0]);
            rule.put(&mut bytes);
            assert!(rule.ok(&bytes));
            bytes
        })
        .collect()
}

/// What an embedded rule of a kind that fits at every word of its range
/// must give: candidates at several places, none offered for use, each
/// marked as something copies cannot settle, and the person pointed at the
/// manual option instead of being asked for more copies.
fn assert_unplaceable(rule: &checksum::TemplateChecksum) {
    let copies = embedded(rule);
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let same: Vec<&checksum::FoundChecksum> = findings
        .found
        .iter()
        .filter(|f| f.checksum.algorithm == rule.algorithm && f.checksum.order == rule.order)
        .filter(|f| (0x40..0x100).contains(&f.checksum.at))
        .collect();
    // Seen from the edge of the range the rule stays offered, saying what
    // it assumes; kept inside the range it cannot be placed.
    let (same, at_edge): (Vec<_>, Vec<_>) =
        same.into_iter().partition(|f| f.checksum.gap.is_some());
    for f in &at_edge {
        assert!(f.ambiguous && f.unplaceable && f.assumed_place, "{f:#?}");
        assert!(
            f.notes.iter().any(|note| note.contains("by hand")),
            "{f:#?}"
        );
    }
    // Nothing of this kind is offered as matching, and no further copy is
    // asked for where none can help.
    assert!(same.iter().all(|f| !f.assumed_place));
    assert!(
        !findings
            .limits
            .iter()
            .any(|limit| limit.contains("add another copy"))
            || findings.found.iter().any(|f| f.ambiguous && !f.unplaceable),
        "{:?}",
        findings.limits
    );
    let mut places: Vec<u64> = same.iter().map(|f| f.checksum.at).collect();
    places.sort_unstable();
    places.dedup();
    assert!(
        places.len() >= 2 && places.contains(&rule.at),
        "{findings:#?}"
    );
    for f in &same {
        assert!(f.ambiguous && f.unplaceable, "{f:#?}");
        assert!(
            f.notes.iter().any(|note| note.contains("by hand")),
            "{f:#?}"
        );
    }
    assert!(
        findings
            .limits
            .iter()
            .any(|limit| limit.contains("by hand")),
        "{:?}",
        findings.limits
    );
    // Five more copies change nothing about it.
    let mut more = copies.clone();
    more.extend((6u32..=10).map(|save| {
        let mut bytes = vec![0u8; 0x400];
        let fresh = noise(500 + save);
        bytes[0x40..0x100].copy_from_slice(&fresh[..0xC0]);
        rule.put(&mut bytes);
        bytes
    }));
    let views: Vec<&[u8]> = more.iter().map(Vec::as_slice).collect();
    let again = checksum::find(&views).unwrap();
    assert!(
        again
            .found
            .iter()
            .filter(|f| f.checksum.algorithm == rule.algorithm)
            .filter(|f| (0x40..0x100).contains(&f.checksum.at) && f.checksum.gap.is_some())
            .all(|f| f.ambiguous && f.unplaceable),
        "{again:#?}"
    );
    // Described by hand, with its position, the rule is usable as it is.
    let mut edited = copies[0].clone();
    edited[0x50] ^= 0x5A;
    assert!(!rule.ok(&edited));
    rule.put(&mut edited);
    assert!(rule.ok(&edited));
}

/// Limit, established with synthetic saves only (no real game of this kind
/// has been tested): an exclusive-or checksum kept inside the range it
/// covers cannot be located from copies.
#[test]
fn an_embedded_exclusive_or_checksum_cannot_be_placed_from_copies() {
    use checksum::{Algorithm, Finish};
    let mut rule = design(
        Algorithm::Xor16,
        ByteOrder::Little,
        Finish::None,
        0x60,
        0x40..0x100,
    );
    // Kept inside its range, counted as zero when worked out.
    rule.gap = Some(checksum::Span {
        start: 0x60,
        end: 0x62,
    });
    assert_unplaceable(&rule);
}

/// The same limit for a sum of whole words that comes to a fixed total.
#[test]
fn an_embedded_whole_word_sum_checksum_cannot_be_placed_from_copies() {
    use checksum::{Algorithm, Finish};
    let mut rule = design(
        Algorithm::Words16,
        ByteOrder::Little,
        Finish::Total(0),
        0x60,
        0x40..0x100,
    );
    // Kept inside its range, counted as zero when worked out.
    rule.gap = Some(checksum::Span {
        start: 0x60,
        end: 0x62,
    });
    assert_unplaceable(&rule);
}

/// The six real Dragon Warrior copies of the acceptance journey (three gold
/// saves, then three with a second journal; ignored by default,
/// EMUWIZ_REAL_DW_SIX_COPIES names their folder).
#[test]
#[ignore = "needs real save copies: set EMUWIZ_REAL_DW_SIX_COPIES"]
fn real_six_copies_give_the_journal_checksum_for_both_journals() {
    let Ok(dir) = std::env::var("EMUWIZ_REAL_DW_SIX_COPIES") else {
        return;
    };
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "srm"))
        .collect();
    names.sort();
    // Six, or more once further gold saves were added before them; the
    // last one has both journals in use.
    assert!(names.len() >= 6, "{names:?}");
    let copies: Vec<Vec<u8>> = names.iter().map(|name| fs::read(name).unwrap()).collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let started = std::time::Instant::now();
    let findings = checksum::find(&views).unwrap();
    let listed: Vec<String> = findings
        .found
        .iter()
        .map(|f| {
            format!(
                "weak {} ambiguous {} {}",
                f.weak,
                f.ambiguous,
                f.checksum.describe()
            )
        })
        .collect();
    eprintln!(
        "SIX {:?} {listed:#?} {:?}",
        started.elapsed(),
        findings.limits
    );
    let first = &findings.found[0];
    assert!(
        first.checksum.at == 0 && first.checksum.start == 2 && !first.weak && !first.ambiguous,
        "{listed:#?}"
    );
    let journals: Vec<u64> = first
        .checksum
        .in_use(copies.last().unwrap())
        .iter()
        .map(|slot| slot.at)
        .collect();
    assert_eq!(journals, [0, 0x400], "{listed:#?}");
    for f in &findings.found[1..] {
        assert!(f.weak || f.ambiguous, "{listed:#?}");
    }
}

/// Copies with changes but no checksum: nothing is offered, constant or
/// not.
#[test]
fn copies_without_a_checksum_offer_no_rule() {
    let base = noise(42);
    let copies: Vec<Vec<u8>> = (0..4u8)
        .map(|n| {
            let mut copy = base[..0x2000].to_vec();
            copy[0x123] = n * 3 + 1;
            copy[0x124] = n.wrapping_mul(29);
            copy[0x800] = 0x40 + n;
            copy[0x1500..0x1502].copy_from_slice(&(1000u16 + u16::from(n) * 37).to_le_bytes());
            copy
        })
        .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let offered: Vec<_> = findings
        .found
        .iter()
        .filter(|f| !f.ambiguous && !f.weak)
        .collect();
    assert!(offered.is_empty(), "{offered:#?}");
}

/// A file protected in two independent ways: a CRC-32 over a header and a
/// sum with a constant per slot. Both are found.
#[test]
fn independently_protected_regions_are_each_found() {
    use checksum::{Algorithm, Finish};
    let stride = 0x200usize;
    let slots = design(
        Algorithm::Sum16,
        ByteOrder::Little,
        Finish::Total(0x5A5A),
        0x40 + 0x1FE,
        0x40..0x40 + 0x1FE,
    );
    let header = design(
        Algorithm::Crc32,
        ByteOrder::Little,
        Finish::None,
        0x1C00,
        0x1C04..0x1D00,
    );
    let copies: Vec<Vec<u8>> = [
        [Some(1), Some(5), None],
        [Some(2), Some(6), None],
        [Some(3), Some(6), Some(9)],
    ]
    .into_iter()
    .enumerate()
    .map(|(n, used)| {
        let mut copy = designed(&slots, stride, used, None);
        copy[0x1C04..0x1D00].copy_from_slice(&noise(900)[..0xFC]);
        copy[0x1C10] = n as u8;
        copy[0x1C11] = 0x80 | n as u8;
        header.put(&mut copy);
        copy
    })
    .collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let findings = checksum::find(&views).unwrap();
    let usable: Vec<_> = findings.found.iter().filter(|f| !f.ambiguous).collect();
    assert!(
        usable
            .iter()
            .any(|f| f.checksum.repeat.is_some() && f.checksum.at == slots.at),
        "{findings:#?}"
    );
    assert!(
        usable
            .iter()
            .any(|f| f.checksum.at == header.at && f.checksum.algorithm == Algorithm::Crc32),
        "{findings:#?}"
    );
}

/// Real Dragon Warrior I & II (GBC) saves made in a scratch emulator: three
/// journals 0x400 bytes apart, each starting with a 16-bit sum of the rest
/// of the journal started from a value of the game's own. Run with
/// EMUWIZ_REAL_DW_COPIES naming a folder of copies; EMUWIZ_REAL_DW_OUT
/// names where to write a copy with journal 1's name changed, fixed up by
/// the rule found, for trying in the game.
#[test]
#[ignore = "needs real save copies"]
fn real_dragon_warrior_journals_are_found_as_one_seeded_sum() {
    let Some(folder) = std::env::var_os("EMUWIZ_REAL_DW_COPIES") else {
        return;
    };
    let mut paths: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "srm"))
        .collect();
    paths.sort();
    let copies: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    let views: Vec<&[u8]> = copies.iter().map(Vec::as_slice).collect();
    let started = std::time::Instant::now();
    let findings = checksum::find(&views).unwrap();
    eprintln!("searched in {:?}", started.elapsed());
    for f in &findings.found {
        eprintln!(
            "found: {} | ambiguous {} weak {} uncertain {:?} | {}",
            f.checksum.summary(),
            f.ambiguous,
            f.weak,
            f.uncertain,
            f.checksum.describe()
        );
    }
    for limit in &findings.limits {
        eprintln!("limit: {limit}");
    }
    let rule = findings
        .found
        .iter()
        .filter(|f| !f.ambiguous && f.checksum.repeat.is_some())
        .max_by_key(|f| f.checksum.repeat.as_ref().unwrap().count)
        .expect("a rule for the journals");
    let checksum = &rule.checksum;
    assert_eq!(
        (checksum.at, checksum.algorithm),
        (0, checksum::Algorithm::Sum16)
    );
    assert_eq!(checksum.repeat.as_ref().unwrap().stride, 0x400);
    // The documented rule (a sum from byte 2 to the journal's end, started
    // from 0x4638) agrees with what was found on every journal in use.
    let documented = |base: usize, save: &[u8]| {
        let sum = save[base + 2..base + 0x400]
            .iter()
            .fold(0x4638u16, |s, b| s.wrapping_add(u16::from(*b)));
        sum == u16::from_le_bytes([save[base], save[base + 1]])
    };
    for copy in &copies {
        for slot in checksum.in_use(copy) {
            assert!(
                slot.ok(copy) && documented(slot.at as usize, copy),
                "{slot:?}"
            );
        }
        // Every journal the game itself accepts is one the template checks
        // and fixes up (journal 2, started later, included).
        for base in [0usize, 0x400] {
            let used = copy[base + 2..base + 0x400]
                .iter()
                .any(|b| *b != copy[base + 2]);
            if used && documented(base, copy) {
                assert!(
                    checksum.in_use(copy).iter().any(|s| s.at as usize == base),
                    "journal at {base:#x} not covered: {checksum:?}"
                );
            }
        }
    }
    // Journal 1's name, changed and fixed up, is still the game's own sum.
    let latest = copies.last().unwrap();
    let mut renamed = latest.clone();
    renamed[0x116] = 0x19; // "P"
    for slot in checksum.in_use(&renamed) {
        slot.put(&mut renamed);
    }
    assert!(documented(0, &renamed));
    let changed: Vec<usize> = (0..renamed.len())
        .filter(|&i| renamed[i] != latest[i])
        .collect();
    assert!(changed.iter().all(|&i| i < 0x400), "{changed:?}");
    eprintln!("renamed copy changed {changed:?}");
    // The order the copies are given in changes nothing.
    let mut order: Vec<usize> = (0..copies.len()).collect();
    for round in 0..copies.len() * 2 {
        order.rotate_left(1);
        if round == copies.len() {
            order.reverse();
        }
        let views: Vec<&[u8]> = order.iter().map(|&i| copies[i].as_slice()).collect();
        let again = checksum::find(&views).unwrap();
        assert!(
            again
                .found
                .iter()
                .any(|f| !f.ambiguous && f.checksum == *checksum),
            "order {order:?}: {again:#?}"
        );
    }
    if let Some(out) = std::env::var_os("EMUWIZ_REAL_DW_OUT") {
        fs::write(out, &renamed).unwrap();
    }
}

#[test]
fn required_bytes_that_are_not_ascii_hex_are_refused_not_a_panic() {
    // "aéa" is four bytes long, so it passed the even-length check and then
    // sliced inside the multi-byte letter.
    for hex in ["aéa", "é0", "0x12", "+1", "zz"] {
        let mut template = quest();
        template.recognise.markers = vec![Marker {
            at: 0,
            hex: hex.into(),
        }];
        assert!(template.check().is_err(), "{hex:?} is refused");
        assert!(
            SaveDocument::open_with_template(vec![0; 64], &template, true).is_err(),
            "{hex:?} is refused when opening"
        );
    }
}

#[test]
fn a_template_never_takes_a_name_the_store_keeps_for_itself() {
    let dir = tempfile::tempdir().unwrap();
    let store = TemplateStore::at(dir.path().join("save-templates"));
    for name in ["Accepted", "Remembered"] {
        let mut template = quest();
        template.name = name.into();
        let stored = store.save(&template, None).unwrap();
        assert_ne!(stored.key, name.to_lowercase(), "{name} is kept elsewhere");
        assert_eq!(stored.key, format!("{}-2", name.to_lowercase()));
        // Kept templates are still listed and one can be accepted without
        // overwriting it.
        store.accept(&template).unwrap();
        assert!(
            store
                .list()
                .templates
                .iter()
                .any(|kept| kept.key == stored.key)
        );
        assert!(
            store.save(&template, Some(&name.to_lowercase())).is_err(),
            "the explicit-key path refuses it too"
        );
    }
}
