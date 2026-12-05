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

/// An installed title's own `PARAM.SFO`: one bounded read of one real file
/// (a link is refused, never followed); `None` when it cannot be read or is
/// not a `PARAM.SFO`.
pub(crate) fn installed_param_sfo(folder: &Path) -> Option<crate::param_sfo::SfoObservation> {
    use std::io::Read;
    let file =
        crate::launch::process_spawn::open_regular_file_nonblocking(&folder.join("PARAM.SFO"))
            .ok()?;
    let mut bytes = Vec::new();
    file.take(crate::param_sfo::MAX_SFO_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    crate::param_sfo::parse_param_sfo(&bytes)
}

/// The title ID an installed title's own `PARAM.SFO` states; `None` when it
/// cannot be read.
fn installed_title_id_from_sfo(folder: &Path) -> Option<String> {
    installed_param_sfo(folder)?
        .get_text("TITLE_ID")
        .map(str::to_string)
}

/// `rpcs3 --no-gui <boot>`, for a boot file inside the RPCS3 profile the
/// binding belongs to. Nothing outside that profile is shown to a Flatpak
/// RPCS3. The caller has checked what `boot` is.
pub(crate) fn rpcs3_boot_command(
    binding: &Rpcs3LaunchBinding,
    boot: PathBuf,
) -> Result<PreparedProcessCommand, String> {
    let arguments = binding
        .installation
        .wrap_arguments(
            &VisibilityPlan::new(),
            vec![OsString::from("--no-gui"), boot.into()],
        )
        .map_err(|error| error.to_string())?;
    Ok(PreparedProcessCommand {
        executable: binding.executable.clone(),
        arguments,
        working_directory: None,
    })
}

/// The command that starts a title RPCS3 has installed, exactly as RPCS3
/// itself accepts it: `rpcs3 --no-gui <dev_hdd0>/game/<TITLE_ID>/USRDIR/EBOOT.BIN`
/// (measured with 0.0.42: "Booting application from command line").
///
/// Refused in plain words unless the title is installed in THIS profile
/// ([`ps3_title_is_installed`]) and its own `PARAM.SFO` states the same
/// title ID as its folder and as `expected_title_id` (the library entry's).
/// Nothing outside the profile is shown to a Flatpak RPCS3. Whether the game
/// then boots is RPCS3's matter (it needs the PS3 system software).
pub fn installed_ps3_title_play_command(
    binding: &Rpcs3LaunchBinding,
    dev_hdd0: &Path,
    expected_title_id: &str,
) -> Result<PreparedProcessCommand, String> {
    if !ps3_title_is_installed(dev_hdd0, expected_title_id) {
        return Err(format!(
            "{expected_title_id} is not installed in this RPCS3 profile"
        ));
    }
    let folder = dev_hdd0.join("game").join(expected_title_id);
    match installed_title_id_from_sfo(&folder) {
        Some(stated) if stated == expected_title_id => {}
        Some(stated) => {
            return Err(format!(
                "the installed game says it is {stated}, not {expected_title_id}"
            ));
        }
        None => return Err("the installed game's PARAM.SFO could not be read".into()),
    }
    rpcs3_boot_command(binding, folder.join("USRDIR").join("EBOOT.BIN"))
}

/// What a PS3 package is to the player, in the words Blue shows. A package
/// row is never "Playable" (that is an extracted game folder or disc image).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ps3PackageStatus {
    /// The game this package installs is in the RPCS3 profile.
    Installed,
    /// A free game package: it can be handed to RPCS3's installer now.
    ReadyToInstall,
    /// Something the package needs is not there; the lines say what.
    Incomplete(Vec<String>),
    /// Everything is there, but EmuWiz does not install this kind of
    /// package yet; the sentence says why.
    NotOfferedYet(String),
    /// The package (or the RPCS3 profile) could not be read.
    CouldNotBeChecked(String),
}

impl Ps3PackageStatus {
    /// The one status word, the same on the card and on the launch page.
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Installed => "Installed",
            Self::ReadyToInstall => "Ready to install",
            Self::Incomplete(_) => "Incomplete",
            Self::NotOfferedYet(_) => "Cannot be installed by EmuWiz yet",
            Self::CouldNotBeChecked(_) => "Could not be checked",
        }
    }

    /// One sentence: what the status means and what to do next.
    pub fn sentence(&self) -> String {
        match self {
            Self::Installed => "This game is installed in RPCS3. Choose Play.".into(),
            Self::ReadyToInstall => {
                "This game is a package: RPCS3 installs it before it can be played. \
                 Choose Install Game."
                    .into()
            }
            Self::Incomplete(missing) => format!(
                "This game cannot be installed or played yet: {} it needs {} missing.",
                match missing.len() {
                    1 => "1 file".to_string(),
                    count => format!("{count} files"),
                },
                if missing.len() == 1 { "is" } else { "are" }
            ),
            Self::NotOfferedYet(why) => why.clone(),
            Self::CouldNotBeChecked(reason) => format!("Could not be checked: {reason}"),
        }
    }

    pub fn can_install(&self) -> bool {
        matches!(self, Self::ReadyToInstall)
    }
}

/// The status of one observed package against one RPCS3 profile.
/// `fact` is [`crate::ps3_packages::observe_package`]'s answer.
pub fn ps3_package_status(
    fact: &Result<crate::ps3_packages::PackageFact, String>,
    dev_hdd0: &Path,
) -> Ps3PackageStatus {
    use crate::ps3_packages::{LicenceNeed, PackageClass};
    let fact = match fact {
        Ok(fact) => fact,
        Err(reason) => return Ps3PackageStatus::CouldNotBeChecked(reason.clone()),
    };
    let game_installed = fact
        .title_id
        .as_deref()
        .is_some_and(|title| ps3_title_is_installed(dev_hdd0, title));
    match fact.class {
        PackageClass::Game if game_installed => Ps3PackageStatus::Installed,
        PackageClass::Game => match (fact.licence_need, &fact.licence) {
            (LicenceNeed::NotNeeded, _) => Ps3PackageStatus::ReadyToInstall,
            (LicenceNeed::Required, None) => Ps3PackageStatus::Incomplete(vec![format!(
                "{}.rap (the licence file for this package)",
                fact.content_id
            )]),
            (LicenceNeed::Required, Some(_)) => Ps3PackageStatus::NotOfferedYet(
                "This package needs a licence file: found. EmuWiz cannot install packages \
                 that need a licence file yet; install it from RPCS3 itself."
                    .into(),
            ),
            (LicenceNeed::NotStated, _) => Ps3PackageStatus::NotOfferedYet(
                "This package does not say which licence it needs, so EmuWiz does not \
                 install it; install it from RPCS3 itself."
                    .into(),
            ),
        },
        // Measured with RPCS3 0.0.42: the package installs, but its game
        // (USRDIR/CONTENT/EBOOT.PBP) is skipped and no EBOOT.BIN exists, so
        // there is nothing RPCS3 can start.
        PackageClass::Ps1Classic => Ps3PackageStatus::NotOfferedYet(
            "PS1 Classic: RPCS3 can install this package but cannot play PS1 Classics.".into(),
        ),
        // Measured the same way: USRDIR/ISO.BIN.ENC and no EBOOT.BIN.
        PackageClass::Ps2Classic => Ps3PackageStatus::NotOfferedYet(
            "PS2 Classic: RPCS3 can install this package but cannot play PS2 Classics.".into(),
        ),
        PackageClass::GameData if !game_installed => Ps3PackageStatus::Incomplete(vec![
            "the game this data belongs to (it is not installed in RPCS3)".into(),
        ]),
        PackageClass::GameData => Ps3PackageStatus::NotOfferedYet(
            "Game data (update or add-on). EmuWiz does not install game data yet; install \
             it from RPCS3 itself."
                .into(),
        ),
        PackageClass::Other | PackageClass::NotStated => Ps3PackageStatus::NotOfferedYet(
            "This package is not a game, or does not say what it is, so EmuWiz does not \
             install it."
                .into(),
        ),
    }
}

/// Bytes free for an unprivileged user on the filesystem holding `path`.
pub fn free_bytes_at(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: statvfs fills its fixed-size output structure.
    if unsafe { libc::statvfs(name.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so the structure is initialised.
    let stats = unsafe { stats.assume_init() };
    Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

/// What "Before you install" shows, all measured before anything is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps3InstallPreview {
    /// Where RPCS3 installs: `<dev_hdd0>/game/`.
    pub install_folder: PathBuf,
    /// The package's content size: what the install adds, to the nearest the
    /// package states.
    pub needed_bytes: u64,
    /// Free space there; `None` when it could not be measured.
    pub free_bytes: Option<u64>,
}

impl Ps3InstallPreview {
    pub fn measure(dev_hdd0: &Path, fact: &crate::ps3_packages::PackageFact) -> Self {
        let install_folder = dev_hdd0.join("game");
        let free_bytes = install_folder
            .ancestors()
            .find(|folder| folder.exists())
            .and_then(free_bytes_at);
        Self {
            install_folder,
            needed_bytes: fact.content_size.max(fact.size),
            free_bytes,
        }
    }

    /// How many bytes are missing; `None` when there is room. Unmeasured
    /// free space counts as not enough: Install stays off until it is known.
    pub fn shortfall(&self) -> Option<u64> {
        match self.free_bytes {
            Some(free) if free >= self.needed_bytes => None,
            Some(free) => Some(self.needed_bytes - free),
            None => Some(self.needed_bytes),
        }
    }
}

/// The install flow's fixed wording (GAME ID's ruling, 2026-12-05).
pub mod wording {
    pub const PREVIEW_HEADING: &str = "Before you install";
    pub const PREVIEW_CONFIRM_NOTE: &str =
        "RPCS3 will open and ask you to confirm. Choose Install there.";
    pub const INSTALL_NOW: &str = "Install now";
    pub const INSTALL_NOW_NOTE: &str = "Nothing is installed until you confirm in RPCS3.";
    pub const CANCEL: &str = "Cancel";
    pub const INSTALL_GAME: &str = "Install Game";
    pub const CHECK_AGAIN: &str = "Check again";
    pub const ORIGINALS_NOTE: &str = "The package file is only read; it is not changed.";
    pub const STARTING: &str = "Starting RPCS3…";
    pub const OPEN: &str = "RPCS3 is open. Choose Install there, wait for it to finish, then \
                            close RPCS3. EmuWiz will check the result when RPCS3 closes.";
    pub const STOP_WAITING: &str = "Stop waiting";
    pub const STOP_WAITING_HOVER: &str =
        "EmuWiz stops waiting. RPCS3 stays open and nothing it is doing is interrupted.";
    pub const CHECKING: &str = "Checking what RPCS3 installed…";
    pub const RESULT_INSTALLED: &str = "Installed. This game is ready to play.";
    pub const RESULT_NOT_INSTALLED: &str = "Not installed: RPCS3 was closed before the game \
                                            was installed. Nothing of EmuWiz's was changed; \
                                            choose Install Game to try again.";
    pub const RESULT_COULD_NOT_START: &str = "RPCS3 could not be started: ";
    pub const STOPPED_WAITING: &str =
        "EmuWiz stopped waiting. Choose Check again after you close RPCS3.";
    pub const INCOMPLETE_REMEDY: &str =
        "Add the missing files to the game's folder, then choose Check again.";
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
    fn fact(
        class: crate::ps3_packages::PackageClass,
        need: crate::ps3_packages::LicenceNeed,
        licence: bool,
    ) -> Result<crate::ps3_packages::PackageFact, String> {
        Ok(crate::ps3_packages::PackageFact {
            path: PathBuf::from("/games/ps3/Game.pkg"),
            content_id: "EP0101-NPEB00747_00-FROGGER000000001".into(),
            title_id: Some("NPEB00747".into()),
            class,
            licence_need: need,
            licence: licence.then(|| PathBuf::from("/games/ps3/exdata/x.rap")),
            size: 1000,
            content_size: 900,
        })
    }

    #[test]
    fn a_package_gets_one_status_and_only_a_free_game_can_be_installed() {
        use crate::ps3_packages::{LicenceNeed, PackageClass};
        let dir = tempfile::tempdir().unwrap();
        let hdd = dir.path().join("dev_hdd0");
        let status = |fact| ps3_package_status(&fact, &hdd);
        let free = status(fact(PackageClass::Game, LicenceNeed::NotNeeded, false));
        assert_eq!(free.badge(), "Ready to install");
        assert!(free.can_install());
        let unlicensed = status(fact(PackageClass::Game, LicenceNeed::Required, false));
        assert_eq!(unlicensed.badge(), "Incomplete");
        assert_eq!(
            unlicensed.sentence(),
            "This game cannot be installed or played yet: 1 file it needs is missing."
        );
        for other in [
            status(fact(PackageClass::Game, LicenceNeed::Required, true)),
            status(fact(PackageClass::Game, LicenceNeed::NotStated, false)),
            status(fact(PackageClass::GameData, LicenceNeed::NotNeeded, false)),
            status(fact(PackageClass::Other, LicenceNeed::NotNeeded, false)),
            status(Err("the file is shorter than its header says".into())),
            unlicensed,
        ] {
            assert!(!other.can_install(), "{other:?}");
        }
        assert_eq!(
            status(Err("unreadable".into())).badge(),
            "Could not be checked"
        );
        // Once RPCS3 has the game, the same package says so.
        install(&hdd, "NPEB00747", true);
        let installed = status(fact(PackageClass::Game, LicenceNeed::NotNeeded, false));
        assert_eq!(installed.badge(), "Installed");
        assert!(!installed.can_install());
    }

    #[test]
    fn the_preview_measures_space_and_never_calls_unknown_space_enough() {
        let dir = tempfile::tempdir().unwrap();
        let hdd = dir.path().join("profile").join("dev_hdd0");
        let fact = fact(
            crate::ps3_packages::PackageClass::Game,
            crate::ps3_packages::LicenceNeed::NotNeeded,
            false,
        )
        .unwrap();
        let preview = Ps3InstallPreview::measure(&hdd, &fact);
        assert_eq!(preview.install_folder, hdd.join("game"));
        assert_eq!(preview.needed_bytes, 1000);
        assert!(preview.free_bytes.is_some());
        let short = Ps3InstallPreview {
            free_bytes: Some(400),
            ..preview.clone()
        };
        assert_eq!(short.shortfall(), Some(600));
        let unknown = Ps3InstallPreview {
            free_bytes: None,
            ..preview
        };
        assert_eq!(unknown.shortfall(), Some(1000));
    }
    /// A minimal PARAM.SFO with one text entry, TITLE_ID.
    fn sfo_with_title(title_id: &str) -> Vec<u8> {
        let key = b"TITLE_ID\0";
        let mut value = title_id.as_bytes().to_vec();
        value.push(0);
        let key_table = 20 + 16;
        let data_table = key_table + key.len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"\0PSF");
        out.extend_from_slice(&0x0101_u32.to_le_bytes());
        out.extend_from_slice(&key_table.to_le_bytes());
        out.extend_from_slice(&data_table.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0x0204_u16.to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(key);
        out.extend_from_slice(&value);
        out
    }

    #[test]
    fn an_installed_title_gets_a_play_command_and_a_mismatch_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let hdd = dir.path().join("dev_hdd0");
        let native = Rpcs3LaunchBinding {
            executable: PathBuf::from("/opt/rpcs3/rpcs3"),
            installation: LaunchInstallation::Native,
        };
        install(&hdd, "NPEB00747", true);
        let folder = hdd.join("game").join("NPEB00747");
        fs::write(folder.join("PARAM.SFO"), sfo_with_title("NPEB00747")).unwrap();
        let command = installed_ps3_title_play_command(&native, &hdd, "NPEB00747").unwrap();
        assert_eq!(
            command.arguments,
            vec![
                OsString::from("--no-gui"),
                folder.join("USRDIR").join("EBOOT.BIN").into()
            ]
        );
        // The folder is named for one game but holds another's PARAM.SFO.
        fs::write(folder.join("PARAM.SFO"), sfo_with_title("NPUB30060")).unwrap();
        let refusal = installed_ps3_title_play_command(&native, &hdd, "NPEB00747").unwrap_err();
        assert!(refusal.contains("NPUB30060"), "{refusal}");
        // An unreadable PARAM.SFO, a half-installed title and a title that is
        // not there are all refused.
        fs::write(folder.join("PARAM.SFO"), b"not an sfo").unwrap();
        assert!(installed_ps3_title_play_command(&native, &hdd, "NPEB00747").is_err());
        install(&hdd, "NPEA00004", false);
        assert!(installed_ps3_title_play_command(&native, &hdd, "NPEA00004").is_err());
        assert!(installed_ps3_title_play_command(&native, &hdd, "NPUA80012").is_err());
    }
}
