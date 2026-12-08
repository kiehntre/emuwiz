//! Explicit Saturn core authority; never ranks cores or changes firmware.
//!
//! A choice names one core of one RetroArch installation: a native RetroArch,
//! or (since 2026-12-04) a Flatpak RetroArch, whose own cores live inside its
//! data folder and are discovered read-only like any other. A core the chosen
//! installation does not have is never replaced by another one; the person is
//! told which core is missing and how to install it there.
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::planning::{CandidatePreference, LaunchPlan, LaunchPlanSummary, LaunchTarget};
use super::readiness::{LaunchBlocker, LaunchBlockerKind, LaunchReadiness};
use crate::emulator_environment::retroarch::{
    CoreFinding, FLATPAK_APP_ID, ProfileKind, ProfileRef, ProfileScope, RetroArchEnvironmentReport,
    RetroArchProfile,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileBinding {
    path: PathBuf,
    device: u64,
    inode: u64,
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    links: u64,
}

impl FileBinding {
    fn capture(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("The selected Saturn backend path is not absolute.".into());
        }
        let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("The selected Saturn backend is missing or is not a regular file.".into());
        }
        let id = super::process_spawn::CapturedFileIdentity::capture(&metadata);
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            path: path.to_owned(),
            device: id.device,
            inode: id.inode,
            size: id.size,
            modified: id.modified,
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            #[cfg(unix)]
            mode: metadata.mode(),
            #[cfg(unix)]
            links: metadata.nlink(),
        })
    }
    fn revalidate(&self) -> Result<(), String> {
        if Self::capture(&self.path)? != *self {
            return Err(
                "The selected Saturn core or RetroArch program changed; select it again.".into(),
            );
        }
        Ok(())
    }
}

/// Which Flatpak installation a Saturn choice belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FlatpakScope {
    User,
    System,
}

impl FlatpakScope {
    fn of(scope: ProfileScope) -> Self {
        match scope {
            ProfileScope::User => Self::User,
            ProfileScope::System => Self::System,
        }
    }
    fn scope(self) -> ProfileScope {
        match self {
            Self::User => ProfileScope::User,
            Self::System => ProfileScope::System,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaturnCoreSelection {
    pub core_stem: String,
    configuration: PathBuf,
    core: FileBinding,
    /// RetroArch itself for a native choice; the `flatpak` program that
    /// starts the Flatpak RetroArch for a Flatpak choice.
    executable: FileBinding,
    metadata_sha256: String,
    /// `None` for a native RetroArch. Left out of a native choice entirely, so
    /// a saved native choice keeps exactly the form an older EmuWiz reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flatpak: Option<FlatpakScope>,
}

/// The Flatpak RetroArch's own data folder, which its sandbox always sees, as
/// laid out by Flatpak (`~/.var/app/org.libretro.RetroArch`).
fn flatpak_data_root(profile: &RetroArchProfile) -> Option<PathBuf> {
    if profile.config_directory.path.lossy {
        return None;
    }
    let config = Path::new(&profile.config_directory.path.display);
    (config.is_absolute()
        && config.ends_with(
            Path::new(".var/app")
                .join(FLATPAK_APP_ID)
                .join("config/retroarch"),
        ))
    .then(|| config.parent()?.parent().map(Path::to_path_buf))
    .flatten()
}

/// How to get a missing Saturn core inside the Flatpak RetroArch.
pub const FLATPAK_CORE_INSTALL_HINT: &str = "Install it inside the Flatpak RetroArch with RetroArch's own Online Updater (Main Menu > Online Updater > Core Downloader), then check installations again in Emulator Setup";

fn metadata_hash(core: &CoreFinding) -> Result<String, String> {
    serde_json::to_vec(&core.info)
        .map(|bytes| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        })
        .map_err(|e| e.to_string())
}

impl SaturnCoreSelection {
    pub fn capture(profile: &RetroArchProfile, core: &CoreFinding) -> Result<Self, String> {
        let flatpak = match profile.profile_kind {
            ProfileKind::Native => None,
            ProfileKind::Flatpak => Some(FlatpakScope::of(profile.scope)),
            ProfileKind::AppImage => {
                return Err("An AppImage RetroArch can't be chosen for Saturn yet; choose a core of a native or Flatpak RetroArch.".into());
            }
        };
        if profile.config_file.path.lossy
            || core.full_path.lossy
            || !super::platform_map::retroarch_platform_matches(&core.info, "Saturn")
        {
            return Err(if flatpak.is_some() {
                "Choose a discovered Flatpak Saturn core with readable metadata.".into()
            } else {
                "Choose a discovered native Saturn core with readable metadata.".into()
            });
        }
        let program = if flatpak.is_some() {
            if !profile.evidence.flatpak_metadata_found {
                return Err("This Flatpak RetroArch is not installed.".into());
            }
            let Some(program) = &profile.evidence.flatpak_program else {
                return Err("The Flatpak RetroArch is installed, but no `flatpak` program was found to start it with.".into());
            };
            if program.lossy {
                return Err("The `flatpak` program path is not exact.".into());
            }
            // The Flatpak loads only cores its sandbox can see.
            if !flatpak_data_root(profile)
                .is_some_and(|root| Path::new(&core.full_path.display).starts_with(root))
            {
                return Err(format!(
                    "The Saturn core {} is kept outside the Flatpak RetroArch's own folder, so the Flatpak cannot load it. {FLATPAK_CORE_INSTALL_HINT}.",
                    core.core_stem
                ));
            }
            program
        } else {
            let [program] = profile.evidence.executables.as_slice() else {
                return Err(
                    "Choose one native RetroArch installation in Emulator Setup first.".into(),
                );
            };
            if program.lossy {
                return Err("The native RetroArch path is not exact.".into());
            }
            program
        };
        let selection = Self {
            core_stem: core.core_stem.clone(),
            configuration: PathBuf::from(&profile.config_file.path.display),
            core: FileBinding::capture(Path::new(&core.full_path.display))?,
            executable: FileBinding::capture(Path::new(&program.display))?,
            metadata_sha256: metadata_hash(core)?,
            flatpak,
        };
        selection.revalidate_files()?;
        Ok(selection)
    }

    /// The RetroArch installation this choice belongs to.
    pub fn profile(&self) -> ProfileRef {
        match self.flatpak {
            None => ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            Some(scope) => ProfileRef {
                profile_kind: ProfileKind::Flatpak,
                scope: scope.scope(),
            },
        }
    }

    fn belongs_to(&self, profile: ProfileRef) -> bool {
        match self.flatpak {
            None => profile.profile_kind == ProfileKind::Native,
            Some(scope) => {
                profile.profile_kind == ProfileKind::Flatpak && profile.scope == scope.scope()
            }
        }
    }

    pub fn revalidate_files(&self) -> Result<(), String> {
        self.core.revalidate()?;
        self.executable.revalidate()?;
        use crate::emulator_environment::retroarch::installation_selection::{
            InstallationExecutable, classify_installation_executable,
        };
        // A real program either way: RetroArch itself, or the `flatpak`
        // program, never a script.
        if classify_installation_executable(
            &crate::emulator_environment::HostReadOnlyFilesystem,
            &self.executable.path,
        ) != InstallationExecutable::Native
        {
            return Err(if self.flatpak.is_some() {
                "The `flatpak` program is no longer a program EmuWiz can verify.".into()
            } else {
                "The selected RetroArch program is no longer native.".into()
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&self.executable.path)
                .map_err(|e| e.to_string())?
                .permissions()
                .mode()
                & 0o111
                == 0
            {
                return Err("The selected RetroArch program is not executable.".into());
            }
        }
        Ok(())
    }

    pub fn validate(&self, environment: &RetroArchEnvironmentReport) -> Result<(), String> {
        // The installation is looked up before the files are checked, so a
        // core that was removed is named with how to get it back, never
        // reported as a bare file error.
        let profiles = environment
            .profiles
            .iter()
            .filter(|p| {
                self.belongs_to(ProfileRef {
                    profile_kind: p.profile_kind,
                    scope: p.scope,
                }) && !p.config_file.path.lossy
                    && Path::new(&p.config_file.path.display) == self.configuration
            })
            .collect::<Vec<_>>();
        let matches = profiles
            .iter()
            .flat_map(|p| p.cores.iter().map(move |c| (*p, c)))
            .filter(|(_, c)| c.core_stem == self.core_stem)
            .collect::<Vec<_>>();
        let [(profile, core)] = matches.as_slice() else {
            return Err(match (self.flatpak, profiles.as_slice()) {
                (Some(_), []) => "The Flatpak RetroArch this Saturn core was chosen from is no longer available; check installations in Emulator Setup, then select a Saturn core again.".into(),
                (Some(_), [_]) if matches.is_empty() => format!(
                    "The selected Saturn core {} is not installed in the Flatpak RetroArch. {FLATPAK_CORE_INSTALL_HINT}, or select another Saturn core. EmuWiz never switches to a different core by itself.",
                    self.core_stem
                ),
                _ => "The selected Saturn core is missing or ambiguous; select it again.".into(),
            });
        };
        self.revalidate_files()?;
        if Self::capture(profile, core)? != *self {
            return Err(
                "The selected Saturn core metadata or installation changed; select it again."
                    .into(),
            );
        }
        Ok(())
    }

    pub fn matches_command(&self, command: &super::retroarch_command::RetroArchCommand) -> bool {
        command.selection.platform_id == "Saturn"
            && self.belongs_to(command.selection.profile)
            && command.selection.core_stem == self.core_stem
            && command.selection.core_library == self.core.path
            && command.executable == self.executable.path
    }
}

/// Only explicit, current authority clears core ambiguity. Every other blocker
/// and warning survives, including BIOS/content/identity readiness failures.
pub fn apply(
    plan: &mut LaunchPlan,
    environment: &RetroArchEnvironmentReport,
    selection: Result<Option<&SaturnCoreSelection>, String>,
) {
    if plan.platform_id.as_deref() != Some("Saturn") {
        return;
    }
    let chosen = selection.and_then(|s| {
        let s = s.ok_or("Choose a Saturn core in Launch details before Play.")?;
        s.validate(environment)?;
        Ok(s)
    });
    for candidate in &mut plan.candidates {
        let selected = chosen.as_ref().is_ok_and(|s| {
            matches!(&candidate.target,
            LaunchTarget::RetroArchCore { profile, core_stem, .. }
                if s.belongs_to(*profile) && core_stem == &s.core_stem)
        });
        candidate.preference = CandidatePreference::Undetermined;
        if chosen.is_ok() {
            candidate
                .blockers
                .retain(|b| b.kind != LaunchBlockerKind::AmbiguousCore);
            // A validated explicit choice resolves both core and profile
            // ambiguity across this plan, including excluded alternatives.
            candidate.warnings.retain(|w| {
                w.kind != super::readiness::LaunchWarningKind::MultipleEligibleProfiles
            });
        }
        if selected {
            candidate.preference = CandidatePreference::Remembered;
        } else {
            candidate.blockers.push(LaunchBlocker::new(
                if chosen.is_ok() {
                    LaunchBlockerKind::CandidateBlocked
                } else {
                    LaunchBlockerKind::AmbiguousCore
                },
                chosen
                    .as_ref()
                    .err()
                    .cloned()
                    .unwrap_or_else(|| "A different Saturn core was explicitly selected.".into()),
            ));
        }
        candidate.readiness = if !candidate.blockers.is_empty() {
            LaunchReadiness::Blocked
        } else if !candidate.warnings.is_empty() {
            LaunchReadiness::ReadyWithWarnings
        } else {
            LaunchReadiness::Ready
        };
    }
    // Readiness explanations must describe the chosen core before alternatives.
    plan.candidates
        .sort_by_key(|c| c.preference != CandidatePreference::Remembered);
    plan.summary = LaunchPlanSummary {
        candidates: plan.candidates.len(),
        ..Default::default()
    };
    for c in &plan.candidates {
        match c.readiness {
            LaunchReadiness::Ready => plan.summary.ready += 1,
            LaunchReadiness::ReadyWithWarnings => plan.summary.ready_with_warnings += 1,
            LaunchReadiness::Blocked => plan.summary.blocked += 1,
        }
    }
}

#[cfg(test)]
mod tests;
