use super::*;
use std::fs;
use std::os::unix::fs::FileExt;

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

/// Codex P2 on #627: after a copy or patch was written, "Open a file…"
/// stayed disabled because the copy still differed from the original.
#[test]
fn writing_a_copy_or_patch_lets_another_file_be_opened() {
    let mut scene = opened();
    scene.state.offset = "0".into();
    scene.state.bytes = "74".into();
    scene.state.set();
    assert!(scene.state.unsaved());
    let ctx = scene.ctx.clone();
    let taken = scene.file.clone();
    scene.state.write(&ctx, taken, None);
    wait(&mut scene);
    assert!(
        scene.state.unsaved(),
        "a failed write keeps the changes unsaved"
    );
    let patch = scene.dir.path().join("first.bps");
    scene.state.write(&ctx, patch, Some(PatchKind::Bps));
    wait(&mut scene);
    assert!(
        !scene.state.unsaved(),
        "the written revision counts as kept"
    );
    let shown = visible(&mut scene);
    assert!(!shown.contains("before opening another file"), "{shown}");
    scene.state.offset = "1".into();
    scene.state.bytes = "48".into();
    scene.state.set();
    assert!(scene.state.unsaved(), "a later change is unsaved again");
    assert!(scene.state.document.as_mut().unwrap().undo());
    scene.state.edited();
    assert!(scene.state.unsaved(), "Undo is a new revision too");
}

/// Codex P2 on #627: the differences were worked out again on every frame.
#[test]
fn differences_are_worked_out_once_per_change() {
    let mut scene = opened();
    let first = scene.state.changes().unwrap();
    visible(&mut scene);
    visible(&mut scene);
    assert!(Arc::ptr_eq(&first, &scene.state.changes().unwrap()));
    assert_eq!(first.bytes, 0);
    scene.state.offset = "4".into();
    scene.state.bytes = "51 55".into();
    scene.state.set();
    let after = scene.state.changes().unwrap();
    assert!(!Arc::ptr_eq(&first, &after));
    assert_eq!(
        (after.bytes, after.places, after.rows.clone()),
        (2, 1, vec![0])
    );

    let other = scene.dir.path().join("other.bin");
    fs::write(&other, b"The quick brown fox jumps over the lazy cat").unwrap();
    let ctx = scene.ctx.clone();
    scene.state.compare_with(&ctx, other);
    wait(&mut scene);
    visible(&mut scene);
    let compared = scene.state.comparison().unwrap();
    visible(&mut scene);
    assert!(Arc::ptr_eq(&compared, &scene.state.comparison().unwrap()));
    assert_eq!((compared.bytes, compared.places), (5, 2));
    scene.state.document.as_mut().unwrap().revert_all();
    scene.state.edited();
    let reverted = scene.state.comparison().unwrap();
    assert_eq!((reverted.bytes, reverted.places), (3, 1));
}

#[test]
fn a_file_over_the_memory_limit_opens_in_sections() {
    let mut scene = scene();
    let big = scene.dir.path().join("disc.iso");
    let file = fs::File::create(&big).unwrap();
    file.set_len(MAX_DOCUMENT_BYTES + 4096).unwrap(); // sparse
    file.write_all_at(b"SEGA SEGAKATANA", 0).unwrap();
    let ctx = scene.ctx.clone();
    scene.state.open(&ctx, big);
    wait(&mut scene);
    assert!(scene.state.document.is_none());
    assert!(scene.state.large.is_some());
    // The section is read on a worker; draw until it has arrived.
    let mut shown = visible(&mut scene);
    for _ in 0..1000 {
        if !shown.contains("Reading this section") && !shown.contains("Counting changes") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        shown = visible(&mut scene);
    }
    assert!(shown.contains("Large file: shown in sections"), "{shown}");
    assert!(shown.contains("00000000  53 45 47 41"), "{shown}");
    assert!(
        shown.contains("BPS and xdelta patches cover files up to 4 GiB"),
        "{shown}"
    );
    assert!(!shown.contains("414fa339"), "{shown}");

    // A small file afterwards goes back to the in-memory view.
    let (ctx, small) = (scene.ctx.clone(), scene.file.clone());
    scene.state.open(&ctx, small);
    wait(&mut scene);
    assert!(scene.state.large.is_none());
    assert!(visible(&mut scene).contains("414fa339"));
}
