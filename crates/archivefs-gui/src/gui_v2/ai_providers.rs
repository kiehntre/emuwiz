//! Settings > AI Providers: saved profiles for any OpenAI-compatible endpoint (a llama.cpp server,
//! LM Studio, others). The person types the address; EmuWiz never assumes a port, never starts a
//! server or a container, and never hardcodes a model. An API key is optional, is sent to the
//! research tools on standard input, is stored apart from the profiles by those tools, and is
//! never shown again: this page only learns whether one is saved.
use archivefs_core::rosetta_bridge::Profile;

/// Typical local addresses (both speak the OpenAI-compatible API; nothing here launches either server).
const LLAMA_CPP_ADDRESS: &str = "http://127.0.0.1:8080/v1";
const OLLAMA_ADDRESS: &str = "http://127.0.0.1:11434/v1";
use eframe::egui;

use super::rosetta_hub::{Reply, Rosetta};
use crate::ui::page_kit::{self as kit, Chip, ListRow};

#[derive(Default)]
pub(super) struct Form {
    name: String,
    base_url: String,
    model: String,
    minutes: String,
    turns: String,
    /// What the person typed this time. Cleared after Save; the saved key is never read back.
    key: String,
    /// Profile whose Delete was clicked once and is waiting for a second click.
    confirm_delete: Option<String>,
}

impl Form {
    fn load(&mut self, p: &Profile) {
        self.name = p.name.clone();
        self.base_url = p.base_url.clone();
        self.model = p.model.clone();
        self.minutes = p.minutes_per_game.to_string();
        self.turns = p.max_turns.to_string();
        self.key.clear();
    }

    fn clear(&mut self) {
        *self = Self {
            base_url: LLAMA_CPP_ADDRESS.into(),
            minutes: "12".into(),
            turns: "50".into(),
            ..Self::default()
        };
    }

    fn profile(&self, keep: Option<&Profile>) -> Profile {
        Profile {
            name: self.name.trim().to_string(),
            base_url: self.base_url.trim().to_string(),
            model: self.model.trim().to_string(),
            minutes_per_game: self.minutes.trim().parse().unwrap_or(12),
            max_turns: self.turns.trim().parse().unwrap_or(50),
            // A changed address or model needs a fresh capability check.
            tools_ok: keep
                .filter(|k| k.base_url == self.base_url.trim() && k.model == self.model.trim())
                .and_then(|k| k.tools_ok),
            vision: keep
                .filter(|k| k.base_url == self.base_url.trim() && k.model == self.model.trim())
                .and_then(|k| k.vision),
            has_key: false,
        }
    }

    /// `None` keeps the saved key, `Some("")` removes it (type a single `-`), text replaces it.
    fn key_for_save(&self) -> Option<String> {
        match self.key.trim() {
            "" => None,
            "-" => Some(String::new()),
            k => Some(k.to_string()),
        }
    }
    /// A key typed this time, for a test or discovery on a form that may not be saved yet.
    fn key_for_call(&self) -> Option<String> {
        Some(self.key.trim().to_string()).filter(|k| !k.is_empty() && k != "-")
    }
}

fn wrapped(ui: &mut egui::Ui, text: impl Into<String>, size: f32) {
    ui.add(egui::Label::new(egui::RichText::new(text.into()).size(size)).wrap());
}

pub(super) fn show(ui: &mut egui::Ui, r: &mut Rosetta) {
    r.drain(ui.ctx());
    wrapped(
        ui,
        "Connect ROSETTA research to any OpenAI-compatible model server that you run yourself (a llama.cpp server, LM \
         Studio, or another). Type the address, choose a model, and test it. EmuWiz does not start, install or choose \
         a server for you, and nothing runs until you press Start on the Research Centre page.",
        kit::BODY,
    );
    ui.add_space(8.0);

    // Where the research tools are.
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("ROSETTA folder").size(kit::BODY));
        let changed = ui
            .add(egui::TextEdit::singleline(&mut r.folder).desired_width(420.0))
            .lost_focus();
        if changed || kit::secondary_button(ui, "Look here").clicked() {
            r.relocate();
        }
        match &r.bridge {
            Ok(_) => kit::status_chip(ui, "Research tools found", Chip::Good),
            Err(_) => kit::status_chip(ui, "Research tools not found", Chip::Attention),
        };
    });
    if let Err(message) = &r.bridge {
        wrapped(ui, message.clone(), kit::SMALL);
        helper_update_row(ui, r);
        return;
    }
    ui.add_space(kit::GAP);

    let mut form = std::mem::take(&mut r.form);
    if form.base_url.is_empty() && form.name.is_empty() {
        form.clear();
    }
    let ctx = ui.ctx().clone();

    kit::section_title(ui, "Saved profiles");
    if r.profiles.is_empty() {
        wrapped(
            ui,
            "No profiles yet. Fill in the form below and press Save.",
            kit::BODY,
        );
    }
    let profiles = r.profiles.clone();
    for p in &profiles {
        let tools = match p.tools_ok {
            Some(true) => "tool calling checked",
            Some(false) => "FAILED the tool-calling check",
            None => "capabilities not checked yet",
        };
        let subtitle = format!(
            "{}   Model: {}   {}   {}",
            p.base_url,
            if p.model.is_empty() {
                "(none chosen)"
            } else {
                &p.model
            },
            tools,
            if p.has_key { "API key saved" } else { "no key" }
        );
        let delete_label = if form.confirm_delete.as_deref() == Some(&p.name) {
            "Really delete?"
        } else {
            "Delete"
        };
        match kit::list_row(
            ui,
            &ListRow {
                name: &p.name,
                subtitle: &subtitle,
                date: "",
                actions: &["Edit", delete_label],
                icon: None,
            },
        ) {
            Some(0) => {
                form.load(p);
                form.confirm_delete = None;
                r.capabilities.clear();
                r.models.clear();
            }
            Some(1) => {
                if form.confirm_delete.as_deref() == Some(&p.name) {
                    let name = p.name.clone();
                    form.confirm_delete = None;
                    r.spawn(&ctx, move |b| {
                        b.delete_provider(&name).map(|_| Reply::Saved)
                    });
                } else {
                    form.confirm_delete = Some(p.name.clone());
                }
            }
            _ => {}
        }
    }
    ui.add_space(kit::GAP);

    kit::section_title(ui, "Profile");
    egui::Grid::new("ai_form_grid")
        .num_columns(2)
        .spacing([12.0, 10.0])
        .show(ui, |ui| {
            let field =
                |ui: &mut egui::Ui, label: &str, text: &mut String, hint: &str, secret: bool| {
                    ui.label(egui::RichText::new(label).size(kit::BODY));
                    ui.add(
                        egui::TextEdit::singleline(text)
                            .password(secret)
                            .hint_text(hint)
                            .desired_width(520.0),
                    );
                    ui.end_row();
                };
            field(
                ui,
                "Name",
                &mut form.name,
                "for example: My llama.cpp",
                false,
            );
            field(
                ui,
                "API base address",
                &mut form.base_url,
                "http://host:port/v1",
                false,
            );
            ui.label("");
            ui.horizontal_wrapped(|ui| {
                if kit::secondary_button(ui, "Use the llama.cpp address").clicked() {
                    form.base_url = LLAMA_CPP_ADDRESS.into();
                }
                if kit::secondary_button(ui, "Use the Ollama address").clicked() {
                    form.base_url = OLLAMA_ADDRESS.into();
                }
            });
            ui.end_row();
            field(
                ui,
                "API key (optional)",
                &mut form.key,
                "leave empty to keep the saved key; type - to remove it",
                true,
            );
            field(
                ui,
                "Model",
                &mut form.model,
                "use Discover models, or type the model name",
                false,
            );
            field(ui, "Minutes per game", &mut form.minutes, "12", false);
            field(ui, "Most steps per game", &mut form.turns, "50", false);
        });
    let saved = profiles.iter().find(|p| p.name == form.name.trim());
    ui.horizontal_wrapped(|ui| {
        if let Some(p) = saved {
            kit::status_chip(
                ui,
                if p.has_key {
                    "A key is saved (never shown)"
                } else {
                    "No key saved"
                },
                Chip::Neutral,
            );
        }
    });
    if !r.models.is_empty() {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Models this server offers (click one to use it)").size(kit::SMALL),
        );
        ui.horizontal_wrapped(|ui| {
            for m in r.models.clone() {
                if ui
                    .selectable_label(form.model == m, egui::RichText::new(&m).size(kit::BODY))
                    .clicked()
                {
                    form.model = m;
                }
            }
        });
    }
    ui.add_space(8.0);
    let draft = form.profile(saved);
    match kit::action_bar(
        ui,
        "Save profile",
        &[
            "Discover models",
            "Test connection",
            "Check capabilities",
            "New profile",
        ],
    ) {
        Some(0) => {
            if draft.name.is_empty() || draft.base_url.is_empty() {
                r.note("Give the profile a name and an address first.");
            } else {
                let key = form.key_for_save();
                let d = draft.clone();
                form.key.clear();
                r.spawn(&ctx, move |b| {
                    b.save_provider(&d, key.as_deref()).map(|_| Reply::Saved)
                });
                r.note(format!("Saved {}", draft.name));
            }
        }
        Some(1) => {
            let key = form.key_for_call();
            let d = draft.clone();
            r.note("Asking the server which models it has ...");
            r.spawn(&ctx, move |b| {
                b.models(&d, key.as_deref()).map(Reply::Models)
            });
        }
        Some(2) => {
            let key = form.key_for_call();
            let d = draft.clone();
            r.note("Testing the connection ...");
            r.spawn(&ctx, move |b| {
                b.test_connection(&d, key.as_deref())
                    .map(|(ok, t)| Reply::Test(ok, t))
            });
        }
        Some(3) => {
            if saved.is_none() {
                r.note("Save the profile first, so the result is remembered.");
            } else if draft.model.is_empty() {
                r.note("Choose a model first.");
            } else {
                let key = form.key_for_call();
                let d = draft.clone();
                r.note("Checking what this model can do (a few short requests) ...");
                r.spawn(&ctx, move |b| {
                    let caps = b.capabilities(&d, key.as_deref())?;
                    Ok(Reply::Capabilities(caps))
                });
                r.profiles_loaded = false; // reload to show the stored result
            }
        }
        Some(4) => form.clear(),
        _ => {}
    }
    if r.busy > 0 {
        ui.add(egui::Spinner::new());
    }
    for (name, c) in &r.capabilities {
        ui.horizontal_wrapped(|ui| {
            kit::status_chip(
                ui,
                if c.ok { "Passed" } else { "Not available" },
                if c.ok { Chip::Good } else { Chip::Attention },
            );
            wrapped(ui, format!("{name}: {}", c.note), kit::BODY);
        });
    }
    if !r.capabilities.is_empty() {
        wrapped(
            ui,
            "Tool calling is required for investigation. Screenshot input is optional: without it the model works from the code and the numbers alone.",
            kit::SMALL,
        );
    }
    for note in r.notes.clone() {
        wrapped(ui, note, kit::SMALL);
    }
    r.form = form;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_key_replaces_a_dash_removes_and_empty_keeps() {
        let mut f = Form::default();
        assert_eq!(f.key_for_save(), None);
        f.key = "  abc  ".into();
        assert_eq!(f.key_for_save().as_deref(), Some("abc"));
        f.key = "-".into();
        assert_eq!(f.key_for_save().as_deref(), Some(""));
        assert_eq!(f.key_for_call(), None, "a dash is not sent as a key");
    }

    #[test]
    fn changing_the_model_or_address_clears_the_capability_result() {
        let saved = Profile {
            name: "a".into(),
            base_url: "http://x/v1".into(),
            model: "m1".into(),
            tools_ok: Some(true),
            ..Default::default()
        };
        let mut f = Form::default();
        f.load(&saved);
        assert_eq!(f.profile(Some(&saved)).tools_ok, Some(true));
        f.model = "m2".into();
        assert_eq!(f.profile(Some(&saved)).tools_ok, None);
    }
}

/// Offers the helper that ships with this EmuWiz when the collection's own copy is missing or out of date. Writes only on click.
pub(super) fn helper_update_row(ui: &mut egui::Ui, r: &mut super::rosetta_hub::Rosetta) {
    if !r.can_update_helper() {
        return;
    }
    wrapped(
        ui,
        "This EmuWiz includes the current research helper. Updating writes three files into your ROSETTA tools folder (the old ones are kept as .previous) and touches nothing else.".to_string(),
        kit::SMALL,
    );
    if kit::secondary_button(ui, "Update research tools").clicked() {
        let ctx = ui.ctx().clone();
        r.update_helper(&ctx);
    }
}
