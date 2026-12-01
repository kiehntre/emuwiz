//! Background jobs of the Homebrew page that change the library folder, and
//! the pictures shown beside games. Every one starts from a click.

use super::view::Entry;
use archivefs_core::{
    homebrew_acquire::{ApprovedDownload, saved_picture},
    homebrew_library::{self, HomebrewPaths, LibraryTarget, Receipt},
    mod_download_transport::UreqModDownloadBackend,
};
use eframe::egui;
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug)]
pub(super) enum Change {
    Add {
        entry: Box<Entry>,
        approved: Box<ApprovedDownload>,
    },
    TakeOut(Box<Receipt>),
}

impl Change {
    pub(super) fn title(&self) -> &str {
        match self {
            Self::Add { entry, .. } => &entry.title,
            Self::TakeOut(receipt) => &receipt.title,
        }
    }
}

pub(super) struct Done {
    pub text: String,
    /// EmuWiz's homebrew artwork and game folders, after a game was added.
    pub folders: Option<(PathBuf, PathBuf)>,
}

pub(super) struct Job {
    pub change: Change,
    pub receiver: Receiver<Result<Done, String>>,
}

pub(super) fn start(change: Change, context: &egui::Context) -> Job {
    let (tx, receiver) = mpsc::channel();
    let work = change.clone();
    let context = context.clone();
    crate::gui_v2::backend::spawn_worker(move || {
        let _ = tx.send(run(work));
        context.request_repaint();
    });
    Job { change, receiver }
}

fn run(change: Change) -> Result<Done, String> {
    let paths = HomebrewPaths::default_location()?;
    let target = LibraryTarget::default_location()?;
    match change {
        Change::Add { entry, approved } => {
            let (_, project) = entry.project.as_ref().ok_or("This game has no record.")?;
            let done = homebrew_library::import(
                &paths,
                &target,
                &project.id,
                &approved,
                &entry.import_details(),
                &UreqModDownloadBackend::new(),
                now_unix(),
            )?;
            let mut text = format!("{} is in your library.", entry.title);
            if let Some(note) = done.note {
                text.push_str(&format!(" {note}"));
            }
            Ok(Done {
                text,
                folders: Some((done.media, done.games)),
            })
        }
        Change::TakeOut(receipt) => {
            let done = homebrew_library::remove(&paths, &target, &receipt.path)?;
            Ok(Done {
                text: format!(
                    "{} is out of your library. Its file is kept at {}.",
                    done.title,
                    done.removed_to.unwrap_or_default().display()
                ),
                folders: None,
            })
        }
    }
}

/// Shows the pictures and descriptions in the library. Done once: a folder the
/// person removes from the artwork sources later is not put back.
pub(super) fn register_artwork((media, games): (PathBuf, PathBuf)) -> Result<(), String> {
    let marker = media.join(".registered");
    if marker.exists() {
        return Ok(());
    }
    crate::gui_v2::local_artwork_folders::register(&media, &games)?;
    std::fs::write(&marker, b"").map_err(|e| format!("Could not save artwork folders: {e}"))
}

const MAX_LOADING: usize = 3;
const MAX_KEPT: usize = 160;

enum Picture {
    Loading(Receiver<Result<egui::ColorImage, String>>),
    Ready(egui::TextureHandle),
    Unavailable,
}

/// Pictures for the games on screen. Only fetches when `enabled`.
#[derive(Default)]
pub(super) struct Pictures {
    pub enabled: bool,
    known: HashMap<String, Picture>,
    order: VecDeque<String>,
}

impl Pictures {
    pub(super) fn poll(&mut self, context: &egui::Context) {
        for (url, picture) in &mut self.known {
            let Picture::Loading(receiver) = picture else {
                continue;
            };
            *picture = match receiver.try_recv() {
                Ok(Ok(image)) => {
                    Picture::Ready(context.load_texture(url, image, egui::TextureOptions::LINEAR))
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => Picture::Unavailable,
                Err(TryRecvError::Empty) => continue,
            };
        }
        while self.order.len() > MAX_KEPT {
            if let Some(url) = self.order.pop_front() {
                self.known.remove(&url);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn started(&self, url: &str) -> bool {
        self.known.contains_key(url)
    }

    pub(super) fn get(
        &mut self,
        url: &str,
        context: &egui::Context,
    ) -> Option<&egui::TextureHandle> {
        if self.enabled && !self.known.contains_key(url) {
            let loading = self
                .known
                .values()
                .filter(|p| matches!(p, Picture::Loading(_)))
                .count();
            if loading < MAX_LOADING {
                self.known
                    .insert(url.into(), Picture::Loading(load(url, context)));
                self.order.push_back(url.into());
            }
        }
        match self.known.get(url) {
            Some(Picture::Ready(texture)) => Some(texture),
            _ => None,
        }
    }
}

fn load(url: &str, context: &egui::Context) -> Receiver<Result<egui::ColorImage, String>> {
    let (tx, rx) = mpsc::channel();
    let url = url.to_string();
    let context = context.clone();
    crate::gui_v2::backend::spawn_worker(move || {
        let loaded = (|| {
            let folder: PathBuf = HomebrewPaths::default_location()?.pictures();
            let path = saved_picture(&UreqModDownloadBackend::new(), &folder, &url)?;
            crate::gui_v2::thumbnail::decode(&path, false, &mut Default::default())
        })();
        let _ = tx.send(loaded);
        context.request_repaint();
    });
    rx
}
