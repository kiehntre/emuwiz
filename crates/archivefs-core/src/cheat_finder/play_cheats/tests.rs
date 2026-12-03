use super::*;
use crate::cheat_finder::cheat_store::{KIND_SET_ONCE, Stage};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: CheatStore,
    game: PathBuf,
    core: PathBuf,
    core_sha: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    let game = dir.path().join("Sonic.md");
    fs::write(&game, &rom).unwrap();
    let core = dir.path().join("genesis_plus_gx_libretro.so");
    fs::write(&core, b"a core").unwrap();
    let core_sha = file_sha256(&core).unwrap();
    let root = dir.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    Fixture {
        _dir: dir,
        root,
        store,
        game,
        core,
        core_sha,
    }
}

fn clock(f: &Fixture, name: &str, kind: &str) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen".into(),
        profile: "mega-drive-genesis-plus-gx".into(),
        region: "work RAM".into(),
        address: 0xfffe24,
        ty: "u8".into(),
        value: 5,
        kind: kind.into(),
        enabled: false,
        core_sha256: f.core_sha.clone(),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

fn add_on(f: &Fixture, c: &SavedCheat) {
    let key = GameKey::of_file(&f.game).unwrap();
    f.store.add(&key, c.clone()).unwrap();
    f.store.set_enabled(&key, &c.id, true).unwrap();
}

fn run(f: &Fixture, stem: &str) -> Option<PlayCheats> {
    prepare(&f.store, &f.root, &f.game, stem, &f.core).unwrap()
}

#[test]
fn nothing_on_is_a_plain_play_and_writes_nothing() {
    let f = fixture();
    let key = GameKey::of_file(&f.game).unwrap();
    f.store
        .add(&key, clock(&f, "Clock hold", KIND_FREEZE))
        .unwrap();
    assert_eq!(
        run(&f, "genesis_plus_gx"),
        None,
        "saved but off: plain Play"
    );
    assert!(!f.root.join("play").exists());
}

#[test]
fn a_turned_on_freeze_is_written_on_for_the_launch_and_only_it() {
    let f = fixture();
    let hold = clock(&f, "Clock hold", KIND_FREEZE);
    let once = clock(&f, "Clock once", KIND_SET_ONCE);
    let off = clock(&f, "Not chosen", KIND_FREEZE);
    add_on(&f, &hold);
    add_on(&f, &once);
    f.store
        .add(&GameKey::of_file(&f.game).unwrap(), off)
        .unwrap();
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert_eq!(
        p.included,
        vec![{
            let mut h = hold.clone();
            h.enabled = true;
            h
        }]
    );
    assert_eq!(p.left_out.len(), 1);
    assert_eq!(p.left_out[0].1, SET_ONCE_IN_PLAY);
    assert_eq!(
        p.summary(),
        "Plays with 1 cheat on; 1 cannot be used with this emulator."
    );
    let src = p.source.unwrap();
    assert_eq!(
        src,
        f.root.join("play").join(format!("{}.cht", p.game_sha256))
    );
    let text = fs::read_to_string(&src).unwrap();
    assert!(text.starts_with("cheats = 1\n"), "{text}");
    assert!(text.contains("Clock hold") && !text.contains("Not chosen"));
    // Mega Drive work RAM through RetroArch: the READ_CORE_RAM offset, swapped.
    assert!(
        text.contains(&format!("cheat0_address = \"{}\"", 0xfe24 ^ 1)),
        "{text}"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&src).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn another_core_another_core_build_or_a_changed_game_never_get_the_cheats() {
    let f = fixture();
    add_on(&f, &clock(&f, "Clock hold", KIND_FREEZE));
    // Another core for the same game.
    let p = run(&f, "picodrive").unwrap();
    assert!(p.included.is_empty() && p.source.is_none());
    assert!(
        p.left_out[0].1.contains("Genesis Plus GX"),
        "{}",
        p.left_out[0].1
    );
    // Another build of the same core.
    fs::write(&f.core, b"an updated core").unwrap();
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert!(p.included.is_empty());
    assert!(
        p.left_out[0].1.contains("different emulator version"),
        "{}",
        p.left_out[0].1
    );
    // The game file changed: a different game, with no cheats of its own.
    let mut rom = fs::read(&f.game).unwrap();
    rom[0x200] ^= 1;
    fs::write(&f.game, rom).unwrap();
    assert_eq!(run(&f, "genesis_plus_gx"), None);
}

#[test]
fn a_game_only_searched_never_gets_writes_during_play() {
    let f = fixture();
    add_on(&f, &clock(&f, "Clock hold", KIND_FREEZE));
    // The cheats belong to this exact file; break its console name so the
    // Mega Drive content rule refuses it, keeping the same bytes elsewhere,
    // by saving the cheat for the broken file instead.
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x110].copy_from_slice(b"SEGA 32X        ");
    fs::write(&f.game, &rom).unwrap();
    let c = clock(&f, "Clock hold", KIND_FREEZE);
    add_on(&f, &c);
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert!(p.included.is_empty());
    assert!(
        p.left_out[0].1.contains("may only search"),
        "{}",
        p.left_out[0].1
    );
}
