use super::*;
use archivefs_core::memory_card_inventory::restore_guard::CardWriteLease;
use archivefs_core::save_snapshots::tree_restore::safety::DirectorySaveBinding;
use std::fs;

struct NoEmulator;
impl QuiescenceProvider for NoEmulator {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

#[test]
fn the_page_steps_back_up_restore_and_undo_one_games_copy() {
    let dir = tempfile::tempdir().unwrap();
    let folders = Folders {
        copies: dir.path().join("game-working"),
        snapshots: dir.path().join("snapshots"),
        journals: dir.path().join("journals"),
        status: dir.path().join("status"),
        destination: None,
        automatic: true,
        keep: 3,
    };
    let game = dir.path().join("Game.crt");
    let folder = folders.copies.join("0123456789abcdef01234567");
    fs::create_dir_all(&folder).unwrap();
    let copy = folder.join("Game.crt");
    fs::write(&copy, b"good progress").unwrap();
    fs::write(
        folder.join("emuwiz-played-from-0123456789abcdef.json"),
        serde_json::to_vec(&game).unwrap(),
    )
    .unwrap();
    let step = |step| {
        run_with(
            &folders,
            Job {
                game: game.clone(),
                platform: "Commodore 64".into(),
                beside: Vec::new(),
                step,
            },
            &NoEmulator,
            &|_| Vec::new(),
        )
    };
    let looked = step(Step::Look);
    assert!(looked.result.is_none());
    // A cartridge: no disks are looked for beside it.
    assert!(looked.found.is_empty() && looked.added.is_none());
    assert_eq!(looked.copies[0].folder, folder);

    let made = step(Step::BackUp(folder.clone()));
    assert!(made.result.unwrap().unwrap().contains("Backed up"));
    fs::write(&copy, b"later progress").unwrap();
    let backup = made.copies[0].backups[0].snapshot.clone();
    let previewed = step(Step::Preview(Box::new(backup)));
    assert_eq!(fs::read(&copy).unwrap(), b"later progress");
    let confirm = previewed.confirm.unwrap();
    assert_eq!(
        confirm.preview.files_to_replace,
        [
            PathBuf::from("Game.crt"),
            PathBuf::from("emuwiz-played-from-0123456789abcdef.json"),
        ]
    );

    let restored = step(Step::Restore(confirm.clone()));
    restored.result.unwrap().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"good progress");
    // The same confirmation is not good for a second time.
    fs::write(&copy, b"played since").unwrap();
    assert!(step(Step::Restore(confirm)).result.unwrap().is_err());
    let journal = restored.copies[0].journal.clone().unwrap();
    assert!(
        step(Step::Undo(Box::new(journal.clone())))
            .result
            .unwrap()
            .is_err()
    );
    assert_eq!(fs::read(&copy).unwrap(), b"played since");
    fs::write(&copy, b"good progress").unwrap();
    step(Step::Undo(Box::new(journal))).result.unwrap().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"later progress");
}

fn found_texts(state: &State) -> (String, Option<(&'static str, Step)>) {
    let mut chosen = state.chosen_by_name.clone();
    let context = egui::Context::default();
    let mut step = None;
    let output = context.run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            step = found_disks(ui, state, &mut chosen, "Trinity", false);
        });
    });
    fn add(shape: &egui::Shape, found: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                found.push_str(text.galley.text());
                found.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, found)),
            _ => {}
        }
    }
    let mut found = String::new();
    for shape in &output.shapes {
        add(&shape.shape, &mut found);
    }
    (found, step)
}

fn found_disk(name: &str, found_by: kept_copies::FoundBy, offered: bool) -> FoundDisk {
    FoundDisk {
        disk: PathBuf::from(format!("/games/{name}")),
        name: name.into(),
        bytes: 174_848,
        found_by,
        offered,
        named_with_game: false,
    }
}

/// Owner decision 2026-12-03: a disk found by its name alone is offered as a
/// clearly labelled, unverified suggestion, added only when ticked; the
/// preview names every file and the game it would join.
#[test]
fn disks_found_beside_a_game_are_listed_with_why_and_name_only_ones_need_a_tick() {
    const { assert!(OFFER_DISKS_FOUND_BY_NAME) };
    let verified = kept_copies::FoundBy::Dat {
        game: "Trinity (1986)(Infocom)".into(),
        catalogue: "tosec-c64".into(),
    };
    let mut state = State {
        found: vec![
            found_disk("Trinity (Side C).d64", verified, true),
            found_disk("Trinity (Side D).d64", kept_copies::FoundBy::Name, true),
        ],
        ..State::default()
    };
    let (text, step) = found_texts(&state);
    assert!(step.is_none());
    assert!(text.contains(FOUND_HEADING), "{text}");
    assert!(text.contains("never rebuilt by itself"), "{text}");
    let line =
        |text: &str, name: &str| text.lines().find(|l| l.contains(name)).unwrap().to_string();
    let side_c = line(&text, "Trinity (Side C)");
    assert!(
        side_c.contains("joins Trinity as one of its disks"),
        "{text}"
    );
    assert!(side_c.contains("verified: tosec-c64"), "{text}");
    let side_d = line(&text, "Trinity (Side D)");
    assert!(
        side_d.contains("found beside the game by its name"),
        "{text}"
    );
    assert!(side_d.contains("unverified suggestion"), "{text}");
    assert!(!side_d.contains("verified:"), "{text}");
    assert!(text.contains("added only if you tick it"), "{text}");
    // Not ticked: the preview copies only the verified disk.
    state.reviewing_add = true;
    let (text, _) = found_texts(&state);
    assert!(
        text.contains("Copied into the private copy of Trinity:"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("• Trinity (Side C).d64")),
        "{text}"
    );
    assert!(
        !text
            .lines()
            .any(|l| l.starts_with("• Trinity (Side D).d64")),
        "{text}"
    );
    assert!(text.contains("no disk there is overwritten"), "{text}");
    assert!(
        text.contains("Confirm add") && text.contains("Cancel"),
        "{text}"
    );
    // Ticked: named in the preview, with what it is.
    state
        .chosen_by_name
        .insert(PathBuf::from("/games/Trinity (Side D).d64"));
    let (text, _) = found_texts(&state);
    let previewed = line(
        &text
            .lines()
            .filter(|l| l.starts_with('•'))
            .collect::<Vec<_>>()
            .join("\n"),
        "Side D",
    );
    assert!(previewed.contains("unverified suggestion"), "{text}");
    // Only a name-only disk, not ticked: nothing to add.
    state.found.remove(0);
    state.chosen_by_name.clear();
    state.reviewing_add = false;
    let (text, _) = found_texts(&state);
    assert!(!text.contains("Add to private copy"), "{text}");
}

fn offer_texts(found: &FoundDisk) -> String {
    let context = egui::Context::default();
    let output = context.run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            let mut accepted = false;
            let choice = launch_offer_shown(ui, found, "Trinity", false, &mut accepted);
            assert_eq!(choice, None, "not clicked");
        });
    });
    let mut text = String::new();
    fn add(shape: &egui::Shape, found: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                found.push_str(text.galley.text());
                found.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, found)),
            _ => {}
        }
    }
    for shape in &output.shapes {
        add(&shape.shape, &mut text);
    }
    text
}

/// Owner decision 2026-12-03: started from a disk not in the copy, the game's
/// page previews adding it (a name-only match said to be unverified), and
/// one button adds it by the Saves page's step and plays.
#[test]
fn a_disk_not_in_the_copy_is_offered_on_the_games_page_to_add_and_play() {
    let by_name = found_disk("Trinity (Side C).d64", kept_copies::FoundBy::Name, true);
    let text = offer_texts(&by_name);
    assert!(text.contains(NOT_IN_COPY_HEADING), "{text}");
    assert!(text.contains("Trinity (Side C).d64"), "{text}");
    assert!(text.contains("joins Trinity as one of its disks"), "{text}");
    assert!(text.contains("unverified suggestion"), "{text}");
    assert!(
        text.contains("A backup of the copy is made first"),
        "{text}"
    );
    assert!(text.contains("nothing already in it changes"), "{text}");
    assert!(text.contains("Undo is on the game's Saves page"), "{text}");
    assert!(text.contains(ADD_AND_PLAY), "{text}");
    assert!(text.contains(NOT_NOW), "{text}");
    assert!(text.contains(ACCEPT_UNVERIFIED), "{text}");
    let verified = found_disk(
        "Trinity (Side C).d64",
        kept_copies::FoundBy::Dat {
            game: "Trinity (1986)(Infocom)".into(),
            catalogue: "tosec-c64".into(),
        },
        true,
    );
    let text = offer_texts(&verified);
    assert!(text.contains("verified: tosec-c64"), "{text}");
    assert!(!text.contains("unverified"), "{text}");
    assert!(
        !text.contains(ACCEPT_UNVERIFIED),
        "no tick for a verified disk"
    );
}

/// The offer driven the way Big Picture drives a page (its D-pad moves focus,
/// Select is Enter): one frame per press, `accepted` kept between them.
struct Pad {
    context: egui::Context,
    accepted: bool,
    pressed: Vec<egui::Event>,
    /// Focus to move on in the next frame, as Big Picture does in its frame.
    move_next: bool,
}

impl Pad {
    fn new() -> Self {
        Self {
            context: egui::Context::default(),
            accepted: false,
            pressed: Vec::new(),
            move_next: false,
        }
    }
    fn frame(&mut self, found: &FoundDisk) -> Option<OfferChoice> {
        let input = egui::RawInput {
            events: std::mem::take(&mut self.pressed),
            ..egui::RawInput::default()
        };
        let mut choice = None;
        let accepted = &mut self.accepted;
        let move_next = std::mem::take(&mut self.move_next);
        let _ = self.context.run(input, |context| {
            if move_next {
                context.memory_mut(|memory| memory.move_focus(egui::FocusDirection::Next));
            }
            egui::CentralPanel::default().show(context, |ui| {
                choice = launch_offer_shown(ui, found, "Trinity", false, accepted);
            });
        });
        choice
    }
    fn key(&mut self, key: egui::Key, found: &FoundDisk) -> Option<OfferChoice> {
        for pressed in [true, false] {
            self.pressed.push(egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let choice = self.frame(found);
        // A press acts on the frame after focus lands, as in Big Picture.
        choice.or_else(|| self.frame(found))
    }
    /// D-pad down: focus to the next control.
    fn next(&mut self, found: &FoundDisk) {
        self.context
            .memory_mut(|memory| memory.move_focus(egui::FocusDirection::Next));
        self.move_next = true;
        assert_eq!(self.frame(found), None);
        assert!(self.context.memory(|m| m.focused()).is_some());
    }
    fn select(&mut self, found: &FoundDisk) -> Option<OfferChoice> {
        self.key(egui::Key::Enter, found)
    }
}

/// Owner 2026-12-03: in Big Picture the offer is used with a controller. An
/// unverified disk needs its tick before Add can be pressed; Add then asks
/// to add and play; "Not now" changes nothing.
#[test]
fn the_offer_is_used_with_a_controller_and_an_unverified_disk_needs_its_tick() {
    let by_name = found_disk("Trinity (Side C).d64", kept_copies::FoundBy::Name, true);
    let mut pad = Pad::new();
    assert_eq!(pad.frame(&by_name), None);
    // First control: the tick. Add is not pressable before it.
    pad.next(&by_name);
    pad.next(&by_name);
    assert_eq!(
        pad.select(&by_name),
        Some(OfferChoice::NotNow),
        "Add is skipped while off"
    );
    assert!(!pad.accepted);
    let mut pad = Pad::new();
    let _ = pad.frame(&by_name);
    pad.next(&by_name);
    assert_eq!(pad.select(&by_name), None);
    assert!(pad.accepted, "Select ticks it");
    pad.next(&by_name);
    assert_eq!(pad.select(&by_name), Some(OfferChoice::AddAndPlay));
    // A verified disk: Add is the first control, no tick asked for.
    let verified = found_disk(
        "Trinity (Side C).d64",
        kept_copies::FoundBy::Dat {
            game: "Trinity (1986)(Infocom)".into(),
            catalogue: "tosec-c64".into(),
        },
        true,
    );
    let mut pad = Pad::new();
    let _ = pad.frame(&verified);
    pad.next(&verified);
    assert_eq!(pad.select(&verified), Some(OfferChoice::AddAndPlay));
    let mut pad = Pad::new();
    let _ = pad.frame(&verified);
    pad.next(&verified);
    pad.next(&verified);
    assert_eq!(pad.select(&verified), Some(OfferChoice::NotNow));
}
