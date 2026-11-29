//! `dat recheck` never reads network or archive-mounted storage by itself:
//! a first-time check and a re-check, end to end, in a subprocess with
//! disposable roots, on a real FUSE mount of a local synthetic archive.
//! Skipped without Ratarmount, unless EMUWIZ_REQUIRE_FUSE_FIXTURE is set.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

// Both games: "abcd" and "efgh".
const DAT: &str = r#"<?xml version="1.0"?><datafile><header><id>17</id><name>Sega - 32X</name><description>Sega - 32X</description><version>1</version><author>No-Intro</author><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header><game name="Near (USA)"><description>Near (USA)</description><rom name="Near (USA).32x" size="4" sha1="81fe8bfe87576c3ecb22426f8e57847382917acf"/></game><game name="Far (USA)"><description>Far (USA)</description><rom name="Far (USA).32x" size="4" sha1="2aed8aa9f826c21ef07d5ee15b48eea06e9c8a62"/></game></datafile>"#;

struct World {
    root: tempfile::TempDir,
    mount: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(&self.mount)
            .status();
    }
}

impl World {
    fn new() -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        for folder in ["home", "data", "config", "cache", "tmp", "pack"] {
            fs::create_dir(base.join(folder)).unwrap();
        }
        let games = base.join("games/sega32x");
        let mount = games.join("remote");
        fs::create_dir_all(&mount).unwrap();
        fs::write(games.join("Near (USA).32x"), "abcd").unwrap();
        fs::write(base.join("pack/Far (USA).32x"), "efgh").unwrap();
        let dat = base.join("32x.dat");
        fs::write(&dat, DAT).unwrap();
        let seen = fs::metadata(&dat).unwrap();
        fs::write(
            base.join("config/config.toml"),
            format!(
                "mount_root = \"{0}/vr\"\nratarmount_bin = \"ratarmount\"\n[[source]]\npath = \"{0}/games\"\nenabled = true\ncreated_at = \"2026-08-25T13:20:00Z\"\n",
                base.display()
            ),
        )
        .unwrap();
        fs::write(
            base.join("config/dat_sources.toml"),
            format!(
                "[[sources]]\nid = \"229\"\ndisplay_name = \"No-Intro: Sega - 32X\"\npath = \"{}\"\nkind = \"file\"\nenabled = true\npriority = 100\nplatform = \"Sega 32X\"\norigin = \"fixture\"\nadded_unix_seconds = 1\nhealth_state = \"valid\"\nhealth_last_validated_unix_seconds = {1}\nhealth_detail = \"ok\"\nhealth_entry_count = 2\nhealth_rom_count = 2\nhealth_formats = [\"Logiqx XML\"]\nhealth_observed_size_bytes = {2}\nhealth_observed_modified_unix_seconds = {1}\n",
                dat.display(),
                seen.mtime(),
                seen.len()
            ),
        )
        .unwrap();
        let world = Self { root, mount };
        world.mount().then_some(world)
    }
    fn base(&self) -> PathBuf {
        fs::canonicalize(self.root.path()).unwrap()
    }
    fn far(&self) -> PathBuf {
        self.mount.join("Far (USA).32x")
    }
    fn mount(&self) -> bool {
        let archive = self.base().join("far.tar");
        let packed = Command::new("tar")
            .arg("cf")
            .arg(&archive)
            .arg("-C")
            .arg(self.base().join("pack"))
            .arg("Far (USA).32x")
            .status();
        assert!(packed.unwrap().success());
        let started = Command::new("ratarmount")
            .arg(&archive)
            .arg(&self.mount)
            .env("HOME", self.base().join("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let until = Instant::now() + Duration::from_secs(10);
        while !self.far().exists() {
            if !started.as_ref().is_ok_and(|s| s.success()) || Instant::now() > until {
                assert!(
                    std::env::var_os("EMUWIZ_REQUIRE_FUSE_FIXTURE").is_none(),
                    "the Ratarmount fixture could not be mounted: {started:?}"
                );
                eprintln!("skipped: no Ratarmount/FUSE here");
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
    fn cli(&self, args: &[&str]) -> Output {
        let base = self.base();
        Command::new(env!("CARGO_BIN_EXE_emuwiz-cli"))
            .env_clear()
            .env("HOME", base.join("home"))
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("EMUWIZ_DATA_HOME", base.join("data"))
            .env("EMUWIZ_CONFIG_HOME", base.join("config"))
            .env("EMUWIZ_CACHE_HOME", base.join("cache"))
            .env("XDG_CACHE_HOME", base.join("cache"))
            .env("TMPDIR", base.join("tmp"))
            .current_dir(&base)
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?}: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    }
    fn refused(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(!out.status.success(), "{args:?} was not refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }
    /// The library games with a verified result.
    fn verified(&self) -> Vec<String> {
        let conn = rusqlite::Connection::open(self.base().join("data/library.sqlite3")).unwrap();
        conn.prepare("SELECT CAST(a.file_name_cached AS TEXT) FROM library_dat_identities i JOIN archives a ON a.id = i.archive_id WHERE i.verification_state LIKE 'verified%' ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn name(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

#[test]
fn bulk_checks_skip_mounted_games_until_they_are_included_and_confirmed() {
    let Some(w) = World::new() else { return };
    let games = name(&w.base().join("games"));
    w.ok(&["source", "scan", &games]);

    // First time: listed as skipped, with its size; not read; local checked.
    let first = ["dat", "recheck", "--unchecked"];
    let text = w.ok(&first);
    assert!(
        text.contains("Games to match for the first time: 1"),
        "{text}"
    );
    assert!(
        text.contains("Skipped, not read (network or archive-mounted storage): 1 games, 4 bytes"),
        "{text}"
    );
    let text = w.ok(&["dat", "recheck", "--unchecked", "--confirm"]);
    assert!(text.contains("1 verified, 0 no match"), "{text}");
    assert_eq!(w.verified(), ["Near (USA).32x"]);

    // Included, it still needs the count and the size repeated.
    let include = ["dat", "recheck", "--unchecked", "--include-remote"];
    assert!(w.ok(&include).contains("1 games, at most 4 bytes to read"));
    for wrong in [
        vec![],
        vec!["--confirm-remote", "1:5"],
        vec!["--confirm-remote", "2:4"],
    ] {
        let mut args = include.to_vec();
        args.push("--confirm");
        args.extend(wrong);
        let error = w.refused(&args);
        assert!(error.contains("would read 1 games (4 bytes)"), "{error}");
        assert!(error.contains("--confirm-remote 1:4"), "{error}");
    }
    assert!(
        w.refused(&["dat", "recheck", "--confirm", "--confirm-remote", "1:4"])
            .contains("only for --include-remote")
    );
    assert_eq!(w.verified(), ["Near (USA).32x"]);
    w.ok(&[
        "dat",
        "recheck",
        "--unchecked",
        "--include-remote",
        "--confirm",
        "--confirm-remote",
        "1:4",
    ]);
    assert_eq!(w.verified(), ["Far (USA).32x", "Near (USA).32x"]);

    // A re-check: what the mounted game is now is not asked by a bulk run,
    // although its saved match is not current evidence.
    let text = w.ok(&["dat", "recheck"]);
    assert!(text.contains("1  remote skipped"), "{text}");
    assert!(text.contains("Eligible: 0"), "{text}");
    let saved = |w: &World| -> Vec<(i64, Vec<u8>)> {
        let conn = rusqlite::Connection::open(w.base().join("data/library.sqlite3")).unwrap();
        conn.prepare("SELECT archive_id, facts_json FROM library_dat_identities ORDER BY 1")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = saved(&w);
    let text = w.ok(&["dat", "recheck", "--confirm"]);
    assert!(text.contains("0 rows saved"), "{text}");
    assert_eq!(saved(&w), before);
    assert!(
        w.refused(&["dat", "recheck", "--include-remote", "--confirm"])
            .contains("--confirm-remote 1:4")
    );
    let text = w.ok(&[
        "dat",
        "recheck",
        "--include-remote",
        "--confirm",
        "--confirm-remote",
        "1:4",
    ]);
    assert!(text.contains("1 rows saved"), "{text}");

    // One game, wherever it is, needs no bulk confirmation.
    let far = name(&w.far());
    let text = w.ok(&["dat", "recheck", "--game", &far, "--confirm"]);
    assert!(text.contains("1 rows saved"), "{text}");
    assert!(
        w.refused(&["dat", "recheck", "--game", "/nowhere", "--confirm"])
            .contains("not in the library")
    );
}
