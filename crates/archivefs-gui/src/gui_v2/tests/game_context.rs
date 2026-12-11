//! The game the person opened follows them into the tools that work on a
//! game's saves, cheats and options, so it is never picked twice.
use super::*;
use crate::gui_v2::routes::ToolPage;

fn app_with_games(context: &egui::Context) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(
        (1..=3)
            .map(|id| archive(id, &format!("Context Fixture {id}"), Some("SNES")))
            .collect(),
    ));
    app.loaded = true;
    app
}

#[test]
fn opening_a_game_then_a_save_tool_shows_that_game() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::BrowsePlayGame(2));
    assert_eq!(app.active_game, Some(2));
    app.go(Route::Tool(ToolPage::SaveManager));
    assert_eq!(app.active_game, Some(2), "a game-less page keeps the game");
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(strings.iter().any(|s| s == "Working on:"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "Context Fixture 2"));
}

#[test]
fn not_this_game_drops_the_context() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::Game(1));
    app.go(Route::Tool(ToolPage::CheatExtras));
    app.active_game = None;
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Working on:"));
}

#[test]
fn a_game_that_left_the_library_is_forgotten() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.active_game = Some(99);
    app.go(Route::Tool(ToolPage::SaveEditor));
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Working on:"));
    assert_eq!(app.active_game, None);
}

#[test]
fn the_all_saves_page_offers_to_narrow_to_the_game_being_worked_on() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::BrowsePlayGame(3));
    app.go(Route::Section(Section::SavesStates));
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(strings.iter().any(|s| s == "Working on:"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "Show only this game's saves"));
    // The per-game page is already about that game: no second strip.
    app.go(Route::Task {
        section: Section::SavesStates,
        game: 3,
    });
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Show only this game's saves"));
}
