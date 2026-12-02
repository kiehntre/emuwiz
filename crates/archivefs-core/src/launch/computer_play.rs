//! How a computer game played from a private copy takes its keys and shows its
//! picture in RetroArch, for that game only.
//!
//! Computers are typed on, but RetroArch takes many keys for itself: some are
//! its own commands (pause, reset, quit), others the joystick's. Its Game Focus
//! gives every key to the game, and then no key is the joystick any more. So it
//! is turned on only for a game known to need it, or when the player says so.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::copy_settings::{Settings, copy_folder, read, value};
use super::game_working_copy::{create_whole, replace};

/// Beside the private copies, not in them: a backup of a game must not bring
/// back an old choice, or lose the record of what was made in RetroArch.
const STORE: &str = "computer-play";

/// Said wherever a game's disks can be changed.
pub const CHANGING_DISKS: &str = "Change disks only when the game asks for one. While it is still \
    saving or writing, a change can spoil the save, and the rest of it can go onto the next disk. \
    EmuWiz cannot see when a game has finished writing, and waiting a while does not prove it \
    has: wait for the game's own message. Your originals are never written to, but the private \
    disks are, so back them up on the game's Saves page first if a save matters.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Controls {
    /// Every key goes to the game.
    Keyboard,
    /// RetroArch's own settings: a controller, or the keys that stand for one.
    Joystick,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub controls: Option<Controls>,
    /// A C128's 80-column screen instead of its 40-column one.
    pub columns_80: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// Where the game was when something was last kept.
    game: PathBuf,
    choice: Choice,
    /// Every file made for this game in RetroArch's folders, written here
    /// before the file is there.
    made: Vec<Made>,
    /// The screen last set, by the options file it was set in (one per
    /// RetroArch profile): what is changed in RetroArch afterwards is not set
    /// back. Kept before by the private copy's folder alone.
    screens: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    path: PathBuf,
    /// Of what was written; RetroArch rewrites a screen's file.
    sha256: String,
    /// Seconds since 1970.
    at: u64,
}

/// What became of a file made in RetroArch's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    AsMade,
    Changed,
    Gone,
}

/// A game played to the end of a save and back with exactly these settings.
struct Verified {
    name: &'static str,
    /// SHA-256 of each original disk.
    disks: &'static [&'static str],
    choice: Choice,
    /// When this game's disks may be changed.
    changing_disks: &'static str,
}

const VERIFIED: &[Verified] = &[Verified {
    name: "Trinity (C128)",
    disks: &[
        "e28ce1ea42bcb364bf17cf6d300e50d2a7abb35deff88f913c070c1db77f56fa",
        "6ed223ef3976f5a1172c5f501c5c025a1b6d79918f6de018f3aac3c725a93d3e",
    ],
    choice: Choice {
        controls: Some(Controls::Keyboard),
        columns_80: Some(true),
    },
    changing_disks: "Trinity: after saving or restoring, leave the save disk in until the game \
        says \"Insert Side 2 of the STORY disk\". Only then change back to Side B.",
}];

fn verified(digest: &str) -> Option<&'static Verified> {
    VERIFIED.iter().find(|game| game.disks.contains(&digest))
}

/// What a game is played with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Play {
    /// What the player chose.
    pub choice: Choice,
    /// The name and settings EmuWiz knows this exact game by.
    pub known: Option<(&'static str, Choice)>,
    /// What is known of when its disks may be changed.
    pub changing_disks: Option<&'static str>,
    /// What was made for it in RetroArch's folders.
    pub made: Vec<(PathBuf, FileState)>,
}

impl Play {
    pub fn controls(&self) -> Option<Controls> {
        let known = self.known.and_then(|(_, known)| known.controls);
        self.choice.controls.or(known)
    }

    pub fn columns_80(&self) -> Option<bool> {
        let known = self.known.and_then(|(_, known)| known.columns_80);
        self.choice.columns_80.or(known)
    }
}

/// Whether EmuWiz can set this for the game `content`.
pub fn applies(platform_id: &str, content: &Path) -> bool {
    super::game_working_copy::is_loose_disk(platform_id, content)
}

pub fn has_80_columns(platform_id: &str) -> bool {
    platform_id == "Commodore 128"
}

/// A choice and a launch must not each write over what the other recorded.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What is kept about one game, by its original disk's SHA-256.
pub(super) struct Store {
    file: PathBuf,
    game: PathBuf,
    digest: String,
}

impl Store {
    /// `copies` is where the private copies are.
    pub(super) fn of(copies: &Path, game: &Path, digest: &str) -> Result<Self, String> {
        let folder = copies.parent().ok_or("EmuWiz has no data folder")?;
        Ok(Self {
            file: folder.join(STORE).join(format!("{digest}.json")),
            game: game.to_path_buf(),
            digest: digest.to_string(),
        })
    }

    fn read(&self) -> Result<Kept, String> {
        match read(&self.file)? {
            Some(text) => serde_json::from_str(&text)
                .map_err(|e| format!("what was chosen for this game cannot be read: {e}")),
            None => Ok(Kept::default()),
        }
    }

    fn write(&self, kept: &mut Kept) -> Result<(), String> {
        kept.game.clone_from(&self.game);
        let fail = |e: String| format!("the choice could not be kept: {e}");
        let text = serde_json::to_vec_pretty(kept).map_err(|e| fail(e.to_string()))?;
        let folder = self.file.parent().ok_or("EmuWiz has no data folder")?;
        std::fs::create_dir_all(folder).map_err(|e| fail(e.to_string()))?;
        replace(&self.file, &text)
            .and_then(|()| sync(folder))
            .and_then(|()| sync(folder.parent().unwrap_or(folder)))
            .map_err(fail)
    }

    /// Records `path` before it is made.
    fn record(&self, kept: &mut Kept, path: &Path, text: &str) -> Result<(), String> {
        kept.made.retain(|made| made.path != path);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        kept.made.push(Made {
            path: path.to_path_buf(),
            sha256: digest(text),
            at: now.map_or(0, |now| now.as_secs()),
        });
        self.write(kept)
    }

    /// Reads nothing but this game's record and the files in it.
    pub(super) fn play(&self) -> Result<Play, String> {
        let kept = self.read()?;
        let mut made = Vec::new();
        for file in &kept.made {
            made.push((file.path.clone(), state(file)?));
        }
        Ok(Play {
            choice: kept.choice,
            known: verified(&self.digest).map(|game| (game.name, game.choice)),
            changing_disks: verified(&self.digest).map(|game| game.changing_disks),
            made,
        })
    }

    pub(super) fn choose(&self, choice: Choice) -> Result<(), String> {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = self.read()?;
        kept.choice = choice;
        self.write(&mut kept)
    }
}

fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(text.as_bytes());
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sync(folder: &Path) -> Result<(), String> {
    std::fs::File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(|e| e.to_string())
}

/// The text of `path` if it is a file itself and not a link to one.
fn own_text(path: &Path) -> Result<Option<(String, std::fs::Metadata)>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    let about = file.metadata().map_err(|e| e.to_string())?;
    let mut text = Vec::new();
    if about.is_file() {
        file.take(1024 * 1024)
            .read_to_end(&mut text)
            .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    }
    let text = about
        .is_file()
        .then(|| String::from_utf8(text).ok())
        .flatten();
    Ok(text.map(|text| (text, about)))
}

fn state(made: &Made) -> Result<FileState, String> {
    match std::fs::symlink_metadata(&made.path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileState::Gone),
        Err(e) => return Err(format!("{} could not be read: {e}", made.path.display())),
        Ok(_) => {}
    }
    Ok(match own_text(&made.path)? {
        Some((text, _)) if digest(&text) == made.sha256 => FileState::AsMade,
        _ => FileState::Changed,
    })
}

/// Takes away a file made here that is still exactly what was made.
fn take_away(made: &Made) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let fail = |e: String| format!("{} could not be removed: {e}", made.path.display());
    let Some((text, about)) = own_text(&made.path)? else {
        return Err(fail("it is not the file that was made".into()));
    };
    let now = std::fs::symlink_metadata(&made.path).map_err(|e| fail(e.to_string()))?;
    if digest(&text) != made.sha256 || (now.dev(), now.ino()) != (about.dev(), about.ino()) {
        return Err(fail("it is not the file that was made".into()));
    }
    std::fs::remove_file(&made.path).map_err(|e| fail(e.to_string()))?;
    sync(made.path.parent().unwrap_or(Path::new("/"))).map_err(fail)
}

const SETTING: &str = "input_auto_game_focus";
/// RetroArch's "detect": on for a core that takes the keyboard.
const KEYBOARD: &str = "input_auto_game_focus = \"2\"\n";
const SCREEN: &str = "vice_c128_video_output";

/// The name RetroArch's folders have for a core this was tried with.
fn core_name(library: &Path) -> Option<&'static str> {
    match library.file_stem()?.to_str()? {
        "vice_x128_libretro" => Some("VICE x128"),
        "vice_x64sc_libretro" => Some("VICE x64sc"),
        _ => None,
    }
}

/// Sets up what `started`, a private copy of the game in `store`, is played
/// with. The same for every launch, so a choice taken back is undone here.
pub(super) fn prepare(
    settings: &Settings,
    arguments: &[OsString],
    started: &Path,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let core = arguments
        .iter()
        .position(|argument| argument == "-L")
        .and_then(|at| arguments.get(at + 1))
        .and_then(|library| core_name(Path::new(library)));
    let (Some(core), Some(copy)) = (core, copy_folder(started)) else {
        return match play.controls() {
            Some(Controls::Keyboard) if play.choice.controls.is_some() => Err(
                "typing in this game was chosen, and EmuWiz cannot set that for this core. \
                 Choose another core, or Joystick"
                    .into(),
            ),
            _ => Ok(()),
        };
    };
    let core_folder = settings.core_folder(core)?;
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    keyboard(settings, &core_folder, copy, store, play)?;
    screen(settings, core, &core_folder, copy, store, play)
}

fn keyboard(
    settings: &Settings,
    core_folder: &Path,
    copy: &str,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    let target = core_folder.join(format!("{copy}.cfg"));
    let mut kept = store.read()?;
    let made = kept.made.iter().find(|made| made.path == target).cloned();
    let was = made.as_ref().map(state).transpose()?;
    let ours = was == Some(FileState::AsMade);
    let forget = |kept: &mut Kept| {
        kept.made.retain(|made| made.path != target);
        store.write(kept)
    };
    if play.controls() != Some(Controls::Keyboard) {
        // Only what was made here, and is still that, is taken away.
        return match (&made, was) {
            (Some(made), Some(FileState::AsMade)) => {
                take_away(made)?;
                forget(&mut kept)
            }
            (Some(_), Some(FileState::Gone)) => forget(&mut kept),
            _ => Ok(()),
        };
    }
    // Something else is there, and it is the player's.
    if !ours && std::fs::symlink_metadata(&target).is_ok() {
        return Ok(());
    }
    let refuse = |why: &str| Err(format!("typing in this game cannot be set up: {why}"));
    if !settings.on("auto_overrides_enable", true) {
        return refuse(
            "RetroArch is set not to load settings for one folder (Settings > Configuration > \
             \"Load Override Files Automatically\"). Turn that on, or choose Joystick",
        );
    }
    // RetroArch 1.21.0 puts back what an override changed only if its settings
    // name it; otherwise it saves the override's value for every game.
    // Looked at for every launch, since the line can go.
    if settings.value(SETTING).is_none() {
        if let Some(made) = made.as_ref().filter(|_| ours) {
            take_away(made)?;
            forget(&mut kept)?;
        }
        return refuse(
            "RetroArch's settings file does not name \"Auto Enable 'Game Focus' Mode\" yet, and \
             RetroArch could then keep it on for every game. Save its settings once (Main Menu > \
             Configuration File > \"Save Current Configuration\"), or choose Joystick",
        );
    }
    let way_out = "input_game_focus_toggle";
    if settings.value(way_out).as_deref() == Some("nul") {
        return refuse(
            "RetroArch has no key to leave the game's keyboard with (Settings > Input > Hotkeys > \
             \"Game Focus\"). Set one, or choose Joystick",
        );
    }
    if ours {
        return Ok(());
    }
    store.record(&mut kept, &target, KEYBOARD)?;
    std::fs::create_dir_all(core_folder)
        .map_err(|e| e.to_string())
        .and_then(|()| create_whole(&target, KEYBOARD.as_bytes()))
        .and_then(|()| sync(core_folder))
        .map_err(|e| format!("typing in this game could not be set up: {e}"))
}

fn screen(
    settings: &Settings,
    core: &str,
    core_folder: &Path,
    copy: &str,
    store: &Store,
    play: &Play,
) -> Result<(), String> {
    if core != "VICE x128" {
        return Ok(());
    }
    let mut kept = store.read()?;
    let target = core_folder.join(format!("{copy}.opt"));
    let key = screen_key(&mut kept, &target, copy);
    let Some(wanted) = play.columns_80() else {
        return take_back_screen(settings, core, &target, &key, store, kept);
    };
    // Set already, in this profile's file, and that file is still there.
    if kept.screens.get(&key) == Some(&wanted) && std::fs::symlink_metadata(&target).is_ok() {
        return Ok(());
    }
    if !settings.on("game_specific_options", true) {
        return Err(
            "the game's screen cannot be set: RetroArch is set not to load options for one \
             folder. Turn on Settings > Configuration > \"Load Content-Specific Core Options \
             Automatically\" and try again"
                .into(),
        );
    }
    let line = format!("{SCREEN} = \"{}\"\n", screen_name(wanted));
    let fail = |e: String| format!("the game's screen could not be set: {e}");
    let recorded = kept.made.iter().any(|made| made.path == target);
    let there = std::fs::symlink_metadata(&target).is_ok();
    match own_text(&target)? {
        // RetroArch reads this instead of the core's options, so it starts as
        // a copy of them.
        None if !there => {
            let mut text = settings.options(core, "vice_", SCREEN)?;
            text.push_str(&line);
            store.record(&mut kept, &target, &text)?;
            std::fs::create_dir_all(core_folder).map_err(|e| fail(e.to_string()))?;
            create_whole(&target, text.as_bytes()).map_err(fail)?;
            sync(core_folder).map_err(fail)?;
        }
        // RetroArch has rewritten it since, so it is known by its record.
        Some((text, _)) if recorded && value(&text, SCREEN).is_some() => {
            let changed = with_screen(&text, &line);
            replace(&target, changed.as_bytes()).map_err(fail)?;
        }
        // Not made here: the player's own.
        _ => {}
    }
    kept.screens.insert(key, wanted);
    store.write(&mut kept)
}

/// The screen's key: its options file. An entry kept by the copy's folder
/// alone moves to this file, so it is still set back when no longer chosen.
fn screen_key(kept: &mut Kept, target: &Path, copy: &str) -> String {
    let key = target.to_string_lossy().into_owned();
    if !kept.screens.contains_key(&key)
        && let Some(was) = kept.screens.remove(copy)
    {
        kept.screens.insert(key.clone(), was);
    }
    key
}

fn with_screen(text: &str, line: &str) -> String {
    let is_screen = |text: &str| {
        text.split_once('=')
            .is_some_and(|(name, _)| name.trim() == SCREEN)
    };
    text.lines()
        .map(|other| match is_screen(other) {
            true => line.to_string(),
            false => format!("{other}\n"),
        })
        .collect()
}

/// A screen that was chosen and no longer is: the core's own again. What the
/// player set in RetroArch since stays.
fn take_back_screen(
    settings: &Settings,
    core: &str,
    target: &Path,
    key: &str,
    store: &Store,
    mut kept: Kept,
) -> Result<(), String> {
    let Some(was) = kept.screens.remove(key) else {
        return Ok(());
    };
    if kept.made.iter().any(|made| made.path == target)
        && let Some((text, _)) = own_text(target)?
        && value(&text, SCREEN).as_deref() == Some(screen_name(was))
    {
        let own = settings
            .option(core, SCREEN)?
            .unwrap_or_else(|| screen_name(false).into());
        let line = format!("{SCREEN} = \"{own}\"\n");
        replace(target, with_screen(&text, &line).as_bytes())
            .map_err(|e| format!("the game's screen could not be set back: {e}"))?;
    }
    store.write(&mut kept)
}

fn screen_name(columns_80: bool) -> &'static str {
    if columns_80 { "VDC" } else { "VICII" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const COPY: &str = "0123456789abcdef01234567";
    const FULL: &str = "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"scroll_lock\"\n";
    const OPTIONS: &str = "vice_autostart = \"enabled\"\nvice_c128_video_output = \"VICII\"\n";

    struct Player {
        dir: tempfile::TempDir,
    }

    impl Player {
        fn new(settings: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("config/VICE x128")).unwrap();
            fs::write(dir.path().join("retroarch.cfg"), settings).unwrap();
            fs::write(dir.path().join("config/VICE x128/VICE x128.opt"), OPTIONS).unwrap();
            Self { dir }
        }
        fn store(&self, digest: &str) -> Store {
            let copies = self.dir.path().join("game-working");
            Store::of(&copies, Path::new("/games/Game.d64"), digest).unwrap()
        }
        fn choose(&self, digest: &str, choice: Choice) {
            self.store(digest).choose(choice).unwrap();
        }
        fn launch(&self, digest: &str) -> Result<(), String> {
            let store = self.store(digest);
            let play = store.play()?;
            let settings = Settings::at(&self.dir.path().join("retroarch.cfg"), None)?;
            let core = "/cores/vice_x128_libretro.so";
            let started = PathBuf::from(format!("/data/game-working/by-name/{COPY}/Game.m3u"));
            let arguments = ["-L".into(), core.into(), started.clone().into_os_string()];
            prepare(&settings, &arguments, &started, &store, &play)
        }
        fn file(&self, kind: &str) -> PathBuf {
            let folder = self.dir.path().join("config/VICE x128");
            folder.join(format!("{COPY}.{kind}"))
        }
        fn text(&self, kind: &str) -> Option<String> {
            fs::read_to_string(self.file(kind)).ok()
        }
        fn unchanged(&self, settings: &str) {
            let now = |name: &str| fs::read_to_string(self.dir.path().join(name)).unwrap();
            assert_eq!(now("retroarch.cfg"), settings);
            assert_eq!(now("config/VICE x128/VICE x128.opt"), OPTIONS);
        }
    }

    fn pick(controls: Controls, columns_80: bool) -> Choice {
        Choice {
            controls: Some(controls),
            columns_80: Some(columns_80),
        }
    }

    #[test]
    fn an_unknown_game_gets_nothing_it_was_not_given() {
        let player = Player::new("");
        player.launch("other").unwrap();
        assert!(player.text("cfg").is_none() && player.text("opt").is_none());
        // Nor does another game of the same system get a known one's.
        assert_eq!(player.store("other").play().unwrap(), Play::default());
        player.unchanged("");
    }

    #[test]
    fn a_known_game_is_set_up_by_its_exact_disk_and_the_player_comes_first() {
        let player = Player::new(FULL);
        let disk = VERIFIED[0].disks[0];
        player.launch(disk).unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        let options = player.text("opt").unwrap();
        assert!(options.contains("vice_autostart = \"enabled\""));
        assert_eq!(value(&options, SCREEN).unwrap(), "VDC");
        // What is then changed in RetroArch stays.
        let own = options.replace("VDC", "VICII");
        fs::write(player.file("opt"), &own).unwrap();
        player.launch(disk).unwrap();
        assert_eq!(player.text("opt").unwrap(), own);
        // The player takes it back, and then again.
        player.choose(disk, pick(Controls::Joystick, false));
        player.launch(disk).unwrap();
        assert!(player.text("cfg").is_none());
        assert_eq!(
            value(&player.text("opt").unwrap(), SCREEN).unwrap(),
            "VICII"
        );
        player.choose(disk, Choice::default());
        player.launch(disk).unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        assert_eq!(value(&player.text("opt").unwrap(), SCREEN).unwrap(), "VDC");
        player.unchanged(FULL);
    }

    #[test]
    fn a_screen_that_is_no_longer_chosen_is_the_cores_own_again() {
        let player = Player::new(FULL);
        let screen = || value(&player.text("opt").unwrap(), SCREEN).unwrap();
        let nothing = || Choice::default();
        for keeps_own in [false, true] {
            player.choose("other", pick(Controls::Joystick, true));
            player.launch("other").unwrap();
            assert_eq!(screen(), "VDC");
            let mut set = player.text("opt").unwrap();
            if keeps_own {
                // Set in RetroArch meanwhile.
                set = set.replace("VDC", "VICII");
            }
            set.push_str("vice_own = \"kept\"\n");
            fs::write(player.file("opt"), &set).unwrap();
            player.choose("other", nothing());
            player.launch("other").unwrap();
            assert_eq!(screen(), "VICII");
            assert!(player.text("opt").unwrap().contains("vice_own = \"kept\""));
        }
        player.unchanged(FULL);
    }

    #[test]
    fn a_chosen_screen_is_set_in_every_profile_and_again_once_its_file_is_gone() {
        let player = Player::new(FULL);
        let screen = |file: &Path| value(&fs::read_to_string(file).unwrap(), SCREEN).unwrap();
        player.choose("other", pick(Controls::Joystick, true));
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VDC");
        // Deleted since: made again.
        fs::remove_file(player.file("opt")).unwrap();
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VDC");
        // Another profile, by RetroArch's own configuration folder.
        let second = player.dir.path().join("second");
        fs::create_dir_all(second.join("VICE x128")).unwrap();
        fs::write(second.join("VICE x128/VICE x128.opt"), OPTIONS).unwrap();
        let other = format!("{FULL}rgui_config_directory = \"{}\"\n", second.display());
        fs::write(player.dir.path().join("retroarch.cfg"), &other).unwrap();
        player.launch("other").unwrap();
        let there = second.join(format!("VICE x128/{COPY}.opt"));
        assert_eq!(screen(&there), "VDC");
        // No longer chosen: each profile's file is given back in that profile.
        player.choose("other", Choice::default());
        player.launch("other").unwrap();
        assert_eq!(screen(&there), "VICII");
        assert_eq!(screen(&player.file("opt")), "VDC");
        fs::write(player.dir.path().join("retroarch.cfg"), FULL).unwrap();
        player.launch("other").unwrap();
        assert_eq!(screen(&player.file("opt")), "VICII");
        player.unchanged(FULL);
    }

    #[test]
    fn a_players_own_files_are_left_alone() {
        let player = Player::new("");
        fs::write(player.file("cfg"), "video_smooth = \"true\"\n").unwrap();
        fs::write(player.file("opt"), OPTIONS).unwrap();
        for controls in [Controls::Keyboard, Controls::Joystick] {
            player.choose("other", pick(controls, true));
            player.launch("other").unwrap();
            assert_eq!(player.text("cfg").unwrap(), "video_smooth = \"true\"\n");
            assert_eq!(player.text("opt").unwrap(), OPTIONS);
        }
    }

    #[test]
    fn what_would_not_work_is_refused() {
        for settings in [
            "input_auto_game_focus = \"0\"\nauto_overrides_enable = \"false\"\n",
            "input_auto_game_focus = \"0\"\ninput_game_focus_toggle = \"nul\"\n",
            // The setting would stay on for every game.
            "input_game_focus_toggle = \"scroll_lock\"\n",
            "# input_auto_game_focus = \"0\"\n",
        ] {
            let player = Player::new(settings);
            player.choose("other", pick(Controls::Keyboard, false));
            assert!(player.launch("other").unwrap_err().contains("Joystick"));
            assert!(player.text("cfg").is_none());
            player.unchanged(settings);
        }
        // The line is gone later, and what was made here with it.
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        fs::write(player.dir.path().join("retroarch.cfg"), "").unwrap();
        assert!(player.launch("other").unwrap_err().contains("every game"));
        assert!(player.text("cfg").is_none());
        let player = Player::new("");
        player.choose("other", Choice::default());
        fs::write(&player.store("other").file, "{").unwrap();
        assert!(player.launch("other").is_err());
    }

    #[test]
    fn every_stop_between_the_record_and_the_file_is_survived() {
        let joystick = pick(Controls::Joystick, false);
        // Recorded, and then nothing: made at the next launch, or forgotten.
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        fs::remove_file(player.file("cfg")).unwrap();
        let made = |player: &Player| player.store("other").play().unwrap().made;
        assert_eq!(made(&player)[0].1, FileState::Gone);
        player.launch("other").unwrap();
        let again = (player.file("cfg"), FileState::AsMade);
        assert!(made(&player).contains(&again));
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        fs::remove_file(player.file("cfg")).unwrap();
        player.choose("other", joystick);
        player.launch("other").unwrap();
        assert!(
            made(&player)
                .iter()
                .all(|(path, _)| *path != player.file("cfg"))
        );
        // The same text without a record is the player's.
        fs::write(player.file("cfg"), KEYBOARD).unwrap();
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), KEYBOARD);
        // Changed since: left, and said.
        fs::remove_file(player.file("cfg")).unwrap();
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        fs::write(player.file("cfg"), "video_smooth = \"true\"\n").unwrap();
        player.choose("other", joystick);
        player.launch("other").unwrap();
        assert_eq!(player.text("cfg").unwrap(), "video_smooth = \"true\"\n");
        let changed = (player.file("cfg"), FileState::Changed);
        assert!(made(&player).contains(&changed));
    }

    #[test]
    fn a_link_is_neither_written_through_nor_removed() {
        let player = Player::new(FULL);
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        let elsewhere = player.dir.path().join("mine.cfg");
        fs::rename(player.file("cfg"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, player.file("cfg")).unwrap();
        player.choose("other", pick(Controls::Joystick, false));
        player.launch("other").unwrap();
        assert!(player.file("cfg").is_symlink());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), KEYBOARD);
        // Nor is a link to nothing.
        fs::remove_file(&elsewhere).unwrap();
        player.choose("other", pick(Controls::Keyboard, false));
        player.launch("other").unwrap();
        assert!(player.file("cfg").is_symlink() && !elsewhere.exists());
    }
}
