use super::*;
use crate::apollo::store::{DisplayChoice, set_display_choice_at};
use std::fs;

fn chains(names: &[&str]) -> MameDisplayCapabilities {
    MameDisplayCapabilities {
        source: Some(PathBuf::from("/nonexistent/mame/bgfx/chains")),
        chains: names.iter().map(|n| n.to_string()).collect(),
    }
}

fn all() -> MameDisplayCapabilities {
    chains(&[
        "unfiltered",
        "default",
        "xbr/xbr-lv2-fast",
        "hqx/hq4x",
        "crt-geom-deluxe",
        "crt-geom",
        "hlsl",
    ])
}

#[test]
fn every_style_maps_to_a_chain_this_installation_has() {
    let caps = all();
    assert_eq!(caps.supported().len(), 6);
    let args = style_arguments(VisualPreset::ClassicCrt, &caps, "artwork").unwrap();
    // Not-installed artwork folder: only the person's own path is passed.
    assert_eq!(
        args,
        [
            "-video",
            "bgfx",
            "-bgfx_path",
            "/nonexistent/mame/bgfx",
            "-artpath",
            "artwork",
            "-bgfx_screen_chains",
            "crt-geom-deluxe"
        ]
        .map(OsString::from)
    );
}

#[test]
fn a_style_without_its_chain_is_not_offered_and_falls_back_when_it_can() {
    let caps = chains(&["unfiltered", "crt-geom"]);
    assert!(caps.support(VisualPreset::SmoothHd).is_err());
    assert_eq!(caps.support(VisualPreset::ClassicCrt), Ok("crt-geom"));
    assert_eq!(
        caps.supported(),
        vec![VisualPreset::Original, VisualPreset::ClassicCrt]
    );
    assert!(style_arguments(VisualPreset::SmoothHd, &caps, "artwork").is_err());
}

#[test]
fn chains_are_read_from_a_folder_one_level_deep() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("unfiltered.json"), "{}").unwrap();
    fs::write(dir.path().join("notes.txt"), "").unwrap();
    fs::create_dir(dir.path().join("xbr")).unwrap();
    fs::write(dir.path().join("xbr/xbr-lv2-fast.json"), "{}").unwrap();
    let caps = MameDisplayCapabilities::read_folder(dir.path()).unwrap();
    assert_eq!(caps.chains, ["unfiltered", "xbr/xbr-lv2-fast"]);
    assert!(MameDisplayCapabilities::read_folder(&dir.path().join("missing")).is_none());
}

fn store_with(choice: &DisplayChoice) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("display_presets.json");
    set_display_choice_at(&store, choice).unwrap();
    (dir, store)
}

/// A MAME that ships chains beside its executable.
fn install() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let chains = dir.path().join("bgfx/chains");
    fs::create_dir_all(&chains).unwrap();
    for name in ["unfiltered", "default", "crt-geom-deluxe", "hlsl"] {
        fs::write(chains.join(format!("{name}.json")), "{}").unwrap();
    }
    fs::create_dir_all(dir.path().join("artwork")).unwrap();
    let exe = dir.path().join("mame");
    fs::write(&exe, "").unwrap();
    (dir, exe)
}

fn base_args() -> Vec<OsString> {
    ["-rompath", "/roms", "sf2"].map(OsString::from).to_vec()
}

#[test]
fn a_remembered_game_style_goes_in_front_of_the_machine_name() {
    let (_install, exe) = install();
    let (_s, store) = store_with(&DisplayChoice::game(
        MAME_EMULATOR_ID,
        "Arcade",
        "sf2",
        Some(VisualPreset::ClassicCrt),
    ));
    let mut args = base_args();
    let applied = apply_remembered_mame_style(&store, "Arcade", "sf2", &exe, &mut args).unwrap();
    assert_eq!(applied.preset, VisualPreset::ClassicCrt);
    assert_eq!(applied.source, DisplayChoiceSource::Game);
    assert_eq!(args.last().unwrap(), "sf2");
    // -video bgfx -bgfx_path <install>/bgfx -artpath <..> -bgfx_screen_chains <chain>
    assert_eq!(args[..2], ["-video", "bgfx"].map(OsString::from));
    assert_eq!(args[2], "-bgfx_path");
    assert_eq!(args[4], "-artpath");
    assert_eq!(args[6], "-bgfx_screen_chains");
    assert_eq!(args[7], "crt-geom-deluxe");
    // The person's own arguments, machine name last, follow unchanged.
    assert_eq!(args[8..], base_args()[..]);
}

#[test]
fn the_system_default_applies_and_a_game_can_opt_out() {
    let (_install, exe) = install();
    let (_s, store) = store_with(&DisplayChoice::system(
        MAME_EMULATOR_ID,
        "Arcade",
        Some(VisualPreset::Original),
    ));
    let mut args = base_args();
    let applied = apply_remembered_mame_style(&store, "Arcade", "sf2", &exe, &mut args).unwrap();
    assert_eq!(applied.source, DisplayChoiceSource::System);
    set_display_choice_at(
        &store,
        &DisplayChoice::game(MAME_EMULATOR_ID, "Arcade", "sf2", None),
    )
    .unwrap();
    let mut args = base_args();
    assert!(apply_remembered_mame_style(&store, "Arcade", "sf2", &exe, &mut args).is_none());
    assert_eq!(args, base_args(), "own settings add nothing");
}

#[test]
fn nothing_remembered_unsupported_or_another_emulator_adds_nothing() {
    let (_install, exe) = install();
    let dir = tempfile::tempdir().unwrap();
    let mut args = base_args();
    // No store file.
    assert!(
        apply_remembered_mame_style(
            &dir.path().join("none.json"),
            "Arcade",
            "sf2",
            &exe,
            &mut args
        )
        .is_none()
    );
    // A style this install lacks (no xbr chain).
    let (_s, store) = store_with(&DisplayChoice::game(
        MAME_EMULATOR_ID,
        "Arcade",
        "sf2",
        Some(VisualPreset::SmoothHd),
    ));
    assert!(apply_remembered_mame_style(&store, "Arcade", "sf2", &exe, &mut args).is_none());
    // A RetroArch choice for the same game is not MAME's.
    let (_s2, store2) = store_with(&DisplayChoice::game(
        "retroarch",
        "Arcade",
        "sf2",
        Some(VisualPreset::ClassicCrt),
    ));
    assert!(apply_remembered_mame_style(&store2, "Arcade", "sf2", &exe, &mut args).is_none());
    assert_eq!(args, base_args());
}

#[test]
fn applying_a_style_writes_nothing_beside_the_store() {
    let (install_dir, exe) = install();
    let (store_dir, store) = store_with(&DisplayChoice::game(
        MAME_EMULATOR_ID,
        "Arcade",
        "sf2",
        Some(VisualPreset::ModernRetro),
    ));
    let count = |dir: &Path| fs::read_dir(dir).unwrap().count();
    let (before_install, before_store) = (count(install_dir.path()), count(store_dir.path()));
    let mut args = base_args();
    apply_remembered_mame_style(&store, "Arcade", "sf2", &exe, &mut args).unwrap();
    assert_eq!(count(install_dir.path()), before_install);
    assert_eq!(count(store_dir.path()), before_store);
}

#[test]
fn the_installations_artwork_is_added_after_the_persons_own_artpath() {
    let (install_dir, exe) = install();
    let caps = MameDisplayCapabilities::discover(Some(&exe));
    let args = style_arguments(VisualPreset::ClassicCrt, &caps, "mine;more").unwrap();
    let want = format!("mine;more;{}", install_dir.path().join("artwork").display());
    assert_eq!(args[4], "-artpath");
    assert_eq!(args[5], OsString::from(want));
    assert_eq!(args[3], install_dir.path().join("bgfx").as_os_str());
}

#[test]
fn the_persons_artpath_is_read_from_their_ini_else_mames_default() {
    assert_eq!(user_artpath(None), "artwork");
    assert_eq!(user_artpath(Some("rompath /r\n")), "artwork");
    assert_eq!(
        user_artpath(Some("rompath /r\nartpath  /my/art;artwork\n")),
        "/my/art;artwork"
    );
    assert_eq!(user_artpath(Some("artpath\t\"/a b\"\n")), "/a b");
    // A longer key that merely starts with the name is not the setting.
    assert_eq!(user_artpath(Some("artpath_extra /x\n")), "artwork");
    assert_eq!(user_artpath(Some("artpath\n")), "artwork");
}
