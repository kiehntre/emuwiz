//! Recently Played: a gaming history of the launches EmuWiz recorded.
//!
//! One card per launch, newest first: the game's cover, its name, the
//! emulator, when it was played and for how long, and a Replay button.
//! Launches where no emulator ever started are kept apart ("Did not start"),
//! so they are never mistaken for games that were really played.
//!
//! Everything comes from the existing session journal through
//! [`super::save_continuity_page`]; nothing is guessed from an emulator's own
//! history. A game whose name play history may not show (history switched off
//! or cleared) appears as "A game", with no cover and no Replay. Replay opens
//! the game's Launch page, which checks its setup before starting it; this
//! page starts nothing itself.

use eframe::egui::{self, RichText};

use super::media_sources::Kind;
use super::routes::{Route, Section, ToolPage};
use super::save_continuity_page::{ShownSession, ran_for, when};
use crate::ui::components::{self as widgets, ActionStyle, StatusTone};
use archivefs_core::save_continuity::session::SessionState;

const COVER: egui::Vec2 = egui::vec2(96.0, 128.0);

/// Which launches are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Played,
    DidNotStart,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Played => "Played",
            Self::DidNotStart => "Did not start",
        }
    }

    pub(super) fn shows(self, session: &ShownSession) -> bool {
        match self {
            Self::All => true,
            Self::Played => !did_not_start(session),
            Self::DidNotStart => did_not_start(session),
        }
    }
}

/// No emulator process was ever started for this launch.
pub(super) fn did_not_start(session: &ShownSession) -> bool {
    session.record.state == SessionState::NeverStarted
}

/// The name shown for a launch: the Library's title for the game, else the
/// recorded one, and only "A game" where play history may not show it.
pub(super) fn display_name(session: &ShownSession, library_title: Option<&str>) -> String {
    if !session.game_shown {
        return "A game".to_string();
    }
    library_title
        .map(str::to_string)
        .unwrap_or_else(|| session.record.game.title.clone())
}

fn played_words(session: &ShownSession) -> String {
    let at = session
        .record
        .started_unix
        .unwrap_or(session.record.requested_unix);
    let mut words = when(at);
    if let Some(ran) = ran_for(&session.record) {
        words.push_str(&format!(" · played for {ran}"));
    } else if session.record.state == SessionState::Started {
        words.push_str(" · playing now");
    }
    words
}

impl super::App {
    /// The page. Reads the recorded sessions on a worker thread.
    pub(super) fn recently_played_page(&mut self, ui: &mut egui::Ui) {
        self.tools.save_continuity.poll(ui.ctx());
        let library = self.library.clone();
        let mut filter = self.tools.played_filter;
        let mut open = None;
        let mut refresh = false;
        let loaded = self.tools.save_continuity.loaded.take();
        if let Some(loaded) = &loaded {
            let played = loaded.sessions.iter().filter(|s| !did_not_start(s)).count();
            let failed = loaded.sessions.len() - played;
            ui.horizontal_wrapped(|ui| {
                for (option, count) in [
                    (Filter::All, loaded.sessions.len()),
                    (Filter::Played, played),
                    (Filter::DidNotStart, failed),
                ] {
                    let text = RichText::new(format!("{} ({count})", option.label())).size(18.0);
                    if ui.selectable_label(filter == option, text).clicked() {
                        filter = option;
                    }
                }
                ui.add_space(12.0);
                refresh =
                    widgets::action_button(ui, "Refresh", ActionStyle::Secondary, true).clicked();
                if widgets::action_button(ui, "Save history", ActionStyle::Secondary, true)
                    .on_hover_text("Play sessions with their save snapshots")
                    .clicked()
                {
                    open = Some(Route::Tool(ToolPage::SaveContinuity));
                }
            });
            ui.add_space(10.0);
            let shown: Vec<&ShownSession> =
                loaded.sessions.iter().filter(|s| filter.shows(s)).collect();
            if shown.is_empty() {
                widgets::empty_state(
                    ui,
                    "Nothing here yet",
                    "Games you start from EmuWiz appear here, with how long you played.",
                    None,
                );
            }
            for session in shown {
                let id = session.record.game.library_id;
                let game = id.and_then(|id| library.game(id));
                let name = display_name(session, game.map(|g| g.title.as_str()));
                let shown_game = session.game_shown.then_some(game).flatten();
                ui.push_id(&session.record.session_id, |ui| {
                    widgets::card(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            match shown_game {
                                Some(game) => self.picture(ui, game, Kind::Cover, COVER),
                                None => {
                                    ui.allocate_space(COVER);
                                }
                            }
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&name).size(22.0).strong());
                                let emulator = if session.record.launch.emulator.is_empty() {
                                    "Emulator not recorded"
                                } else {
                                    session.record.launch.emulator.as_str()
                                };
                                ui.label(RichText::new(emulator).size(16.0));
                                ui.label(RichText::new(played_words(session)).size(16.0));
                                if did_not_start(session) {
                                    widgets::status_badge(ui, "Did not start", StatusTone::Warning);
                                } else if let Some(end) = session.record.end.as_ref()
                                    && end.abnormal()
                                {
                                    widgets::status_badge(
                                        ui,
                                        "Ended unexpectedly",
                                        StatusTone::Warning,
                                    );
                                }
                                ui.add_space(6.0);
                                let id = shown_game.map(|g| g.archive.id);
                                let replay = widgets::action_button(
                                    ui,
                                    RichText::new("Replay").size(18.0),
                                    ActionStyle::Primary,
                                    id.is_some(),
                                )
                                .on_disabled_hover_text(
                                    "This game is not in your Library, or its name is hidden.",
                                );
                                if replay.clicked()
                                    && let Some(game) = id
                                {
                                    open = Some(Route::Task {
                                        section: Section::Launch,
                                        game,
                                    });
                                }
                            });
                        });
                    });
                });
                ui.add_space(8.0);
            }
        } else if self.tools.save_continuity.is_inert() {
            widgets::empty_state(
                ui,
                "Nothing to show",
                "The play-history folder is not available in this profile.",
                None,
            );
        } else {
            ui.label("Reading what was played…");
        }
        self.tools.save_continuity.loaded = loaded;
        self.tools.played_filter = filter;
        if refresh {
            self.tools.save_continuity.reload(ui.ctx());
        }
        if let Some(route) = open {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::save_continuity_page::load;
    use super::*;
    use archivefs_core::save_continuity::session::{
        SaveMark, SessionGame, SessionJournal, SessionLaunch,
    };

    fn two_launches(root: &std::path::Path) {
        let journal = SessionJournal::open(root, "dev").unwrap();
        let ask = |title: &str| {
            journal
                .request(
                    SessionGame {
                        title: title.into(),
                        ..Default::default()
                    },
                    SessionLaunch {
                        emulator: "RetroArch".into(),
                        profile: "native".into(),
                        ..Default::default()
                    },
                    Vec::<SaveMark>::new(),
                )
                .unwrap()
        };
        let broken = ask("Broken Game");
        journal.mark_never_started(&broken.session_id, "test").unwrap();
        ask("Fine Game");
    }

    #[test]
    fn a_launch_that_never_started_is_kept_apart_from_games_played() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        two_launches(&root);
        let loaded = load(&root);
        let failed: Vec<_> = loaded
            .sessions
            .iter()
            .filter(|s| did_not_start(s))
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].record.game.title, "Broken Game");
        let played: Vec<_> = loaded
            .sessions
            .iter()
            .filter(|s| Filter::Played.shows(s))
            .collect();
        assert_eq!(played.len(), 1);
        assert_eq!(played[0].record.game.title, "Fine Game");
        assert_eq!(
            loaded
                .sessions
                .iter()
                .filter(|s| Filter::All.shows(s))
                .count(),
            2
        );
        assert_eq!(
            loaded
                .sessions
                .iter()
                .filter(|s| Filter::DidNotStart.shows(s))
                .count(),
            1
        );
    }

    #[test]
    fn a_hidden_game_is_never_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        two_launches(&root);
        let mut loaded = load(&root);
        let session = &mut loaded.sessions[0];
        session.game_shown = false;
        assert_eq!(display_name(session, Some("Secret Title")), "A game");
        session.game_shown = true;
        assert_eq!(
            display_name(session, Some("Library Title")),
            "Library Title"
        );
        assert_eq!(display_name(session, None), session.record.game.title);
    }
}
