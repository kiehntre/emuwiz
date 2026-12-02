//! "Install missing plugin" for an emulator component EmuWiz can supply from
//! this computer, with a confirmation that lists every file and an Undo
//! (core `recovery::component_install`). Nothing is read or written until
//! the person presses a button; the plan is built on that press.
use super::*;
use archivefs_core::recovery::component_install::{
    self, ComponentInstallPlan, FSUAE_CAPSIMG, InstallReceipt,
};

#[derive(Clone, Default)]
enum RepairState {
    #[default]
    Idle,
    Confirming(ComponentInstallPlan),
    Installed(InstallReceipt),
    Message(String),
}

fn state_id(root: &Path) -> egui::Id {
    egui::Id::new(("component-repair", FSUAE_CAPSIMG, root.to_path_buf()))
}

/// FS-UAE's IPF plugin for `plugins_dir`: the install offer while it is
/// missing, and Undo for an install EmuWiz made.
pub(super) fn show_fsuae_plugin_repair(ui: &mut egui::Ui, plugins_dir: &Path) {
    let Some(receipts) = component_install::default_receipts_folder() else {
        return;
    };
    let id = state_id(plugins_dir);
    let mut state: RepairState = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    let missing =
        archivefs_core::launch::amiga_caps_plugin::require_fsuae_caps_plugin(plugins_dir).is_err();
    let mut next = None;
    ui.group(|ui| match &state {
        RepairState::Idle if missing => {
            ui.label("FS-UAE needs its IPF plugin to start this game.");
            if ui.button("Install missing plugin").clicked() {
                next = Some(
                    match component_install::plan_fsuae_caps_plugin(
                        plugins_dir,
                        &archivefs_core::launch::amiga_caps_plugin::retroarch_system_folders(),
                    ) {
                        Ok(plan) => RepairState::Confirming(plan),
                        Err(reason) => RepairState::Message(reason),
                    },
                );
            }
        }
        RepairState::Idle => {
            if let Some(receipt) =
                component_install::find_receipt(&receipts, FSUAE_CAPSIMG, plugins_dir)
            {
                ui.label(format!("{} was installed by EmuWiz.", receipt.title));
                if ui.button("Undo plugin install").clicked() {
                    next = Some(undo_message(&component_install::undo(&receipt, &receipts)));
                }
            }
        }
        RepairState::Confirming(plan) => {
            ui.label(egui::RichText::new(format!("Install {}?", plan.title)).strong());
            for line in plan.describe() {
                ui.label(egui::RichText::new(line).small());
            }
            ui.label(
                egui::RichText::new(
                    "Nothing existing is changed. Undo removes exactly these files.",
                )
                .small(),
            );
            ui.horizontal(|ui| {
                if ui.button("Install").clicked() {
                    next = Some(match component_install::apply(plan, &receipts) {
                        Ok(receipt) => RepairState::Installed(receipt),
                        Err(reason) => RepairState::Message(reason),
                    });
                }
                if ui.button("Cancel").clicked() {
                    next = Some(RepairState::Idle);
                }
            });
        }
        RepairState::Installed(receipt) => {
            let ready = !missing;
            ui.label(if ready {
                format!(
                    "{} is installed. FS-UAE can now start IPF games.",
                    receipt.title
                )
            } else {
                format!(
                    "{} was installed, but FS-UAE still cannot load it.",
                    receipt.title
                )
            });
            ui.horizontal(|ui| {
                if ui.button("Undo plugin install").clicked() {
                    next = Some(undo_message(&component_install::undo(receipt, &receipts)));
                }
                if ui.button("Done").clicked() {
                    next = Some(RepairState::Idle);
                }
            });
        }
        RepairState::Message(text) => {
            ui.label(text.as_str());
            if ui.button("OK").clicked() {
                next = Some(RepairState::Idle);
            }
        }
    });
    if let Some(next) = next {
        state = next;
    }
    ui.data_mut(|data| data.insert_temp(id, state));
}

fn undo_message(report: &component_install::UndoReport) -> RepairState {
    RepairState::Message(if report.kept.is_empty() {
        "The plugin install was undone.".into()
    } else {
        format!(
            "Undone, except {} changed since it was installed and was left as it is.",
            report
                .kept
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

type StatesCache = (
    PathBuf,
    PathBuf,
    std::time::Instant,
    Result<
        (
            archivefs_core::save_state_versions::EmulatorBuild,
            Vec<archivefs_core::save_state_versions::StateEntry>,
        ),
        String,
    >,
);

thread_local! {
    static STATES: std::cell::RefCell<Option<StatesCache>> = const { std::cell::RefCell::new(None) };
}

/// This game's FS-UAE save states, each with its compatibility with the
/// FS-UAE that would start, reused for a few seconds (reading the version
/// hashes the executable).
fn states_for(
    request: &archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
    refresh: bool,
) -> StatesCache {
    use archivefs_core::launch::fsuae_ipf_zip as route;
    let folder = route::states_folder(&request.states_root, &request.fsuae.expected_game_key);
    let executable = request.fsuae.expected_executable.clone();
    STATES.with(|cache| {
        if !refresh
            && let Some(hit) = cache.borrow().as_ref()
            && hit.0 == folder
            && hit.1 == executable
            && hit.2.elapsed() < std::time::Duration::from_secs(5)
        {
            return hit.clone();
        }
        let value = route::current_build(&executable).map(|current| {
            let listed = archivefs_core::save_state_versions::entries(
                &folder,
                &current,
                &route::is_fsuae_state,
            );
            (current, listed)
        });
        let fresh = (folder, executable, std::time::Instant::now(), value);
        *cache.borrow_mut() = Some(fresh.clone());
        fresh
    })
}

/// The save states this game has in FS-UAE, never hidden after an update:
/// each is shown with whether this FS-UAE version is known to load it, and
/// states from another version can be tried after the person confirms.
pub(super) fn show_fsuae_states(
    ui: &mut egui::Ui,
    request: &archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
) {
    use archivefs_core::save_state_versions::{self as versions, Compatibility};
    let (folder, _, _, value) = states_for(request, false);
    let Ok((current, listed)) = value else {
        return;
    };
    if listed.is_empty() {
        return;
    }
    let running = current.version.as_deref().unwrap_or("unknown version");
    ui.group(|ui| {
        ui.label(format!(
            "Save states for this game: {} (FS-UAE {running} would start).",
            listed.len()
        ));
        for entry in &listed {
            let line = match &entry.compatibility {
                Compatibility::SameVersion => format!("{}: made by this version", entry.file),
                Compatibility::Established => {
                    format!("{}: an earlier version, already tried here", entry.file)
                }
                Compatibility::Uncertain { written_by } => format!(
                    "{}: made by {written_by}; it may not load in this version",
                    entry.file
                ),
            };
            ui.label(egui::RichText::new(line).small());
        }
        if versions::needs_confirmation(&listed) {
            ui.label(
                egui::RichText::new(
                    "EmuWiz copies every state to a backup before FS-UAE starts, so trying them cannot damage the originals.",
                )
                .small(),
            );
            if ui.button("Try older save states").clicked() {
                if let Err(reason) = versions::accept(
                    &folder,
                    &current,
                    &archivefs_core::launch::fsuae_ipf_zip::is_fsuae_state,
                ) {
                    ui.label(reason);
                }
                let _ = states_for(request, true);
            }
        }
    });
}
