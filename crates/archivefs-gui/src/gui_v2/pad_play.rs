//! #437: X twice on a Library game card is that card's Play, on ordinary Blue
//! pages (Big Picture has its own, with the same window).
//!
//! X once still means the previous section: on a card it waits out the
//! double-tap window first, so neither gesture can be mistaken for the other.
//! Play itself is the card's own action, with every check it already makes.

use super::big_picture::DOUBLE_X_SECS;
use super::launch_readiness_summary::ReadinessAction;
use super::*;

/// A first X press on a card, waiting to become Play or the previous section.
#[derive(Clone, Copy)]
pub(super) struct CardTap {
    game: i64,
    control: egui::Id,
    at: f64,
}

/// What an X press does.
#[derive(Debug, PartialEq)]
pub(super) enum CardX {
    /// Not on a card: X keeps its meaning.
    Section,
    /// The first tap.
    Armed,
    Play(i64),
}

/// The card X would play: it has focus on the Library shelf, with nothing
/// over it. Never a text field, menu, dialog, picker or selection mode.
fn target(
    app: &App,
    context: &egui::Context,
    released: Option<egui::LayerId>,
) -> Option<(i64, egui::Id)> {
    if !matches!(
        app.router.current,
        Route::BrowsePlay | Route::BrowsePlayGame(_)
    ) || app.batch_selecting
        || app.simple.all_tools_open()
        || crate::ui::picker::open(context)
        || egui::Popup::is_any_open(context)
        || context.memory(|m| {
            m.areas()
                .top_layer_id(egui::Order::Middle)
                .is_some_and(|l| m.areas().is_visible(&l) && released != Some(l))
        })
    {
        return None;
    }
    let (game, control) = context.data(|d| {
        Some((
            d.get_temp::<i64>(super::browse_play::focused_card_id())?,
            d.get_temp::<egui::Id>(super::browse_play::focused_card_control_id())?,
        ))
    })?;
    let drawn = context
        .read_response(control)
        .is_some_and(|r| r.enabled() && context.content_rect().intersects(r.rect));
    (drawn && context.memory(|m| m.focused()) == Some(control) && app.library.game(game).is_some())
        .then_some((game, control))
}

impl App {
    /// A fresh X press. `tap` is the first tap still waiting, if any.
    pub(super) fn card_x_press(
        &mut self,
        context: &egui::Context,
        tap: Option<CardTap>,
        released: Option<egui::LayerId>,
        now: f64,
    ) -> (CardX, Option<CardTap>) {
        let Some((game, control)) = target(self, context, released) else {
            return (CardX::Section, None);
        };
        if tap.is_some_and(|tap| {
            tap.game == game && tap.control == control && now - tap.at <= DOUBLE_X_SECS
        }) {
            return (CardX::Play(game), None);
        }
        context.request_repaint_after(std::time::Duration::from_secs_f64(DOUBLE_X_SECS));
        (
            CardX::Armed,
            Some(CardTap {
                game,
                control,
                at: now,
            }),
        )
    }

    /// Whether a waiting first tap is still on the card it was pressed on.
    pub(super) fn card_tap_holds(
        &self,
        context: &egui::Context,
        tap: CardTap,
        released: Option<egui::LayerId>,
    ) -> bool {
        target(self, context, released) == Some((tap.game, tap.control))
    }

    pub(super) fn card_tap_expired(tap: CardTap, now: f64) -> bool {
        now - tap.at > DOUBLE_X_SECS
    }

    /// The card's own Play (`ReadinessAction::Play`): it starts the planner's
    /// single safe request once that game's checks have passed; until then it
    /// opens the Launch page, which shows them, and starts nothing. Media Play is never offered for opens its card, which
    /// says why.
    pub(super) fn card_play(&mut self, context: &egui::Context, id: i64) {
        let Some(game) = self.library.game(id) else {
            return;
        };
        if game.is_preservation_only() {
            self.go(Route::BrowsePlayGame(id));
            return;
        }
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ))
        });
        if let Some(route) = workflows.readiness_action_route(context, ReadinessAction::Play, id) {
            self.go(route);
        }
    }

    /// The hint, while the controller is on a card X would play.
    pub(super) fn card_play_hint(&self, context: &egui::Context, released: Option<egui::LayerId>) {
        let Some((game, _)) = target(self, context, released) else {
            return;
        };
        if self
            .library
            .game(game)
            .is_none_or(|game| game.is_preservation_only())
        {
            return;
        }
        egui::Area::new(egui::Id::new("pad_card_play_hint"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .show(context, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label("X twice: Play");
                });
            });
    }
}
