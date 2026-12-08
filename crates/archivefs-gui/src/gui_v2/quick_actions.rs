//! The everyday-journey panel shown on Home and Library: large, labelled
//! buttons that each open the same page as the matching sidebar destination
//! (never a second copy). Owners re-point an action by changing
//! [`QuickAction::target`]; the panel itself stays the same on both pages.
use eframe::egui;

use super::nav_groups::{self, NavIcon};
use super::routes::Route;
use super::simple_shell::palette;

/// Minimum width of one button; the grid fits as many columns as the page
/// allows (and so reflows to one column at large scale instead of clipping).
const BUTTON_MIN_WIDTH: f32 = 250.0;
const BUTTON_HEIGHT: f32 = 64.0;
const GAP: f32 = 12.0;
const MIN_WINDOW_HEIGHT: f32 = 1000.0;
const ROW_BUTTON_HEIGHT: f32 = 52.0;
/// The one-row variant needs this much width per button.
const ROW_BUTTON_MIN_WIDTH: f32 = 168.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuickAction {
    RescanLibrary,
    AddFolder,
    AddFiles,
    ManageFolders,
    Identify,
    DetectSystems,
    Rename,
    Duplicates,
    Artwork,
    CheckLibrary,
}

pub(super) const QUICK_ACTIONS: [QuickAction; 10] = [
    QuickAction::RescanLibrary,
    QuickAction::AddFolder,
    QuickAction::AddFiles,
    QuickAction::ManageFolders,
    QuickAction::Identify,
    QuickAction::DetectSystems,
    QuickAction::Rename,
    QuickAction::Duplicates,
    QuickAction::Artwork,
    QuickAction::CheckLibrary,
];

/// What a click does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QuickTarget {
    Route(Route),
    /// One click: scan every configured game folder (progress and Cancel in
    /// Activity, results on the game-folders page).
    Rescan,
    /// Pick a folder; it is added as a game folder and scanned.
    AddFolder,
    /// Shown disabled with the reason as its tooltip.
    Pending(&'static str),
}

impl QuickAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::RescanLibrary => "Rescan Library",
            Self::AddFolder => "Add New Folder",
            Self::AddFiles => "Add Individual Game Files",
            Self::ManageFolders => "Manage Existing Folders",
            Self::Identify => "Identify Games",
            Self::DetectSystems => "Detect Game Systems",
            Self::Rename => "Rename Games",
            Self::Duplicates => "Find Duplicates",
            Self::Artwork => "Artwork & Metadata",
            Self::CheckLibrary => "Check Library",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::RescanLibrary => "Look for new and changed games in your folders",
            Self::AddFolder => "Pick a folder; EmuWiz detects the systems",
            Self::AddFiles => "Coming soon",
            Self::ManageFolders => "See each folder, its games and last scan",
            Self::Identify => "Check games against trusted catalogues",
            Self::DetectSystems => "Work out which system each game is for",
            Self::Rename => "Preview verified names, then rename with Undo",
            Self::Duplicates => "Review exact copies safely",
            Self::Artwork => "Covers and information for your games",
            Self::CheckLibrary => "Find and fix problems",
        }
    }

    fn icon(self) -> NavIcon {
        match self {
            Self::RescanLibrary => NavIcon::Undo,
            Self::AddFolder => NavIcon::Plus,
            Self::AddFiles => NavIcon::Plus,
            Self::ManageFolders => NavIcon::Folder,
            Self::Identify => NavIcon::Magnifier,
            Self::DetectSystems => NavIcon::Tag,
            Self::Rename => NavIcon::Pencil,
            Self::Duplicates => NavIcon::Copies,
            Self::Artwork => NavIcon::Picture,
            Self::CheckLibrary => NavIcon::Wrench,
        }
    }

    /// The sidebar entry whose page this opens, so a shortcut can never
    /// drift from its destination.
    fn nav_id(self) -> Option<&'static str> {
        Some(match self {
            Self::Identify => "identify-games",
            Self::DetectSystems => "detect-systems",
            Self::Rename => "rename-games",
            Self::Duplicates => "duplicates",
            Self::Artwork => "artwork",
            Self::CheckLibrary => "repair",
            _ => return None,
        })
    }

    pub fn target(self) -> QuickTarget {
        if let Some(entry) = self.nav_id().and_then(nav_groups::entry)
            && let Some(route) = entry.route()
        {
            return QuickTarget::Route(route);
        }
        match self {
            Self::RescanLibrary => QuickTarget::Rescan,
            Self::AddFolder => QuickTarget::AddFolder,
            Self::ManageFolders => QuickTarget::Route(Route::LibraryFolders),
            _ => QuickTarget::Pending(
                "Adding single game files is coming soon: it needs a way to import one file safely.",
            ),
        }
    }
}

/// Whether the window is tall enough for the panel without pushing the page's
/// own first-screen content (cards, toolbar, setup) out of view. Smaller
/// windows keep that content; every action is also a sidebar entry.
pub(super) fn has_room(ui: &egui::Ui) -> bool {
    ui.ctx().content_rect().height() >= MIN_WINDOW_HEIGHT
        && !crate::ui::components::blue_compact(ui)
}

/// The Library's compact version: one row of ten label-only buttons, drawn
/// only when they all fit on one line (so it never takes more than one row
/// from the cards below it). Narrower windows rely on the sidebar.
pub(super) fn quick_action_row(ui: &mut egui::Ui) -> Option<QuickTarget> {
    let width = ui.available_width();
    let count = QUICK_ACTIONS.len() as f32;
    if width < count * ROW_BUTTON_MIN_WIDTH + (count - 1.0) * 8.0 {
        return None;
    }
    let button_width = (width - 8.0 * (count - 1.0)) / count;
    let mut chosen = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for action in QUICK_ACTIONS {
            if let Some(route) = quick_button(ui, action, button_width, true) {
                chosen = Some(route);
            }
        }
    });
    chosen
}

/// Draws the panel and returns the route the person chose.
pub(super) fn quick_action_panel(ui: &mut egui::Ui) -> Option<QuickTarget> {
    let mut chosen = None;
    ui.label(
        egui::RichText::new("Quick actions")
            .size(22.0)
            .strong()
            .color(palette::PRIMARY_TEXT),
    );
    ui.add_space(8.0);
    let width = ui.available_width();
    let columns = (((width + GAP) / (BUTTON_MIN_WIDTH + GAP)).floor() as usize).clamp(1, 5);
    let button_width = (width - GAP * (columns as f32 - 1.0)) / columns as f32;
    for row in QUICK_ACTIONS.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for action in row {
                if let Some(route) = quick_button(ui, *action, button_width, false) {
                    chosen = Some(route);
                }
            }
        });
        ui.add_space(GAP - 4.0);
    }
    chosen
}

fn quick_button(
    ui: &mut egui::Ui,
    action: QuickAction,
    width: f32,
    compact: bool,
) -> Option<QuickTarget> {
    let target = action.target();
    let enabled = !matches!(target, QuickTarget::Pending(_));
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            width,
            if compact {
                ROW_BUTTON_HEIGHT
            } else {
                BUTTON_HEIGHT
            },
        ),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, action.label())
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if !enabled {
            palette::CARD_SURFACE
        } else if response.hovered() {
            palette::SELECTED
        } else {
            palette::RAISED_SURFACE
        };
        painter.rect(
            rect,
            12.0,
            fill,
            egui::Stroke::new(
                1.0_f32,
                if response.hovered() && enabled {
                    palette::ACCENT
                } else {
                    palette::BORDER_SUBTLE
                },
            ),
            egui::StrokeKind::Inside,
        );
        let colour = if enabled {
            palette::PRIMARY_TEXT
        } else {
            palette::DIM_TEXT
        };
        nav_groups::paint_icon(
            painter,
            action.icon(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left() + if compact { 24.0 } else { 32.0 },
                    rect.center().y,
                ),
                egui::vec2(28.0, 28.0),
            ),
            if enabled { palette::ACCENT } else { colour },
        );
        if compact {
            let label = painter.layout(
                action.label().to_owned(),
                egui::FontId::proportional(16.0),
                colour,
                width - 48.0,
            );
            let top = rect.center().y - label.size().y / 2.0;
            painter.galley(egui::pos2(rect.left() + 42.0, top), label, colour);
        } else {
            let text_x = rect.left() + 62.0;
            let room = rect.right() - text_x - 8.0;
            let title = painter.layout(
                action.label().to_owned(),
                egui::FontId::proportional(18.0),
                colour,
                room,
            );
            let hint = painter.layout(
                action.hint().to_owned(),
                egui::FontId::proportional(13.0),
                palette::SECONDARY_TEXT,
                room,
            );
            let total = title.size().y + hint.size().y + 2.0;
            let top = rect.center().y - total / 2.0;
            let title_height = title.size().y;
            painter.galley(egui::pos2(text_x, top), title, colour);
            painter.galley(
                egui::pos2(text_x, top + title_height + 2.0),
                hint,
                palette::SECONDARY_TEXT,
            );
        }
    }
    crate::ui::theme::paint_focus_ring(ui, &response, rect, 12.0);
    let clicked = response.clicked();
    if let QuickTarget::Pending(reason) = &target {
        response.on_hover_text(*reason);
    }
    match target {
        QuickTarget::Pending(_) => None,
        target if clicked => Some(target),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_buttons_start_the_work_or_open_the_game_folders_page() {
        assert_eq!(QuickAction::RescanLibrary.target(), QuickTarget::Rescan);
        assert_eq!(QuickAction::AddFolder.target(), QuickTarget::AddFolder);
        assert_eq!(
            QuickAction::ManageFolders.target(),
            QuickTarget::Route(Route::LibraryFolders)
        );
        assert!(matches!(
            QuickAction::AddFiles.target(),
            QuickTarget::Pending(_)
        ));
    }

    #[test]
    fn shortcuts_open_the_same_page_as_their_sidebar_entry() {
        for (action, id) in [
            (QuickAction::Identify, "identify-games"),
            (QuickAction::Rename, "rename-games"),
            (QuickAction::Duplicates, "duplicates"),
        ] {
            let entry = nav_groups::entry(id).unwrap();
            assert_eq!(
                action.target(),
                QuickTarget::Route(entry.route().unwrap()),
                "{}",
                action.label()
            );
        }
    }

    #[test]
    fn single_file_import_is_shown_disabled() {
        assert!(matches!(
            QuickAction::AddFiles.target(),
            QuickTarget::Pending(_)
        ));
    }
}
