//! Saturn's explicit core preference, separate from RetroArch's own settings.
//!
//! A native choice is kept in `saturn_core_selection.json`, exactly as before.
//! A Flatpak choice is kept in a file of its own, which an EmuWiz from before
//! Flatpak choices existed never reads: written into the native file it would
//! fail that version's strict check and leave Saturn unplayable there. The
//! Flatpak file records the native file's bytes as they were when it was
//! saved, so whichever choice was made last wins in this version: choosing a
//! native core again (here or in an older EmuWiz) changes the native file and
//! so supersedes the Flatpak choice, and nothing is ever deleted.
use std::io::Read;
use std::path::Path;

use archivefs_core::emulator_environment::retroarch::{
    CoreInfoFinding, ProfileKind, RetroArchEnvironmentReport,
};
use archivefs_core::launch::{
    LaunchPlan,
    saturn_core_selection::{self, SaturnCoreSelection},
};
use eframe::egui;

const FILE: &str = "saturn_core_selection.json";
const FLATPAK_FILE: &str = "saturn_core_selection_flatpak.json";

/// A Flatpak choice and the native file it was made over.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatpakChoice {
    /// SHA-256 of the native choice file's bytes when this was saved; `None`
    /// when there was no native file.
    native_file_sha256: Option<String>,
    selection: SaturnCoreSelection,
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match archivefs_core::launch::process_spawn::open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Saturn core selection cannot be read: {e}")),
    };
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 65536 {
        return Err("Saturn core selection is too large.".into());
    }
    Ok(Some(bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn load_at(path: &Path) -> Result<Option<SaturnCoreSelection>, String> {
    read_bounded(path)?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|e| format!("Invalid Saturn core selection: {e}"))
        })
        .transpose()
}

/// The choice in force: the Flatpak choice when it was made over the native
/// file as it is now, otherwise the native file's.
pub(super) fn load_choice_at(
    native: &Path,
    flatpak: &Path,
) -> Result<Option<SaturnCoreSelection>, String> {
    let native_bytes = read_bounded(native)?;
    if let Some(bytes) = read_bounded(flatpak)? {
        let choice: FlatpakChoice = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Invalid Flatpak Saturn core selection: {e}"))?;
        if choice.selection.profile().profile_kind != ProfileKind::Flatpak {
            return Err("The Flatpak Saturn core selection does not name a Flatpak core.".into());
        }
        if choice.native_file_sha256 == native_bytes.as_deref().map(sha256_hex) {
            return Ok(Some(choice.selection));
        }
    }
    native_bytes
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|e| format!("Invalid Saturn core selection: {e}"))
        })
        .transpose()
}

fn write_replacing(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() => return Err("Saturn selection is not a regular file.".into()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let parent = path
        .parent()
        .ok_or("Saturn selection has no parent directory.")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temp.write_all(bytes).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn save_at(path: &Path, selected: &SaturnCoreSelection) -> Result<(), String> {
    write_replacing(
        path,
        &serde_json::to_vec(selected).map_err(|e| e.to_string())?,
    )
}

/// Saves `selected` as the choice in force (see the module documentation).
pub(super) fn save_choice_at(
    native: &Path,
    flatpak: &Path,
    selected: &SaturnCoreSelection,
) -> Result<(), String> {
    if selected.profile().profile_kind != ProfileKind::Flatpak {
        return save_at(native, selected);
    }
    let choice = FlatpakChoice {
        native_file_sha256: read_bounded(native)?.as_deref().map(sha256_hex),
        selection: selected.clone(),
    };
    write_replacing(
        flatpak,
        &serde_json::to_vec(&choice).map_err(|e| e.to_string())?,
    )
}

fn paths() -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    Ok((
        archivefs_core::app_dirs::config_path(FILE).map_err(|e| e.to_string())?,
        archivefs_core::app_dirs::config_path(FLATPAK_FILE).map_err(|e| e.to_string())?,
    ))
}

pub(crate) fn load() -> Result<Option<SaturnCoreSelection>, String> {
    let (native, flatpak) = paths()?;
    load_choice_at(&native, &flatpak)
}

pub(crate) fn apply(plan: &mut LaunchPlan, environment: &RetroArchEnvironmentReport) {
    if plan.platform_id.as_deref() != Some("Saturn") {
        return;
    }
    let selected = load();
    saturn_core_selection::apply(
        plan,
        environment,
        selected.as_ref().map(|s| s.as_ref()).map_err(Clone::clone),
    );
}

pub(super) fn show(ui: &mut egui::Ui, environment: &RetroArchEnvironmentReport) {
    match paths() {
        Ok((native, flatpak)) => show_at(ui, environment, &native, &flatpak),
        Err(error) => {
            ui.label(error);
        }
    }
}

fn installation_label(kind: ProfileKind) -> &'static str {
    match kind {
        ProfileKind::Native => "native RetroArch",
        ProfileKind::Flatpak => "Flatpak RetroArch",
        ProfileKind::AppImage => "RetroArch AppImage",
    }
}

fn show_at(
    ui: &mut egui::Ui,
    environment: &RetroArchEnvironmentReport,
    path: &Path,
    flatpak_path: &Path,
) {
    ui.heading("Saturn core");
    ui.label("Choose the core to use for Saturn games, from a native or a Flatpak RetroArch. No core is selected automatically.");
    let selected = load_choice_at(path, flatpak_path);
    match &selected {
        Err(error) => {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        Ok(Some(selection)) => {
            if let Err(error) = selection.validate(environment) {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else {
                ui.label(format!(
                    "Selected: {} ({})",
                    selection.core_stem,
                    installation_label(selection.profile().profile_kind)
                ));
            }
        }
        Ok(None) => {
            ui.label("No Saturn core selected.");
        }
    }
    let mut count = 0;
    for profile in &environment.profiles {
        // An installed Flatpak RetroArch has its own cores. Say plainly when
        // it has no Saturn core, and how to get one there.
        if profile.profile_kind == ProfileKind::Flatpak
            && profile.evidence.flatpak_metadata_found
            && !profile.cores.iter().any(|core| {
                archivefs_core::launch::platform_map::retroarch_platform_matches(
                    &core.info, "Saturn",
                )
            })
        {
            ui.label(format!(
                "The Flatpak RetroArch has no Saturn core (Beetle Saturn, Kronos, Yabause or YabaSanshiro). {}.",
                saturn_core_selection::FLATPAK_CORE_INSTALL_HINT
            ));
        }
        for core in &profile.cores {
            if !archivefs_core::launch::platform_map::retroarch_platform_matches(
                &core.info, "Saturn",
            ) {
                continue;
            }
            count += 1;
            let name = match &core.info {
                CoreInfoFinding::Found {
                    display_name: Some(name),
                    ..
                } => name.as_str(),
                _ => core.core_stem.as_str(),
            };
            let choice = SaturnCoreSelection::capture(profile, core);
            ui.group(|ui| {
                ui.label(format!("{name} ({})", core.core_stem));
                ui.label(&core.full_path.display);
                let availability = choice.as_ref().err().cloned().unwrap_or_else(|| {
                    if profile.profile_kind == ProfileKind::Flatpak {
                        "Available — installed in the Flatpak RetroArch".into()
                    } else {
                        "Available — native core discovered".into()
                    }
                });
                ui.label(availability);
                if ui
                    .add_enabled(choice.is_ok(), egui::Button::new(format!("Use {name}")))
                    .clicked()
                {
                    let result = choice.and_then(|choice| {
                        choice.validate(environment)?;
                        save_choice_at(path, flatpak_path, &choice)
                    });
                    if let Err(error) = result {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    ui.ctx().request_repaint();
                }
            });
        }
    }
    if count == 0 {
        ui.label("No Saturn core with readable platform metadata was discovered. Check RetroArch in Emulator Setup.");
    }
}

#[cfg(test)]
mod tests;
