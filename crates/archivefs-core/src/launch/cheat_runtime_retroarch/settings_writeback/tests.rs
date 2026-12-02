use super::*;

const REAL: &str = "video_fullscreen = \"false\"\naudio_volume = \"0.000000\"\n\
input_player1_a = \"x\"\ncheat_database_path = \"/home/p/cheats\"\n";

struct Case {
    _d: tempfile::TempDir,
    w: SettingsWriteback,
}

fn case() -> Case {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("launch");
    fs::create_dir_all(root.join("profile")).unwrap();
    let real = d.path().join("retroarch.cfg");
    fs::write(&real, REAL).unwrap();
    let launched = "video_fullscreen = \"false\"\naudio_volume = \"0.000000\"\n\
input_player1_a = \"x\"\n# --- generated ---\ncheat_database_path = \"LAUNCH/cheats\"\n\
config_save_on_exit = \"true\"\n"
        .replace("LAUNCH", &root.to_string_lossy());
    let copy = root.join("profile/retroarch.cfg");
    fs::write(&copy, &launched).unwrap();
    Case {
        w: SettingsWriteback {
            copy,
            real,
            launched,
            real_sha256: sha256(REAL.as_bytes()),
            owned: vec!["cheat_database_path".into(), "config_save_on_exit".into()],
            launch_root: root,
            backup_dir: d.path().join("backups"),
        },
        _d: d,
    }
}

/// What RetroArch would save on exit after the person changed settings.
fn played(c: &Case, edits: &[(&str, &str)]) {
    let mut text = c.w.launched.clone();
    for (k, v) in edits {
        let mut out = String::new();
        let mut found = false;
        for line in text.lines() {
            if line.starts_with(&format!("{k} ")) {
                out.push_str(&format!("{k} = \"{v}\"\n"));
                found = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        if !found {
            out.push_str(&format!("{k} = \"{v}\"\n"));
        }
        text = out;
    }
    fs::write(&c.w.copy, text).unwrap();
}

#[test]
fn settings_changed_during_play_reach_the_players_file_with_a_backup() {
    let c = case();
    played(
        &c,
        &[
            ("video_fullscreen", "true"),
            ("audio_volume", "-3.000000"),
            // Never written back: owned, naming the launch, or new.
            ("cheat_database_path", "/elsewhere"),
            ("config_save_on_exit", "false"),
            ("menu_driver", "ozone"),
        ],
    );
    let r = write_back(&c.w);
    let Writeback::Saved { keys, backup } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(keys, &["video_fullscreen", "audio_volume"]);
    assert_eq!(fs::read_to_string(backup).unwrap(), REAL);
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert_eq!(
        now,
        "video_fullscreen = \"true\"\naudio_volume = \"-3.000000\"\ninput_player1_a = \"x\"\n\
cheat_database_path = \"/home/p/cheats\"\n"
    );
    assert!(r.words().contains("video_fullscreen"));
}

#[test]
fn nothing_is_written_when_nothing_changed_or_only_launch_keys_did() {
    let c = case();
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    played(
        &c,
        &[("cheat_database_path", "/x"), ("menu_driver", "ozone")],
    );
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), REAL);
    assert!(!c.w.backup_dir.exists());
}

#[test]
fn a_file_changed_meanwhile_wins_and_a_linked_file_is_never_written() {
    let c = case();
    played(&c, &[("video_fullscreen", "true")]);
    let other = format!("{REAL}menu_driver = \"rgui\"\n");
    fs::write(&c.w.real, &other).unwrap();
    let r = write_back(&c.w);
    assert!(
        matches!(&r, Writeback::NotSaved(why) if why.contains("changed while you played")),
        "{r:?}"
    );
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), other);
    // A link in place of the file: never followed.
    fs::remove_file(&c.w.real).unwrap();
    let target = c.w.backup_dir.with_file_name("target.cfg");
    fs::write(&target, REAL).unwrap();
    std::os::unix::fs::symlink(&target, &c.w.real).unwrap();
    assert!(matches!(write_back(&c.w), Writeback::NotSaved(_)));
    assert_eq!(fs::read_to_string(&target).unwrap(), REAL);
}

#[test]
fn cheat_memory_access_and_launch_settings_are_never_written_back() {
    let c = case();
    let mut launched = c.w.launched.clone();
    launched.push_str("stdin_cmd_enable = \"false\"\nnetwork_cmd_enable = \"false\"\n");
    let real = format!("{REAL}stdin_cmd_enable = \"false\"\nnetwork_cmd_enable = \"false\"\n");
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        launched: launched.clone(),
        real_sha256: sha256(real.as_bytes()),
        owned: Vec::new(),
        ..c.w.clone()
    };
    fs::write(
        &w.copy,
        launched
            .replace(
                "stdin_cmd_enable = \"false\"",
                "stdin_cmd_enable = \"true\"",
            )
            .replace(
                "network_cmd_enable = \"false\"",
                "network_cmd_enable = \"true\"",
            )
            .replace(
                "config_save_on_exit = \"true\"",
                "config_save_on_exit = \"false\"",
            ),
    )
    .unwrap();
    assert_eq!(write_back(&w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), real);
}

#[test]
fn save_on_exit_follows_the_players_own_setting() {
    use super::super::saves_settings_on_exit as on;
    assert!(on(None), "RetroArch's default");
    assert!(on(Some("video_driver = \"gl\"\n")));
    assert!(on(Some("config_save_on_exit = \"true\"\n")));
    assert!(!on(Some("config_save_on_exit = \"false\"\n")));
    assert!(!on(Some(
        "config_save_on_exit = \"true\"\nconfig_save_on_exit = false\n"
    )));
    assert!(on(Some("# config_save_on_exit = \"false\"\n")));
}

#[test]
fn global_core_options_stay_the_players_own() {
    use super::super::beside_the_settings as beside;
    let real = Path::new("/home/p/.config/retroarch/retroarch.cfg");
    let want = vec![(
        "core_options_path",
        "/home/p/.config/retroarch/retroarch-core-options.cfg".to_string(),
    )];
    assert_eq!(beside(None, real), want);
    assert_eq!(beside(Some("video_driver = \"gl\"\n"), real), want);
    assert_eq!(beside(Some("core_options_path = \"\"\n"), real), want);
    assert!(beside(Some("core_options_path = \"/x/all.opt\"\n"), real).is_empty());
}
