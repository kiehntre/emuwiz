//! Synthetic saves in temporary folders only.

use super::associate::*;
use super::preserve::*;
use super::states::{Slot, screenshot};
use super::*;
use crate::memory_card_manager::sha256_hex;
use crate::memory_card_manager::tests::{icon_sys, ps1_card, ps1_save};
use std::io::Write;
use std::os::unix::fs::symlink;

/// A DuckStation state: header, game path, screenshot.
pub(super) fn duckstation_state(
    title: &str,
    serial: &str,
    game: &str,
    compression: u32,
    stored: &[u8],
    (width, height): (u32, u32),
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(0x4343_5544u32.to_le_bytes());
    bytes.extend(94u32.to_le_bytes());
    let mut field = title.as_bytes().to_vec();
    field.resize(128, 0);
    bytes.extend(&field);
    let mut field = serial.as_bytes().to_vec();
    field.resize(32, 0);
    bytes.extend(&field);
    let path_at = 224u32;
    let shot_at = path_at + game.len() as u32;
    for word in [
        game.len() as u32,
        path_at,
        0,
        compression,
        width,
        height,
        stored.len() as u32,
        shot_at,
        2,
        0,
        0,
        0,
        0,
        0,
    ] {
        bytes.extend(word.to_le_bytes());
    }
    assert_eq!(bytes.len(), 224);
    bytes.extend(game.as_bytes());
    bytes.extend(stored);
    bytes
}

/// A PCSX2 state: a ZIP with a version record and, perhaps, a screenshot.
fn pcsx2_state(path: &Path, picture: Option<(u32, u32)>) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer
        .start_file("PCSX2 Savestate Version.id", stored)
        .unwrap();
    writer.write_all(&[0; 4]).unwrap();
    if let Some((width, height)) = picture {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([200, 10, 20, 0]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        writer.start_file("Screenshot.png", stored).unwrap();
        writer.write_all(png.get_ref()).unwrap();
    }
    writer.finish().unwrap();
}

struct World {
    dir: tempfile::TempDir,
    roots: SearchRoots,
}

impl World {
    fn path(&self, rest: &str) -> PathBuf {
        self.dir.path().join(rest)
    }

    fn write(&self, rest: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(rest);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Every file under the emulators' folders, with its content.
    fn originals(&self) -> BTreeMap<PathBuf, String> {
        fn walk(folder: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    let meta = fs::metadata(&path).unwrap();
                    out.insert(
                        path.clone(),
                        format!(
                            "{} {} {}",
                            sha256_hex(&fs::read(&path).unwrap()),
                            meta.mtime_nsec(),
                            meta.ino()
                        ),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.path("emulators"), &mut out);
        out
    }
}

/// Two DuckStation installs (one with folders set in its settings), one PCSX2
/// with a moved state folder and a folder card, and a RetroArch PS1 card.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("emulators");
    let world = World {
        roots: SearchRoots {
            profiles: vec![
                EmulatorProfile {
                    emulator: StateEmulator::DuckStation,
                    root: root.join("duck-portable"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::DuckStation,
                    root: root.join("duck-custom"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::Pcsx2,
                    root: root.join("pcsx2"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::Pcsx2,
                    root: root.join("not-installed"),
                },
            ],
            standard: Some((
                root.join("home"),
                root.join("home/.config"),
                root.join("home/.local/share"),
            )),
            rpcs3_storage: Vec::new(),
            guard: Guard::default(),
            game_indexes: vec![dir.path().join("GameIndex.yaml")],
            retroarch_configs: vec![root.join("home/.config/retroarch")],
        },
        dir,
    };
    world.write(
        "emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd",
        &ps1_card(&[ps1_save("BESLES-03784STAR", 1, "STAR RACER A")]),
    );
    world.write(
        "emulators/duck-portable/savestates/SLES-03784_resume.sav",
        &duckstation_state(
            "Star Racer",
            "SLES-03784",
            "/games/psx/Star Racer (EU).chd",
            0,
            &[9; 16],
            (2, 2),
        ),
    );
    world.write(
        "emulators/duck-custom/settings.ini",
        b"[MemoryCards]\nDirectory = my cards\n[Folders]\nSaveStates = my states\n",
    );
    world.write(
        "emulators/duck-custom/my cards/shared.mcd",
        &ps1_card(&[ps1_save("BASLUS-00594SAVE", 2, "OTHER GAME")]),
    );
    world.write(
        "emulators/duck-custom/my states/SLUS-00594_3.sav",
        &duckstation_state("Other Game", "SLUS-00594", "", 0, &[], (0, 0)),
    );
    // Ignored: DuckStation is told to use other folders here.
    world.write(
        "emulators/duck-custom/memcards/old.mcd",
        &ps1_card(&[ps1_save("BASLUS-00001OLD", 1, "OLD")]),
    );
    world.write(
        "emulators/pcsx2/inis/PCSX2.ini",
        b"[Folders]\nSavestates = moved/states\nMemoryCards = memcards\n",
    );
    let states = world.path("emulators/pcsx2/moved/states");
    fs::create_dir_all(&states).unwrap();
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).01.p2s"), Some((64, 48)));
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).01.p2s.backup"), None);
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).resume.p2s"), None);
    world.write("emulators/pcsx2/moved/states/broken.p2s", b"not a zip");
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/_pcsx2_superblock",
        b"superblock",
    );
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/BASLUS-20915SNAKE/icon.sys",
        &icon_sys("SNAKE", 0),
    );
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/BASLUS-20915SNAKE/data",
        &[7; 3000],
    );
    world.write(
        "emulators/home/.config/retroarch/saves/Star Racer (EU).srm",
        &ps1_card(&[ps1_save("BESLES-03784STAR", 1, "STAR RACER B")]),
    );
    world.write(
        "GameIndex.yaml",
        b"# comment\nSLUS-20914:\n  name: \"Wrong\"\nSLUS-20915:\n  name: \"Snake Game 3\"\n  region: \"NTSC-U\"\n",
    );
    world
}

fn game<'a>(games: &'a [GameSaves], code: &str) -> &'a GameSaves {
    games
        .iter()
        .find(|game| game.product_code.as_deref() == Some(code))
        .unwrap_or_else(|| panic!("no group for {code}: {games:#?}"))
}

#[test]
fn finds_saves_and_states_of_every_install_where_its_settings_say() {
    let world = world();
    let before = world.originals();
    let library = load(&world.roots);
    let games = by_game(&library);

    let star = game(&games, "SLES-03784");
    // DuckStation card, RetroArch card and the state, in one place.
    assert_eq!(star.entries.len(), 3);
    assert_eq!(star.title, "Star Racer");
    let emulators: BTreeSet<&str> = star
        .entries
        .iter()
        .map(|at| library.entries[*at].emulator.as_str())
        .collect();
    assert_eq!(emulators, BTreeSet::from(["DuckStation", "RetroArch"]));
    let state = star
        .entries
        .iter()
        .map(|at| &library.entries[*at])
        .find(|entry| entry.is_state())
        .unwrap();
    assert_eq!(
        state.kind,
        EntryKind::State {
            slot: Slot::Resume,
            version: Some(94),
            game_file: Some(PathBuf::from("/games/psx/Star Racer (EU).chd")),
        }
    );

    assert_eq!(game(&games, "SLUS-00594").entries.len(), 2);
    assert!(
        !games
            .iter()
            .any(|game| game.product_code.as_deref() == Some("SLUS-00001")),
        "a folder the install does not use was read"
    );
    let snake = game(&games, "SLUS-20915");
    assert_eq!(snake.title, "Snake Game 3");
    let labels: Vec<String> = snake
        .entries
        .iter()
        .filter_map(|at| match &library.entries[*at].kind {
            EntryKind::State { slot, .. } => Some(slot.label()),
            EntryKind::CardSave { .. } => None,
        })
        .collect();
    assert_eq!(snake.entries.len(), 4);
    for expected in ["Slot 1", "Slot 1 (previous)", "Resume point"] {
        assert!(labels.iter().any(|label| label == expected), "{labels:?}");
    }
    assert!(
        library
            .problems
            .iter()
            .any(|problem| problem.contains("broken.p2s")),
        "{:?}",
        library.problems
    );
    assert_eq!(world.originals(), before);
}

#[test]
fn empty_and_missing_folders_are_ordinary() {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["duck/memcards", "duck/savestates"] {
        fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    let library = load(&SearchRoots {
        profiles: [StateEmulator::DuckStation, StateEmulator::Pcsx2]
            .into_iter()
            .zip(["duck", "absent"])
            .map(|(emulator, name)| EmulatorProfile {
                emulator,
                root: dir.path().join(name),
            })
            .collect(),
        ..SearchRoots::default()
    });
    assert!(library.entries.is_empty() && library.problems.is_empty());
}

#[test]
fn a_portable_install_is_found_through_its_launcher_link() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("Apps/Duck");
    fs::create_dir_all(&install).unwrap();
    fs::write(install.join("Duck.AppImage"), b"").unwrap();
    let launcher = dir.path().join("duckstation");
    symlink(install.join("Duck.AppImage"), &launcher).unwrap();
    assert_eq!(portable_folder(&launcher, "portable.txt"), None);
    fs::write(install.join("portable.txt"), b"").unwrap();
    assert_eq!(
        portable_folder(&launcher, "portable.txt"),
        Some(fs::canonicalize(&install).unwrap())
    );
}

#[test]
fn screenshots_are_read_and_damage_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let duck = StateEmulator::DuckStation;
    let pixels: Vec<u8> = (0..16).collect();
    let mut opaque = pixels.clone();
    opaque.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);

    let zstd = zstd::encode_all(&pixels[..], 1).unwrap();
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    zlib.write_all(&pixels).unwrap();
    let zlib = zlib.finish().unwrap();
    for (name, kind, stored) in [
        ("plain", 0, &pixels),
        ("zlib", 1, &zlib),
        ("zstd", 2, &zstd),
    ] {
        let path = at(name);
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (2, 2)),
        )
        .unwrap();
        let shot = screenshot(duck, &path).unwrap().unwrap();
        assert_eq!((shot.width, shot.height), (2, 2), "{name}");
        assert_eq!(shot.rgba, opaque, "{name}");
        // The size in the header disagreeing with the pixels: no picture.
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (1, 2)),
        )
        .unwrap();
        assert_eq!(screenshot(duck, &path).unwrap(), None, "{name}");
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (u32::MAX, 2)),
        )
        .unwrap();
        assert_eq!(screenshot(duck, &path).unwrap(), None, "{name}");
    }
    // Offsets past the end of the file.
    let mut bytes = duckstation_state("T", "SLUS-00001", "/g", 0, &pixels, (2, 2));
    bytes.truncate(230);
    fs::write(at("short"), &bytes).unwrap();
    assert_eq!(screenshot(duck, &at("short")).unwrap(), None);
    fs::write(at("tiny"), b"DUCC").unwrap();
    assert!(states::read_state(duck, &at("tiny")).is_err());
    fs::write(at("gba.sav"), [0; 4096]).unwrap();
    assert!(states::read_state(duck, &at("gba.sav")).is_err());
    symlink(at("plain"), at("link")).unwrap();
    assert!(states::read_state(duck, &at("link")).is_err());

    let state = at("SLUS-20915 (AA31B5BF).01.p2s");
    pcsx2_state(&state, Some((64, 48)));
    let shot = screenshot(StateEmulator::Pcsx2, &state).unwrap().unwrap();
    assert_eq!(shot.width * 48, shot.height * 64);
    assert_eq!(&shot.rgba[..4], [200, 10, 20, 255]);
    let huge = at("huge.p2s");
    pcsx2_state(&huge, Some((5000, 1)));
    assert!(screenshot(StateEmulator::Pcsx2, &huge).is_err());
}

#[test]
fn a_renamed_pcsx2_state_gives_no_disc_code() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "my state.p2s",
        "SLUS-2091 (AA31B5BF).01.p2s",
        "SLUS-20915 (nothex!!).01.p2s",
        "SLUS-20915.01.p2s",
    ] {
        let path = dir.path().join(name);
        pcsx2_state(&path, None);
        let info = states::read_state(StateEmulator::Pcsx2, &path).unwrap();
        assert_eq!(info.product_code, None, "{name}");
    }
}

fn library_game(id: i64, title: &str, path: &Path, platform: CardPlatform) -> LibraryGame {
    LibraryGame {
        id,
        title: title.to_string(),
        path: path.to_path_buf(),
        platform,
        verified_codes: Vec::new(),
    }
}

fn tie(library: &SaveLibrary, game: &GameSaves, games: &[LibraryGame], links: &Links) -> Tied {
    let mounts = storage::Mounts::live();
    tied(&associate(
        library,
        game,
        &LibraryIndex::new(games, links, mounts),
        links,
    ))
}

/// The strength, and the copies that have it.
#[derive(Debug, PartialEq, Eq)]
struct Tied {
    strength: Strength,
    games: Vec<i64>,
}

fn tied(found: &Association) -> Tied {
    Tied {
        strength: found.strength,
        games: found
            .copies
            .iter()
            .filter(|copy| copy.strength == found.strength)
            .map(|copy| copy.id)
            .collect(),
    }
}

#[test]
fn a_tie_is_only_as_strong_as_its_evidence() {
    use CardPlatform::{PlayStation, PlayStation2};
    let world = world();
    let library = load(&world.roots);
    let groups = by_game(&library);
    let star = game(&groups, "SLES-03784");
    let other = game(&groups, "SLUS-00594");
    let none = Links::default();

    assert_eq!(
        tie(&library, star, &[], &none).strength,
        Strength::NotInLibrary
    );

    // A name is a suggestion, and only on the same console.
    let mut named = library_game(
        1,
        "Star Racer (Europe)",
        Path::new("/elsewhere/star.chd"),
        PlayStation,
    );
    let found = tie(&library, star, &[named.clone()], &none);
    assert_eq!(
        (found.strength, found.games),
        (Strength::PossibleByName, vec![1])
    );
    named.platform = PlayStation2;
    assert_eq!(
        tie(&library, star, &[named.clone()], &none).strength,
        Strength::NotInLibrary
    );
    // …and never when that game's own disc code is known to be another.
    named.platform = PlayStation;
    named.verified_codes = vec!["SLES_999.99".into()];
    assert_eq!(
        tie(&library, star, &[named.clone()], &none).strength,
        Strength::NotInLibrary
    );

    // The exact file the emulator wrote into its state beats a name.
    let recorded = library_game(
        2,
        "Something Else",
        Path::new("/games/psx/Star Racer (EU).chd"),
        PlayStation,
    );
    named.verified_codes.clear();
    let found = tie(&library, star, &[named.clone(), recorded.clone()], &none);
    assert_eq!(
        (found.strength, found.games),
        (Strength::RecordedByEmulator, vec![2])
    );
    // Unless that file is known to be another disc.
    let mut replaced = recorded.clone();
    replaced.verified_codes = vec!["SLES-11111".into()];
    assert_eq!(
        tie(&library, star, &[replaced], &none).strength,
        Strength::NotInLibrary
    );

    // A verified disc code beats both, in any spelling, and lists every copy.
    let verified = |id| LibraryGame {
        verified_codes: vec!["SLES_037.84".into()],
        ..library_game(id, "Star", Path::new("/copy"), PlayStation)
    };
    let found = tie(
        &library,
        star,
        &[named, recorded, verified(7), verified(8)],
        &none,
    );
    assert_eq!(
        (found.strength, found.games),
        (Strength::DiscVerified, vec![7, 8])
    );
    // The same digits on the other console are another game.
    let mut ps2 = verified(9);
    ps2.platform = PlayStation2;
    assert_eq!(
        tie(&library, star, &[ps2], &none).strength,
        Strength::NotInLibrary
    );

    // The person's own link, remembered across a reload, and removable.
    let file = world.write("games/other.chd", b"x");
    let mine = [library_game(4, "Unrelated Name", &file, PlayStation)];
    let mut links = Links::default();
    links.choose(other, &file);
    let at = world.path("data/links.json");
    links.save(&at).unwrap();
    let mut links = Links::load(&at).unwrap();
    assert_eq!(
        tie(&library, other, &mine, &links).strength,
        Strength::ChosenByYou
    );
    links.unlink(other);
    assert_eq!(
        tie(&library, other, &mine, &links).strength,
        Strength::NotInLibrary
    );
}

/// A card alone, with a title and file name that match nothing.
#[test]
fn a_card_without_a_state_gets_suggestions_never_a_match() {
    let world = world();
    let retroarch = world.path("emulators/home/.config/retroarch");
    world.write(
        "emulators/duck-portable/memcards/shared.mcd",
        &ps1_card(&[ps1_save("BASLUS-00404SAVE", 1, "ZZZ")]),
    );
    let ps1 = CardPlatform::PlayStation;
    let listed = library_game(1, "Renamed", Path::new("/g/listed.chd"), ps1);
    let named = library_game(2, "Sky Ace 2 (NA)", Path::new("/g/named.chd"), ps1);
    let games = [listed.clone(), named.clone()];
    let none = Links::default();
    let of = |games: &[LibraryGame]| {
        let library = load(&world.roots);
        let groups = by_game(&library);
        let found = tie(&library, game(&groups, "SLUS-00404"), games, &none);
        (found.strength, found.games)
    };
    assert_eq!(of(&games), (Strength::NotInLibrary, vec![]));

    world.write(
        "emulators/home/.config/retroarch/database/rdb/Sony - PlayStation.rdb",
        &catalogue::tests::rdb(&[
            ("SLUS-00404", "Sky Ace 2 (USA)"),
            ("SLUS-00405", "Sky Ace 3 (USA)"),
        ]),
    );
    assert_eq!(of(&games), (Strength::SuggestedByCatalogue, vec![2]));
    // A list in the folder RetroArch is told to use; its file comes first.
    world.write(
        "emulators/home/lists/Sony - PlayStation.lpl",
        br#"{"items":[{"path":"/g/listed.chd","crc32":"SLUS-00404|serial"},
            {"path":"/g/gone.chd","crc32":"SLUS-00404|serial"}]}"#,
    );
    fs::write(
        retroarch.join("retroarch.cfg"),
        "playlist_directory = \"~/lists\"\nsavefile_directory = \"~/ra saves\"\n",
    )
    .unwrap();
    assert_eq!(of(&games), (Strength::SuggestedByCatalogue, vec![1, 2]));
    assert!(!Strength::SuggestedByCatalogue.is_link());
    // A file known to be another disc, or of the other console, is dropped.
    let mut other = listed;
    other.verified_codes = vec!["SLUS-99999".into()];
    let mut ps2 = named;
    ps2.platform = CardPlatform::PlayStation2;
    assert_eq!(of(&[other, ps2]), (Strength::NotInLibrary, vec![]));

    // RetroArch's own save folder is used, and only those card folders.
    world.write(
        "emulators/home/ra saves/Core/Tanks (USA).srm",
        &ps1_card(&[ps1_save("BASLUS-00777SAVE", 1, "TANKS")]),
    );
    let library = load(&world.roots);
    game(&by_game(&library), "SLUS-00777");
}

/// A card-only PS1 game with copies on local disks and on a Ratarmount mount.
struct Copies {
    world: World,
    table: String,
}

impl Copies {
    fn new() -> Self {
        let world = world();
        world.write(
            "emulators/duck-portable/memcards/shared.mcd",
            &ps1_card(&[ps1_save("BASLUS-00404SAVE", 1, "ZZZ")]),
        );
        let mount = fs::canonicalize(world.dir.path())
            .unwrap()
            .join("ratarmount");
        for file in [
            "psx/Sky Ace 2 (NA).chd",
            "ps/Sky Ace 2 (NA).chd",
            "ratarmount/Sky Ace 2 (NA).chd",
        ] {
            world.write(file, b"game");
        }
        // As RetroArch lists it: only the mounted copy.
        world.write(
            "emulators/home/.config/retroarch/playlists/Sony - PlayStation.lpl",
            serde_json::json!({"items": [{
                "path": mount.join("Sky Ace 2 (NA).chd"),
                "crc32": "SLUS-00404|serial",
            }]})
            .to_string()
            .as_bytes(),
        );
        // Only the name on the card ties the local copies.
        fs::rename(
            world.path("emulators/duck-portable/memcards/shared.mcd"),
            world.path("emulators/duck-portable/memcards/Sky Ace 2 (USA)_1.mcd"),
        )
        .unwrap();
        let table = format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            mount.display()
        );
        Self { world, table }
    }

    fn mounts(&self) -> storage::Mounts {
        storage::Mounts::parse(self.table.as_bytes())
    }

    fn file(&self, folder: &str) -> PathBuf {
        fs::canonicalize(self.world.dir.path())
            .unwrap()
            .join(folder)
            .join("Sky Ace 2 (NA).chd")
    }

    fn game(&self, id: i64, folder: &str) -> LibraryGame {
        library_game(
            id,
            "Sky Ace 2 (NA)",
            &self.file(folder),
            CardPlatform::PlayStation,
        )
    }

    fn copies(
        &self,
        games: &[LibraryGame],
        links: &Links,
    ) -> Vec<(i64, Strength, storage::Storage)> {
        self.copies_on(games, links, self.mounts())
    }

    fn copies_on(
        &self,
        games: &[LibraryGame],
        links: &Links,
        mounts: storage::Mounts,
    ) -> Vec<(i64, Strength, storage::Storage)> {
        let library = load(&self.world.roots);
        let groups = by_game(&library);
        let index = LibraryIndex::new(games, links, mounts);
        associate(&library, game(&groups, "SLUS-00404"), &index, links)
            .copies
            .iter()
            .map(|copy| (copy.id, copy.strength, copy.storage))
            .collect()
    }
}

#[test]
fn local_copies_come_first_and_every_copy_is_judged_alone() {
    use Strength::{DiscChecked, PossibleByName, SuggestedByCatalogue};
    use storage::Storage::{Local, Remote, Unknown};
    let copies = Copies::new();
    let none = Links::default();
    let remote = copies.game(1, "ratarmount");
    let local = copies.game(2, "psx");
    let local_too = copies.game(3, "ps");
    let all = [remote.clone(), local.clone(), local_too.clone()];

    // Both kinds: local first, though RetroArch lists only the remote one.
    assert_eq!(
        copies.copies(&all, &none),
        [
            (2, PossibleByName, Local),
            (3, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
    // One kind only.
    assert_eq!(
        copies.copies(&[local.clone()], &none),
        [(2, PossibleByName, Local)]
    );
    assert_eq!(
        copies.copies(&[remote.clone()], &none),
        [(1, SuggestedByCatalogue, Remote)]
    );
    // Remote storage that is connected no longer, with nothing at its place.
    let mut gone = remote.clone();
    gone.path = copies.file("ratarmount").with_file_name("gone.chd");
    gone.title = "Sky Ace 2 (USA)".into();
    let unmounted = storage::Mounts::parse(b"1 1 0:1 / / rw - ext4 /dev/a rw\n");
    assert_eq!(
        copies.copies_on(&[gone.clone(), local.clone()], &none, unmounted.clone()),
        [(2, PossibleByName, Local), (1, PossibleByName, Unknown)]
    );
    // …or mounted but dead: still known to be remote, and not looked at.
    assert_eq!(copies.copies(&[gone], &none), [(1, PossibleByName, Remote)]);

    // A checked remote copy confirms itself alone.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &remote.path,
        "SLUS-00404",
        &copies.mounts(),
    ));
    assert_eq!(
        copies.copies(&all, &links),
        [
            (1, DiscChecked, Remote),
            (2, PossibleByName, Local),
            (3, PossibleByName, Local)
        ]
    );
    // Not after a restart, nor on another mount, nor for a local file that
    // has come to be at the same path.
    let at = copies.world.path("data/links.json");
    links.save(&at).unwrap();
    assert_eq!(
        copies.copies(&[remote.clone()], &Links::load(&at).unwrap()),
        [(1, SuggestedByCatalogue, Remote)]
    );
    let again = copies.table.replace("2 1 0:2", "7 1 0:7");
    assert_eq!(
        copies.copies_on(
            &[remote.clone()],
            &links,
            storage::Mounts::parse(again.as_bytes())
        ),
        [(1, SuggestedByCatalogue, Remote)]
    );
    assert_eq!(
        copies.copies_on(&[remote.clone()], &links, unmounted.clone()),
        [(1, SuggestedByCatalogue, Local)]
    );

    // A checked local copy confirms neither the remote one nor its twin, and
    // is remembered only as that local file.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &local.path,
        "SLUS_004.04",
        &copies.mounts(),
    ));
    links.save(&at).unwrap();
    let links = Links::load(&at).unwrap();
    assert_eq!(
        copies.copies(&all, &links),
        [
            (2, DiscChecked, Local),
            (3, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
    let over = format!(
        "{}5 1 0:5 / {} rw - fuse FuseMount rw\n",
        copies.table,
        local.path.parent().unwrap().display()
    );
    assert_eq!(
        copies.copies_on(&[local], &links, storage::Mounts::parse(over.as_bytes())),
        [(2, PossibleByName, Remote)]
    );

    // A copy found to be another disc goes; the others stay.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &local_too.path,
        "SLUS-99999",
        &copies.mounts(),
    ));
    assert_eq!(
        copies.copies(&all, &links),
        [
            (2, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
}

/// RetroArch told to keep saves in `folder`, which the world then has.
fn retroarch_saves(world: &World, folder: &Path) {
    let config = world.path("emulators/home/.config/retroarch");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("retroarch.cfg"),
        format!("savefile_directory = \"{}\"\n", folder.display()),
    )
    .unwrap();
}

/// Its access time tells whether a folder was listed.
fn age(path: &Path) -> std::time::SystemTime {
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_accessed(old))
        .unwrap();
    old
}

fn accessed(path: &Path) -> std::time::SystemTime {
    fs::metadata(path).unwrap().accessed().unwrap()
}

#[test]
fn only_local_save_folders_are_looked_into_and_the_others_are_named() {
    use storage::{Mounts, Storage};
    let mut world = world();
    let root = fs::canonicalize(world.dir.path()).unwrap();
    for folder in ["kept/Core", "kept"] {
        world.write(
            &format!("{folder}/Tanks (USA).srm"),
            &ps1_card(&[ps1_save("BASLUS-00777SAVE", 1, "TANKS")]),
        );
    }
    let kept = root.join("kept");
    retroarch_saves(&world, &kept);
    let table = |mounts: &[(&Path, &str)]| {
        let mut table = String::from("1 1 0:1 / / rw - ext4 /dev/a rw\n");
        for (at, (point, kind)) in mounts.iter().enumerate() {
            let at = at + 2;
            table += &format!("{at} 1 0:{at} / {} rw - {kind} rw\n", point.display());
        }
        Mounts::parse(table.as_bytes())
    };
    let look = |world: &mut World, mounts: Mounts| {
        world.roots.guard.fixed = Some(mounts);
        let library = load(&world.roots);
        let cards = library
            .cards
            .iter()
            .filter(|card| card.path.starts_with(&root.join("kept")))
            .count();
        (cards, library)
    };
    let others = |library: &SaveLibrary| library.cards.len();

    // Local.
    let (cards, library) = look(&mut world, table(&[]));
    assert_eq!((cards, library.skipped.as_slice()), (2, &[][..]));
    let everything = others(&library);

    // Remote, then a kind EmuWiz does not know: not listed, named, and
    // everything else is still found. Saves never go there either.
    for (kind, storage) in [
        ("fuse FuseMount", Storage::Remote),
        ("nfs4 host:/x", Storage::Remote),
        ("autofs systemd-1", Storage::Remote),
        ("fuse.mergerfs a:b", Storage::Unknown),
        ("fuse.something x", Storage::Unknown),
    ] {
        let untouched = age(&kept);
        let (cards, library) = look(&mut world, table(&[(&kept, kind)]));
        assert_eq!(cards, 0, "{kind}");
        assert_eq!(accessed(&kept), untouched, "{kind}");
        assert_eq!(others(&library), everything - 2);
        assert_eq!(library.skipped.len(), 1, "{:?}", library.skipped);
        let skipped = &library.skipped[0];
        assert_eq!((&skipped.path, skipped.storage), (&kept, storage));
        assert_eq!(skipped.what, "RetroArch save folder");
        assert!(library.save_folders.contains(&kept));
    }

    // No mount table: nothing is known to be local, so nothing is read.
    let (cards, library) = look(&mut world, Mounts::default());
    assert_eq!((cards, others(&library), library.entries.len()), (0, 0, 0));
    assert!(!library.skipped.is_empty());

    // Through a link, and a mount or link deeper inside.
    let link = root.join("link");
    symlink(&kept, &link).unwrap();
    retroarch_saves(&world, &link);
    let remote = |point: &Path| table(&[(point, "fuse FuseMount")]);
    let (cards, library) = look(&mut world, remote(&kept));
    assert_eq!((cards, library.skipped.len()), (0, 1));
    assert_eq!(library.skipped[0].path, link);
    retroarch_saves(&world, &kept);
    let core = kept.join("Core");
    let untouched = age(&core);
    let (cards, library) = look(&mut world, remote(&core));
    assert_eq!((cards, accessed(&core)), (1, untouched));
    assert!(library.skipped.iter().any(|skipped| skipped.path == core));
    world.write(
        "away/b.srm",
        &ps1_card(&[ps1_save("BASLUS-00778S", 1, "B")]),
    );
    symlink(root.join("away/b.srm"), kept.join("b.srm")).unwrap();
    let away = root.join("away");
    let (cards, library) = look(&mut world, remote(&away));
    assert_eq!(cards, 2);
    assert!(
        library
            .skipped
            .iter()
            .any(|skipped| skipped.path == kept.join("b.srm"))
    );

    // Not connected: named, as its storage may come back.
    let gone = root.join("gone/saves");
    retroarch_saves(&world, &gone);
    let (_, library) = look(&mut world, table(&[]));
    assert_eq!(library.skipped.len(), 1);
    assert_eq!(library.skipped[0].storage, Storage::Unknown);
    assert!(library.skipped[0].because.contains("may not be connected"));
    // Mounted but dead: remote, whatever is there.
    let (_, library) = look(&mut world, remote(&root.join("gone")));
    assert_eq!(library.skipped[0].storage, Storage::Remote);
}

#[test]
fn standard_and_emulator_folders_and_lists_are_guarded_too() {
    use storage::{Mounts, Storage};
    let mut world = world();
    let root = fs::canonicalize(world.dir.path())
        .unwrap()
        .join("emulators");
    let retroarch = root.join("home/.config/retroarch");
    for (folder, what) in [
        (retroarch.join("saves"), "Save or save folder"),
        (
            root.join("duck-custom/my cards"),
            "DuckStation memory cards",
        ),
        (
            root.join("duck-custom/my states"),
            "DuckStation save states",
        ),
        (root.join("pcsx2/memcards"), "PCSX2 memory cards"),
        (root.join("pcsx2/moved/states"), "PCSX2 save states"),
        (root.join("pcsx2"), "PCSX2 folder"),
    ] {
        let mounts = format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            folder.display().to_string().replace(' ', "\\040")
        );
        world.roots.guard.fixed = Some(Mounts::parse(mounts.as_bytes()));
        let untouched = age(&folder);
        let library = load(&world.roots);
        assert_eq!(accessed(&folder), untouched, "{}", folder.display());
        assert!(
            library
                .skipped
                .iter()
                .any(|skipped| fs::canonicalize(&skipped.path).unwrap() == folder
                    && skipped.what == what
                    && skipped.storage == Storage::Remote),
            "{what}: {:?}",
            library.skipped
        );
        assert!(library.entries.iter().all(|entry| {
            !fs::canonicalize(&entry.source)
                .unwrap()
                .starts_with(&folder)
        }));
    }

    // RetroArch's lists and settings.
    world.write(
        "emulators/home/.config/retroarch/retroarch.cfg",
        b"savefile_directory = \"/nowhere/at/all\"\n",
    );
    let mounts = format!(
        "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
        retroarch.display()
    );
    world.roots.guard.fixed = Some(Mounts::parse(mounts.as_bytes()));
    let library = load(&world.roots);
    let skipped = |what: &str| library.skipped.iter().any(|skipped| skipped.what == what);
    assert!(skipped("RetroArch settings") && !skipped("RetroArch save folder"));
}

#[test]
fn saves_without_a_code_are_never_tied_to_a_game() {
    let world = world();
    world.write(
        "emulators/duck-portable/memcards/nocode.mcd",
        &ps1_card(&[ps1_save("HOMEBREW", 1, "STAR RACER")]),
    );
    let library = load(&world.roots);
    let groups = by_game(&library);
    let group = groups.last().unwrap();
    assert_eq!(group.product_code, None);
    let games = [library_game(
        1,
        "Star Racer",
        Path::new("/a"),
        CardPlatform::PlayStation,
    )];
    assert_eq!(
        tie(&library, group, &games, &Links::default()).strength,
        Strength::NotInLibrary
    );
}

#[test]
fn a_damaged_links_file_is_an_error_not_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.json");
    assert_eq!(Links::load(&path).unwrap(), Links::default());
    fs::write(&path, b"{").unwrap();
    assert!(Links::load(&path).is_err());
    fs::write(&path, br#"{"format_version":9,"chosen":{},"checked":{}}"#).unwrap();
    assert!(Links::load(&path).is_err());
}

#[test]
fn titles_compare_without_tags_case_punctuation_or_articles() {
    for (a, b) in [
        ("Star Racer (Europe) (En,Fr)", "STAR RACER"),
        ("Legend of Dragoon, The (USA)", "The Legend of Dragoon"),
        (
            "Metal Gear Solid 3 - Snake Eater (USA)",
            "Metal Gear Solid 3: Snake Eater",
        ),
    ] {
        assert_eq!(plain_title(a), plain_title(b), "{a} / {b}");
    }
    assert_ne!(plain_title("Star Racer 2"), plain_title("Star Racer"));
}

#[test]
fn backups_and_exports_are_verified_copies_and_change_no_original() {
    let world = world();
    let before = world.originals();
    let library = load(&world.roots);
    let backups = world.path("data/backups");
    let exports = world.path("data/exports");
    let folders = &library.save_folders;

    let state = world.path("emulators/pcsx2/moved/states/SLUS-20915 (AA31B5BF).01.p2s");
    let describe = Describe {
        what: "Save state".into(),
        emulator: "PCSX2".into(),
        product_code: Some("SLUS-20915".into()),
        title: Some("Snake Game 3".into()),
    };
    let backup = back_up(&state, &describe, &backups, folders).unwrap();
    assert!(!backup.folder);
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    let card_backup = back_up(&card, &Describe::default(), &backups, folders).unwrap();
    assert!(card_backup.folder);
    assert_eq!(card_backup.files.len(), 3);
    let listed = list_backups(&backups);
    assert_eq!(listed.len(), 2);
    for backup in &listed {
        assert_eq!(
            check_backup(backup),
            BackupCheck {
                intact: true,
                original: Original::Unchanged
            }
        );
    }

    // Exports: one save, a whole state, a folder card; never overwriting.
    let duck = world.path("emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let one = export_card_save(&duck, "BESLES-03784STAR", "mcs", &exports, folders).unwrap();
    assert_eq!(fs::metadata(&one).unwrap().len(), 128 + 8192);
    let first = export_copy(&state, &exports, folders).unwrap();
    let second = export_copy(&state, &exports, folders).unwrap();
    assert_ne!(first, second);
    for copy in [&first, &second] {
        assert_eq!(fs::read(copy).unwrap(), fs::read(&state).unwrap());
    }
    let whole = export_copy(&card, &exports, folders).unwrap();
    assert_eq!(
        fs::read(whole.join("BASLUS-20915SNAKE/data")).unwrap(),
        [7; 3000]
    );
    assert_eq!(world.originals(), before);

    // A damaged backup and a changed original are both told apart.
    let backup = &listed[0];
    let source = backup.source.clone();
    let kept = backup.location.join("content");
    let file = if backup.folder {
        kept.join("Folder.ps2/BASLUS-20915SNAKE/data")
    } else {
        kept.join(safe_name(&source.file_name().unwrap().to_string_lossy()))
    };
    fs::write(&file, b"damaged").unwrap();
    assert!(!check_backup(backup).intact);
    let backup = &listed[1];
    let changed = if backup.folder {
        backup.source.join("BASLUS-20915SNAKE/new file")
    } else {
        backup.source.clone()
    };
    fs::write(&changed, b"played on").unwrap();
    assert_eq!(
        check_backup(backup),
        BackupCheck {
            intact: true,
            original: Original::Changed
        }
    );
}

#[test]
fn nothing_is_written_where_emulators_keep_saves_and_links_are_refused() {
    let world = world();
    let library = load(&world.roots);
    let before = world.originals();
    let state = world.path("emulators/duck-portable/savestates/SLES-03784_resume.sav");
    let folders = &library.save_folders;
    let saves = state.parent().unwrap();
    let disguised = world.path("disguised");
    symlink(saves, &disguised).unwrap();
    for destination in [
        saves.to_path_buf(),
        saves.join("made by emuwiz"),
        disguised.clone(),
        disguised.join("deeper/still"),
        world.path("emulators/home/.config/retroarch/saves"),
    ] {
        assert!(
            export_copy(&state, &destination, folders).is_err(),
            "{}",
            destination.display()
        );
        assert!(back_up(&state, &Describe::default(), &destination, folders).is_err());
    }
    assert_eq!(world.originals(), before);

    // A link inside a folder card: refused, and nothing is left behind.
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    symlink("/etc/hostname", card.join("BASLUS-20915SNAKE/link")).unwrap();
    let backups = world.path("data/backups");
    assert!(back_up(&card, &Describe::default(), &backups, folders).is_err());
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    let link = world.path("state link.p2s");
    symlink(&state, &link).unwrap();
    assert!(export_copy(&link, &world.path("data/exports"), folders).is_err());
}

/// Read-only look at real save copies: point `EMUWIZ_SAVE_LIBRARY_SAMPLE` at
/// a folder holding `duckstation/`, `pcsx2/` and `home/` copies.
#[test]
#[ignore = "needs a folder of disposable copies"]
fn real_copies_load() {
    let Some(sample) = std::env::var_os("EMUWIZ_SAVE_LIBRARY_SAMPLE").map(PathBuf::from) else {
        return;
    };
    let library = load(&SearchRoots {
        profiles: vec![
            EmulatorProfile {
                emulator: StateEmulator::DuckStation,
                root: sample.join("duckstation"),
            },
            EmulatorProfile {
                emulator: StateEmulator::Pcsx2,
                root: sample.join("pcsx2"),
            },
        ],
        standard: Some((
            sample.join("home"),
            sample.join("home/.config"),
            sample.join("home/.local/share"),
        )),
        ..SearchRoots::default()
    });
    println!("problems: {:#?}", library.problems);
    for game in by_game(&library) {
        println!("{:?} {}", game.product_code, game.title);
        for at in &game.entries {
            let entry = &library.entries[*at];
            let shot = entry.is_state().then(|| {
                let emulator = if entry.emulator == "PCSX2" {
                    StateEmulator::Pcsx2
                } else {
                    StateEmulator::DuckStation
                };
                screenshot(emulator, &entry.source)
                    .map(|shot| shot.map(|shot| (shot.width, shot.height)))
            });
            println!("   {:?} {:?} {shot:?}", entry.kind, entry.title);
        }
    }
    assert!(!library.entries.is_empty());
}
