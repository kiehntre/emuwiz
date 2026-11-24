//! A finder session: the finder's own RetroArch child, its scratch
//! configuration, the stdin command channel, and the safe stop.
//!
//! **Containment.** Everything RetroArch or the core may write is under the
//! session's scratch folder:
//! - `HOME` is always `scratch/home`, so `~` paths (from the seed or from
//!   RetroArch's defaults) and anything a core writes under HOME land there.
//! - The game and any firmware files are *copied* into `scratch/content`
//!   and `scratch/system`; RetroArch only ever opens the copies. The
//!   originals are only read, once, by the copy. Each file is copied by its
//!   base name alone, so a game made of several files (a `.cue` sheet and
//!   its `.bin` tracks, an `.m3u` playlist, ...) is refused with a clear
//!   message ([`MULTI_FILE_EXTENSIONS`]); support for those is Stage D
//!   work, as are firmware files a core expects in a subfolder.
//! - Every directory and history/favourites path RetroArch writes is set to
//!   scratch by the generated config, which overrides the seed.
//!
//! The user's real `retroarch.cfg` is at most *read* to seed controls and
//! video settings ([`read_seed_config`]); it is never written, and its
//! credentials ([`is_credential_key`]) are never copied. No save state is
//! created or loaded by the finder, and the hotkeys and menu entries that
//! would pause, step, rewind, reset, load or save states or apply cheats
//! are unbound or hidden, so the user cannot move the game behind the
//! adapter's frame count.
//!
//! **D-Bus.** Each session starts its own private session bus
//! ([`super::bus`]) and RetroArch gets only that address in
//! `DBUS_SESSION_BUS_ADDRESS`; its socket is in a short per-session folder
//! under `XDG_RUNTIME_DIR`, not in the scratch root. RetroArch is not given the user's real
//! session bus address; the real socket remains reachable by path outside
//! a sandbox.
//!
//! **Network.** The child starts with an empty environment plus exactly the
//! variables in [`FinderEnvironment`] (no proxy variables). The generated
//! config turns off the network features RetroArch 1.21.0 has a setting
//! for (command port, remote, netplay announce/NAT/relay, achievements,
//! cloud sync, AI service, Discord, online updater, thumbnail downloads)
//! and unbinds the netplay hotkeys. Netplay itself has no off switch: the
//! Netplay main-menu entry (`content_show_netplay`) and the Network
//! settings page (`settings_show_network`) are hidden instead. Whether any
//! other menu path still reaches netplay was not checked (the menu source
//! was not reviewed); a sandbox network namespace removes the route
//! entirely. The command channel itself is stdin/stdout only.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::launch::cheat_runtime_retroarch::{SeedOutcome, compose_base_config, read_seed_config};

use super::backend::{RetroArchStdinBackend, StdinOptions};
use super::bus::{DBUS_DAEMON, PrivateBus};
use super::child::{FinderChild, QUIT_WAIT, StopOutcome, TERM_WAIT};
use super::link::Link;

/// The only environment the child gets. Nothing is inherited. `HOME` and
/// `DBUS_SESSION_BUS_ADDRESS` are not fields: they are always the session's
/// `scratch/home` and its private bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinderEnvironment {
    pub display: Option<OsString>,
    pub wayland_display: Option<OsString>,
    pub xdg_runtime_dir: Option<OsString>,
    pub path: OsString,
}

impl FinderEnvironment {
    /// The variable names this type can ever set.
    pub const NAMES: [&'static str; 6] = [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "HOME",
        "PATH",
        "DBUS_SESSION_BUS_ADDRESS",
    ];

    /// Exactly these pairs, in this order; absent optional values are left
    /// out. `home` is the session's scratch home, `bus` its private bus.
    pub fn pairs(&self, home: &Path, bus: &str) -> Vec<(OsString, OsString)> {
        let values = [
            self.display.clone(),
            self.wayland_display.clone(),
            self.xdg_runtime_dir.clone(),
            Some(home.as_os_str().to_owned()),
            Some(self.path.clone()),
            Some(OsString::from(bus)),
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
    /// sandbox launcher whose `program_args` end with RetroArch's path (then
    /// "never SIGKILL" holds only for the launcher; see [`super::child`]).
    pub program: PathBuf,
    pub program_args: Vec<OsString>,
    pub core: PathBuf,
    /// The game file. Only read, to copy it into `scratch/content`.
    pub content: PathBuf,
    /// Real config, read only, to seed settings. `None`: RetroArch defaults.
    pub seed_config: Option<PathBuf>,
    /// Firmware files, each only read, to copy into `scratch/system`.
    pub firmware: Vec<PathBuf>,
    /// An existing, empty, real (not linked) directory owned by this session.
    pub scratch: PathBuf,
    pub environment: FinderEnvironment,
    pub options: StdinOptions,
    pub quit_wait: Duration,
    pub term_wait: Duration,
    /// Absolute path of `dbus-daemon` for the private bus.
    pub dbus_daemon: PathBuf,
    /// Core options written to the scratch core-options file. Only
    /// [`CoreOption`] values exist, so nothing outside the allowlist can be
    /// set; each option name may appear once.
    pub core_options: Vec<CoreOption>,
}

/// The Spectrum model the Fuse core emulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuseMachine {
    Spectrum48K,
    Spectrum128K,
}

impl FuseMachine {
    pub const ALL: [Self; 2] = [Self::Spectrum48K, Self::Spectrum128K];

    /// The core's own value text (from `fuse_libretro.so`).
    pub const fn value(self) -> &'static str {
        match self {
            Self::Spectrum48K => "Spectrum 48K",
            Self::Spectrum128K => "Spectrum 128K",
        }
    }
}

/// A core option the finder may set. This is the whole allowlist: one
/// option name, each with a fixed list of values. There is no free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreOption {
    FuseMachine(FuseMachine),
}

impl CoreOption {
    pub const fn name(self) -> &'static str {
        match self {
            Self::FuseMachine(_) => "fuse_machine",
        }
    }

    pub const fn value(self) -> &'static str {
        match self {
            Self::FuseMachine(m) => m.value(),
        }
    }

    /// The option for an exact `name` and `value` from the allowlist.
    /// Anything else (another name, another value, different case or
    /// spacing) is refused.
    pub fn from_pair(name: &str, value: &str) -> Result<Self, String> {
        match name {
            "fuse_machine" => FuseMachine::ALL
                .into_iter()
                .find(|m| m.value() == value)
                .map(Self::FuseMachine)
                .ok_or_else(|| {
                    format!(
                        "core option fuse_machine cannot be {value:?}; allowed: {}",
                        FuseMachine::ALL.map(FuseMachine::value).join(", ")
                    )
                }),
            _ => Err(format!(
                "core option {name:?} is not one the finder may set (allowed: fuse_machine)"
            )),
        }
    }
}

/// The scratch core-options file: one line per option, names unique.
pub fn core_options_text(options: &[CoreOption]) -> Result<String, String> {
    let mut text = String::new();
    for (i, option) in options.iter().enumerate() {
        if options[..i].iter().any(|o| o.name() == option.name()) {
            return Err(format!("core option {} is given twice", option.name()));
        }
        text.push_str(&format!("{} = \"{}\"\n", option.name(), option.value()));
    }
    Ok(text)
}

impl FinderLaunch {
    pub const DEFAULT_QUIT_WAIT: Duration = QUIT_WAIT;
    pub const DEFAULT_TERM_WAIT: Duration = TERM_WAIT;
    pub const DEFAULT_DBUS_DAEMON: &'static str = DBUS_DAEMON;
}

/// How a session ended: RetroArch, then its private bus.
#[derive(Debug)]
pub struct SessionStop {
    pub retroarch: StopOutcome,
    /// The daemon is always stopped with its one SIGTERM, so `ForceClosed`
    /// is the normal outcome here; it is not shown to the user.
    pub bus: StopOutcome,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum FinderStartError {
    Scratch(String),
    Config(String),
    Spawn(std::io::Error),
    /// The private bus could not be started.
    Bus(String),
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
            Self::Bus(m) => write!(f, "private D-Bus: {m}"),
            Self::Connect { error, stop, .. } => {
                write!(
                    f,
                    "RetroArch did not set up a finder session: {error} ({stop:?}) {}",
                    stop.notice()
                )
            }
        }
    }
}

impl std::error::Error for FinderStartError {}

/// Folders created under the scratch root.
const SUBDIRS: [&str; 15] = [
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
    "content",
    "recordings",
    "downloads",
];

/// Game formats that name other files, which the single-file copy cannot
/// bring along. Compared without regard to case.
pub const MULTI_FILE_EXTENSIONS: [&str; 6] = ["cue", "m3u", "gdi", "ccd", "toc", "mds"];

/// Refuses a game whose file lists other files (see [`MULTI_FILE_EXTENSIONS`]).
fn refuse_multi_file(content: &Path) -> Result<(), FinderStartError> {
    let ext = content
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext {
        Some(ext) if MULTI_FILE_EXTENSIONS.contains(&ext.as_str()) => {
            Err(FinderStartError::Scratch(format!(
                "{} is a multi-file game (a .{ext} file lists other files). The finder copies \
                 one file into its scratch folder, so it cannot run this game yet. Choose a \
                 single-file game instead (for example .tzx, .tap, .z80 or .sna for the \
                 Spectrum, .gb or .gbc for the Game Boy). Multi-file games are planned for \
                 Stage D.",
                content.display()
            )))
        }
        _ => Ok(()),
    }
}

/// Most bytes copied into scratch (game plus firmware) for one session.
pub const COPY_LIMIT: u64 = 1024 * 1024 * 1024;

/// Hotkeys that could move or change the game behind the adapter's count.
/// Each is unbound for keyboard, joypad button, axis and mouse.
const UNBOUND_HOTKEYS: [&str; 22] = [
    "pause_toggle",
    "frame_advance",
    "load_state",
    "save_state",
    "rewind",
    "reset",
    "toggle_fast_forward",
    "hold_fast_forward",
    "toggle_slowmotion",
    "hold_slowmotion",
    "play_replay",
    "record_replay",
    "halt_replay",
    "cheat_toggle",
    "cheat_index_plus",
    "cheat_index_minus",
    "netplay_host_toggle",
    "netplay_game_watch",
    "netplay_ping_toggle",
    "netplay_player_chat",
    // Run-ahead and preemptive frames run hidden frames with in-memory
    // save/restore, so reads would show a state ahead of the counted frame.
    "runahead_toggle",
    "preempt_toggle",
];

/// Quick Menu entries hidden for the same reason.
const HIDDEN_MENU_ENTRIES: [&str; 8] = [
    "quick_menu_show_save_load_state",
    "quick_menu_show_undo_save_load_state",
    "quick_menu_show_savestate_submenu",
    "quick_menu_show_cheats",
    "quick_menu_show_replay",
    "quick_menu_show_restart_content",
    "quick_menu_show_start_recording",
    "quick_menu_show_start_streaming",
];

/// Seed keys that hold credentials or account details. They are dropped
/// from the seed before it is composed, so they never reach scratch.
pub fn is_credential_key(key: &str) -> bool {
    matches!(
        key,
        "cheevos_username" | "cheevos_password" | "cheevos_token"
    ) || key.starts_with("webdav_")
        || key.ends_with("_stream_key")
        || key.ends_with("_password")
}

/// The seed without credential lines.
fn strip_credentials(seed: &str) -> String {
    seed.lines()
        .filter(|line| {
            line.split_once('=')
                .is_none_or(|(key, _)| !is_credential_key(key.trim()))
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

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
    let lines = vec![
        ("config_save_on_exit", "\"false\"".to_string()),
        // One stdin QUIT must be enough (default needs two within 3 s).
        ("quit_press_twice", "\"false\"".into()),
        ("cloud_sync_enable", "\"false\"".into()),
        ("ai_service_enable", "\"false\"".into()),
        ("menu_show_online_updater", "\"false\"".into()),
        ("netplay_nat_traversal", "\"false\"".into()),
        ("netplay_use_mitm_server", "\"false\"".into()),
        ("core_info_cache_enable", "\"false\"".into()),
        ("rewind_enable", "\"false\"".into()),
        // Use core_options_path (scratch) for core options; with this off,
        // RetroArch reads and writes per-core option files instead.
        ("global_core_options", "\"true\"".into()),
        // Hidden frames with in-memory save/restore: never under the finder.
        ("run_ahead_enabled", "\"false\"".into()),
        ("preemptive_frames_enable", "\"false\"".into()),
        // Hide the Netplay main-menu entry and the Network settings page.
        ("content_show_netplay", "\"false\"".into()),
        ("settings_show_network", "\"false\"".into()),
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
        ("core_assets_directory", dir("downloads")?),
        ("runtime_log_directory", dir("logs")?),
        ("recording_output_directory", dir("recordings")?),
        ("recording_config_directory", dir("config")?),
        (
            "content_favorites_path",
            quoted(&scratch.join("playlists/content_favorites.lpl"))?,
        ),
        (
            "content_history_path",
            quoted(&scratch.join("playlists/content_history.lpl"))?,
        ),
        (
            "content_image_history_path",
            quoted(&scratch.join("playlists/content_image_history.lpl"))?,
        ),
        (
            "content_music_history_path",
            quoted(&scratch.join("playlists/content_music_history.lpl"))?,
        ),
        (
            "content_video_history_path",
            quoted(&scratch.join("playlists/content_video_history.lpl"))?,
        ),
    ];
    let mut lines: Vec<(String, String)> =
        lines.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    for hotkey in UNBOUND_HOTKEYS {
        for suffix in ["", "_btn", "_axis", "_mbtn"] {
            lines.push((format!("input_{hotkey}{suffix}"), "\"nul\"".into()));
        }
    }
    for entry in HIDDEN_MENU_ENTRIES {
        lines.push((entry.to_string(), "\"false\"".into()));
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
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

/// Copies `source` (only read) to `dir/<its file name>`; refuses non-files,
/// two sources with one name, and anything past the session's copy budget.
fn copy_in(source: &Path, dir: &Path, budget: &mut u64) -> Result<PathBuf, FinderStartError> {
    let meta = fs::metadata(source)
        .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", source.display())))?;
    if !meta.is_file() {
        return Err(FinderStartError::Scratch(format!(
            "{} is not a file",
            source.display()
        )));
    }
    if meta.len() > *budget {
        return Err(FinderStartError::Scratch(format!(
            "copying {} would pass the {COPY_LIMIT} byte limit",
            source.display()
        )));
    }
    let name = source
        .file_name()
        .ok_or_else(|| FinderStartError::Scratch(format!("{} has no name", source.display())))?;
    let target = dir.join(name);
    if target.exists() {
        return Err(FinderStartError::Scratch(format!(
            "two files named {} would share one scratch copy",
            target.display()
        )));
    }
    let copied = fs::copy(source, &target)
        .map_err(|e| FinderStartError::Scratch(format!("copy {}: {e}", source.display())))?;
    *budget = budget.saturating_sub(copied);
    Ok(target)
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
    // Before anything is created in scratch.
    refuse_multi_file(&launch.content)?;
    for sub in SUBDIRS {
        fs::create_dir(launch.scratch.join(sub))
            .map_err(|e| FinderStartError::Scratch(format!("{sub}: {e}")))?;
    }
    let mut budget = COPY_LIMIT;
    let content = copy_in(
        &launch.content,
        &launch.scratch.join("content"),
        &mut budget,
    )?;
    for file in &launch.firmware {
        copy_in(file, &launch.scratch.join("system"), &mut budget)?;
    }
    let (seed, outcome) = match &launch.seed_config {
        Some(path) => read_seed_config(path),
        None => (None, SeedOutcome::NoRealConfig),
    };
    let seed = seed.map(|s| strip_credentials(&s));
    if seed.as_deref().is_some_and(seed_grabs_stdin) {
        return Err(FinderStartError::Config(
            "the seeded input driver (linuxraw) takes stdin; the finder cannot talk to RetroArch"
                .into(),
        ));
    }
    let system = launch.scratch.join("system");
    let generated = generated_config(&launch.scratch, &system).map_err(FinderStartError::Config)?;
    let (text, _) = compose_base_config(seed.as_deref(), &generated);
    let config = launch.scratch.join("config/retroarch.cfg");
    fs::write(&config, text).map_err(|e| FinderStartError::Config(e.to_string()))?;
    let options = core_options_text(&launch.core_options).map_err(FinderStartError::Config)?;
    if !options.is_empty() {
        let path = launch
            .scratch
            .join("core-options/retroarch-core-options.cfg");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, options.as_bytes()))
            .map_err(|e| FinderStartError::Config(format!("{}: {e}", path.display())))?;
    }
    let mut args = launch.program_args.clone();
    args.extend([
        OsString::from("--config"),
        config.clone().into_os_string(),
        OsString::from("-L"),
        launch.core.clone().into_os_string(),
        content.into_os_string(),
    ]);
    Ok((config, args, outcome))
}

pub struct FinderSession {
    // Field order is drop order: RetroArch is stopped before its bus.
    child: FinderChild,
    bus: Option<PrivateBus>,
    backend: RetroArchStdinBackend,
    quit_wait: Duration,
    term_wait: Duration,
    seed: SeedOutcome,
}

impl FinderSession {
    pub fn start(launch: FinderLaunch) -> Result<Self, FinderStartError> {
        let (_config, args, seed) = prepare(&launch)?;
        let runtime = launch
            .environment
            .xdg_runtime_dir
            .as_deref()
            .map(Path::new)
            .ok_or_else(|| {
                FinderStartError::Bus(
                    "XDG_RUNTIME_DIR is not set, so the finder has no short, private folder for \
                     its D-Bus socket and cannot start RetroArch safely. Start the finder from a \
                     normal desktop login (where XDG_RUNTIME_DIR is /run/user/<your uid>), or set \
                     XDG_RUNTIME_DIR to a folder you own with mode 0700."
                        .into(),
                )
            })?;
        let bus = PrivateBus::start(&launch.dbus_daemon, &launch.scratch, runtime)
            .map_err(FinderStartError::Bus)?;
        let env = launch
            .environment
            .pairs(&launch.scratch.join("home"), bus.address());
        let (mut child, stdin, stdout) = match FinderChild::spawn(&launch.program, &args, &env) {
            Ok(spawned) => spawned,
            Err(e) => {
                let _ = bus.stop();
                return Err(FinderStartError::Spawn(e));
            }
        };
        let link = Link::new(stdin, stdout);
        match RetroArchStdinBackend::connect(link, launch.options) {
            Ok(backend) => Ok(Self {
                child,
                bus: Some(bus),
                backend,
                quit_wait: launch.quit_wait,
                term_wait: launch.term_wait,
                seed,
            }),
            Err(error) => {
                // The link (and its stdin) is gone; stop without QUIT.
                let stop = child.stop(None, Duration::ZERO, launch.term_wait);
                let stderr = child.take_stderr();
                let bus_stop = bus.stop();
                log::info!("cheat finder: private bus stopped: {bus_stop:?}");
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

    /// The private bus's address, as RetroArch got it.
    pub fn bus_address(&self) -> Option<&str> {
        self.bus.as_ref().map(PrivateBus::address)
    }

    /// The private bus's socket folder, while there is one.
    pub fn bus_folder(&self) -> Option<&Path> {
        self.bus.as_ref().map(PrivateBus::folder)
    }

    /// True once RetroArch has exited by itself. Sends nothing.
    pub fn child_exited(&mut self) -> bool {
        self.child.has_exited()
    }

    /// `QUIT` (twice, on separate main-loop passes, in case the setting is
    /// ignored), then at most one SIGTERM to this session's own child.
    /// Every outcome carries [`StopOutcome::notice`] for the user.
    /// Then the private bus gets its one SIGTERM.
    pub fn stop(mut self) -> SessionStop {
        self.backend.send_quit_twice();
        let outcome = self.child.stop(None, self.quit_wait, self.term_wait);
        if outcome.notice() == super::child::CLOSED_NOTICE {
            log::info!("cheat finder: {}", outcome.notice());
        } else {
            log::warn!("cheat finder: {} ({outcome:?})", outcome.notice());
        }
        let stderr = self.child.take_stderr();
        let bus = match self.bus.take() {
            Some(bus) => bus.stop(),
            None => StopOutcome::Failed("no private bus".into()),
        };
        log::info!("cheat finder: private bus stopped: {bus:?}");
        SessionStop {
            retroarch: outcome,
            bus,
            stderr,
        }
    }
}
