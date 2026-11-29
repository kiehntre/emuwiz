//! PC-8801 games save into their disks, and RetroArch's QUASI88 core throws
//! every disk write away at exit unless its "Save to disk image" option is on
//! (it is off by default). A game would report a successful save and lose it,
//! so a PC-8801 game from an archive is not started until the option is on.
//! RetroArch's settings are read, never changed.

use std::path::{Path, PathBuf};

use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileRef, RetroArchEnvironmentReport, resolve_configured_value,
};

const OPTION: &str = "q88_save_to_disk_image";
const CORE: &str = "QUASI88";
const MAX_BYTES: u64 = 1024 * 1024;

const OFF: &str = "QUASI88 is set to discard what a game writes to its disks, so in-game saves \
     would be lost. In RetroArch, start any PC-8801 game, open Quick Menu > Core Options, turn \
     on \"Save to disk image\", then try again";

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

/// Why a PC-8801 game from an archive would lose its saves with this profile;
/// empty means it would not. `content_stem` is the name RetroArch knows the
/// game by, which may have options of its own.
pub fn findings(
    report: &RetroArchEnvironmentReport,
    wanted: &ProfileRef,
    environment: &DiscoveryEnvironment,
    content_stem: Option<&str>,
) -> Vec<String> {
    let Some(profile) = report.profiles.iter().find(|profile| {
        profile.profile_kind == wanted.profile_kind && profile.scope == wanted.scope
    }) else {
        return vec!["the selected RetroArch settings could not be found".into()];
    };
    let home = environment.home.as_ref().map(PathBuf::from);
    match disk_writes_kept(
        Path::new(&profile.config_file.path.display),
        home.as_deref(),
        content_stem,
    ) {
        Ok(true) => Vec::new(),
        Ok(false) => vec![OFF.into()],
        Err(detail) => vec![detail],
    }
}

/// Whether the option is on, read from the options file RetroArch would use:
/// the game's own, else the shared one, else the core's.
fn disk_writes_kept(
    config: &Path,
    home: Option<&Path>,
    content_stem: Option<&str>,
) -> Result<bool, String> {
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
    let folder = path_of("rgui_config_directory")
        .unwrap_or_else(|| parent.join("config"))
        .join(CORE);
    let mut files = Vec::new();
    if on("game_specific_options", true)
        && let Some(stem) = content_stem
    {
        files.push(folder.join(format!("{stem}.opt")));
    }
    if !on("global_core_options", false) {
        files.push(folder.join(format!("{CORE}.opt")));
    }
    files.push(
        path_of("core_options_path").unwrap_or_else(|| parent.join("retroarch-core-options.cfg")),
    );
    for file in files {
        if let Some(text) = read(&file)? {
            return Ok(value(&text, OPTION).as_deref() == Some("enabled"));
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn check(settings: &str, files: &[(&str, &str)], stem: Option<&str>) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let settings = settings.replace("ROOT", root.to_str().unwrap());
        fs::write(root.join("retroarch.cfg"), settings).unwrap();
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        disk_writes_kept(&root.join("retroarch.cfg"), None, stem).unwrap()
    }

    const ON: &str = "q88_basic_mode = \"N88 V2\"\nq88_save_to_disk_image = \"enabled\"\n";
    const NO: &str = "q88_save_to_disk_image = \"disabled\"\n";

    #[test]
    fn the_core_s_own_options_decide_and_off_is_the_default() {
        assert!(!check("", &[], None));
        assert!(check("", &[("config/QUASI88/QUASI88.opt", ON)], None));
        assert!(!check("", &[("config/QUASI88/QUASI88.opt", NO)], None));
        assert!(!check("", &[("config/QUASI88/QUASI88.opt", "")], None));
        assert!(check(
            "rgui_config_directory = \"ROOT/elsewhere\"",
            &[("elsewhere/QUASI88/QUASI88.opt", ON)],
            None
        ));
    }

    #[test]
    fn the_file_retroarch_would_use_is_the_one_read() {
        // A game's own options replace the core's.
        let both = [
            ("config/QUASI88/QUASI88.opt", ON),
            ("config/QUASI88/Ys (Disk A).opt", NO),
        ];
        assert!(!check("", &both, Some("Ys (Disk A)")));
        assert!(check("", &both, Some("Hydlide")));
        assert!(check(
            "game_specific_options = \"false\"",
            &both,
            Some("Ys (Disk A)")
        ));
        // With one shared file, the core's is not used.
        let shared = "global_core_options = \"true\"\ncore_options_path = \"ROOT/all.opt\"";
        assert!(!check(shared, &[("config/QUASI88/QUASI88.opt", ON)], None));
        assert!(check(shared, &[("all.opt", ON)], None));
        assert!(check(
            "global_core_options = \"true\"",
            &[("retroarch-core-options.cfg", ON)],
            None
        ));
    }
}
