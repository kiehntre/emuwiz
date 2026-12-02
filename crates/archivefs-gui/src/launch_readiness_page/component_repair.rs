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
