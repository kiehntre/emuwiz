//! PS3 package games and RPCS3: which titles a profile has installed, and the
//! one command that hands a package to RPCS3's own installer.
//!
//! EmuWiz never unpacks a package itself and never writes into an RPCS3
//! profile. `rpcs3 --installpkg <file>` opens RPCS3's own "PKG Installation"
//! window; nothing is installed until the player confirms there, RPCS3 prints
//! no progress and does not close by itself afterwards (measured with the
//! 0.0.42 Flatpak build). The result is therefore read back from the profile
//! with [`ps3_title_is_installed`] once RPCS3 has closed.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::launch::installation::{InstallationError, VisibilityPlan};
use crate::launch::process_spawn::PreparedProcessCommand;
use crate::patch_manager::Rpcs3LaunchBinding;

/// A PS3 title ID as RPCS3 names its install folder: four capital letters and
/// five digits (`NPEB00747`).
pub fn valid_ps3_title_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 9
        && bytes[..4].iter().all(u8::is_ascii_uppercase)
        && bytes[4..].iter().all(u8::is_ascii_digit)
}

fn real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// The folder RPCS3 installs a title into: `<dev_hdd0>/game/<TITLE_ID>`.
pub fn installed_ps3_title_folder(dev_hdd0: &Path, title_id: &str) -> Option<PathBuf> {
    valid_ps3_title_id(title_id).then(|| dev_hdd0.join("game").join(title_id))
}

/// Whether the profile holds a startable install of `title_id`: its folder
/// with `PARAM.SFO` and `USRDIR/EBOOT.BIN`, each a real file (no links). A
/// folder holding only game data (an update or add-on without the game) is
/// not an installed game.
pub fn ps3_title_is_installed(dev_hdd0: &Path, title_id: &str) -> bool {
    installed_ps3_title_folder(dev_hdd0, title_id).is_some_and(|folder| {
        real_directory(&folder)
            && real_file(&folder.join("PARAM.SFO"))
            && real_directory(&folder.join("USRDIR"))
            && real_file(&folder.join("USRDIR").join("EBOOT.BIN"))
    })
}

/// The title IDs of every startable install in the profile. Reads folder
/// names and the presence of two files per title; never file contents. An
/// unreadable or missing `game` folder gives an empty set.
pub fn installed_ps3_title_ids(dev_hdd0: &Path) -> BTreeSet<String> {
    let Ok(entries) = fs::read_dir(dev_hdd0.join("game")) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| ps3_title_is_installed(dev_hdd0, name))
        .collect()
}

/// Why a package cannot be handed to RPCS3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rpcs3PackageInstallRefusal {
    /// Not an absolute path to a real `.pkg` file.
    PackageUnusable(String),
    Installation(InstallationError),
}

impl std::fmt::Display for Rpcs3PackageInstallRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PackageUnusable(reason) => write!(formatter, "{reason}"),
            Self::Installation(error) => write!(formatter, "{error}"),
        }
    }
}

/// The command that opens RPCS3's own installer for one package:
/// `rpcs3 --installpkg <real package file>`. `package` is the real file (a
/// library row reached through a link is resolved by the caller through the
/// shared link gate first). A Flatpak RPCS3 is granted exactly that file,
/// read-only; nothing else is added to what it can see.
pub fn rpcs3_install_package_command(
    binding: &Rpcs3LaunchBinding,
    package: &Path,
) -> Result<PreparedProcessCommand, Rpcs3PackageInstallRefusal> {
    let is_package = package
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"));
    if !package.is_absolute() || !is_package || !real_file(package) {
        return Err(Rpcs3PackageInstallRefusal::PackageUnusable(
            "the package is not a real .pkg file at an absolute path".into(),
        ));
    }
    let mut visibility = VisibilityPlan::new();
    visibility.read_only(package, "the PS3 package to install");
    let arguments = binding
        .installation
        .wrap_arguments(
            &visibility,
            vec![OsString::from("--installpkg"), package.into()],
        )
        .map_err(Rpcs3PackageInstallRefusal::Installation)?;
    Ok(PreparedProcessCommand {
        executable: binding.executable.clone(),
        arguments,
        working_directory: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::installation::LaunchInstallation;

    fn install(dev_hdd0: &Path, title: &str, with_eboot: bool) {
        let folder = dev_hdd0.join("game").join(title);
        fs::create_dir_all(folder.join("USRDIR")).unwrap();
        fs::write(folder.join("PARAM.SFO"), b"sfo").unwrap();
        if with_eboot {
            fs::write(folder.join("USRDIR").join("EBOOT.BIN"), b"self").unwrap();
        }
    }

    #[test]
    fn only_complete_real_title_folders_count_as_installed() {
        let dir = tempfile::tempdir().unwrap();
        let hdd = dir.path().join("dev_hdd0");
        install(&hdd, "NPEB00747", true);
        // Game data without the game (an update or add-on installed alone).
        install(&hdd, "NPUB30060", false);
        // RPCS3's own bookkeeping and odd names are not titles.
        fs::create_dir_all(hdd.join("game").join("$locks")).unwrap();
        install(&hdd, "not-a-title", true);
        // A link is never followed.
        std::os::unix::fs::symlink(
            hdd.join("game").join("NPEB00747"),
            hdd.join("game").join("NPEA00004"),
        )
        .unwrap();
        assert_eq!(
            installed_ps3_title_ids(&hdd),
            BTreeSet::from(["NPEB00747".to_string()])
        );
        assert!(ps3_title_is_installed(&hdd, "NPEB00747"));
        assert!(!ps3_title_is_installed(&hdd, "NPUB30060"));
        assert!(!ps3_title_is_installed(&hdd, "NPEA00004"));
        assert!(!ps3_title_is_installed(&hdd, "../NPEB00747"));
        assert!(installed_ps3_title_ids(&dir.path().join("absent")).is_empty());
    }

    #[test]
    fn the_install_command_hands_rpcs3_exactly_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("Free Game.pkg");
        fs::write(&package, b"\x7fPKG").unwrap();
        let native = Rpcs3LaunchBinding {
            executable: PathBuf::from("/opt/rpcs3/rpcs3"),
            installation: LaunchInstallation::Native,
        };
        let command = rpcs3_install_package_command(&native, &package).unwrap();
        assert_eq!(
            command.arguments,
            vec![OsString::from("--installpkg"), package.clone().into()]
        );
        let flatpak = Rpcs3LaunchBinding {
            executable: PathBuf::from("/usr/bin/flatpak"),
            installation: LaunchInstallation::flatpak("net.rpcs3.RPCS3").unwrap(),
        };
        let command = rpcs3_install_package_command(&flatpak, &package).unwrap();
        let text: Vec<String> = command
            .arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text.first().map(String::as_str), Some("run"));
        assert_eq!(text[text.len() - 3], "net.rpcs3.RPCS3");
        assert_eq!(text[text.len() - 2], "--installpkg");
        let grants: Vec<&String> = text
            .iter()
            .filter(|argument| argument.starts_with("--filesystem="))
            .collect();
        assert_eq!(
            grants,
            vec![&format!("--filesystem={}:ro", package.display())]
        );
        // A link, a folder or another kind of file is not handed over.
        let link = dir.path().join("Link.pkg");
        std::os::unix::fs::symlink(&package, &link).unwrap();
        let other = dir.path().join("Free Game.iso");
        fs::write(&other, b"x").unwrap();
        for bad in [
            link.as_path(),
            other.as_path(),
            dir.path(),
            Path::new("x.pkg"),
        ] {
            assert!(matches!(
                rpcs3_install_package_command(&native, bad),
                Err(Rpcs3PackageInstallRefusal::PackageUnusable(_))
            ));
        }
    }
}
