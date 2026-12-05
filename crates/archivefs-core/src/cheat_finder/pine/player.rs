//! Starting a Cheat Finder session on the player's own standalone PCSX2:
//! what the command line and Blue both do. The player's settings, cards and
//! states are only read; the session runs on copies in a folder of its own.

use std::path::PathBuf;

use super::keep::{self, Baseline, Keeping, keep_progress};
use super::session::{APP_ID, Card, Expected, Pcsx2};
use crate::cheat_finder::disc_key;
use crate::cheat_finder::finder::StartFailure;
use crate::cheat_finder::lane::LaneSession as _;
use crate::cheat_finder::profiles::{self, PCSX2_PROFILE_ID};
use crate::cheat_finder::standalone::run::{PlayerStart, StandaloneArgs, StandaloneRun};
use crate::cheat_finder::standalone::{Environment, SaveChoice, Waits};
use crate::cheat_finder::verified_builds::{
    VerifiedBuilds, installed_flatpak_commit, unchecked_message,
};
use crate::launch::cheat_runtime_pcsx2::{TESTED_DEPLOYMENT, players_pcsx2};
use crate::memory_card_inventory::restore_guard::{ProcScanQuiescence, unix_now};
use crate::memory_card_manager::restore::Places;
use crate::patch_manager::{
    Pcsx2InstallationType, Pcsx2ProfileDiscoveryRoots, discover_pcsx2_profiles,
};
use crate::save_library::storage::Guard;
use crate::save_snapshots::tree_restore::safety::FilesystemSpace;

/// What the player chose for a PCSX2 session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pcsx2Start {
    pub player: PlayerStart,
    /// Run the compatibility check for the installed PCSX2 build, in a
    /// fresh session, and remember a pass.
    pub check_version: bool,
    /// Hide every device from the emulator and render in software, for a
    /// session on a test display.
    pub test_display: bool,
    /// The PCSX2 settings folder whose memory cards and save states the
    /// session uses (one of [`players_installs`]). `None`: the only one
    /// there is; with several the start is refused until one is chosen.
    pub config: Option<PathBuf>,
    /// The BIOS image to copy in (default: the one the settings name).
    pub bios: Option<PathBuf>,
    /// How the person runs the compatibility check from where they are
    /// ("run: <command>", or "use <a button>"): part of the refusal for a
    /// PCSX2 build not checked yet.
    pub how_to_check: String,
}

/// `--test-display`: keyboard controls only, software rendering, no sound.
const TEST_DISPLAY_SETTINGS: &str = "\
[EmuCore/GS]
Renderer = 13
VsyncEnable = 0
[SPU2/Output]
OutputModule = nullout
Backend = Null
[InputSources]
Keyboard = true
Mouse = false
SDL = false
[Pad1]
Type = DualShock2
Up = Keyboard/Up
Down = Keyboard/Down
Left = Keyboard/Left
Right = Keyboard/Right
Cross = Keyboard/X
Circle = Keyboard/C
Square = Keyboard/Z
Triangle = Keyboard/S
Start = Keyboard/Return
Select = Keyboard/Backspace
L1 = Keyboard/Q
R1 = Keyboard/E
L2 = Keyboard/1
R2 = Keyboard/3
LUp = Keyboard/I
LDown = Keyboard/K
LLeft = Keyboard/J
LRight = Keyboard/L
[Pad2]
Type = None
";

/// One PCSX2 installation's own settings folder on this machine, with the
/// memory cards its settings name. A session starts from copies of ONE
/// installation's cards and keeps progress onto those same cards; cards of
/// different installations are never mixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayersInstall {
    /// For people: which PCSX2 this is.
    pub label: String,
    /// The Flatpak's own settings (the PCSX2 a session runs in).
    pub flatpak: bool,
    /// Its settings folder. Only read.
    pub config: PathBuf,
    /// Its enabled memory cards by slot, or why its settings cannot be used.
    pub cards: Result<Vec<(u8, PathBuf)>, String>,
}

/// Why a session runs in the Flatpak PCSX2 whichever installation's saves
/// it starts from.
pub const WHY_FLATPAK: &str = "Cheat Finder runs the game in the Flatpak version of PCSX2, \
    because Flatpak's sandbox is what keeps the session away from your real memory cards, \
    save states and settings (it works on copies). A native or AppImage PCSX2 cannot be \
    confined that way yet, but its memory cards and settings can be used: the session copies \
    them and Keep Progress writes back only to those same cards.";

/// Every PCSX2 settings folder found here, through the same discovery the
/// rest of EmuWiz uses ([`discover_pcsx2_profiles`]). Read-only, local.
pub fn players_installs() -> Vec<PlayersInstall> {
    let Ok(roots) = Pcsx2ProfileDiscoveryRoots::from_environment() else {
        return Vec::new();
    };
    let Ok(found) = discover_pcsx2_profiles(&roots) else {
        return Vec::new();
    };
    let mut installs: Vec<PlayersInstall> = Vec::new();
    for profile in found.profiles {
        let config = profile.configuration_path;
        let has_settings = ["inis/PCSX2.ini", "PCSX2.ini"]
            .iter()
            .any(|leaf| config.join(leaf).is_file());
        if !has_settings || installs.iter().any(|i| i.config == config) {
            continue;
        }
        let flatpak = matches!(
            profile.installation_type,
            Pcsx2InstallationType::FlatpakUser | Pcsx2InstallationType::FlatpakSystem
        );
        installs.push(PlayersInstall {
            label: match profile.installation_type {
                Pcsx2InstallationType::FlatpakUser | Pcsx2InstallationType::FlatpakSystem => {
                    "PCSX2 (Flatpak)".to_string()
                }
                Pcsx2InstallationType::Portable => {
                    format!("PCSX2 (portable, in {})", config.display())
                }
                _ => format!(
                    "PCSX2 (native or AppImage, settings in {})",
                    config.display()
                ),
            },
            flatpak,
            cards: players_pcsx2(&config).map(|players| players.cards),
            config,
        });
    }
    installs
}

/// The settings folder a session uses when none was chosen: the only one
/// there is. With several, the player chooses; EmuWiz never picks one
/// installation's saves over another's by itself.
fn only_install() -> Result<PathBuf, String> {
    let mut installs = players_installs();
    match installs.len() {
        0 => Err(
            "no PCSX2 settings were found. Start PCSX2 once and set it up (BIOS and a memory \
             card), then try again"
                .into(),
        ),
        1 => Ok(installs.remove(0).config),
        _ => Err(format!(
            "more than one PCSX2 installation has settings and memory cards here ({}). Choose \
             which one's saves this session uses",
            installs
                .iter()
                .map(|i| i.label.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
}

/// Whether a session on the player's PCSX2 can start now. Read-only: looks
/// at the installed Flatpak and at the builds this machine has checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// Cheat Finder was tested on this build, or its check passed here.
    Ready { build: String },
    /// PCSX2 is installed, but this build has not been checked yet.
    CheckRequired { build: String },
    /// No PCSX2 Flatpak was found, in the finder's words.
    NotInstalled(String),
}

/// The per-user Flatpak installation: Flatpak's own variable, when set.
fn flatpak_user_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
    {
        return Ok(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".local/share/flatpak"))
        .ok_or_else(|| "HOME is not set".to_string())
}

/// See [`Readiness`]. Local files only; starts nothing.
pub fn readiness() -> Readiness {
    let installed = flatpak_user_dir().and_then(|dir| installed_flatpak_commit(&dir, APP_ID));
    let build = match installed {
        Ok(build) => build,
        Err(why) => return Readiness::NotInstalled(why),
    };
    let verified = StandaloneRun::<Pcsx2>::default_store().is_ok_and(|root| {
        VerifiedBuilds::at(&root).is_verified(PCSX2_PROFILE_ID, &build, &[TESTED_DEPLOYMENT])
    });
    if verified {
        Readiness::Ready { build }
    } else {
        Readiness::CheckRequired { build }
    }
}

/// Starts a Cheat Finder session on the player's own standalone PCSX2.
/// Every refusal is in the player's words. Blocks until the game runs:
/// never call it on an interface thread.
pub fn start_for_player(
    content: PathBuf,
    parent: PathBuf,
    options: &Pcsx2Start,
) -> Result<StandaloneRun<Pcsx2>, StartFailure> {
    let fail = |reason: String| StartFailure {
        reason,
        closing: None,
        diagnostics: None,
        kept_log: None,
    };
    let profile = profiles::by_id(PCSX2_PROFILE_ID)
        .ok_or_else(|| fail("Cheat Finder has no PlayStation 2 profile".into()))?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| fail("HOME is not set".into()))?;
    let config = match &options.config {
        Some(config) => config.clone(),
        None => only_install().map_err(fail)?,
    };
    let players = players_pcsx2(&config).map_err(|e| fail(format!("your PCSX2 settings: {e}")))?;
    let bios = options.bios.clone().unwrap_or_else(|| players.bios.clone());
    // The game's verified disc identity: PCSX2 must name the same game
    // before anything is searched or changed.
    let key = disc_key::identify(&content, "ps2").map_err(fail)?;
    let expected = Expected::from_disc_key(&key.canonical)
        .ok_or_else(|| fail("this game has no PlayStation 2 serial and executable CRC".into()))?;
    // Flatpak's own variable for the per-user installation, when set.
    let user_dir = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".local/share/flatpak"));
    // PCSX2 updates by itself. The installed build is used when Cheat
    // Finder shipped tested on it or this machine's check passed on it;
    // otherwise only the check may run.
    let installed = installed_flatpak_commit(&user_dir, APP_ID).map_err(fail)?;
    let store_root = StandaloneRun::<Pcsx2>::default_store();
    let builds = store_root.clone().map(|root| VerifiedBuilds::at(&root));
    let verified = builds
        .as_ref()
        .is_ok_and(|builds| builds.is_verified(PCSX2_PROFILE_ID, &installed, &[TESTED_DEPLOYMENT]));
    if !verified && !options.check_version {
        return Err(fail(unchecked_message(
            "PCSX2",
            &installed,
            &options.how_to_check,
        )));
    }
    let fresh = options.player.saves == SaveChoice::Fresh || options.check_version;
    let keeping = options.player.keep_progress;
    if keeping && fresh {
        return Err(fail(
            "Keep Progress keeps progress made on copies of your saves: it is not available \
             for a fresh game or a compatibility check"
                .into(),
        ));
    }
    let serial = expected.serial.clone();
    let mut emulator = Pcsx2::new(
        PathBuf::from("/usr/bin/flatpak"),
        user_dir,
        installed.clone(),
        bios,
        expected,
    );
    emulator.cards = players
        .cards
        .iter()
        .map(|(slot, file)| Card {
            slot: *slot,
            file: file.clone(),
        })
        .collect();
    emulator.states = Some(players.states.clone());
    emulator.verified = verified;
    emulator.protect = players.folders.clone();
    emulator.protect.push(config);
    emulator.protect.push(home.join(".var/app").join(APP_ID));
    emulator.settings_extra = if options.test_display {
        TEST_DISPLAY_SETTINGS.into()
    } else {
        players.input.clone()
    };
    if options.test_display {
        emulator.hide_devices = true;
        emulator
            .extra_options
            .push("--env=LIBGL_ALWAYS_SOFTWARE=1".into());
    }
    // The player's cards as they are before the session: what the session's
    // copies are compared with at close.
    let baselines: Vec<Baseline> = if keeping {
        emulator
            .cards
            .iter()
            .map(|card| Baseline::of(&card.file))
            .collect::<Result<_, _>>()
            .map_err(|e| fail(format!("your memory card cannot be read: {e}")))?
    } else {
        Vec::new()
    };
    let records = store_root.clone().map(|root| root.join(keep::RECORDS));
    let mut run = StandaloneRun::start(
        emulator,
        StandaloneArgs {
            profile,
            scratch_parent: parent,
            content,
            saves: if fresh {
                SaveChoice::Fresh
            } else {
                SaveChoice::PlayersCopies
            },
            environment: Environment::from_process(),
            waits: Waits::default(),
            kept_logs: crate::cheat_finder::kept_log::default_kept_logs_dir(),
            store_root,
            blind: options.player.blind,
        },
    )?;
    if options.check_version {
        let short: String = installed.chars().take(12).collect();
        let checked = run
            .session()
            .backend()
            .self_check()
            .and_then(|()| builds?.record(PCSX2_PROFILE_ID, &installed));
        match checked {
            Ok(()) => run.note(&format!(
                "Cheat Finder works with this version of PCSX2 (build {short}). This is \
                 remembered: the check is not needed again until PCSX2 changes."
            )),
            Err(why) => {
                let closing = run.close();
                return Err(StartFailure {
                    closing: Some(closing),
                    ..fail(format!(
                        "Cheat Finder is not available for this version of PCSX2 (build {short}): \
                     the check did not pass ({why}). Playing the game normally is not affected."
                    ))
                });
            }
        }
    }
    if keeping {
        let places = Places::standard()
            .map_err(|e| fail(format!("no folder for memory card backups: {e}")))?;
        let records = records.map_err(fail)?;
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&records)
                .map_err(|e| fail(format!("{}: {e}", records.display())))?;
        }
        let work = run.session().scratch_root();
        run.keep_progress_at_close(Box::new(move |progress| {
            let baseline = baselines
                .iter()
                .find(|b| b.card == progress.original)
                .ok_or("this card was not read before the session; nothing was written")?;
            let guard = Guard::default();
            let observer = ProcScanQuiescence::new();
            keep_progress(
                progress,
                baseline,
                &Keeping {
                    serial: serial.clone(),
                    work: work.clone(),
                    card_backups: places.backups.clone(),
                    journals: places.journals.clone(),
                    records: records.clone(),
                    guard: &guard,
                    quiescence: &observer,
                    space: &FilesystemSpace,
                    keep_automatic: keep::keep_setting(),
                    unix_seconds: unix_now(),
                },
            )
        }));
        run.note(
            "Keeping progress: when you quit, this game's saves made in the session are merged \
             into your own memory cards as they are then (each card backed up and checked first, \
             with Undo). Any other changed save waits for your choice; nothing is thrown away.",
        );
    }
    Ok(run)
}
