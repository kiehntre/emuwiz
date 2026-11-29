//! PC-8801 games save into their disks, and RetroArch's QUASI88 core throws
//! every disk write away at exit unless its "Save to disk image" option is on
//! (it is off by default). Turning that on for the core would also let it
//! write into original disk images, so it is turned on for one kept set only:
//! RetroArch reads an options file named after the folder its content is in,
//! and a set's folder (`launch::game_working_copy`) is named by 24 digits of
//! its own digest, which no library folder is. `retroarch.cfg`, the core's
//! options and every other file are left as they are.

use std::path::{Path, PathBuf};

use super::game_working_copy::replace;
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileRef, discover_retroarch_environment, resolve_configured_value,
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

/// The last value `key` is given, unquoted.
fn value(text: &str, key: &str) -> Option<String> {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| name.trim() == key)
        .map(|(_, raw)| raw.trim().trim_matches('"').to_string())
        .next_back()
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
    let folder = path_of("rgui_config_directory")
        .unwrap_or_else(|| parent.join("config"))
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
            "what the game writes to its disks would be lost: RetroArch has options for this \
             game alone ({}) with \"Save to disk image\" off",
            own.display()
        ));
    }
    let target = folder.join(format!("{set}.opt"));
    let mut text = read(&target)?;
    if text.is_none() {
        // The core's other options stay what they are.
        let mut files = Vec::new();
        if !on("global_core_options", false) {
            files.push(folder.join(format!("{CORE}.opt")));
        }
        files.push(
            path_of("core_options_path")
                .unwrap_or_else(|| parent.join("retroarch-core-options.cfg")),
        );
        for file in files {
            text = read(&file)?;
            if text.is_some() {
                break;
            }
        }
    }
    let text = text.unwrap_or_default();
    if value(&text, OPTION).as_deref() == Some("enabled")
        && std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file())
    {
        return Ok(());
    }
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
        .and_then(|()| replace(&target, kept.as_bytes()))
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
        // What RetroArch saved there since is kept, and writes stay on.
        fs::write(
            profile.0.path().join(&own),
            "q88_cpu_clock = \"4\"\nq88_save_to_disk_image = \"disabled\"\n",
        )
        .unwrap();
        profile.enable(&started()).unwrap();
        assert_eq!(
            profile.text(&own).unwrap(),
            "q88_cpu_clock = \"4\"\nq88_save_to_disk_image = \"enabled\"\n"
        );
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
        let profile = Profile::new("game_specific_options = \"false\"", &[]);
        assert!(profile.enable(&started()).is_err());
        let profile = Profile::new("", &[("config/QUASI88/Ys (Disk A).opt", NO)]);
        assert!(profile.enable(&started()).is_err());
        assert!(profile.text(&format!("config/QUASI88/{SET}.opt")).is_none());
    }
}
