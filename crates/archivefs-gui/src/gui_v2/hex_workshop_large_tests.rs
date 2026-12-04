//! The sectioned view: navigation, edits, search, comparison and writes,
//! driven through the page's own methods and worker.

use super::*;
use archivefs_core::hex_workshop::checksums;
use std::fs;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const LENGTH: u64 = 3 * VIEW_BYTES as u64 + 100;

struct Scene {
    dir: tempfile::TempDir,
    ctx: egui::Context,
    path: PathBuf,
    large: Large,
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("track01.bin");
    let file = fs::File::create(&path).unwrap();
    file.set_len(LENGTH).unwrap();
    file.write_all_at(b"NEEDLE", 2 * VIEW_BYTES as u64 + 7)
        .unwrap();
    let document = SectionedDocument::open(&path, &TrustedRoots::none()).unwrap();
    Scene {
        dir,
        ctx: egui::Context::default(),
        path,
        large: Large::new(Box::new(document), TrustedRoots::none()),
    }
}

fn wait(scene: &mut Scene) {
    for _ in 0..1000 {
        scene.large.poll();
        if !scene.large.busy() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the worker did not finish");
}

/// One frame of the page, and the text it drew.
fn frame(ctx: &egui::Context, large: &mut Large) -> String {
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
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 2400.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, large, false));
        },
    );
    let mut all = String::new();
    for clipped in output.shapes {
        text(&clipped.shape, &mut all);
    }
    all
}

/// The page once the section on screen has been read.
fn visible(scene: &mut Scene) -> String {
    for _ in 0..1000 {
        let shown = frame(&scene.ctx, &mut scene.large);
        if scene.large.loading.is_none() && !shown.contains("Reading this section") {
            return shown;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the section was never read");
}

/// Bytes that can be made to wait, like a file on slow storage.
struct Slow {
    bytes: Vec<u8>,
    held: Arc<(Mutex<bool>, Condvar)>,
    armed: Arc<AtomicBool>,
}

impl ByteSource for Slow {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), HexError> {
        if self.armed.load(Ordering::SeqCst) {
            let (lock, released) = &*self.held;
            let mut held = lock.lock().unwrap();
            while *held {
                held = released.wait(held).unwrap();
            }
        }
        let start = offset as usize;
        buffer.copy_from_slice(&self.bytes[start..start + buffer.len()]);
        Ok(())
    }
}

#[test]
fn a_slow_read_never_holds_up_the_page() {
    let mut bytes = vec![0; LENGTH as usize];
    let second = VIEW_BYTES;
    bytes[second + 3..second + 7].copy_from_slice(b"SLOW");
    let held = Arc::new((Mutex::new(true), Condvar::new()));
    let armed = Arc::new(AtomicBool::new(false));
    let source = Slow {
        bytes,
        held: Arc::clone(&held),
        armed: Arc::clone(&armed),
    };
    let document = SectionedDocument::from_source(Box::new(source)).unwrap();
    // From here on every read waits until it is let go.
    armed.store(true, Ordering::SeqCst);
    let mut large = Large::new(Box::new(document), TrustedRoots::none());
    let ctx = egui::Context::default();

    let started = Instant::now();
    let shown = frame(&ctx, &mut large);
    assert!(shown.contains("Reading this section"), "{shown}");
    assert!(shown.contains("Counting changes"), "{shown}");
    // Moving on while the read waits answers at once too, and edits wait.
    Actions {
        move_to: Some(second as u64),
        ..Actions::default()
    }
    .apply(&mut large, &ctx);
    large.offset = "10".into();
    large.bytes = "AA".into();
    large.set(&ctx);
    assert_eq!(
        large.message,
        Some((false, "Wait for the current work to finish.".into()))
    );
    assert!(frame(&ctx, &mut large).contains("Reading this section"));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the page waited for the read"
    );

    *held.0.lock().unwrap() = false;
    held.1.notify_all();
    let mut scene = Scene {
        dir: tempfile::tempdir().unwrap(),
        ctx,
        path: PathBuf::new(),
        large,
    };
    let shown = visible(&mut scene);
    assert!(shown.contains("00010000  00 00 00 53 4C 4F 57"), "{shown}");
    assert!(shown.contains("Unchanged"), "{shown}");

    // A change reads its original bytes on the worker too.
    *held.0.lock().unwrap() = true;
    let started = Instant::now();
    scene.large.offset = "10005".into();
    scene.large.bytes = "41 42".into();
    let ctx = scene.ctx.clone();
    scene.large.set(&ctx);
    let shown = frame(&ctx, &mut scene.large);
    assert!(shown.contains("Reading the bytes to change"), "{shown}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the page waited for the read"
    );
    assert!(!scene.large.document.is_modified());
    *held.0.lock().unwrap() = false;
    held.1.notify_all();
    wait(&mut scene);
    let shown = visible(&mut scene);
    assert!(shown.contains("00010000  00 00 00 53 4C 41 42"), "{shown}");
    assert!(shown.contains("2 byte(s) changed in 1 place(s)"), "{shown}");
}

#[test]
fn going_to_an_offset_shows_that_section_with_the_files_own_offsets() {
    let mut scene = scene();
    scene.large.offset = format!("{:X}", 2 * VIEW_BYTES + 7);
    Actions {
        go_to: true,
        ..Actions::default()
    }
    .apply(&mut scene.large, &scene.ctx.clone());
    assert_eq!(scene.large.start, 2 * VIEW_BYTES as u64);
    let shown = visible(&mut scene);
    assert!(
        shown.contains("00020000  00 00 00 00 00 00 00 4E 45 45 44 4C 45"),
        "{shown}"
    );
    assert!(shown.contains("2048-byte sector 64"), "{shown}");

    scene.large.offset = format!("{LENGTH:X}");
    Actions {
        go_to: true,
        ..Actions::default()
    }
    .apply(&mut scene.large, &scene.ctx.clone());
    assert!(visible(&mut scene).contains("an offset inside the file"));
}

#[test]
fn a_change_is_shown_and_the_file_is_left_alone() {
    let mut scene = scene();
    scene.large.offset = "30005".into();
    scene.large.bytes = "41 42".into();
    let ctx = scene.ctx.clone();
    scene.large.set(&ctx);
    wait(&mut scene);
    assert!(scene.large.unsaved());
    let shown = visible(&mut scene);
    assert!(shown.contains("2 byte(s) changed in 1 place(s)"), "{shown}");
    assert!(shown.contains("00030000  00 00 00 00 00 41 42"), "{shown}");
    let on_disk = fs::read(&scene.path).unwrap();
    assert_eq!(&on_disk[0x30005..0x30007], &[0, 0]);
    scene.large.undo(&ctx);
    wait(&mut scene);
    assert!(!scene.large.unsaved());
}

#[test]
fn search_moves_on_to_the_next_match() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.large.find = "NEEDLE".into();
    scene.large.find(&ctx, true);
    wait(&mut scene);
    let at = 2 * VIEW_BYTES as u64 + 7;
    assert_eq!(
        scene.large.message,
        Some((true, format!("Found at {at:X}.")))
    );
    assert_eq!(scene.large.start, 2 * VIEW_BYTES as u64);
    scene.large.find(&ctx, true);
    wait(&mut scene);
    assert_eq!(
        scene.large.message,
        Some((
            false,
            format!("Not found between {:X} and the end of the file.", at + 1)
        ))
    );
    scene.large.find = "4E 45".into();
    scene.large.go_to(0);
    scene.large.find(&ctx, false);
    wait(&mut scene);
    assert_eq!(
        scene.large.message,
        Some((true, format!("Found at {at:X}.")))
    );
}

#[test]
fn comparison_finds_the_difference_and_moves_to_it() {
    let mut scene = scene();
    let other = scene.dir.path().join("other.bin");
    let file = fs::File::create(&other).unwrap();
    file.set_len(LENGTH).unwrap();
    let ctx = scene.ctx.clone();
    scene.large.compare_with(&ctx, other);
    wait(&mut scene);
    let shown = visible(&mut scene);
    assert!(shown.contains("6 byte(s) differ"), "{shown}");
    assert_eq!(
        scene.large.next_difference(),
        Some(2 * VIEW_BYTES as u64 + 7)
    );
    scene.large.go_to(2 * VIEW_BYTES as u64 + 7);
    assert!(visible(&mut scene).contains("The other file"));
}

#[test]
fn copies_patches_and_checksums_stream_through_the_file() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.large.offset = "10".into();
    scene.large.bytes = "FF".into();
    scene.large.set(&ctx);
    wait(&mut scene);
    let copy = scene.dir.path().join("copy.bin");
    scene.large.write(&ctx, copy.clone(), Output::Copy);
    wait(&mut scene);
    assert!(!scene.large.unsaved());
    let mut expected = fs::read(&scene.path).unwrap();
    expected[0x10] = 0xFF;
    assert_eq!(fs::read(&copy).unwrap(), expected);

    let patch = scene.dir.path().join("copy.bps");
    scene
        .large
        .write(&ctx, patch.clone(), Output::Patch(PatchKind::Bps));
    wait(&mut scene);
    assert!(patch.exists());

    // An existing file is never replaced.
    scene.large.write(&ctx, scene.path.clone(), Output::Copy);
    wait(&mut scene);
    assert!(matches!(&scene.large.message, Some((false, why)) if why.contains("already exists")));

    scene.large.sums(&ctx, false);
    wait(&mut scene);
    assert_eq!(scene.large.working_sums, Some(checksums::of(&expected)));
}

#[test]
fn a_patch_applies_to_a_new_copy_and_xdelta_exports_back() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let page = visible(&mut scene);
    assert!(page.contains("Apply a patch to a copy"), "{page}");
    assert!(
        page.contains("Free space is checked before writing"),
        "{page}"
    );
    assert!(page.contains("512 MiB"), "{page}");
    let original = fs::read(&scene.path).unwrap();
    scene.large.offset = "20".into();
    scene.large.bytes = "AB CD".into();
    scene.large.set(&ctx);
    wait(&mut scene);
    let mut expected = original.clone();
    expected[0x20..0x22].copy_from_slice(&[0xAB, 0xCD]);

    let mut outputs = vec![("edits.bps", Output::Patch(PatchKind::Bps))];
    // xdelta3 is required: its absence fails the test unless
    // EMUWIZ_ALLOW_NO_XDELTA3=1 asks for the xdelta half to be skipped.
    match large_patch::xdelta_version() {
        Some((tool, version)) => {
            eprintln!("xdelta3: {} ({version})", tool.display());
            assert!(scene.large.xdelta);
            assert!(visible(&mut scene).contains("Export xdelta patch"));
            outputs.push(("edits.xdelta", Output::Xdelta));
        }
        None if std::env::var_os("EMUWIZ_ALLOW_NO_XDELTA3").is_some_and(|v| v == "1") => {
            eprintln!("SKIPPED the xdelta half: xdelta3 is not installed");
        }
        None => panic!("xdelta3 is required on PATH (or set EMUWIZ_ALLOW_NO_XDELTA3=1 to skip)"),
    }
    for (name, output) in outputs {
        let patch = scene.dir.path().join(name);
        scene.large.write(&ctx, patch.clone(), output);
        wait(&mut scene);
        assert!(
            matches!(&scene.large.message, Some((true, _))),
            "{:?}",
            scene.large.message
        );
        let copy = scene.dir.path().join(format!("{name}.bin"));
        scene.large.apply_patch(&ctx, patch, copy.clone());
        wait(&mut scene);
        match &scene.large.message {
            Some((true, said)) => {
                assert!(said.contains("The original is unchanged"), "{said}");
                assert!(said.contains(&checksums::of(&expected).sha256), "{said}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read(&copy).unwrap(), expected);
        // An existing name is refused and kept.
        scene
            .large
            .apply_patch(&ctx, scene.dir.path().join(name), copy.clone());
        wait(&mut scene);
        assert!(
            matches!(&scene.large.message, Some((false, why)) if why.contains("already exists"))
        );
    }
    assert_eq!(
        fs::read(&scene.path).unwrap(),
        original,
        "the original was changed"
    );
}

#[test]
fn work_can_be_stopped() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.large.sums(&ctx, true);
    scene.large.job.as_ref().unwrap().progress.cancel();
    wait(&mut scene);
    // Either it finished first or it stopped and said so; nothing half-done.
    match &scene.large.message {
        Some((false, why)) => assert!(why.contains("stopped"), "{why}"),
        _ => assert!(scene.large.original_sums.is_some()),
    }
}

#[test]
fn rows_are_marked_where_the_sections_differ() {
    assert_eq!(differing_rows(&[0; 40], &[0; 40]), Vec::<usize>::new());
    let mut right = vec![0; 40];
    right[17] = 1;
    assert_eq!(differing_rows(&[0; 40], &right), vec![1]);
    assert_eq!(differing_rows(&[0; 40], &[0; 20]), vec![1, 2]);
}

#[test]
fn nothing_changes_while_the_page_opens_another_file() {
    let mut scene = scene();
    scene.large.offset = "10".into();
    scene.large.bytes = "AA".into();
    let ctx = scene.ctx.clone();
    scene.large.set(&ctx);
    wait(&mut scene);
    let edited = scene.large.revision;
    // The page is opening another file, which will replace this one.
    scene.large.blocked = true;
    scene.large.bytes = "BB".into();
    scene.large.set(&ctx);
    scene.large.undo(&ctx);
    scene.large.revert();
    assert!(!scene.large.busy());
    assert_eq!(scene.large.revision, edited);
    assert_eq!(scene.large.document.read(0x10, 1).unwrap(), [0xAA]);
    assert_eq!(
        scene.large.message,
        Some((false, "Wait for the current work to finish.".into()))
    );
}

#[test]
fn an_edit_after_comparing_marks_the_comparison_out_of_date() {
    let mut scene = scene();
    let twin = scene.dir.path().join("twin.bin");
    fs::copy(&scene.path, &twin).unwrap();
    let ctx = scene.ctx.clone();
    scene.large.compare_with(&ctx, twin.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("0 byte(s) differ"));

    scene.large.offset = "10".into();
    scene.large.bytes = "AA".into();
    scene.large.set(&ctx);
    wait(&mut scene);
    scene.large.go_to(0);
    assert_eq!(scene.large.next_difference(), None);
    let shown = visible(&mut scene);
    assert!(shown.contains("out of date"), "{shown}");
    assert!(!shown.contains("0 byte(s) differ"), "{shown}");

    scene.large.compare_with(&ctx, twin);
    wait(&mut scene);
    assert!(visible(&mut scene).contains("1 byte(s) differ"));
    scene.large.go_to(LENGTH - 1);
    scene.large.go_to(0);
    assert_eq!(scene.large.next_difference(), Some(0x10));
}

#[test]
fn next_difference_reaches_the_tail_of_a_longer_compared_file() {
    let mut scene = scene();
    let longer = scene.dir.path().join("longer.bin");
    fs::copy(&scene.path, &longer).unwrap();
    let file = fs::OpenOptions::new().write(true).open(&longer).unwrap();
    let extra = 2 * VIEW_BYTES as u64;
    file.set_len(LENGTH + extra).unwrap();
    file.write_all_at(b"TAIL", LENGTH + VIEW_BYTES as u64)
        .unwrap();
    let ctx = scene.ctx.clone();
    scene.large.compare_with(&ctx, longer);
    wait(&mut scene);

    // The only difference is the other file's extra tail, past this
    // file's end; Next difference goes there and moves on through it.
    let first = scene.large.next_difference().unwrap();
    assert!(first >= LENGTH - diff::ROW as u64, "{first:X}");
    scene.large.go_to(first);
    assert_eq!(scene.large.start, first / 16 * 16);
    let shown = visible(&mut scene);
    assert!(shown.contains("The other file"), "{shown}");
    let mut stops = vec![scene.large.start];
    while let Some(next) = scene.large.next_difference() {
        scene.large.go_to(next);
        assert!(
            scene.large.start > *stops.last().unwrap(),
            "stuck at {next:X}"
        );
        stops.push(scene.large.start);
        if stops.len() > 3 {
            break;
        }
    }
    // Sections past this file's end show the other file's bytes.
    scene.large.go_to(LENGTH + VIEW_BYTES as u64);
    assert_eq!(scene.large.start, (LENGTH + VIEW_BYTES as u64) / 16 * 16);
    let shown = visible(&mut scene);
    assert!(shown.contains("54 41 49 4C"), "{shown}");
}
