//! Standalone PCSX2 as a [`StandaloneEmulator`]: the Flatpak the player
//! uses for normal play, started on a data folder of the session's own.
//!
//! What keeps the player's PCSX2 untouched:
//! - It is started through [`FlatpakApp`]: scratch home, host and home
//!   filesystems taken away, only the session folder (read-write) and the
//!   one game file (read-only) granted, and a proof step before the game
//!   boots that the player's profile, cards, states and BIOS are out of
//!   reach.
//! - Settings, BIOS, memory cards and save states are all in the session
//!   folder. Cards and states are [`bring_copy`] copies; the originals are
//!   only ever read.
//! - PINE is switched on only in the session's own settings file. The PINE
//!   socket appearing in the session folder is therefore the proof that
//!   PCSX2 is running on the session's settings and not the player's, and
//!   [`Pcsx2::connect`] returns nothing until it has seen it there and the
//!   emulator has named the expected game.

use std::ffi::OsString;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::backend::PineBackend;
use super::work::PineWork;
use super::{Game, Pine};
use crate::cheat_finder::standalone::{
    LaunchPlan, Progress, SaveChoice, StandaloneEmulator, bring_copy,
    flatpak::{Devices, FlatpakApp},
};

pub const APP_ID: &str = "net.pcsx2.PCSX2";
/// The PINE socket's name in the runtime folder (PCSX2's own choice).
pub const SOCKET_NAME: &str = "pcsx2.sock";
/// One PINE exchange may take this long. A full-memory read is about a
/// second (measured).
pub const IO_WAIT: Duration = Duration::from_secs(10);
/// PCSX2's own save-state slots. Only these are ever copied in; the
/// capture slot (255) is the session's.
const PLAYER_SLOTS: std::ops::RangeInclusive<u8> = 1..=10;

/// The game the session expects PCSX2 to name, from the library's verified
/// disc identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    /// For example `SCUS-97472`.
    pub serial: String,
    /// The executable's CRC, eight hex digits.
    pub crc: String,
}

impl Expected {
    /// From a disc key's canonical text, `disc:ps2|SCUS-97472|crc=C19A374E`.
    pub fn from_disc_key(canonical: &str) -> Option<Self> {
        let mut facts = canonical.strip_prefix("disc:ps2|")?.split('|');
        let serial = facts.next()?.to_owned();
        let crc = facts.find_map(|fact| fact.strip_prefix("crc="))?.to_owned();
        (plain_code(&serial) && crc.len() == 8 && crc.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(Self { serial, crc })
    }
}

/// One memory card of the player's, as PCSX2's settings name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// 1 or 2.
    pub slot: u8,
    /// The player's own card file. Only read.
    pub file: PathBuf,
}

pub struct Pcsx2 {
    /// The `flatpak` program.
    pub flatpak: PathBuf,
    /// The Flatpak installation that holds PCSX2 (`--user` installs live
    /// under the player's home, which the child's `HOME` no longer names).
    pub flatpak_user_dir: PathBuf,
    /// PCSX2 is in the system-wide Flatpak installation instead.
    pub flatpak_system: bool,
    /// The exact tested deployment; an updated PCSX2 is not started.
    pub deployment: String,
    /// The player's BIOS image. Copied in, since PCSX2 writes beside it.
    pub bios: PathBuf,
    pub cards: Vec<Card>,
    /// The player's save-state folder, when its states should be offered.
    pub states: Option<PathBuf>,
    pub expected: Expected,
    /// Hide every device from the sandbox (tests: the player's controller
    /// is live). Normal play leaves this off so the controller works.
    pub hide_devices: bool,
    /// Extra `flatpak run` options, for tests (software rendering).
    pub extra_options: Vec<OsString>,
    /// Further whole sections for the session's settings file: the
    /// player's control bindings, or a test's keyboard and renderer.
    pub settings_extra: String,
    /// Cheat Finder has been checked on exactly `deployment`: values may
    /// be changed. Otherwise the session can only run the check.
    pub verified: bool,
    /// The player's own PCSX2 folders. With the cards, states and BIOS
    /// they are what the proof step requires to be out of reach before
    /// the game boots.
    pub protect: Vec<PathBuf>,
    brought: Vec<Progress>,
}

impl Pcsx2 {
    pub fn new(
        flatpak: PathBuf,
        flatpak_user_dir: PathBuf,
        deployment: String,
        bios: PathBuf,
        expected: Expected,
    ) -> Self {
        let verified = deployment == crate::launch::cheat_runtime_pcsx2::TESTED_DEPLOYMENT;
        Self {
            flatpak,
            flatpak_user_dir,
            flatpak_system: false,
            deployment,
            bios,
            cards: Vec::new(),
            states: None,
            expected,
            hide_devices: false,
            extra_options: Vec::new(),
            settings_extra: String::new(),
            verified,
            protect: Vec::new(),
            brought: Vec::new(),
        }
    }

    /// The data folder PCSX2 is given, and the folder it really uses
    /// inside it (measured: `<datapath>/PCSX2/`).
    fn data(scratch: &Path) -> PathBuf {
        scratch.join("pcsx2").join("PCSX2")
    }

    pub fn states_folder(scratch: &Path) -> PathBuf {
        Self::data(scratch).join("sstates")
    }

    pub fn cards_folder(scratch: &Path) -> PathBuf {
        Self::data(scratch).join("memcards")
    }

    pub fn socket(scratch: &Path) -> PathBuf {
        scratch.join("run").join(SOCKET_NAME)
    }

    /// The settings the session's PCSX2 runs on. `cards` are the card file
    /// names now in the session's card folder, by slot.
    fn settings(bios_name: &str, cards: &[(u8, String)]) -> String {
        let mut text = format!(
            "[UI]\nSettingsVersion = 1\nSetupWizardIncomplete = false\nConfirmShutdown = false\n\
             PauseOnFocusLoss = false\n\
             [Folders]\nBios = bios\nMemoryCards = memcards\nSavestates = sstates\n\
             [Filenames]\nBIOS = {bios_name}\n\
             [EmuCore]\nEnablePINE = true\nPINESlot = 28011\nEnableCheats = false\n\
             EnableFastBoot = true\nSaveStateOnShutdown = false\n\
             [AutoUpdater]\nCheckAtStartup = false\n\
             [Achievements]\nEnabled = false\n\
             [MemoryCards]\n"
        );
        for slot in 1..=2u8 {
            match cards.iter().find(|(s, _)| *s == slot) {
                Some((_, name)) => text.push_str(&format!(
                    "Slot{slot}_Enable = true\nSlot{slot}_Filename = {name}\n"
                )),
                // A fresh game still needs somewhere to save: PCSX2 makes
                // a new card of this name in the session's own folder.
                None if slot == 1 => {
                    text.push_str("Slot1_Enable = true\nSlot1_Filename = CheatFinderSession.ps2\n")
                }
                None => text.push_str(&format!("Slot{slot}_Enable = false\n")),
            }
        }
        text
    }

    /// This game's states in the player's folder: `<serial> (<CRC>).NN.p2s`
    /// for PCSX2's own slots only.
    fn state_names(&self) -> Vec<String> {
        PLAYER_SLOTS
            .map(|slot| {
                format!(
                    "{} ({}).{slot:02}.p2s",
                    self.expected.serial,
                    self.expected.crc.to_ascii_uppercase()
                )
            })
            .collect()
    }
}

fn plain_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.starts_with('.') && !n.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| format!("{} has no plain file name", path.display()))
}

fn plain_code(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

impl StandaloneEmulator for Pcsx2 {
    type Backend = PineWork<UnixStream>;

    fn prepare(
        &mut self,
        scratch: &Path,
        content: &Path,
        saves: SaveChoice,
    ) -> Result<LaunchPlan, String> {
        self.brought.clear();
        if !plain_code(&self.expected.serial)
            || self.expected.crc.len() != 8
            || !self.expected.crc.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("this game has no verified PlayStation 2 disc identity".into());
        }
        if self.deployment.len() != 64 || !self.deployment.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("no tested PCSX2 deployment is named".into());
        }
        if !content.is_absolute() || !scratch.is_absolute() {
            return Err("the game and the session folder must be absolute paths".into());
        }
        // A Unix socket's path is at most 107 bytes: PCSX2 could not open
        // its memory interface in a longer one.
        if Self::socket(scratch).as_os_str().len() > 107 {
            return Err(
                "the session folder's path is too long for PCSX2's memory interface; choose a \
                 shorter place for session folders"
                    .into(),
            );
        }
        let data = Self::data(scratch);
        let make = |folder: &Path| {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)
                .map_err(|e| format!("{}: {e}", folder.display()))
        };
        for leaf in ["inis", "bios", "memcards", "sstates"] {
            make(&data.join(leaf))?;
        }
        for leaf in ["home", "run"] {
            make(&scratch.join(leaf))?;
        }

        let bios_name = plain_name(&self.bios)?;
        bring_copy(&self.bios, &data.join("bios"), &bios_name)?;

        let mut cards = Vec::new();
        if saves == SaveChoice::PlayersCopies {
            for card in &self.cards {
                if !(1..=2).contains(&card.slot) || cards.iter().any(|(s, _)| *s == card.slot) {
                    return Err("memory cards are slot 1 and slot 2, once each".into());
                }
                let name = plain_name(&card.file)?;
                let copy = bring_copy(&card.file, &Self::cards_folder(scratch), &name)?;
                self.brought.push(Progress {
                    session_file: copy,
                    original: card.file.clone(),
                    label: format!("Memory card {}", card.slot),
                    left_by_itself: false,
                });
                cards.push((card.slot, name));
            }
            if let Some(states) = &self.states {
                for name in self.state_names() {
                    let source = states.join(&name);
                    // Most slots are empty; a state that cannot be copied
                    // is left out, never half-copied (bring_copy).
                    if std::fs::symlink_metadata(&source).is_ok_and(|m| m.is_file()) {
                        bring_copy(&source, &Self::states_folder(scratch), &name)?;
                    }
                }
            }
        }

        let ini = data.join("inis").join("PCSX2.ini");
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&ini)
                .map_err(|e| format!("{}: {e}", ini.display()))?;
            // The session's own sections may not be given again.
            let reserved = [
                "[UI]",
                "[Folders]",
                "[Filenames]",
                "[EmuCore]",
                "[MemoryCards]",
            ];
            if self.settings_extra.contains('\0')
                || self
                    .settings_extra
                    .lines()
                    .any(|line| reserved.iter().any(|r| line.trim().eq_ignore_ascii_case(r)))
            {
                return Err("the extra PCSX2 settings name a section the session owns".into());
            }
            let mut text = Self::settings(&bios_name, &cards);
            text.push_str(&self.settings_extra);
            file.write_all(text.as_bytes())
                .map_err(|e| format!("{}: {e}", ini.display()))?;
        }

        let mut must_not_write = self.protect.clone();
        must_not_write.extend(self.cards.iter().map(|card| card.file.clone()));
        must_not_write.extend(self.states.clone());
        must_not_write.push(self.bios.clone());
        let app = FlatpakApp {
            flatpak: self.flatpak.clone(),
            user_dir: self.flatpak_user_dir.clone(),
            system: self.flatpak_system,
            app_id: APP_ID.into(),
            commit: Some(self.deployment.clone()),
            read_write: vec![scratch.to_path_buf()],
            read_only: vec![content.to_path_buf()],
            devices: if self.hide_devices {
                Devices::Hidden
            } else {
                Devices::AsInstalled
            },
            must_not_write,
            // The PINE socket must be in the session folder, where this
            // process can reach it and nothing else is listening.
            inside_environment: vec![("XDG_RUNTIME_DIR".into(), scratch.join("run"))],
            extra_options: self.extra_options.clone(),
        };
        app.plan(
            scratch,
            vec![
                "-datapath".into(),
                scratch.join("pcsx2").into_os_string(),
                "-logfile".into(),
                scratch.join("pcsx2.log").into_os_string(),
                "-earlyconsolelog".into(),
                "-batch".into(),
                "--".into(),
                content.as_os_str().to_owned(),
            ],
            vec![Self::socket(scratch)],
        )
    }

    fn connect(&mut self, scratch: &Path, _deadline: Instant) -> Result<Self::Backend, String> {
        let socket = Self::socket(scratch);
        let stream = UnixStream::connect(&socket)
            .map_err(|_| "PCSX2 has not opened its memory interface yet".to_string())?;
        stream
            .set_read_timeout(Some(IO_WAIT))
            .and_then(|()| stream.set_write_timeout(Some(IO_WAIT)))
            .map_err(|e| e.to_string())?;
        let backend = PineBackend::connect(Pine::new(stream), Self::states_folder(scratch))
            .map_err(|e| format!("{e:?}"))?;
        same_game(backend.game(), &self.expected)?;
        Ok(PineWork::new(
            backend,
            self.deployment.clone(),
            self.verified,
        ))
    }

    /// PCSX2 shuts down in an orderly way on one termination request (its
    /// own handler: "attempting graceful shutdown"), flushing its memory
    /// cards; it runs inside the Flatpak sandbox, below the session's child.
    fn quits_when_asked_to_terminate(&self) -> Option<&'static str> {
        Some("pcsx2-qt")
    }

    fn progress(&mut self, _scratch: &Path) -> Vec<Progress> {
        self.brought.clone()
    }
}

/// PCSX2 must name exactly the game the session was started for.
fn same_game(game: &Game, expected: &Expected) -> Result<(), String> {
    if game.serial.eq_ignore_ascii_case(&expected.serial)
        && game.crc.eq_ignore_ascii_case(&expected.crc)
    {
        Ok(())
    } else {
        Err("PCSX2 is not running the game this session was started for (yet)".into())
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
