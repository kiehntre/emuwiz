use super::*;
use std::fs;

/// A Zelda save built from the documented layout: file 1, three hearts.
fn zelda() -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    save[0x3E5] = 0xAA;
    save[0x3E6] = 0x55;
    save[0x36C] = 0x18;
    save[0x36D] = 0x18;
    let sum = save[..0x4FE].chunks_exact(2).fold(0x5A5Au16, |sum, w| {
        sum.wrapping_sub(u16::from_le_bytes([w[0], w[1]]))
    });
    save[0x4FE..0x500].copy_from_slice(&sum.to_le_bytes());
    save
}

struct Scene {
    _home: tempfile::TempDir,
    ctx: egui::Context,
    state: State,
    save: PathBuf,
}

fn scene() -> Scene {
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let save = saves.join("Game.srm");
    fs::write(&save, zelda()).unwrap();
    let data = home.path().join("emuwiz");
    let state = State::for_home(
        home.path(),
        Dirs {
            staging: data.join("staging"),
            backups: data.join("backups"),
            receipts: data.join("receipts"),
        },
    );
    Scene {
        _home: home,
        ctx: egui::Context::default(),
        state,
        save,
    }
}

fn wait(scene: &mut Scene) {
    for _ in 0..500 {
        scene.state.poll(&scene.ctx);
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
                egui::vec2(1200.0, 2400.0),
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

fn opened(scene: &mut Scene) {
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(scene);
    scene
        .state
        .open_path(&scene.ctx.clone(), scene.save.clone());
    wait(scene);
}

#[test]
fn the_page_lists_opens_and_shows_named_values() {
    let mut scene = scene();
    opened(&mut scene);
    let text = visible(&mut scene);
    for expected in [
        "RetroArch saves EmuWiz can edit (1)",
        "Checksums correct",
        "Rupees",
        "Heart containers",
        "Sword",
        "No changes yet.",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
}

#[test]
fn original_and_proposed_values_are_shown_and_nothing_is_written() {
    let mut scene = scene();
    opened(&mut scene);
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(777));
    scene.state.edited(result);
    let text = visible(&mut scene);
    for expected in [
        "Proposed changes",
        "Original",
        "Proposed",
        "777",
        "Replace the save…",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(
        !text.contains("Replace this save?"),
        "confirmation needs a preview first"
    );
    assert_eq!(fs::read(&scene.save).unwrap(), zelda());
    // A refused value is explained and not kept.
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(1000));
    scene.state.edited(result);
    assert!(visible(&mut scene).contains("must be between 0 and 999"));
}

#[test]
fn the_hex_and_compare_tabs_show_differences() {
    let mut scene = scene();
    opened(&mut scene);
    scene.state.tab = Tab::Hex;
    assert!(visible(&mut scene).contains("00000000"));
    let mut other = zelda();
    other[0x360] = 5;
    other[0x4FE] = other[0x4FE].wrapping_sub(5);
    let path = scene.save.with_file_name("other.srm");
    fs::write(&path, other).unwrap();
    scene.state.compare_with(&scene.ctx.clone(), path);
    wait(&mut scene);
    scene.state.tab = Tab::Compare;
    let text = visible(&mut scene);
    assert!(
        text.contains("The other save") && text.contains("Rupees"),
        "{text}"
    );
}

#[test]
fn an_unsupported_file_is_refused_in_plain_words() {
    let mut scene = scene();
    let path = scene.save.with_file_name("noise.bin");
    fs::write(&path, b"not a save at all").unwrap();
    scene.state.started = true;
    scene.state.open_path(&scene.ctx.clone(), path);
    wait(&mut scene);
    assert!(scene.state.opened.is_none());
    assert!(visible(&mut scene).contains("does not recognise this"));
}
