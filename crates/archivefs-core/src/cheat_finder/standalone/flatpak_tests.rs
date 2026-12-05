use super::*;

fn app(scratch: &Path) -> FlatpakApp {
    FlatpakApp {
        system: false,
        flatpak: "/usr/bin/flatpak".into(),
        user_dir: "/home/player/.local/share/flatpak".into(),
        app_id: "org.example.Emulator".into(),
        commit: None,
        read_write: vec![scratch.to_path_buf()],
        read_only: vec!["/games/game.iso".into()],
        devices: Devices::GraphicsOnly,
        must_not_write: vec!["/home/player/.var/app/org.example.Emulator".into()],
        inside_environment: vec![("XDG_RUNTIME_DIR".into(), scratch.join("run"))],
        extra_options: Vec::new(),
    }
}

fn texts(arguments: &[OsString]) -> Vec<String> {
    arguments
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn the_whole_method_is_in_the_launch() {
    let scratch = Path::new("/session/scratch");
    let plan = app(scratch)
        .plan(scratch, vec!["--game".into()], vec![scratch.join("run/s")])
        .unwrap();
    let run = texts(&plan.arguments);
    assert_eq!(plan.program, PathBuf::from("/usr/bin/flatpak"));
    assert_eq!(&run[..2], ["run", "--user"]);
    let mut system_wide = app(scratch);
    system_wide.system = true;
    let plan = system_wide.plan(scratch, Vec::new(), Vec::new()).unwrap();
    assert!(plan.arguments.iter().any(|a| a == "--system"));
    assert!(!plan.arguments.iter().any(|a| a == "--user"));
    for option in [
        "--nofilesystem=host:reset",
        "--nofilesystem=home",
        "--unshare=network",
        "--filesystem=/session/scratch",
        "--filesystem=/games/game.iso:ro",
        "--nodevice=all",
        "--device=dri",
        "--env=XDG_RUNTIME_DIR=/session/scratch/run",
    ] {
        assert!(run.iter().any(|a| a == option), "{option}");
    }
    assert_eq!(&run[run.len() - 2..], ["org.example.Emulator", "--game"]);
    assert_eq!(
        plan.environment,
        vec![(
            OsString::from("FLATPAK_USER_DIR"),
            OsString::from("/home/player/.local/share/flatpak")
        )]
    );
}

#[test]
fn the_proof_runs_in_the_same_sandbox_and_checks_every_point() {
    let scratch = Path::new("/session/scratch");
    let plan = app(scratch).plan(scratch, Vec::new(), Vec::new()).unwrap();
    let proof = plan.preflight.unwrap();
    let (run, check) = (texts(&plan.arguments), texts(&proof.arguments));
    // Same options as the launch, up to the application.
    let options = run.len() - 1;
    assert_eq!(&check[..options], &run[..options]);
    assert_eq!(
        &check[options..options + 3],
        ["--command=sh", "org.example.Emulator", "-c"]
    );
    let script = check.last().unwrap();
    assert!(script.contains("'/session/scratch/home/.var/app/org.example.Emulator'/*"));
    assert!(script.contains("test -w '/session/scratch'"));
    assert!(script.contains("test -e '/games/game.iso' && test -w '/games/game.iso'"));
    assert!(script.contains("test -e '/home/player/.var/app/org.example.Emulator'"));
    assert!(script.contains("/dev/input"));
    assert_eq!(proof.expect, PROVEN);
}

#[test]
fn the_proof_script_does_what_it_says() {
    // Run the script itself with a plain shell: proven when the folders are
    // as required, refused when a protected path can be written.
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap().join("scratch");
    let mut app = app(&scratch);
    app.devices = Devices::AsInstalled;
    let config = app.app_data(&scratch).join("config");
    std::fs::create_dir_all(&config).unwrap();
    let protected = scratch.parent().unwrap().join("players-card");
    std::fs::write(&protected, b"card").unwrap();
    app.read_only = Vec::new();
    app.must_not_write = vec![scratch.parent().unwrap().join("absent")];
    let run = |app: &FlatpakApp| {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(app.proof_script(&scratch).unwrap())
            .env_clear()
            .env("XDG_CONFIG_HOME", &config)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    assert_eq!(run(&app), (true, PROVEN.to_string()));
    app.must_not_write = vec![protected];
    assert_eq!(run(&app), (false, "writable\n".to_string()));
}

#[test]
fn a_write_grant_outside_the_session_folder_is_refused() {
    let scratch = Path::new("/session/scratch");
    let mut outside = app(scratch);
    outside.read_write.push("/home/player".into());
    assert!(outside.plan(scratch, Vec::new(), Vec::new()).is_err());
    let mut stepping = app(scratch);
    stepping.read_write = vec!["/session/scratch/../other".into()];
    assert!(stepping.plan(scratch, Vec::new(), Vec::new()).is_err());
    let mut id = app(scratch);
    id.app_id = "--filesystem=host".into();
    assert!(id.plan(scratch, Vec::new(), Vec::new()).is_err());
}
