//! The whole History journey for #390, by actual clicks.
use super::*;
use crate::tests::startup_shared_recovery::{age_record, crashed_install};

fn frame(
    ctx: &egui::Context,
    workflows: &mut NativeWorkflows,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Pos2)> {
    fn visit(shape: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(t) => out.push((
                t.galley.text().to_string(),
                egui::Rect::from_min_size(t.pos, t.galley.size()).center(),
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| visit(shape, out)),
            _ => {}
        }
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600., 1200.),
        )),
        events,
        ..Default::default()
    };
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| workflows.show_interrupted_installs(ui));
    });
    let mut out = Vec::new();
    output
        .shapes
        .iter()
        .for_each(|shape| visit(&shape.shape, &mut out));
    out
}

fn has(texts: &[(String, egui::Pos2)], part: &str) -> bool {
    texts.iter().any(|(text, _)| text.contains(part))
}

fn settled(ctx: &egui::Context, workflows: &mut NativeWorkflows) -> Vec<(String, egui::Pos2)> {
    for _ in 0..400 {
        frame(ctx, workflows, vec![]);
        if workflows.interrupted_installs_idle() {
            return frame(ctx, workflows, vec![]);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("the check never finished");
}

fn click(ctx: &egui::Context, workflows: &mut NativeWorkflows, label: &str) {
    let texts = frame(ctx, workflows, vec![]);
    let pos = texts
        .iter()
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("{label} not in {texts:?}"))
        .1;
    for pressed in [true, false] {
        frame(
            ctx,
            workflows,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}

#[test]
fn review_then_set_aside_then_put_back() {
    let crashed = crashed_install("gone-blue");
    std::fs::remove_dir_all(&crashed.destination).unwrap();
    let record = crashed.history.join("crashed-gone-blue.pending.json");
    age_record(&record);
    let ctx = egui::Context::default();
    let mut workflows = NativeWorkflows::new(ctx.clone());

    let texts = settled(&ctx, &mut workflows);
    assert!(has(&texts, "EmuWiz cannot check it"), "{texts:?}");
    // Setting aside is only offered after the record has been reviewed.
    assert!(!has(&texts, "Set this record aside"), "{texts:?}");

    click(&ctx, &mut workflows, "Review this record");
    let texts = frame(&ctx, &mut workflows, vec![]);
    assert!(has(&texts, "game.cht: no backup recorded"), "{texts:?}");
    click(&ctx, &mut workflows, "Keep it");
    assert!(record.is_file());

    click(&ctx, &mut workflows, "Review this record");
    click(&ctx, &mut workflows, "Set this record aside");
    let texts = settled(&ctx, &mut workflows);
    assert!(has(&texts, "set aside, not deleted"), "{texts:?}");
    assert!(!has(&texts, "EmuWiz cannot check it"), "{texts:?}");
    assert!(!record.exists());

    // Its folder returns: the panel says so instead of staying silent.
    std::fs::create_dir(&crashed.destination).unwrap();
    workflows.interrupted_installs = Default::default();
    let texts = settled(&ctx, &mut workflows);
    assert!(
        has(&texts, "is available again: put this record back"),
        "{texts:?}"
    );
    std::fs::remove_dir(&crashed.destination).unwrap();

    click(&ctx, &mut workflows, "Put back");
    let texts = settled(&ctx, &mut workflows);
    assert!(has(&texts, "EmuWiz cannot check it"), "{texts:?}");
    assert!(record.is_file());
}

#[test]
fn nothing_is_shown_when_no_install_was_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let _env = crate::cheats_mods::duckstation_environment::test_environment::install(
        crate::cheats_mods::duckstation_environment::test_environment::TestMachine {
            duckstation: None,
            history_root: dir.path().join("history"),
            backup_root: dir.path().join("backups"),
        },
    );
    let ctx = egui::Context::default();
    let mut workflows = NativeWorkflows::new(ctx.clone());
    assert!(settled(&ctx, &mut workflows).is_empty());
}
