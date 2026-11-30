//! Every fixture is built here from the documented layout; no game data.

use super::*;
use crate::save_continuity::discover::DiscoveryRoots;
use crate::save_snapshots::SaveRestoreRefusal;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::fs;
use std::path::PathBuf;

fn number(value: u64) -> Value {
    Value::Number(value)
}

fn red() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    put(&mut save, 0x2598, &[0x80, 0x92, 0x87, 0x50]);
    put(&mut save, 0x25F6, &[0x81, 0x50]);
    save[0x25CA] = 0xFF; // empty bag
    put(&mut save, 0x25F3, &[0x00, 0x30, 0x00]);
    put(&mut save, 0x2F2C, &[1, 0x99, 0xFF]);
    let mon = 0x2F34;
    save[mon] = 0x99;
    put(&mut save, mon + 1, &[0, 15]);
    save[mon + 0x21] = 5;
    put(&mut save, mon + 0x22, &[0, 20]);
    put(&mut save, 0x307E, &[0x82, 0x50]);
    save[0x30C1] = 0xFF; // empty box
    pokemon_gen1::Gen1.repair(&[], &mut save);
    save
}

fn gen3(key_at: Option<usize>, key: u32, money_at: usize, sizes: (usize, usize)) -> Vec<u8> {
    let mut save = vec![0u8; 0x2_0000];
    for slot in 0..2usize {
        for index in 0..14usize {
            let at = (slot * 14 + index) * 0x1000;
            let id = (index + slot) % 14;
            put(&mut save, at + 0xFF4, &(id as u16).to_le_bytes());
            put(&mut save, at + 0xFF8, &0x0801_2025u32.to_le_bytes());
            put(&mut save, at + 0xFFC, &(slot as u32 + 4).to_le_bytes());
            if id == 0 {
                put(&mut save, at, &[0xBB, 0xBC, 0xFF]);
                if let Some(key_at) = key_at {
                    put(&mut save, at + key_at, &key.to_le_bytes());
                    save[at + 0xA00] = 1;
                }
                if key_at == Some(0xF20) {
                    put(&mut save, at + 0xAC, &1u32.to_le_bytes());
                }
            }
            if id == 1 {
                put(&mut save, at + money_at, &(3000 ^ key).to_le_bytes());
                put(
                    &mut save,
                    at + money_at + 4,
                    &(50 ^ key as u16).to_le_bytes(),
                );
            }
            let used = match id {
                0 => sizes.0,
                4 => sizes.1,
                13 => 0x7D0,
                _ => 0xF80,
            };
            let sum = save[at..at + used]
                .chunks_exact(4)
                .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
            let sum = (sum >> 16).wrapping_add(sum) as u16;
            put(&mut save, at + 0xFF6, &sum.to_le_bytes());
        }
    }
    save
}

fn emerald() -> Vec<u8> {
    gen3(Some(0xAC), 0xDEAD_BEEF, 0x490, (0xF2C, 0xF08))
}

fn ruby() -> Vec<u8> {
    gen3(None, 0, 0x490, (0x890, 0xC40))
}

fn firered() -> Vec<u8> {
    gen3(Some(0xF20), 0x1234_5678, 0x290, (0xF24, 0xEE8))
}

fn zelda(mirrored: bool) -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    put(&mut save, 0x3E5, &[0xAA, 0x55]);
    save[0x36C] = 0x18;
    save[0x36D] = 0x18;
    let original = save.clone();
    zelda_lttp::Lttp.repair(&original, &mut save);
    if mirrored {
        save.copy_within(0..0x500, 0xF00);
    }
    save
}

fn sonic() -> Vec<u8> {
    let mut save = vec![0xFF; 980];
    for start in [0x140usize, 0x196] {
        for at in start..start + 0x54 {
            save[at * 2 + 1] = 0;
        }
        for slot in 1..8 {
            save[(start + slot * 10) * 2 + 1] = 0x80;
        }
        save[(start + 8) * 2 + 1] = 3;
        save[(start + 0x50) * 2 + 1] = 0x42;
        save[(start + 0x51) * 2 + 1] = 0x44;
    }
    sonic3k::Sonic3K.repair(&[], &mut save);
    save
}

fn ff7() -> Vec<u8> {
    let mut card = vec![0u8; 0x2_0000];
    put(&mut card, 0, b"MC");
    for block in 1..16usize {
        card[block * 0x80] = 0xA0;
        put(&mut card, block * 0x80 + 8, &[0xFF, 0xFF]);
    }
    for (block, name) in [
        (1usize, &b"BASCUS-94163FF7-S01"[..]),
        (2, b"BASLUS-00067DRAX00"),
    ] {
        card[block * 0x80] = 0x51;
        put(&mut card, block * 0x80 + 4, &0x2000u32.to_le_bytes());
        put(&mut card, block * 0x80 + 0x0A, name);
        put(&mut card, block * 0x2000, b"SC");
        card[block * 0x2000 + 0x1FFF] = 0x5A;
    }
    for frame in 0..16 {
        let at = frame * 0x80;
        card[at + 0x7F] = card[at..at + 0x7F].iter().fold(0, |x, b| x ^ b);
    }
    let save = 0x2000;
    card[save + 0x204] = 7;
    put(&mut card, save + 0x220, &500u32.to_le_bytes());
    put(&mut card, save + 0xD7C, &500u32.to_le_bytes());
    put(&mut card, save + 0x255, &[8, 20, 18, 19, 17, 6, 14]);
    put(&mut card, save + 0x6FC, &[0xFF; 640]);
    put(&mut card, save + 0x6FC, &((5u16 << 9) | 3).to_le_bytes());
    // The Vincent record holding Sephiroth.
    let guest = save + 0x254 + 7 * 0x84;
    put(&mut card, guest, &[10, 50, 85, 72, 68, 70, 65, 46]);
    put(&mut card, guest + 0x38, &100u16.to_le_bytes());
    put(&mut card, save + 0x254 + 0x2C, &100u16.to_le_bytes());
    put(&mut card, save + 0x254 + 0x38, &200u16.to_le_bytes());
    let original = card.clone();
    ff7_card::Ff7Card.repair(&original, &mut card);
    card
}

fn all() -> Vec<(&'static str, Vec<u8>, &'static str, u64)> {
    vec![
        ("pokemon-red-blue", red(), "money", 999_999),
        ("pokemon-ruby-sapphire", ruby(), "money", 999_999),
        ("pokemon-emerald", emerald(), "money", 123_456),
        ("pokemon-firered-leafgreen", firered(), "money", 123_456),
        ("zelda-lttp", zelda(true), "file.0.rupees", 777),
        ("sonic-3-knuckles", sonic(), "slot.0.lives", 42),
        ("ff7-ps1-card", ff7(), "block.1.gil", 1_000_000),
    ]
}

#[test]
fn each_format_is_recognised_edited_and_checksummed() {
    for (id, bytes, field, value) in all() {
        let mut document =
            SaveDocument::open(bytes.clone()).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(document.info().id, id);
        assert!(document.checksums().iter().all(Checksum::ok), "{id}");
        // Recomputing untouched checksums changes nothing.
        document.repair_checksums().unwrap();
        assert_eq!(document.working(), bytes, "{id}");
        document.set(field, &number(value)).unwrap();
        let edited = document.finished().unwrap().to_vec();
        let again = SaveDocument::open(edited).unwrap();
        assert_eq!(again.info().id, id);
        let stored = again.fields().into_iter().find(|f| f.id == field).unwrap();
        assert_eq!(stored.value, number(value), "{id}");
        assert_eq!(document.original(), bytes);
        assert!(
            document
                .changes()
                .iter()
                .any(|c| c.after == value.to_string())
        );
        document.discard_changes();
        assert!(!document.is_changed() && document.changes().is_empty());
    }
}

#[test]
fn every_editable_field_round_trips_at_its_limits() {
    for (id, bytes, ..) in all() {
        let fields = SaveDocument::open(bytes.clone()).unwrap().fields();
        assert!(!fields.is_empty());
        for field in fields {
            let values = match &field.kind {
                FieldKind::Number { min, max } => vec![number(*min), number(*max)],
                FieldKind::Choice(options) => options.iter().map(|o| number(o.0)).collect(),
                FieldKind::Toggle => vec![Value::Toggle(true), Value::Toggle(false)],
                FieldKind::Text { max_chars } => vec![Value::Text("Z".repeat(*max_chars))],
                FieldKind::ReadOnly => continue,
            };
            for value in values {
                let mut document = SaveDocument::open(bytes.clone()).unwrap();
                document
                    .set(&field.id, &value)
                    .unwrap_or_else(|e| panic!("{id} {} {value}: {e}", field.id));
                if document.is_changed() {
                    document.finished().unwrap();
                }
            }
            if let FieldKind::Number { max, .. } = field.kind {
                let mut document = SaveDocument::open(bytes.clone()).unwrap();
                assert!(document.set(&field.id, &number(max + 1)).is_err());
                assert!(!document.is_changed());
            }
        }
    }
}

#[test]
fn unknown_blank_truncated_and_corrupt_files_are_refused() {
    assert_eq!(
        SaveDocument::open(vec![0xFF; 0x2000]).unwrap_err(),
        OpenError::Blank
    );
    assert_eq!(
        SaveDocument::open(Vec::new()).unwrap_err(),
        OpenError::Blank
    );
    let noise: Vec<u8> = (0..0x8000u32).map(|i| ((i * 31) >> 3) as u8).collect();
    assert_eq!(
        SaveDocument::open(noise).unwrap_err(),
        OpenError::Unsupported
    );
    for (id, bytes, ..) in all() {
        let mut short = bytes.clone();
        short.truncate(bytes.len() / 2);
        assert!(SaveDocument::open(short).is_err(), "{id}");
    }
    // One wrong byte under a checksum.
    for (bytes, at) in [
        (red(), 0x2600),
        (emerald(), 14 * 0x1000 + 0x200),
        (firered(), 0x200),
    ] {
        let mut bad = bytes;
        bad[at] ^= 1;
        // Generation 3 falls back to the other slot, as the game does; with
        // both slots damaged it is refused.
        if bad.len() == 0x2_0000 {
            for sector in 0..28 {
                bad[sector * 0x1000 + 4] ^= 1;
            }
        }
        assert!(SaveDocument::open(bad).is_err());
    }
}

#[test]
fn yellow_is_named_and_refused() {
    let mut save = red();
    save[0x271C] = 90;
    pokemon_gen1::Gen1.repair(&[], &mut save);
    let error = SaveDocument::open(save).unwrap_err().to_string();
    assert!(error.contains("Yellow"), "{error}");
}

#[test]
fn gen3_edits_only_the_newest_slot() {
    let bytes = emerald();
    let mut document = SaveDocument::open(bytes.clone()).unwrap();
    document.set("money", &number(7)).unwrap();
    // Counter 5 (the second slot) is the newer one.
    assert_eq!(document.working()[..14 * 0x1000], bytes[..14 * 0x1000]);
    assert_ne!(document.working()[14 * 0x1000..], bytes[14 * 0x1000..]);
    assert_eq!(
        document.set_byte(0x10, 1).unwrap_err(),
        EditError::OutsideEditableArea
    );
    // A damaged newer slot is not made valid: the older one is used.
    let mut damaged = bytes;
    damaged[20 * 0x1000] ^= 1;
    let mut document = SaveDocument::open(damaged.clone()).unwrap();
    document.set("money", &number(7)).unwrap();
    assert_eq!(document.working()[14 * 0x1000..], damaged[14 * 0x1000..]);
}

#[test]
fn zelda_mirror_follows_only_when_it_matched() {
    let mut document = SaveDocument::open(zelda(true)).unwrap();
    document.set("file.0.rupees", &number(5)).unwrap();
    let save = document.working();
    assert_eq!(save[..0x500], save[0xF00..0x1400]);
    let mut document = SaveDocument::open(zelda(false)).unwrap();
    document.set("file.0.rupees", &number(5)).unwrap();
    assert!(document.working()[0xF00..0x1400].iter().all(|b| *b == 0));
}

#[test]
fn only_documented_checksums_are_repaired_and_only_on_request() {
    for (mut bytes, at) in [(zelda(false), 0x360usize), (ff7(), 0x2000 + 0x300)] {
        bytes[at] ^= 1;
        let mut document = SaveDocument::open(bytes).unwrap();
        assert!(document.needs_repair().is_some() && document.fields().is_empty());
        assert!(document.set_byte(at, 0).is_err());
        document.repair_checksums().unwrap();
        assert!(document.needs_repair().is_none() && !document.fields().is_empty());
        document.finished().unwrap();
        document.discard_changes();
        assert!(document.needs_repair().is_some());
    }
    // A good mirror is the game's own repair: not offered.
    let mut bytes = zelda(true);
    bytes[0x360] ^= 1;
    assert!(matches!(
        SaveDocument::open(bytes),
        Err(OpenError::Damaged { .. })
    ));
    // One damaged Sonic copy: the game restores it, EmuWiz does not choose.
    let mut bytes = sonic();
    bytes[(0x140 + 8) * 2 + 1] = 9;
    assert!(matches!(
        SaveDocument::open(bytes),
        Err(OpenError::Damaged { .. })
    ));
}

#[test]
fn card_edits_never_touch_another_games_block_or_the_directory() {
    let bytes = ff7();
    let mut document = SaveDocument::open(bytes.clone()).unwrap();
    assert!(document.export_only());
    for offset in [0x81, 0x4000, 0x5FFF] {
        assert_eq!(
            document.set_byte(offset, 0xEE).unwrap_err(),
            EditError::OutsideEditableArea
        );
    }
    document.set("block.1.gil", &number(9)).unwrap();
    let changed = diff::ranges(&bytes, document.working());
    assert!(changed.iter().all(|r| r.start >= 0x2000 && r.end <= 0x4000));
    // Both copies of the gil were written.
    assert_eq!(u32le(document.working(), 0x2220), 9);
}

#[test]
fn hex_edits_are_checked_like_any_other() {
    let mut document = SaveDocument::open(sonic()).unwrap();
    // Only one of the two copies: refused, since the game needs both alike.
    assert!(document.set_byte((0x140 + 8) * 2 + 1, 9).is_err());
    // The unused even bytes must stay unused.
    assert!(document.set_byte((0x140 + 8) * 2, 9).is_err());
    assert!(!document.is_changed());
    let mut document = SaveDocument::open(zelda(false)).unwrap();
    document.set_byte(0x360, 50).unwrap();
    assert!(document.checksums().iter().all(Checksum::ok));
    assert!(
        document
            .changes()
            .iter()
            .any(|c| c.label == "Rupees" && c.after == "50")
    );
    assert!(document.set_byte(0x1FFF, 1).is_err());
}

#[test]
fn comparing_two_saves_names_what_differs() {
    let left = SaveDocument::open(red()).unwrap();
    let mut right = left.clone();
    right.set("money", &number(42)).unwrap();
    let changes = compare_fields(&left, &right).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].before.as_str(), changes[0].after.as_str()),
        ("3000", "42")
    );
    assert!(compare_fields(&left, &SaveDocument::open(sonic()).unwrap()).is_none());
    assert_eq!(diff::ranges(b"abc", b"aXcd"), vec![1..2, 3..4]);
    assert_eq!(diff::rows(&[1..2, 3..4, 40..41]), vec![0, 2]);
    assert!(diff::hex_row(b"AB", 0).contains("41 42"));
    assert_eq!(diff::parse_hex("0x1F"), Some(31));
}

#[test]
fn a_hex_edit_may_not_change_which_slot_or_file_the_game_loads() {
    for at in [0xFF4usize, 0xFF8, 0xFFC] {
        let mut document = SaveDocument::open(emerald()).unwrap();
        assert!(document.set_byte(14 * 0x1000 + at, 0x77).is_err(), "{at:X}");
        assert!(!document.is_changed());
    }
    // Two Zelda files; removing the first one's marker would lose it.
    let mut save = zelda(false);
    save.copy_within(0..0x500, 0x500);
    let mut document = SaveDocument::open(save).unwrap();
    assert!(document.set_byte(0x3E5, 0).is_err());
    assert!(!document.is_changed());
}

#[test]
fn a_value_that_disappears_or_changes_meaning_is_listed() {
    let mut save = emerald();
    let bag = 14 * 0x1000; // section 1 is the first sector of the newer slot
    let key = 0xDEAD_BEEFu32 as u16;
    put(&mut save, bag + 0x560, &68u16.to_le_bytes());
    put(&mut save, bag + 0x562, &(5 ^ key).to_le_bytes());
    gen3_fix(&mut save);
    let open = || SaveDocument::open(save.clone()).unwrap();
    let mut document = open();
    document.set_byte(bag + 0x560, 0).unwrap();
    let changes = document.changes();
    assert!(
        changes
            .iter()
            .any(|c| c.before == "5" && c.after == "not present")
    );
    let mut document = open();
    document.set_byte(bag + 0x560, 69).unwrap();
    let changes = document.changes();
    assert!(
        changes
            .iter()
            .any(|c| c.before.contains("item 68") && c.after.contains("item 69"))
    );
}

#[test]
fn a_repair_never_covers_a_zelda_file_with_an_intact_mirror() {
    let mut save = zelda(false);
    save.copy_within(0..0x500, 0x500);
    save.copy_within(0x500..0xA00, 0x1400);
    save[0x360] ^= 1; // file 1: no mirror, repairable alone
    save[0x860] ^= 1; // file 2: intact mirror
    assert!(matches!(
        SaveDocument::open(save),
        Err(OpenError::Damaged { .. })
    ));
}

/// Recomputes both slots' section 1 checksums of a fixture.
fn gen3_fix(save: &mut [u8]) {
    for sector in 0..28 {
        let at = sector * 0x1000;
        if u16le(save, at + 0xFF4) == 1 {
            let sum = save[at..at + 0xF80]
                .chunks_exact(4)
                .fold(0u32, |sum, word| sum.wrapping_add(u32le(word, 0)));
            let sum = (sum >> 16).wrapping_add(sum) as u16;
            put(save, at + 0xFF6, &sum.to_le_bytes());
        }
    }
}

struct Says(EmulatorQuiescence);

impl QuiescenceProvider for Says {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

struct Scene {
    _home: tempfile::TempDir,
    roots: DiscoveryRoots,
    save: PathBuf,
    dirs: commit::Dirs,
}

/// A home with one RetroArch holding one Zelda save.
fn scene() -> Scene {
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let save = saves.join("Some Game.srm");
    fs::write(&save, zelda(true)).unwrap();
    fs::write(saves.join("Other.srm"), b"not a save this editor knows").unwrap();
    let data = home.path().join("emuwiz");
    Scene {
        roots: DiscoveryRoots::under_home(home.path()),
        save,
        dirs: commit::Dirs {
            staging: data.join("staging"),
            backups: data.join("backups"),
            receipts: data.join("receipts"),
        },
        _home: home,
    }
}

#[test]
fn replace_backs_up_journals_and_undo_restores_the_exact_bytes() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    assert_eq!(found.saves.len(), 1);
    assert_eq!(found.saves[0].path, scene.save);
    let original = fs::read(&scene.save).unwrap();
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document.set("file.0.rupees", &number(321)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.refusals().is_empty());
    assert_eq!(
        fs::read(&scene.save).unwrap(),
        original,
        "a preview writes nothing"
    );
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    drop(prepared);
    assert_eq!(fs::read(&scene.save).unwrap(), opened.document.working());
    assert_eq!(fs::read_dir(&scene.dirs.staging).unwrap().count(), 0);
    // Undo is found from the journal alone.
    let receipt = commit::undoable(&scene.save, &scene.dirs).unwrap();
    assert_eq!(receipt.transaction_id, applied.receipt.transaction_id);
    commit::undo(&receipt, &closed).unwrap();
    assert_eq!(fs::read(&scene.save).unwrap(), original);
    assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
}

#[test]
fn replace_is_refused_when_unsafe_and_nothing_changes() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    assert!(
        commit::prepare(&opened, &found, &scene.dirs, &closed).is_err(),
        "no changes yet"
    );
    opened.document.set("file.0.rupees", &number(321)).unwrap();
    let original = fs::read(&scene.save).unwrap();
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        let says = Says(state);
        let prepared = commit::prepare(&opened, &found, &scene.dirs, &says).unwrap();
        assert!(!prepared.refusals().is_empty());
        assert!(matches!(
            commit::apply(&prepared, &scene.dirs, 1, &says),
            Err(commit::CommitError::Refused(_))
        ));
    }
    // A file discovery did not list as RetroArch's.
    assert!(matches!(
        commit::prepare(&opened, &commit::Found::default(), &scene.dirs, &closed),
        Err(commit::CommitError::NotARetroArchSave)
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), original);
    // Played since it was opened.
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    let mut newer = original;
    newer[0x1FF0] ^= 1;
    fs::write(&scene.save, &newer).unwrap();
    assert!(matches!(
        commit::prepare(&opened, &found, &scene.dirs, &closed),
        Err(commit::CommitError::ChangedOnDisk)
    ));
    assert!(matches!(
        commit::apply(&prepared, &scene.dirs, 2, &closed),
        Err(commit::CommitError::Refused(
            crate::save_snapshots::SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged
            )
        ))
    ));
    assert_eq!(fs::read(&scene.save).unwrap(), newer);
}

#[test]
fn undo_takes_only_the_editors_own_receipts() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document.set("file.0.rupees", &number(9)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    assert!(prepared.matches(&opened));
    let receipt = commit::apply(&prepared, &scene.dirs, 1000, &closed)
        .unwrap()
        .receipt;
    opened.document.set("file.0.rupees", &number(8)).unwrap();
    assert!(
        !prepared.matches(&opened),
        "a preview never covers a later edit"
    );
    let written = fs::read(&scene.save).unwrap();
    // The same journal entry as Saves & States would leave: another snapshot
    // id, and the kind whose undo deletes the save.
    for foreign in [
        {
            let mut r = receipt.clone();
            r.snapshot_id = "1795995176-snapshot".into();
            r
        },
        {
            let mut r = receipt.clone();
            r.target_was_missing = true;
            r.pre_restore_target_sha256 = None;
            r
        },
        {
            let mut r = receipt.clone();
            r.target_binding.game_identity = Some("game".into());
            r
        },
    ] {
        fs::write(&receipt.receipt_path, serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
        let error = commit::undo(&foreign, &closed).unwrap_err();
        assert!(matches!(error, commit::CommitError::NotAnEditorReceipt));
        assert!(!error.may_have_changed_the_save());
        assert_eq!(fs::read(&scene.save).unwrap(), written);
    }
    // The editor's own one is offered again, and refused while it is running.
    fs::write(&receipt.receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let own = commit::undoable(&scene.save, &scene.dirs).unwrap();
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        assert!(commit::undo(&own, &Says(state)).is_err());
        assert_eq!(fs::read(&scene.save).unwrap(), written);
    }
    commit::undo(&own, &closed).unwrap();
}

#[test]
fn errors_after_publication_are_never_called_unchanged() {
    use crate::save_snapshots::SaveRestoreError as E;
    let late = |e| commit::CommitError::Refused(e).may_have_changed_the_save();
    assert!(late(E::Io {
        path: PathBuf::new(),
        detail: String::new()
    }));
    assert!(late(E::Refused(SaveRestoreRefusal::RollbackFailed)));
    assert!(late(E::Refused(
        SaveRestoreRefusal::PostWriteVerificationFailed
    )));
    assert!(!late(E::Refused(SaveRestoreRefusal::DestinationChanged)));
}

#[test]
fn undo_refuses_once_the_game_has_saved_again() {
    let scene = scene();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    let mut opened = commit::read(&scene.save).unwrap();
    opened.document.set("file.0.rupees", &number(9)).unwrap();
    let prepared = commit::prepare(&opened, &found, &scene.dirs, &closed).unwrap();
    let applied = commit::apply(&prepared, &scene.dirs, 1000, &closed).unwrap();
    let mut played = fs::read(&scene.save).unwrap();
    played[0x1FF0] ^= 1;
    fs::write(&scene.save, &played).unwrap();
    assert!(commit::undoable(&scene.save, &scene.dirs).is_none());
    assert!(commit::undo(&applied.receipt, &closed).is_err());
    assert_eq!(fs::read(&scene.save).unwrap(), played);
}

#[test]
fn cards_are_exported_to_a_new_file_and_never_replaced() {
    let scene = scene();
    let card = scene.save.with_file_name("card.srm");
    fs::write(&card, ff7()).unwrap();
    let mut opened = commit::read(&card).unwrap();
    opened.document.set("block.1.gil", &number(9)).unwrap();
    let closed = Says(EmulatorQuiescence::Closed);
    let found = commit::find(&scene.roots);
    assert!(matches!(
        commit::prepare(&opened, &found, &scene.dirs, &closed),
        Err(commit::CommitError::ExportOnly)
    ));
    let copy = scene.save.with_file_name("copy.mcr");
    commit::export(&opened, &copy).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), opened.document.working());
    assert_eq!(fs::read(&card).unwrap(), ff7());
    assert!(
        commit::export(&opened, &copy).is_err(),
        "an existing file is kept"
    );
    let link = scene.save.with_file_name("link.srm");
    std::os::unix::fs::symlink(&card, &link).unwrap();
    assert!(commit::read(&link).is_err(), "links are not followed");
}

/// Real scratch saves (never production): set `EMUWIZ_SAVE_EDITOR_SCRATCH` to
/// a folder of `<name>.srm` files and `EMUWIZ_SAVE_EDITOR_EDITS` to
/// `name:field=value,...`. Edited copies go to `<name>.edited.srm`.
#[test]
#[ignore = "needs scratch saves made by an emulator"]
fn edit_scratch_saves() {
    let folder = PathBuf::from(std::env::var_os("EMUWIZ_SAVE_EDITOR_SCRATCH").unwrap());
    if std::env::var_os("EMUWIZ_SAVE_EDITOR_EDITS").is_none() {
        let mut files: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        for path in files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            match commit::read(&path) {
                Ok(opened) => {
                    println!("OK      {name}: {}", opened.document.info().game);
                    for f in opened.document.fields() {
                        println!(
                            "          {} [{}] {} = {}",
                            f.id,
                            f.group,
                            f.label,
                            f.display()
                        );
                    }
                }
                Err(error) => println!("REFUSED {name}: {error}"),
            }
        }
        return;
    }
    for job in std::env::var("EMUWIZ_SAVE_EDITOR_EDITS")
        .unwrap()
        .split(';')
    {
        let (name, edits) = job.split_once(':').unwrap();
        let mut opened = commit::read(&folder.join(format!("{name}.srm"))).unwrap();
        for edit in edits.split(',') {
            let (field, value) = edit.split_once('=').unwrap();
            let kind = opened.document.fields().into_iter().find(|f| f.id == field);
            let value = match kind.unwrap_or_else(|| panic!("no {field}")).kind {
                FieldKind::Toggle => Value::Toggle(value == "1"),
                FieldKind::Text { .. } => Value::Text(value.into()),
                _ => number(value.parse().unwrap()),
            };
            opened.document.set(field, &value).unwrap();
        }
        println!("{name}: {}", opened.document.info().game);
        for change in opened.document.changes() {
            println!(
                "  {} / {}: {} -> {}",
                change.group, change.label, change.before, change.after
            );
        }
        commit::export(&opened, &folder.join(format!("{name}.edited.srm"))).unwrap();
    }
}

#[test]
fn ff7_names_a_shared_record_by_the_character_stored_in_it() {
    let fields = SaveDocument::open(ff7()).unwrap().fields();
    assert!(fields.iter().any(|f| f.group == "Block 1: Sephiroth"));
    assert!(!fields.iter().any(|f| f.group.contains("Vincent")));
    let item = fields.iter().find(|f| f.id == "block.1.it0").unwrap();
    assert_eq!(item.value, number(5));
}
