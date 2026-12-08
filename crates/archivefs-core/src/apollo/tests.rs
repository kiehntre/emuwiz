use std::collections::BTreeSet;
use std::io::Write;

use super::fsuae::*;
use super::store::*;
use super::{FSUAE_EMULATOR_ID as FSUAE, VisualPreset};

fn all_shaders() -> FsUaeDisplayCapabilities {
    FsUaeDisplayCapabilities {
        shaders: ["sharp-bilinear", "super-xbr-3p", "xbrz4x", "crt", "hq2x"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        source: None,
    }
}

fn args(list: Vec<std::ffi::OsString>) -> Vec<String> {
    list.into_iter().map(|a| a.into_string().unwrap()).collect()
}

#[test]
fn every_style_maps_to_real_fsuae_options_and_keeps_the_amiga_shape() {
    let caps = all_shaders();
    for preset in VisualPreset::ALL {
        let options = args(fsuae_preset_arguments(preset, &caps).unwrap());
        assert!(
            options.contains(&"--keep_aspect=1".to_string()),
            "{preset:?}"
        );
        assert!(
            options.iter().any(|o| o.starts_with("--shader=")),
            "{preset:?}"
        );
        assert!(
            options.iter().any(|o| o.starts_with("--scanlines=")),
            "{preset:?}"
        );
    }
    assert_eq!(
        args(fsuae_preset_arguments(VisualPreset::ClassicCrt, &caps).unwrap()),
        [
            "--keep_aspect=1",
            "--texture_filter=linear",
            "--shader=crt",
            "--scanlines=0",
            "--zoom=auto"
        ]
    );
    // Original switches off any shader or scanlines the person's own
    // configuration may have set.
    assert_eq!(
        args(fsuae_preset_arguments(VisualPreset::Original, &caps).unwrap()),
        [
            "--keep_aspect=1",
            "--texture_filter=nearest",
            "--shader=none",
            "--scanlines=0",
            "--zoom=auto"
        ]
    );
}

#[test]
fn a_style_whose_shader_is_not_installed_is_never_offered() {
    let none = FsUaeDisplayCapabilities::default();
    let offered: Vec<_> = fsuae_supported_presets(&none)
        .into_iter()
        .filter(|(_, ok)| ok.is_ok())
        .map(|(p, _)| p)
        .collect();
    assert_eq!(offered, [VisualPreset::Original, VisualPreset::ModernRetro]);
    let refused = fsuae_preset_options(VisualPreset::ClassicCrt, &none).unwrap_err();
    assert_eq!(refused.missing_shader, "crt");
}

#[test]
fn shaders_are_read_from_the_installed_fs_uae_dat() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("usr/bin");
    let share = root.path().join("usr/share/fs-uae");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(bin.join("fs-uae"), b"").unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(share.join("fs-uae.dat")).unwrap());
    for name in [
        "share/fs-uae/shaders/crt.shader",
        "share/fs-uae/shaders/sharp-bilinear.shader",
        "share/fs-uae/shaders/nested/ignored.shader",
        "share/fs-uae/themes/x.png",
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
    let caps = detect_fsuae_capabilities(&bin.join("fs-uae"));
    assert_eq!(
        caps.shaders,
        BTreeSet::from(["crt".to_string(), "sharp-bilinear".to_string()])
    );
    assert!(fsuae_preset_options(VisualPreset::ClassicCrt, &caps).is_ok());
    assert!(fsuae_preset_options(VisualPreset::SmoothHd, &caps).is_err());
}

#[test]
fn an_unreadable_installation_offers_only_styles_without_shaders() {
    let caps = detect_fsuae_capabilities(std::path::Path::new("/nonexistent/apollo/bin/fs-uae"));
    assert!(caps.shaders.is_empty());
    assert!(caps.source.is_none());
}

#[test]
fn a_game_choice_beats_the_system_default_and_undo_restores_each_step() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let file = load_display_presets_at(&path).unwrap();
    assert!(effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).is_none());

    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::Balanced)),
    )
    .unwrap();
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", "dizzy", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let (choice, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).unwrap();
    assert_eq!(choice.preset, Some(VisualPreset::ClassicCrt));
    assert_eq!(source, DisplayChoiceSource::Game);
    let (other, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("other")).unwrap();
    assert_eq!(other.preset, Some(VisualPreset::Balanced));
    assert_eq!(source, DisplayChoiceSource::System);
    // A different emulator or system never sees these choices.
    assert!(effective_display_choice(&file, "amiberry", "Amiga", Some("dizzy")).is_none());
    assert!(effective_display_choice(&file, FSUAE, "Amiga CD32", Some("dizzy")).is_none());

    // Change the game's style, then restore its defaults.
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", "dizzy", Some(VisualPreset::SmoothHd)),
    )
    .unwrap();
    let game_slot = Slot::new(DisplayChoiceScope::Game, FSUAE, "Amiga", Some("dizzy"));
    clear_display_choice_at(&path, &game_slot).unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let (choice, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).unwrap();
    assert_eq!(
        (choice.preset, source),
        (Some(VisualPreset::Balanced), DisplayChoiceSource::System)
    );

    // Undo walks back: restore -> Smooth HD -> Classic CRT -> none -> no system default.
    let expect = [
        Some(VisualPreset::SmoothHd),
        Some(VisualPreset::ClassicCrt),
        Some(VisualPreset::Balanced),
    ];
    for preset in expect {
        assert_eq!(
            undo_display_change_at(&path).unwrap(),
            Some(game_slot.clone())
        );
        let file = load_display_presets_at(&path).unwrap();
        let effective = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy"))
            .and_then(|(c, _)| c.preset);
        assert_eq!(effective, preset);
    }
    let system_slot = Slot::new(DisplayChoiceScope::System, FSUAE, "Amiga", None);
    assert_eq!(undo_display_change_at(&path).unwrap(), Some(system_slot));
    let file = load_display_presets_at(&path).unwrap();
    assert!(file.choices.is_empty());
    assert_eq!(undo_display_change_at(&path).unwrap(), None);
}

#[test]
fn own_settings_for_one_game_overrides_a_system_style() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    set_display_choice_at(&path, &DisplayChoice::game(FSUAE, "Amiga", "dizzy", None)).unwrap();
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("dizzy"), exe).is_empty());
}

#[test]
fn launch_arguments_follow_the_choice_and_skip_an_unsupported_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("g"), exe).is_empty());
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ModernRetro)),
    )
    .unwrap();
    let got = args(fsuae_launch_display_arguments(
        &path,
        "Amiga",
        Some("g"),
        exe,
    ));
    assert!(got.contains(&"--scanlines=1".to_string()));
    // Classic CRT needs a shader this (unreadable) installation lacks: the
    // launch goes ahead with the emulator's own settings.
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("g"), exe).is_empty());
}

#[test]
fn an_unreadable_file_is_an_error_and_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    std::fs::write(&path, b"{ not json").unwrap();
    assert!(load_display_presets_at(&path).is_err());
    let result = set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::Original)),
    );
    assert!(result.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
    // Launch still goes ahead, with no style.
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", None, exe).is_empty());
}

#[test]
fn undo_history_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    for i in 0..(MAX_UNDO_STEPS + 10) {
        let preset = VisualPreset::ALL[i % VisualPreset::ALL.len()];
        set_display_choice_at(&path, &DisplayChoice::system(FSUAE, "Amiga", Some(preset))).unwrap();
    }
    assert_eq!(
        load_display_presets_at(&path).unwrap().history.len(),
        MAX_UNDO_STEPS
    );
}

#[test]
fn an_unidentified_game_keeps_its_style_by_contents() {
    // Same rule as launch preferences: the unverified key's file name part
    // is dropped, so a rename keeps the choice.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let digest = "0123456789abcdef";
    let before = format!("unverified:Dizzy.hdf:{digest}");
    let after = format!("unverified:Dizzy (renamed).hdf:{digest}");
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", &before, Some(VisualPreset::CartoonHd)),
    )
    .unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let found = effective_display_choice(&file, FSUAE, "Amiga", Some(&after));
    assert_eq!(found.unwrap().0.preset, Some(VisualPreset::CartoonHd));
}

// ---------------------------------------------------------------------
// RetroArch
// ---------------------------------------------------------------------

mod retroarch {
    use std::ffi::OsString;
    use std::path::Path;

    use super::super::RETROARCH_EMULATOR_ID as RA;
    use super::super::VisualPreset;
    use super::super::retroarch::*;
    use super::super::store::*;

    /// A RetroArch settings file and a shader folder holding `presets`.
    fn install(dir: &Path, driver: Option<&str>, presets: &[&str]) -> std::path::PathBuf {
        let config = dir.join("retroarch.cfg");
        let mut text = String::from("config_save_on_exit = \"true\"\n");
        if let Some(driver) = driver {
            text.push_str(&format!("video_driver = \"{driver}\"\n"));
        }
        std::fs::write(&config, text).unwrap();
        for preset in presets {
            let path = dir.join("shaders").join(preset);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "shaders = 1\n").unwrap();
        }
        config
    }

    const SLANG_ALL: &[&str] = &[
        "shaders_slang/nearest.slangp",
        "shaders_slang/pixel-art-scaling/sharp-bilinear-simple.slangp",
        "shaders_slang/edge-smoothing/xbr/super-xbr.slangp",
        "shaders_slang/edge-smoothing/xbrz/xbrz-freescale.slangp",
        "shaders_slang/crt/crt-geom.slangp",
        "shaders_slang/pixel-art-scaling/sharp-bilinear-scanlines.slangp",
    ];

    #[test]
    fn a_vulkan_retroarch_offers_every_style_from_its_own_slang_presets() {
        let temp = tempfile::tempdir().unwrap();
        let config = install(temp.path(), Some("vulkan"), SLANG_ALL);
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert_eq!(caps.language, Some(ShaderLanguage::Slang));
        for preset in VisualPreset::ALL {
            let path = caps.support(preset).unwrap();
            assert!(path.starts_with(temp.path()), "{preset:?}: {path:?}");
        }
        assert!(
            caps.support(VisualPreset::ClassicCrt)
                .unwrap()
                .ends_with("crt/crt-geom.slangp")
        );
    }

    #[test]
    fn a_missing_preset_or_a_driver_without_shaders_is_never_offered() {
        let temp = tempfile::tempdir().unwrap();
        let config = install(temp.path(), Some("vulkan"), &SLANG_ALL[..1]);
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert!(caps.support(VisualPreset::Original).is_ok());
        assert!(matches!(
            caps.support(VisualPreset::ClassicCrt),
            Err(RetroArchUnsupported::MissingPreset { .. })
        ));

        let other = tempfile::tempdir().unwrap();
        let config = install(other.path(), Some("sdl2"), SLANG_ALL);
        let caps = detect_retroarch_capabilities(&config, Some(&other.path().join("shaders")));
        assert!(caps.presets.is_empty());
        assert!(matches!(
            caps.support(VisualPreset::Original),
            Err(RetroArchUnsupported::NoShaderDriver { .. })
        ));
    }

    #[test]
    fn the_gl_driver_uses_glsl_presets_not_slang_ones() {
        let temp = tempfile::tempdir().unwrap();
        // No video_driver line: RetroArch's Linux default, "gl".
        let config = install(
            temp.path(),
            None,
            &[SLANG_ALL[4], "shaders_glsl/crt/crt-geom.glslp"],
        );
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert_eq!(caps.language, Some(ShaderLanguage::Glsl));
        assert!(
            caps.support(VisualPreset::ClassicCrt)
                .unwrap()
                .ends_with("shaders_glsl/crt/crt-geom.glslp")
        );
    }

    #[test]
    fn launch_settings_keep_the_real_file_unchanged_and_the_amiga_shape() {
        let text = appended_settings();
        assert_eq!(config_value(&text, "config_save_on_exit"), Some("false"));
        assert_eq!(
            config_value(&text, "aspect_ratio_index"),
            Some(CORE_PROVIDED_ASPECT_INDEX)
        );
    }

    #[test]
    fn arguments_join_an_existing_append_file_instead_of_replacing_it() {
        let mut arguments: Vec<OsString> = vec!["-L".into(), "core.so".into(), "game.hdf".into()];
        add_retroarch_display_arguments(
            &mut arguments,
            Path::new("/s/crt.slangp"),
            Path::new("/a.cfg"),
        );
        assert_eq!(
            arguments,
            [
                "-L",
                "core.so",
                "game.hdf",
                "--appendconfig",
                "/a.cfg",
                "--set-shader",
                "/s/crt.slangp"
            ]
            .map(OsString::from)
        );

        let mut arguments: Vec<OsString> = vec![
            "--appendconfig".into(),
            "/mine.cfg".into(),
            "game.hdf".into(),
        ];
        add_retroarch_display_arguments(
            &mut arguments,
            Path::new("/s/crt.slangp"),
            Path::new("/a.cfg"),
        );
        assert_eq!(arguments[1], OsString::from("/mine.cfg|/a.cfg"));
        assert_eq!(
            arguments.iter().filter(|a| *a == "--appendconfig").count(),
            1
        );
    }

    #[test]
    fn play_follows_the_remembered_choice_and_own_settings_add_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let config = install(temp.path(), Some("vulkan"), SLANG_ALL);
        let before = std::fs::read(&config).unwrap();
        let store = temp.path().join("display_presets.json");
        let out = temp.path().join("apollo");
        let shaders = temp.path().join("shaders");
        let run = |game: &str| {
            let mut arguments = Vec::new();
            let applied = apply_remembered_retroarch_style(
                &store,
                &out,
                "Amiga",
                Some(game),
                &config,
                Some(&shaders),
                &mut arguments,
            );
            (applied, arguments)
        };

        // Nothing remembered: the command is untouched.
        assert_eq!(run("dizzy"), (None, Vec::new()));

        set_display_choice_at(
            &store,
            &DisplayChoice::system(RA, "Amiga", Some(VisualPreset::ClassicCrt)),
        )
        .unwrap();
        let (applied, arguments) = run("dizzy");
        assert_eq!(applied, Some(VisualPreset::ClassicCrt));
        let appended = std::path::PathBuf::from(&arguments[1]);
        assert!(appended.starts_with(&out));
        assert_eq!(
            std::fs::read_to_string(appended).unwrap(),
            appended_settings()
        );
        assert!(Path::new(&arguments[3]).ends_with("crt/crt-geom.slangp"));

        // An FS-UAE choice never reaches RetroArch.
        set_display_choice_at(
            &store,
            &DisplayChoice::game(
                super::super::FSUAE_EMULATOR_ID,
                "Amiga",
                "other",
                Some(VisualPreset::SmoothHd),
            ),
        )
        .unwrap();
        assert_eq!(run("other").0, Some(VisualPreset::ClassicCrt));

        // "RetroArch's own settings" for one game adds nothing.
        set_display_choice_at(&store, &DisplayChoice::game(RA, "Amiga", "dizzy", None)).unwrap();
        assert_eq!(run("dizzy"), (None, Vec::new()));

        // The person's RetroArch settings file was only read.
        assert_eq!(std::fs::read(&config).unwrap(), before);
    }
}
