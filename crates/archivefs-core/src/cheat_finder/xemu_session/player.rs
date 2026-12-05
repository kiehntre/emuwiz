//! Starting a Cheat Finder session on the player's own xemu, from a game
//! file alone: the one way in for the command line and for Blue.
//!
//! Finds the player's xemu (the Flatpak when installed, else the program
//! EmuWiz found), reads which firmware and hard disk their settings name,
//! and starts the session on copies and over the hard disk without ever
//! writing it. Refusals are worded for a player: no terminal commands.

use std::path::PathBuf;

use super::super::disc_key;
use super::super::finder::StartFailure;
use super::super::kept_log::default_kept_logs_dir;
use super::super::profiles::{self, XEMU_PROFILE_ID};
use super::super::standalone::flatpak::Devices;
use super::super::standalone::run::{StandaloneArgs, StandaloneRun};
use super::super::standalone::{Environment, SaveChoice, Waits};
use super::super::verified_builds::{VerifiedBuilds, installed_flatpak_commit};
use super::super::xemu_backend::RETAIL_RAM;
use super::super::xemu_work::TESTED_BUILDS;
use super::{APP_ID, QemuImg, SILENT, XemuEmulator, XemuFiles, XemuFlatpak};
use crate::patch_manager::{
    XemuGameRequest, XemuInstallationType, XemuProfileDiscoveryRoots, XemuSystemFileKind,
    discover_xemu_profiles, inspect_xemu_game,
};

/// What the player chose for a session on xemu.
#[derive(Debug, Clone, Default)]
pub struct XemuStart {
    /// A fresh game (the blank hard disk) or the player's own saves.
    pub fresh: bool,
    /// Search without the frame counter's help.
    pub blind: bool,
    /// Hide every device from xemu, render in software and bind the
    /// keyboard: for a session on a test display.
    pub test_display: bool,
    /// The player's xemu settings file, when not the one EmuWiz finds.
    pub config: Option<PathBuf>,
}

fn refusal(reason: impl Into<String>) -> StartFailure {
    StartFailure {
        reason: reason.into(),
        closing: None,
        diagnostics: None,
        kept_log: None,
    }
}

fn file_name(kind: XemuSystemFileKind) -> &'static str {
    match kind {
        XemuSystemFileKind::McpxBootRom => "MCPX boot ROM",
        XemuSystemFileKind::FlashBios => "BIOS (flash ROM)",
        XemuSystemFileKind::Eeprom => "EEPROM",
        XemuSystemFileKind::HddImage => "hard disk",
        XemuSystemFileKind::DvdImage => "game disc",
    }
}

/// Starts a Cheat Finder session for `content` on the player's xemu.
/// `parent` is where the session's own folder is made.
pub fn start_for_player(
    content: PathBuf,
    parent: PathBuf,
    options: &XemuStart,
) -> Result<StandaloneRun<XemuEmulator>, StartFailure> {
    let profile = profiles::by_id(XEMU_PROFILE_ID)
        .ok_or_else(|| refusal("Cheat Finder has no Xbox support in this version of EmuWiz"))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| refusal("EmuWiz could not find your home folder"))?;
    // The game must be a verified Xbox disc: xemu must then hold exactly
    // this title before anything is searched or changed. Bounded: the
    // disc's directory and executable header, never the whole image.
    let identity = crate::game_identity::inspect_catalogued_game_identity_in_roots_with_budget(
        &content,
        Some("xbox"),
        &crate::safe_read::TrustedRoots::none(),
        disc_key::BUDGET,
    );
    let title_id = identity
        .verified_xbox_title_id()
        .and_then(|id| u32::from_str_radix(id, 16).ok())
        .ok_or_else(|| {
            refusal(
                "EmuWiz could not confirm which Xbox game this file is, so Cheat Finder cannot \
                 make sure xemu is running the same game. Nothing was started",
            )
        })?;
    let roots = XemuProfileDiscoveryRoots::from_environment().map_err(|_| {
        refusal("EmuWiz could not work out where xemu keeps its settings on this computer")
    })?;
    let found = discover_xemu_profiles(&roots);
    let chosen = found
        .profiles
        .iter()
        .filter(|p| p.eligible)
        .filter(|p| match &options.config {
            Some(config) => &p.config_path == config,
            None => true,
        })
        .min_by_key(|p| p.installation_type != XemuInstallationType::FlatpakUser)
        .ok_or_else(|| {
            refusal(
                "EmuWiz found no xemu it can use. Install xemu, start it once so that it makes \
                 its settings, then try again",
            )
        })?;
    let inspected = inspect_xemu_game(chosen, &XemuGameRequest::default());
    let file = |kind: XemuSystemFileKind| {
        inspected
            .config
            .system_files
            .iter()
            .find(|f| f.kind == kind)
            .and_then(|f| f.configured_path.clone())
            .ok_or_else(|| {
                refusal(format!(
                    "Your xemu settings do not name the {} file. Choose it in xemu's own \
                     Settings, under System, then try again",
                    file_name(kind)
                ))
            })
    };
    let files = XemuFiles {
        bootrom: file(XemuSystemFileKind::McpxBootRom)?,
        flashrom: file(XemuSystemFileKind::FlashBios)?,
        eeprom: file(XemuSystemFileKind::Eeprom)?,
        hard_disk: file(XemuSystemFileKind::HddImage)?,
    };
    let executable = chosen
        .executable_candidates
        .first()
        .map(|e| e.path.clone())
        .unwrap_or_else(|| PathBuf::from("/usr/bin/xemu"));
    let mut emulator = XemuEmulator::new(executable, files, RETAIL_RAM, title_id);
    if chosen.installation_type == XemuInstallationType::FlatpakUser {
        // Flatpak's own variable first, as `flatpak` itself reads it.
        let user_dir = std::env::var_os("FLATPAK_USER_DIR")
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
            .unwrap_or_else(|| home.join(".local/share/flatpak"));
        let commit = installed_flatpak_commit(&user_dir, APP_ID).map_err(|_| {
            refusal(
                "EmuWiz could not tell which version of the xemu Flatpak is installed, so it \
                 was not started",
            )
        })?;
        let mut protect = vec![
            home.join(".var/app").join(APP_ID),
            home.join(".local/share/xemu"),
        ];
        if let Some(folder) = inspected.config.path.parent() {
            protect.push(folder.to_path_buf());
        }
        emulator.flatpak = Some(XemuFlatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            user_dir,
            commit,
            devices: if options.test_display {
                Devices::GraphicsOnly
            } else {
                Devices::AsInstalled
            },
            protect,
            extra_options: if options.test_display {
                vec![
                    "--env=LIBGL_ALWAYS_SOFTWARE=1".into(),
                    format!("--env={}={}", SILENT.0, SILENT.1).into(),
                ]
            } else {
                Vec::new()
            },
        });
    }
    emulator.keyboard = options.test_display;
    emulator.silent = options.test_display;
    let qemu_img = PathBuf::from("/usr/bin/qemu-img");
    if std::fs::metadata(&qemu_img).is_ok_and(|m| m.is_file()) {
        emulator.disk_tool = Some(Box::new(QemuImg { program: qemu_img }));
    }
    emulator.blank_hard_disk = crate::xemu_blank_hdd::stored_default();
    let mut run = StandaloneRun::start(
        emulator,
        StandaloneArgs {
            profile,
            scratch_parent: parent,
            content,
            saves: if options.fresh {
                SaveChoice::Fresh
            } else {
                SaveChoice::PlayersCopies
            },
            environment: Environment::from_process(),
            waits: Waits::default(),
            kept_logs: default_kept_logs_dir(),
            store_root: StandaloneRun::<XemuEmulator>::default_store(),
            blind: options.blind,
        },
    )?;
    // No version pinning: a build is trusted when Cheat Finder shipped
    // tested on it, or when this computer's own check passed on it before.
    if let Ok(root) = StandaloneRun::<XemuEmulator>::default_store() {
        let work = run.session().backend();
        if !work.verified()
            && VerifiedBuilds::at(&root).is_verified(XEMU_PROFILE_ID, work.build(), TESTED_BUILDS)
        {
            work.set_verified(true);
        }
    }
    Ok(run)
}

/// Checks that changing values works on the xemu build this session runs
/// (one byte of the running game is changed and put back while it is
/// paused), and remembers a pass so the check is not needed again until
/// xemu changes. The answer is worded for the player either way.
pub fn check_build(run: &mut StandaloneRun<XemuEmulator>) -> Result<String, String> {
    let work = run.session().backend();
    let build = work.build().to_string();
    let short: String = build.chars().take(12).collect();
    let checked = work.self_check().and_then(|()| {
        VerifiedBuilds::at(&StandaloneRun::<XemuEmulator>::default_store()?)
            .record(XEMU_PROFILE_ID, &build)
    });
    match checked {
        Ok(()) => Ok(format!(
            "Cheat Finder can change values with this version of xemu (build {short}). This is \
             remembered: the check is not needed again until xemu changes."
        )),
        Err(why) => Err(format!(
            "Changing values is not available with this version of xemu (build {short}): the \
             check did not pass ({why}). Searching still works, and playing the game normally \
             is not affected."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blue holds the session as `Box<dyn LaneSession + Send>`: xemu's own
    /// part must be sendable. (The whole run is, once the shared run's
    /// keep-progress hook is `Send`: asked of its owner 2026-12-05.)
    #[test]
    fn the_emulator_can_be_handed_to_another_thread() {
        fn is_send<T: Send>() {}
        is_send::<XemuEmulator>();
    }
}
