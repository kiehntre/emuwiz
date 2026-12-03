//! The CAPS/SPS plugin check for Amiga IPF floppies.
//!
//! IPF preservation images are decoded by the SPS library (`capsimg.so`),
//! which RetroArch's PUAE core loads from RetroArch's system folder. Without
//! it the core boots to an empty drive, so an IPF launch is refused with a
//! clear reason instead.

use std::path::Path;

/// The plugin file PUAE looks for in RetroArch's system folder.
pub const CAPS_PLUGIN_FILE: &str = "capsimg.so";

/// Whether this launch is an Amiga IPF that needs the plugin.
pub fn needs_caps_plugin(platform_id: &str, content: &Path) -> bool {
    platform_id == "Amiga"
        && content
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ipf"))
}

/// The libretro cores that load the plugin from RetroArch's system folder
/// (PUAE and its frozen 2021 branch).
pub const CAPS_CORE_STEMS: &[&str] = &["puae", "puae2021"];

/// Ok when the selected core is a PUAE build: the plugin check proves
/// nothing for any other core.
pub fn require_caps_core(core_stem: &str) -> Result<(), String> {
    if CAPS_CORE_STEMS.contains(&core_stem) {
        Ok(())
    } else {
        Err(format!(
            "Amiga IPF games start only with RetroArch's PUAE core, which reads the CAPS/SPS plugin; the selected core is {core_stem}."
        ))
    }
}

/// The ELF machine this build runs on, which a loadable plugin must match.
fn host_elf_machine() -> Option<u16> {
    match std::env::consts::ARCH {
        "x86_64" => Some(62),
        "aarch64" => Some(183),
        _ => None,
    }
}

/// Ok when `capsimg.so` in the system folder is a regular file (not a link)
/// holding a 64-bit little-endian ELF shared object for this machine, i.e.
/// one RetroArch on this host could load.
pub fn require_caps_plugin(system_directory: Option<&Path>) -> Result<(), String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(directory) = system_directory else {
        return Err("Amiga IPF games need the CAPS/SPS plugin (capsimg.so) in RetroArch's system folder, and RetroArch's system folder could not be found.".into());
    };
    let plugin = directory.join(CAPS_PLUGIN_FILE);
    let missing = || {
        format!(
            "Amiga IPF games need the CAPS/SPS plugin (capsimg.so), which is not in RetroArch's system folder ({}).",
            directory.display()
        )
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&plugin)
    else {
        return Err(missing());
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
    {
        return Err(missing());
    }
    let mut header = [0u8; 20];
    let loadable = file.read_exact(&mut header).is_ok()
        && header[..4] == *b"\x7fELF"
        && header[4] == 2 // 64-bit
        && header[5] == 1 // little-endian
        && u16::from_le_bytes([header[16], header[17]]) == 3 // shared object
        && host_elf_machine() == Some(u16::from_le_bytes([header[18], header[19]]));
    if loadable {
        Ok(())
    } else {
        Err(format!(
            "The CAPS/SPS plugin in RetroArch's system folder ({}) is not a library this computer can load; install the build for this machine.",
            plugin.display()
        ))
    }
}

/// FS-UAE reads IPF through the same SPS library, loaded as a plugin:
/// `<plugins dir>/CAPSImg/Plugin.ini` beside
/// `<plugins dir>/CAPSImg/Linux/<arch>/capsimg.so`.
pub const FSUAE_PLUGIN_FOLDER: &str = "CAPSImg";
const FSUAE_PLUGIN_INI: &str = "[plugin]\nname = CAPSImg\nversion = 5.1\n";
/// Largest FS-UAE configuration read for its folder settings.
const MAX_FSUAE_CONFIG_BYTES: u64 = 256 * 1024;

/// FS-UAE's name for this machine's plugin sub-folder.
fn fsuae_arch_folder() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86-64"),
        _ => None,
    }
}

/// The plugins folder FS-UAE uses with `config`: its `plugins_dir`, else
/// `<base_dir>/Plugins`, else FS-UAE's default `~/Documents/FS-UAE/Plugins`.
/// Read only; relative values are refused (FS-UAE would resolve them
/// against folders EmuWiz cannot see).
pub fn fsuae_plugins_dir(config: &Path, home: &Path) -> std::path::PathBuf {
    use std::io::Read;
    let mut text = String::new();
    if let Ok(file) = crate::launch::process_spawn::open_regular_file_nonblocking(config) {
        let _ = file.take(MAX_FSUAE_CONFIG_BYTES).read_to_string(&mut text);
    }
    let setting = |wanted: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim().eq_ignore_ascii_case(wanted))
                .then(|| std::path::PathBuf::from(value.trim()))
                .filter(|path| path.is_absolute())
        })
    };
    setting("plugins_dir")
        .or_else(|| setting("base_dir").map(|base| base.join("Plugins")))
        .unwrap_or_else(|| home.join("Documents/FS-UAE/Plugins"))
}

/// The two files FS-UAE needs for IPF, for the setup step to name.
pub fn fsuae_caps_plugin_files(
    plugins_dir: &Path,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let folder = plugins_dir.join(FSUAE_PLUGIN_FOLDER);
    let library = folder
        .join("Linux")
        .join(fsuae_arch_folder()?)
        .join(CAPS_PLUGIN_FILE);
    Some((folder.join("Plugin.ini"), library))
}

/// What to put in `Plugin.ini` (shown to the person; EmuWiz writes nothing).
pub fn fsuae_plugin_ini_text() -> &'static str {
    FSUAE_PLUGIN_INI
}

/// Ok when FS-UAE can load the IPF plugin from `plugins_dir`: a regular
/// `Plugin.ini` and a loadable `capsimg.so` for this machine (the same
/// library check as RetroArch's). Otherwise a reason that names the
/// missing file and what to put there.
pub fn require_fsuae_caps_plugin(plugins_dir: &Path) -> Result<(), String> {
    let Some((ini, library)) = fsuae_caps_plugin_files(plugins_dir) else {
        return Err("FS-UAE's IPF plugin has no build for this kind of computer.".into());
    };
    let regular = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
    };
    let setup = || {
        format!(
            "Copy capsimg.so (the same file RetroArch's PUAE core uses) to {} and create {} containing:\n{}",
            library.display(),
            ini.display(),
            FSUAE_PLUGIN_INI
        )
    };
    if !regular(&ini) {
        return Err(format!(
            "FS-UAE needs its IPF plugin to start Amiga IPF games, and {} is missing. {}",
            ini.display(),
            setup()
        ));
    }
    let folder = library.parent().expect("the library has a folder");
    require_caps_plugin(Some(folder)).map_err(|_| {
        format!(
            "FS-UAE needs its IPF plugin to start Amiga IPF games, and {} is missing or not a library this computer can load. {}",
            library.display(),
            setup()
        )
    })
}

/// RetroArch's system folders on this computer (where PUAE's `capsimg.so`
/// lives), read only. Used as the source for installing FS-UAE's plugin.
pub fn retroarch_system_folders() -> Vec<std::path::PathBuf> {
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, PathPurpose, discover_retroarch_environment,
    };
    let filesystem = crate::emulator_environment::HostReadOnlyFilesystem;
    let environment = DiscoveryEnvironment::from_process_environment();
    let Ok(report) = discover_retroarch_environment(&filesystem, &environment) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    for profile in &report.profiles {
        for path in &profile.paths {
            if path.purpose == PathPurpose::System
                && let Some(resolved) = &path.resolved_path
                && !resolved.lossy
            {
                let folder = std::path::PathBuf::from(&resolved.display);
                if !folders.contains(&folder) {
                    folders.push(folder);
                }
            }
        }
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_amiga_ipf_needs_the_plugin() {
        assert!(needs_caps_plugin(
            "Amiga",
            Path::new("/g/Klax (Europe).IPF")
        ));
        assert!(!needs_caps_plugin("Amiga", Path::new("/g/a.adf")));
        assert!(!needs_caps_plugin("Amiga", Path::new("/g/a.hdf")));
        assert!(!needs_caps_plugin("AtariST", Path::new("/g/a.ipf")));
    }

    #[test]
    fn the_plugin_must_be_a_real_non_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(require_caps_plugin(None).is_err());
        let missing = require_caps_plugin(Some(dir.path())).unwrap_err();
        assert!(missing.contains("capsimg.so"), "{missing}");

        let plugin = dir.path().join(CAPS_PLUGIN_FILE);
        std::fs::write(&plugin, b"").unwrap();
        assert!(require_caps_plugin(Some(dir.path())).is_err(), "empty file");

        std::fs::remove_file(&plugin).unwrap();
        let elsewhere = dir.path().join("real.so");
        std::fs::write(&elsewhere, b"ELF").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &plugin).unwrap();
        assert!(require_caps_plugin(Some(dir.path())).is_err(), "symlink");

        std::fs::remove_file(&plugin).unwrap();
        std::fs::write(&plugin, b"ELF").unwrap();
        assert!(
            require_caps_plugin(Some(dir.path())).is_err(),
            "not an ELF library"
        );

        std::fs::remove_file(&plugin).unwrap();
        std::fs::write(&plugin, elf_header(host_elf_machine().unwrap_or(62), 3)).unwrap();
        assert!(require_caps_plugin(Some(dir.path())).is_ok());

        std::fs::remove_file(&plugin).unwrap();
        std::fs::write(&plugin, elf_header(40, 3)).unwrap();
        assert!(
            require_caps_plugin(Some(dir.path())).is_err(),
            "ARM32 build"
        );

        std::fs::remove_file(&plugin).unwrap();
        std::fs::write(&plugin, elf_header(host_elf_machine().unwrap_or(62), 2)).unwrap();
        assert!(
            require_caps_plugin(Some(dir.path())).is_err(),
            "executable, not a library"
        );
    }

    #[test]
    fn fsuae_plugins_folder_follows_the_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config = dir.path().join("Default.fs-uae");
        // No configuration: FS-UAE's own default.
        assert_eq!(
            fsuae_plugins_dir(&config, &home),
            home.join("Documents/FS-UAE/Plugins")
        );
        std::fs::write(&config, "[fs-uae]\nbase_dir = /data/fsuae\n").unwrap();
        assert_eq!(
            fsuae_plugins_dir(&config, &home),
            Path::new("/data/fsuae/Plugins")
        );
        std::fs::write(
            &config,
            "[fs-uae]\nbase_dir = /data/fsuae\nplugins_dir = /opt/plugins\n",
        )
        .unwrap();
        assert_eq!(fsuae_plugins_dir(&config, &home), Path::new("/opt/plugins"));
        // A relative folder is never trusted.
        std::fs::write(&config, "plugins_dir = Plugins\n").unwrap();
        assert_eq!(
            fsuae_plugins_dir(&config, &home),
            home.join("Documents/FS-UAE/Plugins")
        );
    }

    #[test]
    fn fsuae_needs_both_plugin_files() {
        let dir = tempfile::tempdir().unwrap();
        let plugins = dir.path();
        let Some((ini, library)) = fsuae_caps_plugin_files(plugins) else {
            return; // no FS-UAE plugin build for this machine
        };
        let missing = require_fsuae_caps_plugin(plugins).unwrap_err();
        assert!(missing.contains("Plugin.ini"), "{missing}");
        assert!(missing.contains("capsimg.so"), "{missing}");
        std::fs::create_dir_all(library.parent().unwrap()).unwrap();
        std::fs::write(&ini, fsuae_plugin_ini_text()).unwrap();
        let error = require_fsuae_caps_plugin(plugins).unwrap_err();
        assert!(error.contains("not a library"), "{error}");
        std::fs::write(&library, elf_header(host_elf_machine().unwrap_or(62), 3)).unwrap();
        assert!(require_fsuae_caps_plugin(plugins).is_ok());
        std::fs::remove_file(&ini).unwrap();
        assert!(require_fsuae_caps_plugin(plugins).is_err(), "no Plugin.ini");
    }

    fn elf_header(machine: u16, kind: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[16..18].copy_from_slice(&kind.to_le_bytes());
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes
    }

    #[test]
    fn only_the_puae_core_reads_the_plugin() {
        assert!(require_caps_core("puae").is_ok());
        assert!(require_caps_core("puae2021").is_ok());
        assert!(require_caps_core("uae4arm").is_err());
    }
}
