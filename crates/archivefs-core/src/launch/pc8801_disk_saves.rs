//! PC-8801 games save into their disks, and RetroArch's QUASI88 core throws
//! every disk write away at exit unless its "Save to disk image" option is on
//! (it is off by default). Turning that on for the core would also let it
//! write into original disk images, so it is turned on for one kept set only:
//! RetroArch reads an options file named after the folder its content is in,
//! and a set's folder (`launch::game_working_copy`) is named by 24 digits of
//! its own digest, which no library folder is. `retroarch.cfg`, the core's
//! options and every other file are left as they are.
//!
//! RetroArch (1.21) reads that file instead of the core's options, not on top
//! of them: an option missing from it gets the core's default, and RetroArch
//! then saves every option there. One option alone cannot be overridden, so
//! the file starts as a copy of the options in use. From then on it is
//! independent: later changes to the core's options do not reach the set. It
//! is made once and never written again; one that is already there and turns
//! disk writes off is the person's choice, and Play is refused instead.

use std::path::{Path, PathBuf};

use super::game_working_copy::create_whole as create;
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileRef, config_key_occurrences, discover_retroarch_environment,
    resolve_configured_value,
};

const OPTION: &str = "q88_save_to_disk_image";
const OPTION_PREFIX: &str = "q88_";
const CORE: &str = "QUASI88";
const MAX_BYTES: u64 = 1024 * 1024;

fn read(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    let mut text = String::new();
    match std::fs::File::open(path) {
        Ok(file) => file
            .take(MAX_BYTES)
            .read_to_string(&mut text)
            .map(|_| Some(text))
            .map_err(|e| format!("{} could not be read: {e}", path.display())),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("{} could not be read: {e}", path.display())),
    }
}

/// The value RetroArch uses for `key`: the first of repeated ones.
fn value(text: &str, key: &str) -> Option<String> {
    config_key_occurrences(text, &[key])
        .occurrences
        .into_iter()
        .next()
        .map(|(_, _, value)| value)
}

/// Turns on disk writes for the set `started` (its playlist) belongs to.
pub(super) fn keep_writes_to(started: &Path, wanted: &ProfileRef) -> Result<(), String> {
    let environment = DiscoveryEnvironment::from_process_environment();
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
        .map_err(|error| format!("RetroArch could not be inspected: {error}"))?;
    let profile = report
        .profiles
        .iter()
        .find(|profile| {
            profile.profile_kind == wanted.profile_kind && profile.scope == wanted.scope
        })
        .ok_or("the selected RetroArch settings could not be found")?;
    let home = environment.home.as_ref().map(PathBuf::from);
    enable(
        Path::new(&profile.config_file.path.display),
        home.as_deref(),
        started,
    )
}

fn enable(config: &Path, home: Option<&Path>, started: &Path) -> Result<(), String> {
    let settings = read(config)?.ok_or("RetroArch settings could not be read")?;
    let parent = config.parent().ok_or("RetroArch settings have no folder")?;
    let path_of = |key: &str| -> Option<PathBuf> {
        let raw = value(&settings, key).filter(|raw| !raw.is_empty() && raw != "default")?;
        let resolved = match home {
            Some(home) => resolve_configured_value(&raw, home)?,
            None => PathBuf::from(raw),
        };
        resolved.is_absolute().then_some(resolved)
    };
    let on = |key: &str, default: bool| {
        value(&settings, key).map_or(default, |v| matches!(v.as_str(), "true" | "1"))
    };
    if !on("game_specific_options", true) {
        return Err(
            "what a game writes to its disks would be lost: RetroArch is set not to \
             load options for one folder. Turn on Settings > Configuration > \"Load \
             Content-Specific Core Options Automatically\" and try again"
                .into(),
        );
    }
    let set = started
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|name| name.len() == 24 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("this is not a set EmuWiz keeps")?;
    let folder = match path_of("rgui_config_directory") {
        Some(folder) => folder,
        None if value(&settings, "rgui_config_directory")
            .is_none_or(|raw| raw.is_empty() || raw == "default") =>
        {
            parent.join("config")
        }
        // Options in the wrong folder would not be read, and saves be lost.
        None => {
            return Err(
                "RetroArch's configuration folder (rgui_config_directory) is not one EmuWiz \
                 can follow"
                    .into(),
            );
        }
    }
    .join(CORE);
    // A game's own options come before its folder's.
    let own = started
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| folder.join(format!("{stem}.opt")))
        .ok_or("the disk list has no name")?;
    if let Some(text) = read(&own)?
        && value(&text, OPTION).as_deref() != Some("enabled")
    {
        return Err(format!(
            "your saves would be lost: RetroArch's options for games named like this one ({}) do \
             not turn \"Save to disk image\" on, and EmuWiz does not change them. Rename or move \
             that file away and try again: EmuWiz then turns saving on for its private copy of \
             the game only. Turning it on in that file is not advised, as it would also apply to \
             an original disk of the same name",
            own.display()
        ));
    }
    let target = folder.join(format!("{set}.opt"));
    if std::fs::symlink_metadata(&target).is_ok() {
        return match value(&read(&target)?.unwrap_or_default(), OPTION).as_deref() {
            Some("enabled") => Ok(()),
            _ => Err(format!(
                "your saves would be lost: RetroArch's options for EmuWiz's private copy of this \
                 game ({}) do not turn \"Save to disk image\" on, and EmuWiz does not change \
                 options that are already there. With RetroArch closed, set {OPTION} = \
                 \"enabled\" in that file, or rename it and EmuWiz will make a new one. That file \
                 applies to the private copy only: your original game is never written. Leave the \
                 option off in QUASI88's general options",
                target.display()
            )),
        };
    }
    // The core's other options stay what they are.
    let mut files = Vec::new();
    if !on("global_core_options", false) {
        files.push(folder.join(format!("{CORE}.opt")));
    }
    files.push(
        path_of("core_options_path").unwrap_or_else(|| parent.join("retroarch-core-options.cfg")),
    );
    let mut text = None;
    for file in files {
        text = read(&file)?;
        if text.is_some() {
            break;
        }
    }
    let text = text.unwrap_or_default();
    let mut kept: String = text
        .strip_prefix('\u{feff}')
        .unwrap_or(&text)
        .lines()
        .filter(|line| {
            line.split_once('=').is_some_and(|(name, _)| {
                name.trim().starts_with(OPTION_PREFIX) && name.trim() != OPTION
            })
        })
        .flat_map(|line| [line, "\n"])
        .collect();
    kept.push_str(&format!("{OPTION} = \"enabled\"\n"));
    std::fs::create_dir_all(&folder)
        .map_err(|error| error.to_string())
        .and_then(|()| create(&target, kept.as_bytes()))
        .map_err(|error| {
            format!("disk writes could not be turned on for this game's private copy: {error}")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SET: &str = "0123456789abcdef01234567";
    const NO: &str = "q88_cpu_clock = \"8\"\nq88_save_to_disk_image = \"disabled\"\n";

    struct Profile(tempfile::TempDir);

    impl Profile {
        fn new(settings: &str, files: &[(&str, &str)]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let settings = settings.replace("ROOT", dir.path().to_str().unwrap());
            fs::write(dir.path().join("retroarch.cfg"), settings).unwrap();
            for (name, text) in files {
                let path = dir.path().join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(dir)
        }

        fn enable(&self, started: &str) -> Result<(), String> {
            enable(
                &self.0.path().join("retroarch.cfg"),
                None,
                Path::new(started),
            )
        }

        fn text(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.path().join(name)).ok()
        }
    }

    fn started() -> String {
        format!("/data/game-working/{SET}/Ys (Disk A).m3u")
    }

    #[test]
    fn only_the_kept_set_s_own_options_turn_writes_on() {
        let own = format!("config/QUASI88/{SET}.opt");
        let profile = Profile::new("", &[("config/QUASI88/QUASI88.opt", NO)]);
        profile.enable(&started()).unwrap();
        assert_eq!(
            profile.text(&own).unwrap(),
            "q88_cpu_clock = \"8\"\nq88_save_to_disk_image = \"enabled\"\n"
        );
        assert_eq!(profile.text("config/QUASI88/QUASI88.opt").unwrap(), NO);
        assert_eq!(profile.text("retroarch.cfg").unwrap(), "");
        // What RetroArch or the person saved there since is left alone, and
        // so independent of the core's options.
        let since =
            "# mine\nother = \"1\"\nq88_cpu_clock = \"4\"\nq88_save_to_disk_image = \"enabled\"\n";
        fs::write(profile.0.path().join(&own), since).unwrap();
        profile.enable(&started()).unwrap();
        assert_eq!(profile.text(&own).unwrap(), since);
        // No options at all yet, and a folder of the user's choosing.
        let profile = Profile::new("rgui_config_directory = \"ROOT/elsewhere\"", &[]);
        profile.enable(&started()).unwrap();
        assert!(
            profile
                .text(&format!("elsewhere/QUASI88/{SET}.opt"))
                .is_some()
        );
        // One shared options file holds other cores' options too.
        let profile = Profile::new(
            "global_core_options = \"true\"\ncore_options_path = \"ROOT/all.opt\"",
            &[("all.opt", "puae_model = \"A500\"\nq88_cpu_clock = \"8\"\n")],
        );
        profile.enable(&started()).unwrap();
        assert_eq!(
            profile.text(&own).unwrap(),
            "q88_cpu_clock = \"8\"\nq88_save_to_disk_image = \"enabled\"\n"
        );
    }

    #[test]
    fn anything_that_would_lose_saves_or_reach_an_original_is_refused() {
        // A library folder is never named like a set's.
        for content in ["/library/pc88/Ys (Disk A).d88", "/data/0123/Ys.m3u"] {
            let profile = Profile::new("", &[]);
            assert!(profile.enable(content).is_err());
            assert!(!profile.0.path().join("config").exists());
        }
        for settings in [
            "game_specific_options = \"false\"",
            "rgui_config_directory = \":/config\"",
        ] {
            let profile = Profile::new(settings, &[]);
            assert!(profile.enable(&started()).is_err(), "{settings}");
        }
        // This file would apply to an original of that name too.
        let profile = Profile::new("", &[("config/QUASI88/Ys (Disk A).opt", NO)]);
        let refusal = profile.enable(&started()).unwrap_err();
        assert!(refusal.contains("move that file away"), "{refusal}");
        assert!(refusal.contains("is not advised"), "{refusal}");
        assert_eq!(profile.text("config/QUASI88/Ys (Disk A).opt").unwrap(), NO);
        assert!(profile.text(&format!("config/QUASI88/{SET}.opt")).is_none());
    }

    #[test]
    fn the_first_of_repeated_options_counts_as_in_retroarch() {
        let on = "q88_save_to_disk_image = \"enabled\"\n";
        let off_first = format!("{NO}{on}");
        let on_first = format!("{on}{NO}");
        for name in [
            format!("config/QUASI88/{SET}.opt"),
            "config/QUASI88/Ys (Disk A).opt".to_string(),
        ] {
            let profile = Profile::new("", &[(&name, &off_first)]);
            assert!(profile.enable(&started()).is_err(), "{name}");
            let profile = Profile::new("", &[(&name, &on_first)]);
            profile.enable(&started()).unwrap();
        }
        let profile = Profile::new(
            "game_specific_options = \"false\"\ngame_specific_options = \"true\"\n",
            &[],
        );
        assert!(profile.enable(&started()).is_err());
    }

    #[test]
    fn options_already_there_for_the_set_are_never_changed() {
        let own = format!("config/QUASI88/{SET}.opt");
        for text in [NO, "q88_cpu_clock = \"8\"\n", ""] {
            let profile = Profile::new("", &[(&own, text)]);
            let refusal = profile.enable(&started()).unwrap_err();
            assert!(refusal.contains(&own), "{refusal}");
            assert!(
                refusal.contains("set q88_save_to_disk_image = \"enabled\" in that file")
                    && refusal.contains("private copy only: your original game is never written"),
                "{refusal}"
            );
            assert_eq!(profile.text(&own).unwrap(), text);
        }
        // Nor one reached through a link, or a link that leads nowhere.
        let profile = Profile::new("", &[("mine.opt", NO), ("config/QUASI88/QUASI88.opt", NO)]);
        let link = profile.0.path().join(&own);
        std::os::unix::fs::symlink(profile.0.path().join("mine.opt"), &link).unwrap();
        assert!(profile.enable(&started()).is_err());
        assert_eq!(profile.text("mine.opt").unwrap(), NO);
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("nowhere", &link).unwrap();
        assert!(profile.enable(&started()).is_err());
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    }
}
