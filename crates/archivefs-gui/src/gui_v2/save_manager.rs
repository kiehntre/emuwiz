//! Blue page: the Save Manager. Every PS1 and PS2 save and save state on this
//! machine, by game, with the library game it belongs to, and verified
//! backups and exports.
//!
//! Originals are only read. All reading, hashing and writing happens on a
//! worker thread; this module owns the page state and its drawing. Nothing
//! here needs the library database: the page hands its games over.

use crate::ui::components::{
    ActionStyle, StatusTone, action_button, banner, card, format_size, status_badge, tab_row,
};
use archivefs_core::memory_card_manager::{
    CardHealth, CardPlatform,
    backup::{self as card_backup, CardBackup},
};
use archivefs_core::save_library::{
    self as saves, EntryKind, GameSaves, SaveEntry, SaveLibrary, SearchRoots, StateEmulator,
    associate::{self, Association, DiscCheck, LibraryGame, LibraryIndex, Links, Strength},
    disc_check::{CheckFailure, DiscChecker},
    preserve::{self, Describe, SaveBackup},
    states,
    storage::{Guard, Mounts, Storage},
};
use eframe::egui;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

mod view;
pub(super) use view::show;

/// Where this page writes. All are EmuWiz's own folders, except the export
/// folder, which the person may change.
#[derive(Clone, Debug)]
pub(super) struct Folders {
    pub card_backups: PathBuf,
    pub backups: PathBuf,
    pub exports: PathBuf,
    pub links: PathBuf,
}

impl Folders {
    fn live() -> Result<Self, String> {
        let text = |error: archivefs_core::ArchiveFsError| error.to_string();
        Ok(Self {
            card_backups: card_backup::default_backup_root().map_err(text)?,
            backups: preserve::default_backup_root().map_err(text)?,
            exports: preserve::default_export_root().map_err(text)?,
            links: Links::default_path().map_err(text)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PlatformFilter {
    #[default]
    All,
    Ps1,
    Ps2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LinkFilter {
    #[default]
    All,
    Linked,
    Unlinked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Games,
    Cards,
    Backups,
}

/// What the page asks its owner to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Request {
    OpenGame(i64),
    OpenCard(PathBuf),
}

/// What the person asked of one save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Act {
    BackUp(Vec<usize>),
    ExportOne(usize),
    ExportWhole(PathBuf),
    BackUpCard(PathBuf),
}

struct Loaded {
    library: SaveLibrary,
    card_backups: Vec<CardBackup>,
    backups: Vec<SaveBackup>,
    links: Result<Links, String>,
}

struct Done {
    text: Result<String, String>,
    card_backups: Vec<CardBackup>,
    backups: Vec<SaveBackup>,
}

enum Outcome {
    Loaded(Box<Loaded>),
    Done(Done),
    Checked(PathBuf, String),
}

/// Screenshots for one game, read on their own thread.
type Shots = Vec<(PathBuf, Option<states::Screenshot>)>;

/// Checks at once on local storage, and on any other. Apart, so that storage
/// that does not answer never holds up a local check.
const LOCAL_CHECKS: usize = 4;
const OTHER_CHECKS: usize = 2;

/// A disc check under way. Stopped when dropped.
struct DiscJob {
    id: i64,
    path: PathBuf,
    storage: Storage,
    /// The code of the saves it was checked for.
    wanted: Option<String>,
    started: Instant,
    cancel: Arc<AtomicBool>,
    receiver: Receiver<Result<DiscCheck, CheckFailure>>,
}

impl DiscJob {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for DiscJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct State {
    folders: Option<Folders>,
    /// Fixed places to look (tests); otherwise this user's emulators.
    roots: Option<SearchRoots>,
    started: bool,
    job: Option<Receiver<Outcome>>,
    busy: Option<String>,
    library: Arc<SaveLibrary>,
    games: Vec<GameSaves>,
    links: Links,
    /// Why links cannot be saved, if they could not be read.
    links_problem: Option<String>,
    seen_library: std::sync::Weak<super::library::Library>,
    /// Whether the app has any games yet; until then nothing is "not matched".
    library_known: bool,
    library_games: Vec<LibraryGame>,
    associations: Vec<Association>,
    /// The mount table at the last matching; storage shown comes from it.
    mounts: Mounts,
    storage_seen: HashMap<i64, Storage>,
    guard: Guard,
    /// Each has its own reader, so none can hold up the page or the others.
    disc_jobs: Vec<DiscJob>,
    checker: Option<DiscChecker>,
    card_backups: Vec<CardBackup>,
    backups: Vec<SaveBackup>,
    checks: HashMap<PathBuf, String>,
    selected: Option<String>,
    tab: Tab,
    platform: PlatformFilter,
    link: LinkFilter,
    search: String,
    linking: Option<String>,
    link_search: String,
    disc_notes: BTreeMap<i64, String>,
    message: Option<(bool, String)>,
    shots_job: Option<Receiver<Shots>>,
    shots_for: Option<String>,
    textures: HashMap<PathBuf, Option<egui::TextureHandle>>,
}

impl State {
    #[cfg(test)]
    fn for_test(roots: SearchRoots, folders: Folders) -> Self {
        Self {
            roots: Some(roots),
            folders: Some(folders),
            ..Self::default()
        }
    }

    fn folders(&mut self) -> Result<Folders, String> {
        if self.folders.is_none() {
            self.folders = Some(Folders::live()?);
        }
        Ok(self.folders.clone().expect("set above"))
    }

    /// Takes the games from `library` when it is not the one seen last. A
    /// weak handle only, so the page never makes the app copy its library.
    pub(super) fn follow(&mut self, library: &super::SharedLibrary) {
        if !std::ptr::eq(self.seen_library.as_ptr(), Arc::as_ptr(library)) {
            self.seen_library = Arc::downgrade(library);
            self.library_known = !library.games.is_empty();
            self.set_library(library_games(&library.games));
        }
    }

    fn set_library(&mut self, games: Vec<LibraryGame>) {
        if games != self.library_games {
            self.library_games = games;
            self.associate();
        }
    }

    fn associate(&mut self) {
        self.mounts = self.guard.mounts();
        self.storage_seen.clear();
        let index = LibraryIndex::new(&self.library_games, &self.links, self.mounts.clone());
        self.associations = self
            .games
            .iter()
            .map(|game| associate::associate(&self.library, game, &index, &self.links))
            .collect();
    }

    /// Where a library file is kept. Never looks at remote storage.
    fn storage_of(&mut self, game: &LibraryGame) -> Storage {
        let mounts = &self.mounts;
        *self
            .storage_seen
            .entry(game.id)
            .or_insert_with(|| mounts.place(&game.path).storage)
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        busy: impl Into<String>,
        work: impl FnOnce() -> Outcome + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        self.busy = Some(busy.into());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    }

    pub(super) fn refresh(&mut self, ctx: &egui::Context) {
        let folders = match self.folders() {
            Ok(folders) => folders,
            Err(error) => {
                self.message = Some((false, error));
                return;
            }
        };
        let roots = self.roots.clone();
        let guard = self.guard.clone();
        self.start(ctx, "Looking for saves…", move || {
            let mut roots = roots.unwrap_or_else(SearchRoots::live);
            roots.guard = guard;
            let library = saves::load(&roots);
            Outcome::Loaded(Box::new(Loaded {
                library,
                card_backups: card_backup::list_backups(&folders.card_backups),
                backups: preserve::list_backups(&folders.backups),
                links: Links::load(&folders.links),
            }))
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.poll_shots(ctx);
        if let Some(job) = &self.job {
            let outcome = match job.try_recv() {
                Ok(outcome) => Some(Ok(outcome)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(())),
            };
            if let Some(outcome) = outcome {
                self.job = None;
                self.busy = None;
                match outcome {
                    Ok(outcome) => self.finish(outcome),
                    Err(()) => {
                        self.message = Some((false, "The save worker stopped. Try again.".into()));
                    }
                }
            }
        }
        let mut at = 0;
        while at < self.disc_jobs.len() {
            let result = match self.disc_jobs[at].receiver.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => {
                    at += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(CheckFailure::Unreadable(
                    "the check stopped unexpectedly".into(),
                )),
            };
            let job = self.disc_jobs.remove(at);
            self.finish_disc(&job, result);
        }
        if !self.disc_jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    fn finish_disc(&mut self, job: &DiscJob, result: Result<DiscCheck, CheckFailure>) {
        let file = located(&job.path, job.storage);
        let check = match result {
            Ok(check) => check,
            Err(failure) => {
                let note = format!("{file}: {}", failure.explanation());
                // The page may be showing another game by now.
                if !matches!(failure, CheckFailure::Unreadable(_)) {
                    self.message = Some((false, note.clone()));
                }
                self.disc_notes.insert(job.id, note);
                return;
            }
        };
        let other = job
            .wanted
            .as_ref()
            .filter(|wanted| saves::plain_code(wanted) != saves::plain_code(&check.code));
        let note = match &other {
            Some(wanted) => format!(
                "The disc code in {file} is {}, not {wanted}: that file is not this game.",
                check.code
            ),
            None => format!(
                "The disc code in {file} is {}. This says nothing of other copies.",
                check.code
            ),
        };
        // The file then leaves the suggestions, and its note with it.
        if other.is_some() {
            self.message = Some((false, note.clone()));
        }
        self.disc_notes.insert(job.id, note);
        self.links.remember(&check);
        self.save_links();
        self.associate();
    }

    fn finish(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Loaded(loaded) => {
                self.games = saves::by_game(&loaded.library);
                self.library = Arc::new(loaded.library);
                self.card_backups = loaded.card_backups;
                self.backups = loaded.backups;
                match loaded.links {
                    Ok(mut links) => {
                        links.keep_session(&self.links);
                        self.links = links;
                        self.links_problem = None;
                    }
                    Err(error) => self.links_problem = Some(error),
                }
                self.associate();
                // States may have been written again.
                self.textures.clear();
                self.shots_for = None;
                if self
                    .selected
                    .as_ref()
                    .is_none_or(|key| !self.games.iter().any(|game| &game.key() == key))
                {
                    self.selected = self.games.first().map(GameSaves::key);
                }
            }
            Outcome::Done(done) => {
                self.card_backups = done.card_backups;
                self.backups = done.backups;
                self.message = Some(match done.text {
                    Ok(text) => (true, text),
                    Err(text) => (false, text),
                });
            }
            Outcome::Checked(location, text) => {
                self.checks.insert(location, text);
            }
        }
    }

    fn poll_shots(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.shots_job else { return };
        match job.try_recv() {
            Ok(shots) => {
                for (path, shot) in shots {
                    let texture = shot.map(|shot| {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [shot.width as usize, shot.height as usize],
                            &shot.rgba,
                        );
                        ctx.load_texture(
                            format!("save-state:{}", path.display()),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.textures.insert(path, texture);
                }
                self.shots_job = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.shots_job = None,
        }
    }

    /// Reads the selected game's screenshots once.
    fn want_shots(&mut self, ctx: &egui::Context, game: &GameSaves) {
        let key = game.key();
        if self.shots_job.is_some() || self.shots_for.as_ref() == Some(&key) {
            return;
        }
        let wanted: Vec<(StateEmulator, PathBuf)> = game
            .entries
            .iter()
            .map(|index| &self.library.entries[*index])
            .filter(|entry| entry.is_state() && !self.textures.contains_key(&entry.source))
            .filter_map(|entry| Some((state_emulator(entry)?, entry.source.clone())))
            .collect();
        self.shots_for = Some(key);
        if wanted.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.shots_job = Some(receiver);
        let ctx = ctx.clone();
        let guard = self.guard.clone();
        std::thread::spawn(move || {
            let shots = wanted
                .into_iter()
                .map(|(emulator, path)| {
                    let shot = guard
                        .is_local(&path)
                        .then(|| states::screenshot(emulator, &path).ok().flatten())
                        .flatten();
                    (path, shot)
                })
                .collect();
            let _ = sender.send(shots);
            ctx.request_repaint();
        });
    }

    fn save_links(&mut self) {
        let Ok(folders) = self.folders() else { return };
        if let Some(problem) = &self.links_problem {
            self.message = Some((
                false,
                format!(
                    "This was not remembered, so the existing file is kept as it is: {problem}"
                ),
            ));
            return;
        }
        if let Err(error) = self.links.save(&folders.links) {
            self.message = Some((false, format!("This was not remembered: {error}")));
        }
    }

    /// Why a check of this file cannot start now.
    fn check_blocked(&self, id: i64, storage: Storage) -> Option<&'static str> {
        if self.disc_jobs.iter().any(|job| job.id == id) {
            return Some("This file is being checked.");
        }
        let local = storage == Storage::Local;
        let running = self
            .disc_jobs
            .iter()
            .filter(|job| (job.storage == Storage::Local) == local)
            .count();
        (running >= if local { LOCAL_CHECKS } else { OTHER_CHECKS })
            .then_some("Enough checks are running on such storage. Wait, or cancel one.")
    }

    /// Reads the disc code of exactly this file, on the storage shown.
    fn check_disc(&mut self, ctx: &egui::Context, game: &LibraryGame, wanted: Option<String>) {
        let storage = self.storage_of(game);
        if self.check_blocked(game.id, storage).is_some() {
            return;
        }
        if self.checker.is_none() {
            match DiscChecker::live() {
                Ok(checker) => self.checker = Some(checker),
                Err(error) => {
                    self.message = Some((false, format!("The disc cannot be checked: {error}")));
                    return;
                }
            }
        }
        let checker = self.checker.clone().expect("set above");
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        self.disc_notes.remove(&game.id);
        self.disc_jobs.push(DiscJob {
            id: game.id,
            path: game.path.clone(),
            storage,
            wanted,
            started: Instant::now(),
            cancel: Arc::clone(&cancel),
            receiver,
        });
        let (platform, path, ctx) = (game.platform, game.path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = sender.send(checker.check(platform, &path, storage, &cancel));
            ctx.request_repaint();
        });
    }

    fn link(&mut self, game: &GameSaves, file: &Path) {
        self.links.choose(game, file);
        self.save_links();
        self.associate();
        self.linking = None;
    }

    fn unlink(&mut self, game: &GameSaves) {
        self.links.unlink(game);
        self.save_links();
        self.associate();
    }

    pub(super) fn act(&mut self, ctx: &egui::Context, act: Act) {
        let folders = match self.folders() {
            Ok(folders) => folders,
            Err(error) => {
                self.message = Some((false, error));
                return;
            }
        };
        let library = Arc::clone(&self.library);
        let titles = self.display_titles();
        let guard = self.guard.clone();
        let busy = match &act {
            Act::BackUp(_) | Act::BackUpCard(_) => "Backing up and verifying…",
            Act::ExportOne(_) | Act::ExportWhole(_) => "Exporting and verifying…",
        };
        self.start(ctx, busy, move || {
            let text = match act {
                Act::BackUp(indexes) => back_up(&library, &indexes, &titles, &folders, &guard),
                Act::BackUpCard(path) => back_up_source(&library, &path, None, &folders, &guard)
                    .map(|_| "Backup saved and verified. The card was only read.".to_string())
                    .map_err(|error| format!("No backup was made: {error}")),
                Act::ExportOne(index) => export_one(&library, index, &folders, &guard),
                Act::ExportWhole(path) => guard
                    .require_local(&path)
                    .and_then(|()| {
                        preserve::export_copy(&path, &folders.exports, &library.save_folders)
                            .map_err(|error| error.to_string())
                    })
                    .map(|copy| format!("Copied and verified: {}", copy.display()))
                    .map_err(|error| format!("Nothing was exported: {error}")),
            };
            Outcome::Done(Done {
                text,
                card_backups: card_backup::list_backups(&folders.card_backups),
                backups: preserve::list_backups(&folders.backups),
            })
        });
    }

    fn check_card_backup(&mut self, ctx: &egui::Context, backup: &CardBackup) {
        let record = backup.record_file();
        self.start(ctx, "Checking the backup…", move || {
            let text = match card_backup::verify_backup(&record) {
                Ok(check) => check.detail,
                Err(error) => format!("Could not check this backup: {error}"),
            };
            Outcome::Checked(record, text)
        });
    }

    fn check_backup(&mut self, ctx: &egui::Context, backup: &SaveBackup) {
        let backup = backup.clone();
        self.start(ctx, "Checking the backup…", move || {
            let text = preserve::check_backup(&backup).detail().to_string();
            Outcome::Checked(backup.location, text)
        });
    }

    /// Group key to the title shown.
    fn display_titles(&self) -> HashMap<String, String> {
        self.games
            .iter()
            .enumerate()
            .map(|(at, game)| (game.key(), self.title(at).to_string()))
            .collect()
    }

    /// The library's title where the game is linked, else the saves' own.
    fn title(&self, at: usize) -> &str {
        let game = &self.games[at];
        self.associations
            .get(at)
            .filter(|association| association.strength.is_link())
            .and_then(|association| association.copies.first())
            .and_then(|copy| self.library_game(copy.id))
            .map_or(game.title.as_str(), |game| game.title.as_str())
    }

    fn library_game(&self, id: i64) -> Option<&LibraryGame> {
        self.library_games.iter().find(|game| game.id == id)
    }

    fn strength(&self, at: usize) -> Strength {
        self.associations
            .get(at)
            .map_or(Strength::NotInLibrary, |association| association.strength)
    }

    fn visible(&self) -> Vec<usize> {
        let needle = self.search.trim().to_lowercase();
        (0..self.games.len())
            .filter(|at| {
                let game = &self.games[*at];
                let platform = match self.platform {
                    PlatformFilter::All => true,
                    PlatformFilter::Ps1 => game.platform == CardPlatform::PlayStation,
                    PlatformFilter::Ps2 => game.platform == CardPlatform::PlayStation2,
                };
                let linked = self.strength(*at).is_link();
                let link = match self.link {
                    LinkFilter::All => true,
                    LinkFilter::Linked => linked,
                    LinkFilter::Unlinked => !linked,
                };
                let found = needle.is_empty()
                    || self.title(*at).to_lowercase().contains(&needle)
                    || game.title.to_lowercase().contains(&needle)
                    || game
                        .product_code
                        .as_deref()
                        .is_some_and(|code| code.to_lowercase().contains(&needle));
                platform && link && found
            })
            .collect()
    }
}

/// `/path/to/file (Local)`.
fn located(path: &Path, storage: Storage) -> String {
    format!("{} ({})", path.display(), storage.label())
}

fn state_emulator(entry: &SaveEntry) -> Option<StateEmulator> {
    [StateEmulator::DuckStation, StateEmulator::Pcsx2]
        .into_iter()
        .find(|emulator| emulator.label() == entry.emulator)
}

/// Backs up one card or state, with whichever mechanism its kind has.
fn back_up_source(
    library: &SaveLibrary,
    source: &Path,
    title: Option<String>,
    folders: &Folders,
    guard: &Guard,
) -> Result<PathBuf, String> {
    guard.require_local(source)?;
    let state = library
        .entries
        .iter()
        .find(|entry| entry.is_state() && entry.source == source);
    let folder_card = source.is_dir();
    if state.is_none() && !folder_card {
        return card_backup::backup_card(source, &folders.card_backups)
            .map(|backup| backup.backup_file)
            .map_err(|error| error.to_string());
    }
    let describe = match state {
        Some(state) => Describe {
            what: "Save state".into(),
            emulator: state.emulator.clone(),
            product_code: state.product_code.clone(),
            title,
        },
        None => Describe {
            what: "PS2 folder card".into(),
            emulator: "PCSX2".into(),
            ..Describe::default()
        },
    };
    preserve::back_up(source, &describe, &folders.backups, &library.save_folders)
        .map(|backup| backup.location)
        .map_err(|error| error.to_string())
}

/// Backs up everything the given saves live in: each card once, each state.
fn back_up(
    library: &SaveLibrary,
    indexes: &[usize],
    titles: &HashMap<String, String>,
    folders: &Folders,
    guard: &Guard,
) -> Result<String, String> {
    let mut sources: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    for index in indexes {
        let Some(entry) = library.entries.get(*index) else {
            continue;
        };
        let title = entry.product_code.as_deref().and_then(|code| {
            titles
                .get(&format!(
                    "{}:{}",
                    entry.platform.label(),
                    saves::plain_code(code)
                ))
                .cloned()
        });
        sources.insert(entry.source.clone(), title);
    }
    let mut made = 0;
    let mut failed = Vec::new();
    for (source, title) in &sources {
        match back_up_source(library, source, title.clone(), folders, guard) {
            Ok(_) => made += 1,
            Err(error) => failed.push(format!(
                "{}: {error}",
                source
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )),
        }
    }
    if failed.is_empty() {
        Ok(format!(
            "{made} verified backup(s) saved. A memory card is backed up whole. The originals \
             were only read."
        ))
    } else {
        Err(format!(
            "{made} backup(s) saved and verified; {} not made. {}",
            failed.len(),
            failed.join("  ")
        ))
    }
}

fn export_one(
    library: &SaveLibrary,
    index: usize,
    folders: &Folders,
    guard: &Guard,
) -> Result<String, String> {
    let entry = library
        .entries
        .get(index)
        .ok_or("that save is no longer listed")?;
    guard.require_local(&entry.source)?;
    let exported = match &entry.kind {
        EntryKind::CardSave {
            name,
            export_format: Some(format),
            ..
        } => preserve::export_card_save(
            &entry.source,
            name,
            format,
            &folders.exports,
            &library.save_folders,
        ),
        EntryKind::CardSave { .. } => {
            return Err("This save cannot be exported on its own; export the whole card.".into());
        }
        EntryKind::State { .. } => {
            preserve::export_copy(&entry.source, &folders.exports, &library.save_folders)
        }
    };
    exported
        .map(|path| format!("Exported and verified: {}", path.display()))
        .map_err(|error| format!("Nothing was exported: {error}"))
}

/// The library's PS1 and PS2 games, as the association needs them.
fn library_games(games: &[super::library::Game]) -> Vec<LibraryGame> {
    use archivefs_core::game_identity::{IdentityKind, IdentityStatus};
    games
        .iter()
        .filter_map(|game| {
            let platform = match archivefs_core::canonical_platform_for_alias(&game.platform)
                .unwrap_or(&game.platform)
            {
                "PSX" => CardPlatform::PlayStation,
                "PS2" => CardPlatform::PlayStation2,
                _ => return None,
            };
            let verified_codes = game
                .archive
                .identity_report
                .iter()
                // A report an unfinished scan left behind is history.
                .filter(|_| !game.inspection_incomplete)
                .flat_map(|report| report.evidence.iter())
                .filter(|evidence| {
                    matches!(
                        evidence.kind,
                        IdentityKind::Ps1Serial | IdentityKind::Ps2Serial
                    ) && evidence.status == IdentityStatus::Verified
                })
                .filter_map(|evidence| evidence.value.clone())
                .collect();
            Some(LibraryGame {
                id: game.archive.id,
                title: game.title.clone(),
                path: game.archive.absolute_path.clone(),
                platform,
                verified_codes,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "save_manager_tests.rs"]
mod tests;
