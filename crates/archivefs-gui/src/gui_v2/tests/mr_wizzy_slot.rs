//! Mr Wizzy's quiet slot under a page header: his name, one sentence, and the
//! two things the person can do with it (open the longer explanation, hide it).
use super::*;

const SIZE: [f32; 2] = [1280.0, 900.0];

fn click_label(context: &egui::Context, app: &mut App, label: &str) {
    context.style_mut(|style| style.animation_time = 0.0);
    frame(context, app, SIZE);
    let layout = frame(context, app, SIZE);
    let point = text_bounds(&layout, label)
        .into_iter()
        .find(|rect| rect.min.y > 64.0 && rect.max.y < SIZE[1] - 64.0)
        .unwrap_or_else(|| panic!("{label} is not on screen: {:?}", text(&layout)))
        .center();
    for pressed in [true, false] {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(SIZE[0], SIZE[1]),
                )),
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
    }
}

fn problems_page() -> (egui::Context, App) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Problems);
    app.library = Arc::new(Library::new(vec![archive(1, "Missing Game", Some("PS2"))]));
    app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
    (context, app)
}

#[test]
fn the_slot_is_named_mr_wizzy_and_offers_hide() {
    let (context, mut app) = problems_page();
    frame(&context, &mut app, SIZE);
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(
        strings.iter().any(|value| value.starts_with("Mr Wizzy · ")),
        "{strings:?}"
    );
    assert!(
        !strings.iter().any(|value| value.starts_with("Mr Wiz ·")),
        "the old name is gone: {strings:?}"
    );
    assert!(strings.iter().any(|value| value == "Hide"), "{strings:?}");
}

#[test]
fn hiding_the_note_keeps_it_hidden_and_the_page_unchanged() {
    let (context, mut app) = problems_page();
    click_label(&context, &mut app, "Hide");
    let after = text(&frame(&context, &mut app, SIZE));
    assert!(
        !after.iter().any(|value| value.starts_with("Mr Wizzy · ")),
        "the note came back after Hide: {after:?}"
    );
    // Hidden for the session: another frame does not bring it back.
    let later = text(&frame(&context, &mut app, SIZE));
    assert!(!later.iter().any(|value| value.starts_with("Mr Wizzy · ")));
    // The page itself is still there.
    assert!(later.iter().any(|value| value == "Problems & Repair"));
}
