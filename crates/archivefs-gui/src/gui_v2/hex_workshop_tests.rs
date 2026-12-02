use super::*;
use std::fs;

struct Scene {
    dir: tempfile::TempDir,
    ctx: egui::Context,
    state: State,
    file: PathBuf,
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("game.bin");
    fs::write(&file, b"The quick brown fox jumps over the lazy dog").unwrap();
    let state = State {
        trusted: Some(TrustedRoots::none()),
        ..State::default()
    };
    Scene {
        dir,
        ctx: egui::Context::default(),
        state,
        file,
    }
}

fn wait(scene: &mut Scene) {
    for _ in 0..1000 {
        scene.state.poll();
        if scene.state.job.is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the worker did not finish");
}

fn visible(scene: &mut Scene) -> String {
    fn text(shape: &egui::epaint::Shape, output: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, output)),
            _ => {}
        }
    }
    let state = &mut scene.state;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 2400.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, state));
        },
    );
    let mut all = String::new();
    for clipped in output.shapes {
        text(&clipped.shape, &mut all);
    }
    all
}

fn opened() -> Scene {
    let mut scene = scene();
    let (ctx, file) = (scene.ctx.clone(), scene.file.clone());
    scene.state.open(&ctx, file);
    wait(&mut scene);
    scene
}

#[test]
fn an_opened_file_shows_its_size_bytes_and_checksums() {
    let mut scene = opened();
    let shown = visible(&mut scene);
    assert!(shown.contains("43 bytes"), "{shown}");
    assert!(shown.contains("Unchanged"), "{shown}");
    assert!(shown.contains("414fa339"), "{shown}");
    assert!(shown.contains("00000000  54 68 65 20"), "{shown}");
}

#[test]
fn a_change_is_shown_and_the_original_is_left_alone() {
    let mut scene = opened();
    scene.state.offset = "10".into();
    scene.state.bytes = "46 4F 58".into();
    scene.state.set();
    let shown = visible(&mut scene);
    assert!(shown.contains("3 byte(s) changed in 1 place(s)"), "{shown}");
    assert_eq!(
        fs::read(&scene.file).unwrap(),
        b"The quick brown fox jumps over the lazy dog"
    );
}

#[test]
fn bad_input_changes_nothing_and_says_why() {
    let mut scene = opened();
    scene.state.offset = "10".into();
    scene.state.bytes = "4".into();
    scene.state.set();
    assert!(matches!(&scene.state.message, Some((false, _))));
    assert!(!scene.state.modified());
    scene.state.bytes = "41".into();
    scene.state.offset = "2B".into();
    scene.state.set();
    assert!(!scene.state.modified(), "one past the end is refused");
}

#[test]
fn copies_and_patches_are_new_files() {
    let mut scene = opened();
    scene.state.offset = "0".into();
    scene.state.bytes = "74".into();
    scene.state.set();
    let ctx = scene.ctx.clone();
    let copy = scene.dir.path().join("copy.bin");
    scene.state.write(&ctx, copy.clone(), None);
    wait(&mut scene);
    assert!(matches!(&scene.state.message, Some((true, _))));
    assert_eq!(
        fs::read(&copy).unwrap(),
        b"the quick brown fox jumps over the lazy dog"
    );
    let patch = scene.dir.path().join("game.ips");
    scene.state.write(&ctx, patch.clone(), Some(PatchKind::Ips));
    wait(&mut scene);
    assert_eq!(fs::read(&patch).unwrap(), b"PATCH\0\0\0\0\x01tEOF");
    // The original itself is never a destination.
    let file = scene.file.clone();
    scene.state.write(&ctx, file, None);
    wait(&mut scene);
    assert!(matches!(&scene.state.message, Some((false, _))));
    assert_eq!(
        fs::read(&scene.file).unwrap(),
        b"The quick brown fox jumps over the lazy dog"
    );
}

#[test]
fn compare_counts_differing_bytes() {
    let mut scene = opened();
    let other = scene.dir.path().join("other.bin");
    fs::write(&other, b"The quick BROWN fox jumps over the lazy dog").unwrap();
    let ctx = scene.ctx.clone();
    scene.state.compare_with(&ctx, other);
    wait(&mut scene);
    let shown = visible(&mut scene);
    assert!(shown.contains("byte(s) differ, in 1 place(s)"), "{shown}");
}
