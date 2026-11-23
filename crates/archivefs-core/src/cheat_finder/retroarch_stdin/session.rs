//! A finder session: the finder's own RetroArch child, its scratch
//! configuration, the stdin command channel, and the safe stop.
//!
//! Everything RetroArch may write goes under the session's scratch folder:
//! saves, save states, config, core options, logs, screenshots, cheats,
//! caches. The user's real `retroarch.cfg` is at most *read* to seed
//! controls and video settings ([`read_seed_config`]); it is never written.
//! No save state is created or loaded by the finder.
//!
//! The child starts with an empty environment plus exactly the variables
//! in [`FinderEnvironment`]. Proxy variables can not be passed at all, and
//! the generated config turns off every RetroArch network feature; the
//! command channel itself is stdin/stdout only.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::launch::cheat_runtime_retroarch::{SeedOutcome, compose_base_config, read_seed_config};

use super::backend::{RetroArchStdinBackend, StdinOptions};
use super::child::{FinderChild, QUIT_WAIT, StopOutcome, TERM_WAIT};
use super::link::Link;

/// The only environment the child gets. Nothing is inherited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinderEnvironment {
    pub display: Option<OsString>,
    pub wayland_display: Option<OsString>,
    pub xdg_runtime_dir: Option<OsString>,
    /// Should be a scratch folder: RetroArch and cores may write under HOME.
    pub home: OsString,
    pub path: OsString,
}

impl FinderEnvironment {
    /// The variable names this type can ever set.
    pub const NAMES: [&'static str; 5] = [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "HOME",
        "PATH",
    ];

    /// Exactly these pairs, in this order; absent optional values are left out.
    pub fn pairs(&self) -> Vec<(OsString, OsString)> {
        let values = [
            self.display.clone(),
            self.wayland_display.clone(),
            self.xdg_runtime_dir.clone(),
            Some(self.home.clone()),
            Some(self.path.clone()),
        ];
        Self::NAMES
            .iter()
            .zip(values)
            .filter_map(|(name, value)| value.map(|v| (OsString::from(name), v)))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct FinderLaunch {
    /// Absolute path of the program to start: RetroArch itself, or a
    /// sandbox launcher whose `program_args` end with RetroArch's path.
    pub program: PathBuf,
    pub program_args: Vec<OsString>,
    pub core: PathBuf,
    /// A copy of the game, never a library file.
    pub content: PathBuf,
    /// Real config, read only, to seed settings. `None`: RetroArch defaults.
    pub seed_config: Option<PathBuf>,
    /// Firmware folder. `None`: an empty scratch folder.
    pub system_directory: Option<PathBuf>,
    /// An existing, empty, real (not linked) directory owned by this session.
    pub scratch: PathBuf,
    pub environment: FinderEnvironment,
    pub options: StdinOptions,
    pub quit_wait: Duration,
    pub term_wait: Duration,
}

impl FinderLaunch {
    pub const DEFAULT_QUIT_WAIT: Duration = QUIT_WAIT;
    pub const DEFAULT_TERM_WAIT: Duration = TERM_WAIT;
}

#[derive(Debug)]
pub enum FinderStartError {
    Scratch(String),
    Config(String),
    Spawn(std::io::Error),
    /// RetroArch started but the session could not be set up; it was stopped.
    Connect {
        error: archivefs_memscan::BackendError,
        stop: StopOutcome,
        stderr: Vec<u8>,
    },
}

impl fmt::Display for FinderStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scratch(m) => write!(f, "scratch folder: {m}"),
            Self::Config(m) => write!(f, "finder config: {m}"),
            Self::Spawn(e) => write!(f, "could not start RetroArch: {e}"),
            Self::Connect { error, stop, .. } => {
                write!(
                    f,
                    "RetroArch did not set up a finder session: {error} ({stop:?})"
                )?;
                if let Some(notice) = stop.notice() {
                    write!(f, " {notice}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for FinderStartError {}

/// Folders created under the scratch root.
const SUBDIRS: [&str; 12] = [
    "saves",
    "states",
    "system",
    "cheats",
    "logs",
    "config",
    "core-options",
    "cache",
    "screenshots",
    "playlists",
    "thumbnails",
    "home",
];

fn quoted(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid text", path.display()))?;
    if text.contains('"') || text.contains('\n') {
        return Err(format!("{text} cannot be written into a config value"));
    }
    Ok(format!("\"{text}\""))
}

/// The keys the finder owns. Written last, so they override the seed.
pub fn generated_config(scratch: &Path, system: &Path) -> Result<String, String> {
    let dir = |name: &str| quoted(&scratch.join(name));
    let mut lines = vec![
        ("config_save_on_exit", "\"false\"".to_string()),
        ("stdin_cmd_enable", "\"true\"".into()),
        ("network_cmd_enable", "\"false\"".into()),
        ("network_remote_enable", "\"false\"".into()),
        ("netplay_public_announce", "\"false\"".into()),
        ("netplay_start_as_spectator", "\"false\"".into()),
        ("cheevos_enable", "\"false\"".into()),
        ("discord_allow", "\"false\"".into()),
        ("network_on_demand_thumbnails", "\"false\"".into()),
        ("menu_show_core_updater", "\"false\"".into()),
        ("auto_overrides_enable", "\"false\"".into()),
        ("auto_remaps_enable", "\"false\"".into()),
        ("game_specific_options", "\"false\"".into()),
        ("pause_nonactive", "\"false\"".into()),
        ("savestate_auto_save", "\"false\"".into()),
        ("savestate_auto_load", "\"false\"".into()),
        ("savestate_auto_index", "\"false\"".into()),
        ("autosave_interval", "\"0\"".into()),
        ("savefiles_in_content_dir", "\"false\"".into()),
        ("savestates_in_content_dir", "\"false\"".into()),
        ("systemfiles_in_content_dir", "\"false\"".into()),
        ("screenshots_in_content_dir", "\"false\"".into()),
        ("apply_cheats_after_load", "\"false\"".into()),
        ("history_list_enable", "\"false\"".into()),
        ("content_runtime_log", "\"false\"".into()),
        ("content_runtime_log_aggregate", "\"false\"".into()),
        ("log_to_file", "\"true\"".into()),
        ("savefile_directory", dir("saves")?),
        ("savestate_directory", dir("states")?),
        ("system_directory", quoted(system)?),
        ("cheat_database_path", dir("cheats")?),
        ("log_dir", dir("logs")?),
        ("rgui_config_directory", dir("config")?),
        ("input_remapping_directory", dir("config")?),
        (
            "core_options_path",
            quoted(&scratch.join("core-options/retroarch-core-options.cfg"))?,
        ),
        ("cache_directory", dir("cache")?),
        ("screenshot_directory", dir("screenshots")?),
        ("playlist_directory", dir("playlists")?),
        ("thumbnails_directory", dir("thumbnails")?),
    ];
    lines.sort_by_key(|(k, _)| *k);
    Ok(lines
        .into_iter()
        .map(|(k, v)| format!("{k} = {v}\n"))
        .collect())
}

/// An input driver that reads the terminal takes stdin, which RetroArch
/// then refuses to use for commands.
fn seed_grabs_stdin(seed: &str) -> bool {
    seed.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| {
            k.trim() == "input_driver" && v.trim().trim_matches('"') == "linuxraw"
        })
    })
}

fn check_scratch(scratch: &Path) -> Result<(), FinderStartError> {
    let meta = fs::symlink_metadata(scratch)
        .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", scratch.display())))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(FinderStartError::Scratch(format!(
            "{} is not a real directory",
            scratch.display()
        )));
    }
    if !scratch.is_absolute() {
        return Err(FinderStartError::Scratch(
            "the path must be absolute".into(),
        ));
    }
    let empty = fs::read_dir(scratch)
        .map_err(|e| FinderStartError::Scratch(e.to_string()))?
        .next()
        .is_none();
    if !empty {
        return Err(FinderStartError::Scratch(format!(
            "{} must be empty: a session never reuses scratch data",
            scratch.display()
        )));
    }
    Ok(())
}

/// The config file and argv the session will use. Nothing is started.
pub fn prepare(
    launch: &FinderLaunch,
) -> Result<(PathBuf, Vec<OsString>, SeedOutcome), FinderStartError> {
    check_scratch(&launch.scratch)?;
    for sub in SUBDIRS {
        fs::create_dir(launch.scratch.join(sub))
            .map_err(|e| FinderStartError::Scratch(format!("{sub}: {e}")))?;
    }
    let (seed, outcome) = match &launch.seed_config {
        Some(path) => read_seed_config(path),
        None => (None, SeedOutcome::NoRealConfig),
    };
    if seed.as_deref().is_some_and(seed_grabs_stdin) {
        return Err(FinderStartError::Config(
            "the seeded input driver (linuxraw) takes stdin; the finder cannot talk to RetroArch"
                .into(),
        ));
    }
    let system = launch
        .system_directory
        .clone()
        .unwrap_or_else(|| launch.scratch.join("system"));
    let generated = generated_config(&launch.scratch, &system).map_err(FinderStartError::Config)?;
    let (text, _) = compose_base_config(seed.as_deref(), &generated);
    let config = launch.scratch.join("config/retroarch.cfg");
    fs::write(&config, text).map_err(|e| FinderStartError::Config(e.to_string()))?;
    let mut args = launch.program_args.clone();
    args.extend([
        OsString::from("--config"),
        config.clone().into_os_string(),
        OsString::from("-L"),
        launch.core.clone().into_os_string(),
        launch.content.clone().into_os_string(),
    ]);
    Ok((config, args, outcome))
}

pub struct FinderSession {
    child: FinderChild,
    backend: RetroArchStdinBackend,
    quit_wait: Duration,
    term_wait: Duration,
    seed: SeedOutcome,
}

impl FinderSession {
    pub fn start(launch: FinderLaunch) -> Result<Self, FinderStartError> {
        let (_config, args, seed) = prepare(&launch)?;
        let (mut child, stdin, stdout) =
            FinderChild::spawn(&launch.program, &args, &launch.environment.pairs())
                .map_err(FinderStartError::Spawn)?;
        let link = Link::new(stdin, stdout);
        match RetroArchStdinBackend::connect(link, launch.options) {
            Ok(backend) => Ok(Self {
                child,
                backend,
                quit_wait: launch.quit_wait,
                term_wait: launch.term_wait,
                seed,
            }),
            Err(error) => {
                // The link (and its stdin) is gone; stop without QUIT.
                let stop = child.stop(None, Duration::ZERO, launch.term_wait);
                let stderr = child.take_stderr();
                Err(FinderStartError::Connect {
                    error,
                    stop,
                    stderr,
                })
            }
        }
    }

    pub fn backend(&mut self) -> &mut RetroArchStdinBackend {
        &mut self.backend
    }

    pub fn seed(&self) -> &SeedOutcome {
        &self.seed
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// `QUIT`, then at most one SIGTERM to this session's own child.
    /// A forced close carries [`StopOutcome::notice`] for the user.
    pub fn stop(mut self) -> (StopOutcome, Vec<u8>) {
        self.backend.send_quit();
        let outcome = self.child.stop(None, self.quit_wait, self.term_wait);
        if let Some(notice) = outcome.notice() {
            log::warn!("cheat finder: {notice}");
        }
        let stderr = self.child.take_stderr();
        (outcome, stderr)
    }
}
