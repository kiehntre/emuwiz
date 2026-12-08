//! RetroArch's installation picker. Discovery and preflight own eligibility;
//! this control only saves their validated choice beside the core override.
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
#[cfg(test)]
use archivefs_core::emulator_environment::retroarch::installation_selection::load_executable_override_at;
use archivefs_core::emulator_environment::retroarch::installation_selection::{
    EXECUTABLE_OVERRIDE_FILE, FLATPAK_SELECTION_FILE, InstallationExecutable,
    SelectedExecutableProblem, classify_installation_executable, flatpak_installation_path,
    load_installation_selection_at, selected_flatpak_scope, selected_installation_problem,
};
use archivefs_core::emulator_environment::retroarch::{
    AppImageIdentificationConfidence, ConfigAssociation, DiscoveryEnvironment, ExecutableState,
    ProfileKind, ProfileScope, RetroArchEnvironmentReport, discover_retroarch_environment,
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Why the saved RetroArch choice can't be used, in the words Play, the
/// bezel panel and Emulator Setup all show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectionIssue {
    /// The saved choice file itself can't be read safely.
    Unreadable(String),
    Unusable {
        path: PathBuf,
        problem: SelectedExecutableProblem,
    },
    /// The chosen Flatpak RetroArch is not installed any more.
    FlatpakNotInstalled(PathBuf),
}

/// How to change the saved choice, said with every refusal that it causes.
pub(crate) const CHANGE_CHOICE_HELP: &str =
    "Choose another RetroArch installation in Emulator Setup, or use automatic detection there.";

impl SelectionIssue {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Unreadable(detail) => format!(
                "EmuWiz can't read your saved RetroArch choice ({detail}). Choose the installation again in Emulator Setup."
            ),
            Self::FlatpakNotInstalled(path) => format!(
                "The Flatpak RetroArch you chose is no longer installed ({}). EmuWiz does not switch to another RetroArch by itself. {CHANGE_CHOICE_HELP} Nothing was started or changed.",
                path.display()
            ),
            Self::Unusable { path, problem } => {
                let path = path.display();
                let reason = match problem {
                    SelectedExecutableProblem::Missing => {
                        format!("The RetroArch program you chose ({path}) is no longer there.")
                    }
                    SelectedExecutableProblem::NotExecutable => format!(
                        "The RetroArch program you chose ({path}) is not a runnable program file."
                    ),
                    SelectedExecutableProblem::FlatpakLauncher => format!(
                        "The RetroArch program you chose ({path}) is a launcher for the Flatpak RetroArch. EmuWiz never runs a launcher script; with automatic detection it starts the Flatpak RetroArch itself for plain Play."
                    ),
                    SelectedExecutableProblem::UnsupportedProgram => format!(
                        "The RetroArch program you chose ({path}) is a script or program EmuWiz can't confirm is RetroArch."
                    ),
                    SelectedExecutableProblem::NotDiscovered => format!(
                        "The RetroArch program you chose ({path}) is no longer found with RetroArch settings EmuWiz can use."
                    ),
                };
                format!(
                    "{reason} Choose a native, verified AppImage or Flatpak installation in Emulator Setup, or use automatic detection. Nothing was started or changed."
                )
            }
        }
    }
}

/// The saved choice's problem, from the same checks discovery makes before
/// honouring it. `None` for automatic detection or a usable program. Pages
/// ask every frame, so the answer is reused for up to a second; saving a
/// choice, starting a scan and each revalidation tick forget it.
pub(crate) fn current_selection_issue() -> Option<SelectionIssue> {
    const FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(1);
    let mut cache = SELECTION_ISSUE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, issue)) = cache.as_ref()
        && at.elapsed() < FRESH_FOR
    {
        return issue.clone();
    }
    let issue = read_selection_issue();
    *cache = Some((std::time::Instant::now(), issue.clone()));
    issue
}

type CachedSelectionIssue = Option<(std::time::Instant, Option<SelectionIssue>)>;
static SELECTION_ISSUE: std::sync::Mutex<CachedSelectionIssue> = std::sync::Mutex::new(None);

/// Drops the reused answer so the next question reads the choice again.
pub(crate) fn forget_selection_issue() {
    *SELECTION_ISSUE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

fn read_selection_issue() -> Option<SelectionIssue> {
    match saved_selection() {
        Err(detail) => Some(SelectionIssue::Unreadable(detail)),
        Ok(None) => None,
        Ok(Some(path)) => selection_issue_of(path),
    }
}

/// The two folders a Flatpak RetroArch is installed into (this user's and
/// the whole system's), as discovery itself resolves them.
fn flatpak_roots() -> (PathBuf, PathBuf) {
    DiscoveryEnvironment::process_flatpak_roots()
}

/// The saved choice `path`'s own problem, by the checks discovery makes.
fn selection_issue_of(path: PathBuf) -> Option<SelectionIssue> {
    let (user, system) = flatpak_roots();
    let problem = selected_installation_problem(&HostReadOnlyFilesystem, &path, &user, &system)?;
    Some(if selected_flatpak_scope(&path, &user, &system).is_some() {
        SelectionIssue::FlatpakNotInstalled(path)
    } else {
        SelectionIssue::Unusable { path, problem }
    })
}

/// For a discovery that failed with `error`: the saved choice's problem, but
/// only when the failure really was discovery refusing that choice (any other
/// failure keeps its own message). A program that is fine on its own but no
/// longer paired with usable settings is `NotDiscovered`.
pub(crate) fn selection_issue_after_refused_discovery(error: &str) -> Option<SelectionIssue> {
    let refused = archivefs_core::emulator_environment::retroarch::DiscoveryError::ExecutableSelectionUnavailable
        .to_string();
    if !error.contains(&refused) {
        return None;
    }
    current_selection_issue().or_else(|| match saved_selection() {
        Ok(Some(path)) => {
            let (user, system) = flatpak_roots();
            Some(if selected_flatpak_scope(&path, &user, &system).is_some() {
                SelectionIssue::FlatpakNotInstalled(path)
            } else {
                SelectionIssue::Unusable {
                    path,
                    problem: SelectedExecutableProblem::NotDiscovered,
                }
            })
        }
        _ => None,
    })
}

/// What a RetroArch scan was based on: the saved choice when it started and
/// each program it found when it finished. A difference later means the
/// cached result may no longer be true, so the caller rescans; it never
/// decides readiness itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InstallationFingerprint {
    selection: Option<Result<Option<PathBuf>, String>>,
    programs: Vec<(PathBuf, Option<ProgramIdentity>)>,
}

/// The program's own metadata without following links, as the launch binding
/// sees it (discovery records PATH links by their resolved target).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProgramIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
    mode: u32,
}

fn program_identity(path: &Path) -> Option<ProgramIdentity> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|metadata| ProgramIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            mode: metadata.mode(),
        })
}

/// The saved installation choice: a program, a Flatpak RetroArch's
/// installation folder, or `None` for automatic detection. Read the way
/// launch discovery reads it.
fn saved_selection() -> Result<Option<PathBuf>, String> {
    let file = |name| archivefs_core::app_dirs::config_path(name).map_err(|e| e.to_string());
    let (user, system) = flatpak_roots();
    load_installation_selection_at(
        &file(EXECUTABLE_OVERRIDE_FILE)?,
        &file(FLATPAK_SELECTION_FILE)?,
        &user,
        &system,
    )
}

/// Remembers the choice in the sidecar its kind belongs to and clears the
/// other one, so exactly one choice is ever saved; `None` clears both
/// (automatic detection). A Flatpak RetroArch has a sidecar of its own, which
/// an EmuWiz from before it could be chosen never reads.
fn save_installation_selection_at(
    programs: &Path,
    flatpak: &Path,
    selected: Option<&Path>,
    flatpak_roots: (&Path, &Path),
) -> Result<(), String> {
    let is_flatpak = selected.is_some_and(|path| {
        selected_flatpak_scope(path, flatpak_roots.0, flatpak_roots.1).is_some()
    });
    let (kept, cleared) = if is_flatpak {
        (flatpak, programs)
    } else {
        (programs, flatpak)
    };
    // The new choice first: an interrupted save never leaves automatic
    // detection behind where a choice was asked for.
    save_executable_override_at(kept, selected)?;
    save_executable_override_at(cleared, None)
}

impl InstallationFingerprint {
    /// Taken as a scan starts: the saved choice and, when there is one, its
    /// program, so restoring or replacing it later is noticed even when the
    /// scan refused it.
    pub(crate) fn at_scan_start() -> Self {
        let selection = saved_selection();
        let programs = match &selection {
            Ok(Some(path)) => vec![(path.clone(), program_identity(path))],
            _ => Vec::new(),
        };
        Self {
            selection: Some(selection),
            programs,
        }
    }

    /// Adds the programs a finished scan found.
    pub(crate) fn with_programs(mut self, report: &RetroArchEnvironmentReport) -> Self {
        // Programs plus the evidence the BIOS readiness in this report was
        // derived from (config, system dir, probed firmware path prefixes),
        // so adding/removing a BIOS or editing `retroarch.cfg` rescans.
        self.programs = report_programs(report)
            .into_iter()
            .chain(archivefs_core::emulator_environment::retroarch::firmware_evidence_paths(report))
            .map(|path| {
                let identity = program_identity(&path);
                (path, identity)
            })
            .collect();
        self
    }

    /// True when the saved choice or any found program differs from what
    /// the scan saw.
    pub(crate) fn changed(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| *selection != saved_selection())
            || self
                .programs
                .iter()
                .any(|(path, identity)| program_identity(path) != *identity)
    }
}

fn report_programs(report: &RetroArchEnvironmentReport) -> Vec<PathBuf> {
    let mut programs: Vec<PathBuf> = report
        .profiles
        .iter()
        .filter(|profile| profile.profile_kind != ProfileKind::Flatpak)
        .flat_map(|profile| {
            profile
                .evidence
                .executables
                .iter()
                .chain(profile.app_images.iter().map(|image| &image.path))
        })
        .filter(|path| !path.lossy)
        .map(|path| PathBuf::from(&path.display))
        .collect();
    programs.sort();
    programs.dedup();
    programs
}

/// Only the EmuWiz sidecar is written; emulator installations are untouched.
fn save_executable_override_at(path: &Path, selected: Option<&Path>) -> Result<(), String> {
    if let Some(selected) = selected {
        let text = selected
            .to_str()
            .filter(|text| !text.contains(['\n', '\r']) && selected.is_absolute())
            .ok_or("Choose an absolute UTF-8 program path")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // Reject an existing link or non-file rather than overwriting its target.
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err("RetroArch selection file is not a regular file".into());
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
        use std::io::Write;
        // Publish one complete sidecar atomically: an interrupted save must
        // not expose a transient blank file (which means automatic).
        let parent = path
            .parent()
            .ok_or("Selection file has no parent directory")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        temporary
            .write_all(format!("{text}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        temporary.as_file().sync_all().map_err(|e| e.to_string())?;
        temporary.persist(path).map_err(|e| e.to_string())?;
        Ok(())
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Installation {
    /// What is saved as the choice: the program, or for a Flatpak RetroArch
    /// the folder it is installed into.
    program: PathBuf,
    settings: String,
    kind: &'static str,
}

const FLATPAK_THIS_USER: &str = "Flatpak (installed for you)";
const FLATPAK_ALL_USERS: &str = "Flatpak (installed for all users)";

enum Update {
    Available(Vec<Installation>, Vec<String>),
    Saved,
}

#[derive(Default)]
pub(crate) struct InstallationPicker {
    pending: Option<Receiver<Result<Update, String>>>,
    saving: bool,
    loaded: bool,
    choices: Vec<Installation>,
    unsupported: Vec<String>,
    message: Option<String>,
    /// The running listing was requested by the user, not Setup opening.
    rediscovery: bool,
}

fn supported_choices(
    report: &RetroArchEnvironmentReport,
    environment: &DiscoveryEnvironment,
) -> Vec<Installation> {
    let mut choices = Vec::new();
    for profile in &report.profiles {
        if profile.config_file.path.lossy {
            continue;
        }
        // An installed Flatpak RetroArch, told apart from a native one by
        // its label and by the settings it uses (its own, under ~/.var/app).
        if profile.profile_kind == ProfileKind::Flatpak && profile.evidence.flatpak_metadata_found {
            let (root, kind) = match profile.scope {
                ProfileScope::User => (&environment.user_flatpak_root, FLATPAK_THIS_USER),
                ProfileScope::System => (&environment.system_flatpak_root, FLATPAK_ALL_USERS),
            };
            choices.push(Installation {
                program: flatpak_installation_path(root),
                settings: profile.config_file.path.display.clone(),
                kind,
            });
        }
        if profile.profile_kind == ProfileKind::Native {
            for program in &profile.evidence.executables {
                if !program.lossy {
                    choices.push(Installation {
                        program: PathBuf::from(&program.display),
                        settings: profile.config_file.path.display.clone(),
                        kind: "Native",
                    });
                }
            }
        }
        for image in &profile.app_images {
            if image.confidence == AppImageIdentificationConfidence::Exact
                && image.executable == Some(ExecutableState::Executable)
                && !image.path.lossy
                && !matches!(
                    image.config_association,
                    ConfigAssociation::Unknown | ConfigAssociation::Ambiguous
                )
                && classify_installation_executable(
                    &HostReadOnlyFilesystem,
                    image.path.display.as_ref(),
                ) == InstallationExecutable::Native
            {
                choices.push(Installation {
                    program: PathBuf::from(&image.path.display),
                    settings: profile.config_file.path.display.clone(),
                    kind: "AppImage",
                });
            }
        }
    }
    choices.sort_by(|left, right| left.program.cmp(&right.program));
    choices.dedup_by(|left, right| left.program == right.program);
    choices
}

const AUTOMATIC_LINE: &str = "Automatic detection: EmuWiz uses whichever RetroArch can play the game. When more than one can (several native programs, or a native RetroArch and the Flatpak one), Play asks which to use instead of picking for you; choose one here to always use it.";
const CHOICE_HELP: &str = "Choose a discovered native program, a verified AppImage or the Flatpak RetroArch. The installation and the settings shown under it are used together, for Play, its cores and its save folders. EmuWiz then uses only that installation: if it cannot play a game, EmuWiz says why and never switches to another one by itself. Emulator installations and settings are not changed.";
const FLATPAK_NOTE: &str = "The Flatpak RetroArch keeps its own settings, cores and saves, apart from a native RetroArch's. It plays games, including games inside archives and multi-disc games with a playlist, uses its own Saturn cores, and takes per-game bezels; cheats, trainers and the Cheat Finder still need a native or AppImage RetroArch. Launcher scripts are never run.";

/// The "Selected: ..." line for the saved choice `path`, named by the kind
/// the listing found for it when there is one.
fn selected_line(choices: &[Installation], path: &Path) -> String {
    match choices.iter().find(|choice| choice.program == path) {
        Some(choice) => format!("Selected: {}: {}", choice.kind, path.display()),
        None => format!("Selected: {}", path.display()),
    }
}

impl InstallationPicker {
    /// Called by the regular controller update, even when Setup is hidden.
    /// Every completed save attempt requires fresh discovery: a failure must
    /// not leave cached authority for a stale or unreadable on-disk choice.
    pub(crate) fn poll(&mut self, context: &egui::Context) -> bool {
        let mut refresh = false;
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    refresh = std::mem::take(&mut self.saving);
                    match result {
                        Ok(Update::Saved) => {
                            self.message = None;
                        }
                        Ok(Update::Available(choices, unsupported)) => {
                            self.choices = choices;
                            self.unsupported = unsupported;
                            self.message = None;
                            // A requested rediscovery can change what Play
                            // would use, so RetroArch's readiness is checked
                            // again too (the first listing on opening Setup
                            // already runs beside Setup's own scan).
                            refresh |= std::mem::take(&mut self.rediscovery);
                        }
                        Err(message) => self.message = Some(message),
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    refresh = std::mem::take(&mut self.saving);
                    self.rediscovery = false;
                    self.message =
                        Some("The installation check stopped. Try checking again.".into());
                }
                Err(TryRecvError::Empty) => {
                    context.request_repaint();
                }
            }
        }
        refresh
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        if !self.loaded {
            self.scan(context.clone());
        }
        ui.label("RetroArch installation");
        let current = saved_selection();
        match &current {
            Ok(Some(path)) => {
                ui.label(selected_line(&self.choices, path));
                if let Some(issue) = selection_issue_of(path.clone()) {
                    ui.colored_label(ui.visuals().error_fg_color, issue.message());
                }
            }
            Ok(None) => {
                ui.label(AUTOMATIC_LINE);
            }
            Err(message) => {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
        }
        ui.label(CHOICE_HELP);
        if self.choices.is_empty() && self.pending.is_none() {
            ui.label("No supported RetroArch installation was found. Install a native RetroArch program, a verified AppImage or the Flatpak RetroArch, then check again.");
        }
        let mut picked = None;
        for choice in &self.choices {
            let selected = current.as_ref().ok().and_then(Option::as_ref) == Some(&choice.program);
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new(format!("{}: {}", choice.kind, choice.program.display()))
                        .selected(selected),
                )
                .clicked()
            {
                picked = Some(choice.program.clone());
            }
            ui.small(format!("Settings: {}", choice.settings));
        }
        if let Some(picked) = picked {
            self.start(Some(picked), context.clone());
        }
        for unsupported in &self.unsupported {
            ui.label(format!("Read-only: {unsupported}"));
        }
        ui.small(FLATPAK_NOTE);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Check installations again"),
                )
                .clicked()
            {
                self.check_again(context.clone());
            }
            if !matches!(current, Ok(None))
                && ui
                    .add_enabled(
                        self.pending.is_none(),
                        egui::Button::new("Use automatic installation detection"),
                    )
                    .clicked()
            {
                self.start(None, context.clone());
            }
        });
        if self.pending.is_some() {
            ui.spinner();
            ui.label("Checking RetroArch installations…");
        }
        if let Some(message) = &self.message {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
    }

    /// "Check installations again": a rediscovery whose completion also
    /// refreshes RetroArch readiness.
    pub(crate) fn check_again(&mut self, context: egui::Context) {
        self.rediscovery = true;
        self.scan(context);
    }

    fn scan(&mut self, context: egui::Context) {
        self.loaded = true;
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        std::thread::spawn(move || {
            let mut environment = DiscoveryEnvironment::from_process_environment();
            // Inventory choices using existing discovery before applying the
            // saved selection; no second installation finder exists here.
            environment.explicit_executables.clear();
            let result = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
                .map(|report| {
                    let choices = supported_choices(&report, &environment);
                    // An installed Flatpak RetroArch is a choice above; only
                    // launcher scripts for one that is not installed are
                    // listed as something that cannot be chosen.
                    let mut unsupported: Vec<_> = report
                        .profiles
                        .iter()
                        .filter(|profile| {
                            profile.profile_kind == ProfileKind::Flatpak
                                && !profile.evidence.flatpak_metadata_found
                                && !profile.evidence.executables.is_empty()
                        })
                        .map(|profile| {
                            format!(
                                "Flatpak ({:?}); {}",
                                profile.scope, profile.config_file.path.display
                            )
                        })
                        .collect();
                    unsupported.extend(
                        report
                            .diagnostics
                            .iter()
                            .filter(|diagnostic| {
                                diagnostic.code == "retroarch_launcher_script_unresolved"
                            })
                            .filter_map(|diagnostic| diagnostic.path.as_ref())
                            .map(|path| format!("Unresolved launcher: {}", path.display)),
                    );
                    Update::Available(choices, unsupported)
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn start(&mut self, selected: Option<PathBuf>, context: egui::Context) {
        self.loaded = true;
        self.saving = true;
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        self.message = None;
        std::thread::spawn(move || {
            let result = (|| {
                let file =
                    |name| archivefs_core::app_dirs::config_path(name).map_err(|e| e.to_string());
                let (programs, flatpak) = (
                    file(EXECUTABLE_OVERRIDE_FILE)?,
                    file(FLATPAK_SELECTION_FILE)?,
                );
                let environment = DiscoveryEnvironment::from_process_environment();
                let roots = (
                    environment.user_flatpak_root.clone(),
                    environment.system_flatpak_root.clone(),
                );
                if let Some(selected) = &selected {
                    let mut environment = environment;
                    environment.explicit_executables = vec![selected.clone()];
                    discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
                        .map_err(|e| e.to_string())?;
                }
                save_installation_selection_at(
                    &programs,
                    &flatpak,
                    selected.as_deref(),
                    (&roots.0, &roots.1),
                )?;
                Ok(Update::Saved)
            })();
            let _ = sender.send(result);
            context.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn selection_sidecar_round_trips_atomically_and_rejects_a_link() {
        let root = tempfile::tempdir().unwrap();
        let sidecar = root.path().join("emuwiz/retroarch_executable_override.txt");
        let selected = root.path().join("bin/retroarch");
        save_executable_override_at(&sidecar, Some(&selected)).unwrap();
        assert_eq!(
            load_executable_override_at(&sidecar).unwrap(),
            Some(selected)
        );
        save_executable_override_at(&sidecar, None).unwrap();
        assert_eq!(load_executable_override_at(&sidecar).unwrap(), None);
        let target = root.path().join("untouched");
        fs::write(&target, "untouched").unwrap();
        std::os::unix::fs::symlink(&target, &sidecar).unwrap();
        assert!(save_executable_override_at(&sidecar, Some(Path::new("/another"))).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
    }

    #[test]
    fn setup_offers_native_and_verified_appimage_with_their_own_settings_only() {
        let root = tempfile::tempdir().unwrap();
        for directory in [
            "bin",
            "wrapper",
            "Applications",
            "desktop",
            "Applications/RetroArch.AppImage.config/retroarch",
        ] {
            fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        let native = root.path().join("bin/retroarch");
        let image = root.path().join("Applications/RetroArch.AppImage");
        let wrapper = root.path().join("wrapper/retroarch");
        fs::write(&native, b"\x7fELFnative").unwrap();
        fs::write(&image, b"\x7fELFimage").unwrap();
        fs::write(
            &wrapper,
            "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
        )
        .unwrap();
        for executable in [&native, &image, &wrapper] {
            fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(
            root.path().join("desktop/retroarch.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=RetroArch\nExec={}\n",
                image.display()
            ),
        )
        .unwrap();
        let environment = DiscoveryEnvironment {
            home: Some(root.path().into()),
            xdg_config_home: None,
            path: Some(
                std::env::join_paths([root.path().join("bin"), root.path().join("wrapper")])
                    .unwrap(),
            ),
            explicit_executables: Vec::new(),
            user_flatpak_root: root.path().join("user-flatpak"),
            system_flatpak_root: root.path().join("system-flatpak"),
            app_image_search_roots: vec![root.path().join("Applications")],
            desktop_file_roots: vec![root.path().join("desktop")],
        };
        let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
        let choices = supported_choices(&report, &environment);
        assert_eq!(choices.len(), 2);
        let native = choices
            .iter()
            .find(|choice| choice.program == native)
            .unwrap();
        let image = choices
            .iter()
            .find(|choice| choice.program == image)
            .unwrap();
        assert_eq!(native.kind, "Native");
        assert_eq!(image.kind, "AppImage");
        assert!(native.settings.ends_with(".config/retroarch/retroarch.cfg"));
        assert!(
            image
                .settings
                .ends_with("RetroArch.AppImage.config/retroarch/retroarch.cfg")
        );
        assert!(!choices.iter().any(|choice| choice.program == wrapper));
    }

    #[test]
    fn setup_shows_native_and_flatpak_apart_and_remembers_either_choice_or_automatic() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let native = home.join("bin/retroarch");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, b"\x7fELFnative").unwrap();
        fs::set_permissions(&native, fs::Permissions::from_mode(0o755)).unwrap();
        let user_root = home.join("user-flatpak");
        let system_root = home.join("system-flatpak");
        let flatpak = flatpak_installation_path(&user_root);
        fs::create_dir_all(&flatpak).unwrap();
        let mut environment = DiscoveryEnvironment {
            home: Some(home.into()),
            xdg_config_home: None,
            path: Some(home.join("bin").into_os_string()),
            explicit_executables: Vec::new(),
            user_flatpak_root: user_root.clone(),
            system_flatpak_root: system_root.clone(),
            app_image_search_roots: Vec::new(),
            desktop_file_roots: Vec::new(),
        };

        // Both installations are offered, told apart by kind and settings;
        // the Flatpak for a scope that is not installed is not.
        let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
        let choices = supported_choices(&report, &environment);
        assert_eq!(choices.len(), 2, "{choices:?}");
        let shown_native = choices.iter().find(|c| c.program == native).unwrap();
        let shown_flatpak = choices.iter().find(|c| c.program == flatpak).unwrap();
        assert_eq!(shown_native.kind, "Native");
        assert_eq!(shown_flatpak.kind, FLATPAK_THIS_USER);
        assert!(
            shown_native
                .settings
                .ends_with(".config/retroarch/retroarch.cfg")
        );
        assert!(
            shown_flatpak
                .settings
                .ends_with(".var/app/org.libretro.RetroArch/config/retroarch/retroarch.cfg")
        );
        assert_ne!(shown_native.settings, shown_flatpak.settings);
        assert_eq!(
            selected_line(&choices, &flatpak),
            format!("Selected: {FLATPAK_THIS_USER}: {}", flatpak.display())
        );
        assert!(AUTOMATIC_LINE.contains("Play asks which to use"));
        assert!(CHOICE_HELP.contains("never switches to another one"));

        // The choice is remembered in the sidecar of its kind, and changing
        // it (to the other kind, or back to automatic) leaves exactly one.
        let programs = home.join("config/retroarch_executable_override.txt");
        let flatpak_file = home.join("config/retroarch_flatpak_selection.txt");
        let roots = (user_root.as_path(), system_root.as_path());
        let saved = || {
            load_installation_selection_at(&programs, &flatpak_file, &user_root, &system_root)
                .unwrap()
        };
        assert_eq!(saved(), None);
        save_installation_selection_at(&programs, &flatpak_file, Some(&flatpak), roots).unwrap();
        assert_eq!(saved(), Some(flatpak.clone()));
        // An EmuWiz from before the Flatpak could be chosen reads only the
        // program file: nothing there, so it detects automatically.
        assert_eq!(load_executable_override_at(&programs).unwrap(), None);
        // Discovery with the remembered choice uses the Flatpak alone.
        environment.explicit_executables = saved().into_iter().collect();
        let chosen = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
        assert_eq!(chosen.profiles.len(), 1);
        assert_eq!(chosen.profiles[0].profile_kind, ProfileKind::Flatpak);

        save_installation_selection_at(&programs, &flatpak_file, Some(&native), roots).unwrap();
        assert_eq!(saved(), Some(native.clone()));
        assert!(!flatpak_file.exists());
        save_installation_selection_at(&programs, &flatpak_file, Some(&flatpak), roots).unwrap();
        assert_eq!(saved(), Some(flatpak.clone()));
        assert!(!programs.exists());
        save_installation_selection_at(&programs, &flatpak_file, None, roots).unwrap();
        assert_eq!(saved(), None);
        assert!(!programs.exists() && !flatpak_file.exists());

        // A chosen Flatpak that was uninstalled is refused in words that say
        // how to change the choice, and discovery offers nothing in its place.
        save_installation_selection_at(&programs, &flatpak_file, Some(&flatpak), roots).unwrap();
        fs::remove_dir_all(&flatpak).unwrap();
        environment.explicit_executables = saved().into_iter().collect();
        assert!(discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).is_err());
        let message = SelectionIssue::FlatpakNotInstalled(flatpak.clone()).message();
        assert!(
            message.contains("no longer installed")
                && message.contains("does not switch to another RetroArch")
                && message.contains("Emulator Setup"),
            "{message}"
        );
    }

    #[test]
    fn fingerprint_notices_bios_and_config_changes_behind_a_cached_report() {
        use archivefs_core::emulator_environment::retroarch::{CoreInfoFinding, FirmwarePresence};
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        for dir in ["cores", "info", "system"] {
            fs::create_dir_all(p.join(dir)).unwrap();
        }
        fs::create_dir_all(p.join(".config/retroarch")).unwrap();
        let cfg = p.join(".config/retroarch/retroarch.cfg");
        let write_cfg = |system: &str| {
            fs::write(
                &cfg,
                format!(
                    "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsystem_directory = \"{}\"\n",
                    p.join("cores").display(),
                    p.join("info").display(),
                    p.join(system).display()
                ),
            )
            .unwrap();
        };
        write_cfg("system");
        fs::write(p.join("cores/psx_libretro.so"), "stub").unwrap();
        fs::write(
            p.join("info/psx.info"),
            "firmware_count = \"1\"\nfirmware0_path = \"dc/scph.bin\"\nfirmware0_opt = \"false\"\n",
        )
        .unwrap();
        let environment = DiscoveryEnvironment {
            home: Some(p.into()),
            xdg_config_home: None,
            path: None,
            explicit_executables: Vec::new(),
            user_flatpak_root: p.join("user-flatpak"),
            system_flatpak_root: p.join("system-flatpak"),
            app_image_search_roots: Vec::new(),
            desktop_file_roots: Vec::new(),
        };
        let scan =
            || discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
        let presence = |report: &RetroArchEnvironmentReport| match &report.profiles[0].cores[0].info
        {
            CoreInfoFinding::Found { firmware, .. } => firmware[0].presence,
            other => panic!("{other:?}"),
        };
        let fingerprint = |report: &RetroArchEnvironmentReport| {
            InstallationFingerprint {
                selection: None,
                programs: Vec::new(),
            }
            .with_programs(report)
        };

        let report = scan();
        assert_eq!(presence(&report), FirmwarePresence::Missing);
        let print = fingerprint(&report);
        assert!(!print.changed(), "nothing changed yet");

        // Adding the BIOS (and its parent directory) must invalidate the cache.
        fs::create_dir_all(p.join("system/dc")).unwrap();
        assert!(print.changed(), "new parent directory");
        fs::write(p.join("system/dc/scph.bin"), "x").unwrap();
        let report = scan();
        assert_eq!(presence(&report), FirmwarePresence::PresentUnverified);
        let print = fingerprint(&report);
        assert!(!print.changed());

        // Removing it, and repointing system_directory, both invalidate too.
        fs::remove_file(p.join("system/dc/scph.bin")).unwrap();
        assert!(print.changed(), "BIOS removed");
        let print = fingerprint(&scan());
        fs::create_dir_all(p.join("other-system")).unwrap();
        write_cfg("other-system");
        assert!(print.changed(), "retroarch.cfg changed");
        assert_eq!(presence(&scan()), FirmwarePresence::Missing);
    }
}
