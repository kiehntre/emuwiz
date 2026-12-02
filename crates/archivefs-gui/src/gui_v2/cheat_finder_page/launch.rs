//! How the game launches, for the Cheat Finder: read only. It uses the same
//! checks as Game Details' launch preview (the Bezel page's chain): nothing
//! is started, staged, extracted or written. The finder then starts its own
//! private RetroArch from these paths.

use std::io::Read;
use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::finder::{
    FinderArgs, Mode, default_scratch_parent, scratch_parent,
};
use archivefs_core::cheat_finder::kept_log::default_kept_logs_dir;
use archivefs_core::cheat_finder::profiles::Profile;
use archivefs_core::cheat_finder::retroarch_stdin::FinderEnvironment;
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::emulator_environment::retroarch::DiscoveryEnvironment;
use archivefs_core::launch::{RetroArchLaunchRequest, preflight_retroarch_launch};
use eframe::egui;

use super::LaunchPaths;
use crate::gui_v2::App;
use crate::gui_v2::native_workflows::NativeWorkflows;

/// Bytes read from the start of the game file to decide whether another
/// core suits it, and which machine it is for.
pub(in crate::gui_v2) const HEAD_BYTES: u64 = archivefs_core::cheat_finder::profiles::GAME_HEAD;

impl App {
    /// The RetroArch program, core, game file and seed config this game's
    /// normal launch would use. Read only.
    pub(in crate::gui_v2) fn finder_launch(
        &mut self,
        ctx: &egui::Context,
        game_id: i64,
    ) -> Result<LaunchPaths, String> {
        resolve_launch(self.finder_launch_request(ctx, game_id, true)?)
    }

    /// The launch request of this game's normal launch, from what EmuWiz
    /// already worked out (in memory; `revalidate` first re-checks the
    /// RetroArch install as the launch pages do). Read only, no process.
    pub(in crate::gui_v2) fn finder_launch_request(
        &mut self,
        ctx: &egui::Context,
        game_id: i64,
        revalidate: bool,
    ) -> Result<RetroArchLaunchRequest, String> {
        let path = self
            .library
            .game(game_id)
            .map(|game| game.archive.absolute_path.clone())
            .ok_or("This game is no longer in the current library.")?;
        let workflows = self
            .native_workflows
            .get_or_insert_with(|| NativeWorkflows::new(ctx.clone()));
        if revalidate {
            workflows.revalidate_retroarch(ctx);
        }
        let request = workflows.retroarch_bezel_request(game_id, &path)?;
        if request.expected_appimage_executable.is_some() {
            return Err(
                "The Cheat Finder needs RetroArch's own program; a RetroArch AppImage is not \
                 supported yet."
                    .into(),
            );
        }
        Ok(request)
    }
}

/// The paths a launch request resolves to: the read-only preflight and the
/// check that the program is RetroArch's own (ELF). Reads files only and
/// starts no process; safe to run off the GUI thread.
pub(in crate::gui_v2) fn resolve_launch(
    request: RetroArchLaunchRequest,
) -> Result<LaunchPaths, String> {
    let command = preflight_retroarch_launch(
        &request,
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .map_err(|e| {
        format!(
            "EmuWiz could not check how this game launches: {}",
            e.detail
        )
    })?;
    if !is_program(&command.executable) {
        return Err(
            "The Cheat Finder needs RetroArch's own program, not a script or a Flatpak, so \
             that closing the game reaches RetroArch itself."
                .into(),
        );
    }
    Ok(LaunchPaths {
        retroarch: command.executable,
        core: command.selection.core_library,
        content: command.selection.content_path,
        seed_config: request.expected_configuration_file.clone(),
    })
}

/// The finder's start, from the launch check and the chosen profile. The
/// core is the launched one, or the chosen profile's core next to it (128K
/// uses the same Fuse core; gambatte sits beside mgba). The finder checks
/// the core again by its real file name before anything starts.
pub(in crate::gui_v2) fn finder_args(
    paths: &LaunchPaths,
    profile: &'static Profile,
    mode: Mode,
) -> Result<FinderArgs, String> {
    let launched = paths.core.file_stem().and_then(|s| s.to_str());
    let core = if launched == Some(profile.core_file) {
        paths.core.clone()
    } else {
        paths
            .core
            .with_file_name(format!("{}.so", profile.core_file))
    };
    Ok(FinderArgs {
        profile,
        mode,
        retroarch: paths.retroarch.clone(),
        core,
        content: paths.content.clone(),
        seed_config: paths.seed_config.clone(),
        firmware: Vec::new(),
        scratch_parent: scratch_parent(None, default_scratch_parent)?,
        environment: FinderEnvironment::from_process(),
        blind: false,
        // A failed start shows RetroArch's last output (Advanced details).
        diagnostics: true,
        kept_logs: default_kept_logs_dir(),
        play_saves: None,
    })
}

/// The start of the game file, read only, at most [`HEAD_BYTES`].
pub(in crate::gui_v2) fn game_head(content: &Path) -> Vec<u8> {
    let mut head = Vec::new();
    if let Ok(file) = std::fs::File::open(content) {
        let _ = file.take(HEAD_BYTES).read_to_end(&mut head);
    }
    head
}

/// A real program (ELF), not a script that might start RetroArch as a
/// child the finder could not stop.
fn is_program(path: &PathBuf) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

/// Stage B, ordinary Play with cheats: the exact folders the person's own
/// RetroArch keeps this game's saves in, after every save and state there
/// for this game was backed up (Save Manager's pre-cheat backup) and checked.
/// `Err`: why the game cannot start with cheats (the page then offers Play
/// without cheats). Reads files and runs the core-name probe; never writes a
/// save.
pub(in crate::gui_v2) fn ordinary_play_saves(
    paths: &LaunchPaths,
    core: &Path,
) -> Result<
    (
        archivefs_core::cheat_finder::retroarch_stdin::PlaySaves,
        String,
    ),
    String,
> {
    use archivefs_core::cheat_finder::play_protect;
    use archivefs_core::emulator_environment::retroarch::{
        PathPurpose, discover_retroarch_environment,
    };
    use archivefs_core::launch::libretro_probe::{
        CurrentExecutableLauncher, probe_core_library_name,
    };
    use archivefs_core::save_library::{preserve, storage::Guard};
    let config = paths
        .seed_config
        .as_ref()
        .ok_or("RetroArch's own settings file is not known, so where saves go cannot be proven")?;
    let report = discover_retroarch_environment(
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .map_err(|e| format!("RetroArch's folders could not be found: {e:?}"))?;
    let profile = report
        .profiles
        .iter()
        .find(|p| !p.config_file.path.lossy && Path::new(&p.config_file.path.display) == config)
        .ok_or("this game's RetroArch settings are no longer where they were")?;
    let find = |purpose: PathPurpose| {
        profile
            .paths
            .iter()
            .find(|p| p.purpose == purpose)
            .and_then(|p| p.resolved_path.as_ref())
            .filter(|p| !p.lossy)
            .map(|p| PathBuf::from(&p.display))
    };
    let name = probe_core_library_name(core, &CurrentExecutableLauncher)
        .map_err(|e| e.explanation())?
        .library_name;
    let saves = play_protect::play_saves(
        config,
        find(PathPurpose::Saves).as_deref(),
        find(PathPurpose::SaveStates).as_deref(),
        &name,
        &paths.content,
    )?;
    let files = play_protect::save_files(&saves.saves, &saves.states, "", &paths.content);
    let title = paths
        .content
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let root = preserve::default_backup_root().map_err(|e| e.to_string())?;
    let done = play_protect::protect(
        &files,
        &title,
        &format!("RetroArch ({name})"),
        &root,
        &[saves.saves.clone(), saves.states.clone()],
        &Guard::default(),
    )?;
    Ok((saves, done.summary()))
}
