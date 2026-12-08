//! Starting a Cheat Finder session on the player's own standalone PCSX2:
//! what the command line and Blue both do. The player's settings, cards and
//! states are only read; the session runs on copies in a folder of its own.

use std::path::{Path, PathBuf};

use super::keep::{self, Baseline, Keeping, keep_progress};
use super::session::{APP_ID, Card, Expected, Pcsx2};
use crate::cheat_finder::disc_key;
use crate::cheat_finder::finder::StartFailure;
use crate::cheat_finder::lane::LaneSession as _;
use crate::cheat_finder::profiles::{self, PCSX2_PROFILE_ID};
use crate::cheat_finder::standalone::run::{PlayerStart, StandaloneArgs, StandaloneRun};
use crate::cheat_finder::standalone::{Environment, SaveChoice, Waits};
use crate::cheat_finder::verified_builds::{
    VerifiedBuilds, flatpak_system_dir, installed_flatpak, unchecked_message,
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

/// The compatibility gate: Cheat Finder shipped tested on this build, or
/// this machine's own check passed on it. The same for a per-user and a
/// system-wide installation: where PCSX2 is installed never opens the gate.
fn may_use_build(builds: Option<&VerifiedBuilds>, build: &str) -> bool {
    builds.is_some_and(|builds| builds.is_verified(PCSX2_PROFILE_ID, build, &[TESTED_DEPLOYMENT]))
}

/// Whether the PCSX2 a session would start is the system-wide Flatpak
/// installation. Running one is covered by automated tests only so far;
/// the per-user installation is the one verified in real use. Local files
/// only.
pub fn uses_system_wide_flatpak() -> bool {
    flatpak_user_dir()
        .and_then(|dir| installed_flatpak(&dir, &flatpak_system_dir(), APP_ID))
        .is_ok_and(|(_, system_wide)| system_wide)
}

/// Said where a system-wide installation is used.
pub const SYSTEM_WIDE_NOTE: &str = "Your PCSX2 is a system-wide Flatpak installation. Cheat \
    Finder supports it, but so far that has only been checked by automated tests, not on a real \
    system-wide installation; the per-user Flatpak is the one verified in real use. The version \
    check applies either way.";

/// See [`Readiness`]. Local files only; starts nothing.
pub fn readiness() -> Readiness {
    let installed =
        flatpak_user_dir().and_then(|dir| installed_flatpak(&dir, &flatpak_system_dir(), APP_ID));
    let build = match installed {
        Ok((build, _)) => build,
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

/// What happened to a session folder that was keeping progress and never
/// reached its close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftoverOffer {
    /// Its saves are now with those waiting for the player's decision (or
    /// nothing was left to keep); what was done, in words.
    Offered(String),
    /// A card in it could not be read in full, so nothing could be compared
    /// or kept. The folder, with the session's card in it, is kept as it is
    /// (never removed by itself); `why` is the reason in words.
    Preserved { folder: PathBuf, why: String },
}

impl LeftoverOffer {
    /// The words the player sees.
    pub fn words(&self) -> String {
        match self {
            Self::Offered(said) => said.clone(),
            Self::Preserved { folder, why } => format!(
                "Saves of a Cheat Finder session that did not end normally could not be \
                 offered yet ({why}). They stay in {}.",
                folder.display()
            ),
        }
    }
}

/// Puts the saves of sessions that were keeping progress and never reached
/// their close (leftover folders in `parent`) with the saves waiting for the
/// player's decision ([`keep::offer_leftover`]). Says what it did, or why it
/// could not. The player's cards are not touched. Reads files and the
/// process list: never call it on an interface thread.
pub fn offer_leftover_progress(parent: &Path, places: &Places, records: &Path) -> Vec<String> {
    offer_leftovers(parent, places, records)
        .iter()
        .map(LeftoverOffer::words)
        .collect()
}

/// As [`offer_leftover_progress`], but says which folders were preserved
/// because their card could not be read, so they can be listed and opened.
pub fn offer_leftovers(parent: &Path, places: &Places, records: &Path) -> Vec<LeftoverOffer> {
    let Ok(listing) = crate::cheat_finder::leftovers::list_leftovers(parent) else {
        return Vec::new();
    };
    let guard = Guard::default();
    let observer = ProcScanQuiescence::new();
    let now = unix_now();
    listing
        .leftovers
        .iter()
        .filter_map(|leftover| {
            let offered = keep::with_work_folder(records, now, |work| {
                keep::offer_leftover(
                    &leftover.folder,
                    &Keeping {
                        serial: String::new(),
                        work: work.to_path_buf(),
                        card_backups: places.backups.clone(),
                        journals: places.journals.clone(),
                        records: records.to_path_buf(),
                        guard: &guard,
                        quiescence: &observer,
                        space: &FilesystemSpace,
                        keep_automatic: keep::keep_setting(),
                        unix_seconds: now,
                    },
                )
            });
            match offered {
                Ok(said) => said.map(LeftoverOffer::Offered),
                Err(why) => Some(LeftoverOffer::Preserved {
                    folder: leftover.folder.clone(),
                    why,
                }),
            }
        })
        .collect()
}

/// Session folders in `parent` whose card could not be read in full, with
/// why: kept as they are, never removed by EmuWiz. Read-only, and it needs
/// no proof that a folder is unused, so a folder that cannot be proven
/// unused is listed too. Reads files and the process list: never call it on
/// an interface thread.
pub fn preserved_session_cards(parent: &Path) -> Vec<(PathBuf, String)> {
    use crate::cheat_finder::leftovers::{Status, list_leftovers};
    let Ok(listing) = list_leftovers(parent) else {
        return Vec::new();
    };
    let names = listing.leftovers.iter().map(|l| l.name.clone()).chain(
        listing
            .kept
            .iter()
            .filter(|kept| kept.status == Status::NotEstablished)
            .map(|kept| kept.name.clone()),
    );
    names
        .flat_map(|name| {
            let folder = parent.join(name);
            keep::unreadable_session_cards(&folder)
                .into_iter()
                .map(move |why| (folder.clone(), why))
        })
        .collect()
}

/// PCSX2 saves on a new card of the session's own when slot 1 has none of
/// the player's: nothing would track it, and closing would remove it with
/// the progress the player asked to keep. Refused before the game starts.
fn keep_progress_has_a_card(keeping: bool, cards: &[Card]) -> Result<(), String> {
    if keeping && !cards.iter().any(|card| card.slot == 1) {
        return Err(
            "Keep Progress needs one of your memory cards as a file in slot 1 of this \
             installation, and it has none (it may use a folder card, or its card does not \
             exist yet). The game would save on a new card that is removed when it closes, \
             so it is not started; play without Keep Progress, or set up a card in slot 1 \
             first."
                .into(),
        );
    }
    Ok(())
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
    let (installed, system_wide) =
        installed_flatpak(&user_dir, &flatpak_system_dir(), APP_ID).map_err(fail)?;
    let store_root = StandaloneRun::<Pcsx2>::default_store();
    let builds = store_root.clone().map(|root| VerifiedBuilds::at(&root));
    let verified = may_use_build(builds.as_ref().ok(), &installed);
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
    emulator.flatpak_system = system_wide;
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
    keep_progress_has_a_card(keeping, &emulator.cards).map_err(fail)?;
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
            // PCSX2 is asked to shut down and given time to write its
            // memory cards before anything is forced.
            waits: Waits {
                quit: std::time::Duration::from_secs(30),
                ..Waits::default()
            },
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
        // A note in the session folder, so the saves can still be offered if
        // the session never reaches its close.
        let cards: Vec<keep::IntentCard> = run
            .session()
            .progress()
            .into_iter()
            .filter_map(|progress| {
                let baseline = baselines.iter().find(|b| b.card == progress.original)?;
                Some(keep::IntentCard {
                    session_file: progress.session_file,
                    original: progress.original,
                    label: progress.label,
                    baseline: baseline.clone(),
                })
            })
            .collect();
        let mut unkept = cards.len();
        let noted = keep::write_intent(
            run.session().folder(),
            &keep::Intent {
                serial: serial.clone(),
                cards,
            },
        );
        let note = match noted {
            Ok(note) => note,
            Err(why) => {
                let closing = run.close();
                return Err(StartFailure {
                    closing: Some(closing),
                    ..fail(format!(
                        "Keep Progress could not be prepared ({why}), so the game was not started."
                    ))
                });
            }
        };
        run.keep_progress_at_close(Box::new(move |progress| {
            let baseline = baselines
                .iter()
                .find(|b| b.card == progress.original)
                .ok_or("this card was not read before the session; nothing was written")?;
            let guard = Guard::default();
            let observer = ProcScanQuiescence::new();
            let kept = keep_progress(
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
            )?;
            // Every card kept or offered: the folder holds nothing more.
            unkept = unkept.saturating_sub(1);
            if unkept == 0 {
                let _ = std::fs::remove_file(&note);
            }
            Ok(kept)
        }));
        run.note(
            "Keeping progress: save in the game, then close it (from here or from PCSX2 itself). \
             PCSX2 is asked to shut down and given time to finish writing. This game's saves \
             made in the session are then merged into your own memory cards as they are at that \
             moment (each card backed up and checked first, with Undo). Any other changed save \
             waits for your choice. If PCSX2 crashes or has to be stopped, every changed save \
             waits for your choice instead. Nothing is thrown away.",
        );
    }
    Ok(run)
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn a_system_wide_pcsx2_on_an_unchecked_build_is_refused_like_a_per_user_one() {
        let tmp = tempfile::tempdir().unwrap();
        let system = tmp.path().join("system");
        let app = system.join("app").join(APP_ID).join("current");
        std::fs::create_dir_all(&app).unwrap();
        let build = "e".repeat(64);
        std::os::unix::fs::symlink(&build, app.join("active")).unwrap();
        let found = installed_flatpak(&tmp.path().join("user"), &system, APP_ID).unwrap();
        assert_eq!(found, (build.clone(), true));
        let store = tmp.path().join("store");
        std::fs::create_dir_all(&store).unwrap();
        let builds = VerifiedBuilds::at(&store);
        // Not shipped as tested and not checked here: the gate stays shut.
        assert!(!may_use_build(Some(&builds), &build));
        assert!(!may_use_build(None, &build));
        // Only this machine's own check opens it, for that build alone.
        builds.record(PCSX2_PROFILE_ID, &build).unwrap();
        assert!(may_use_build(Some(&builds), &build));
        assert!(!may_use_build(Some(&builds), &"f".repeat(64)));
    }

    /// Keep Progress with no card of the player's in slot 1 would let PCSX2
    /// save on a new session card that nothing tracks and close removes.
    #[test]
    fn keep_progress_is_refused_when_slot_one_has_no_card_of_the_players() {
        let card = |slot: u8| Card {
            slot,
            file: PathBuf::from(format!("/cards/Mcd00{slot}.ps2")),
        };
        // No card at all, or only a slot 2 card: nothing would be tracked.
        for cards in [vec![], vec![card(2)]] {
            let refused = keep_progress_has_a_card(true, &cards).unwrap_err();
            assert!(refused.contains("slot 1"), "{refused}");
        }
        // Slot 1 has the player's card, or Keep Progress is not asked for.
        assert!(keep_progress_has_a_card(true, &[card(1)]).is_ok());
        assert!(keep_progress_has_a_card(true, &[card(2), card(1)]).is_ok());
        assert!(keep_progress_has_a_card(false, &[]).is_ok());
    }
}
