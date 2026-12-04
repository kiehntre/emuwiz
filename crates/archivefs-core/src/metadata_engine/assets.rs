//! The engine's artwork cache and resumable downloads.
//!
//! One file per asset, named from the game key, the provider, the asset kind
//! and the provider's address for it, so nothing is downloaded twice and no
//! address or key appears in a file name. A download is written to a `.part`
//! file beside its destination; if the connection drops, the next attempt
//! asks the provider for the remaining bytes only. A finished file is checked
//! to be the kind of file it should be, then linked into place: an existing
//! destination is never replaced or removed.
//!
//! Downloads that could not finish are kept in a queue file, so they resume
//! after a restart. Downloads that can never succeed (not found, wrong kind
//! of file, too large, host not approved) are remembered and not retried.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::evidence::GameKey;
use super::http::{EngineTransport, HttpRequest, approved_https_url};
use super::provider::AssetReference;
use crate::metadata_aggregation::{AssetKind, Provider, artwork_cache_key};

pub const ASSETS_DIRECTORY_NAME: &str = "assets";
pub const QUEUE_FILE_NAME: &str = "download-queue.json";
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_VIDEO_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_MANUAL_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_ATTEMPTS: u32 = 5;
const MAX_QUEUE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REMEMBERED_FAILURES: usize = 20_000;
const DEFAULT_RATE_LIMIT_PAUSE_SECONDS: u64 = 60 * 60;
const EXTENSIONS: [&str; 6] = ["png", "jpg", "webp", "mp4", "webm", "pdf"];

/// The only hosts each provider's assets may be downloaded from.
pub fn approved_hosts(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::LibretroThumbnails => &["thumbnails.libretro.com"],
        Provider::TheGamesDb => &["cdn.thegamesdb.net"],
        Provider::SteamGridDb => &["cdn2.steamgriddb.com"],
        _ => &[],
    }
}

pub const fn max_bytes(kind: AssetKind) -> u64 {
    match kind {
        AssetKind::Video => MAX_VIDEO_BYTES,
        AssetKind::Manual => MAX_MANUAL_BYTES,
        _ => MAX_IMAGE_BYTES,
    }
}

/// The file extension for content that is an acceptable `kind`, from its
/// first bytes. A provider's content type or file name is never trusted.
pub fn accepted_extension(kind: AssetKind, head: &[u8]) -> Option<&'static str> {
    let image = || {
        if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("png")
        } else if head.starts_with(b"\xff\xd8\xff") {
            Some("jpg")
        } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
            Some("webp")
        } else {
            None
        }
    };
    match kind {
        AssetKind::Video => {
            if head.len() >= 12 && &head[4..8] == b"ftyp" {
                Some("mp4")
            } else if head.starts_with(b"\x1a\x45\xdf\xa3") {
                Some("webm")
            } else {
                None
            }
        }
        AssetKind::Manual => head.starts_with(b"%PDF-").then_some("pdf"),
        _ => image(),
    }
}

#[derive(Debug, Clone)]
pub struct AssetCache {
    root: PathBuf,
}

impl AssetCache {
    pub fn new(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(ASSETS_DIRECTORY_NAME),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn stem(&self, key: &GameKey, provider: Provider, reference: &AssetReference) -> PathBuf {
        let name = artwork_cache_key(key.as_str(), provider, reference.kind, &reference.url);
        self.root.join(provider.slug()).join(&name[..2]).join(name)
    }

    /// The finished file for this asset, if it was downloaded.
    pub fn cached(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> Option<PathBuf> {
        let stem = self.stem(key, provider, reference);
        EXTENSIONS
            .iter()
            .map(|extension| stem.with_extension(extension))
            .find(|path| {
                fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
            })
    }

    fn part_path(&self, key: &GameKey, provider: Provider, reference: &AssetReference) -> PathBuf {
        self.stem(key, provider, reference).with_extension("part")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// The address is not on the provider's approved hosts, or the provider
    /// tried to send the client elsewhere.
    NotAllowed(String),
    NotFound,
    TooLarge {
        limit: u64,
    },
    WrongKind,
    Refused {
        status: u16,
    },
    RateLimited {
        retry_after_seconds: Option<u64>,
    },
    /// The connection dropped; what arrived is kept for the next attempt.
    Interrupted {
        bytes_kept: u64,
    },
    Transient(String),
    Cancelled,
    Storage(String),
}

impl DownloadError {
    /// Whether trying again later could work.
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::NotAllowed(_)
                | Self::NotFound
                | Self::TooLarge { .. }
                | Self::WrongKind
                | Self::Refused { .. }
        )
    }

    pub fn detail(&self) -> String {
        match self {
            Self::NotAllowed(detail) => format!("not downloaded: {detail}"),
            Self::NotFound => "the provider does not have this file".to_string(),
            Self::TooLarge { limit } => format!("the file is larger than {limit} bytes"),
            Self::WrongKind => "the file is not the kind of file it should be".to_string(),
            Self::Refused { status } => {
                format!("the provider refused the download (HTTP {status})")
            }
            Self::RateLimited { .. } => "the provider asked EmuWiz to slow down".to_string(),
            Self::Interrupted { bytes_kept } => format!(
                "the connection dropped; {bytes_kept} bytes are kept and the download will resume"
            ),
            Self::Transient(detail) => format!("temporary failure: {detail}"),
            Self::Cancelled => "cancelled".to_string(),
            Self::Storage(detail) => format!("could not store the file: {detail}"),
        }
    }
}

pub struct AssetDownloader<'a> {
    cache: &'a AssetCache,
    transport: &'a dyn EngineTransport,
    #[cfg(test)]
    test_origin: Option<String>,
}

impl<'a> AssetDownloader<'a> {
    pub fn new(cache: &'a AssetCache, transport: &'a dyn EngineTransport) -> Self {
        Self {
            cache,
            transport,
            #[cfg(test)]
            test_origin: None,
        }
    }

    /// Tests only: also accept addresses on this local test server.
    #[cfg(test)]
    pub(crate) fn with_test_origin(mut self, origin: &str) -> Self {
        self.test_origin = Some(origin.to_string());
        self
    }

    pub fn cache(&self) -> &AssetCache {
        self.cache
    }

    fn check_address(&self, provider: Provider, url: &str) -> Result<(), DownloadError> {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin
            && url.starts_with(&format!("{origin}/"))
        {
            return Ok(());
        }
        approved_https_url(url, approved_hosts(provider))
            .map(|_| ())
            .map_err(DownloadError::NotAllowed)
    }

    /// Downloads one asset into the cache, resuming a partial file. Returns
    /// the finished file. Makes no request when the asset is already cached.
    pub fn download(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        cancel: Option<&AtomicBool>,
    ) -> Result<PathBuf, DownloadError> {
        if let Some(path) = self.cache.cached(key, provider, reference) {
            return Ok(path);
        }
        self.check_address(provider, &reference.url)?;
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(DownloadError::Cancelled);
        }
        let part = self.cache.part_path(key, provider, reference);
        let storage = |error: std::io::Error| DownloadError::Storage(error.kind().to_string());
        if let Some(parent) = part.parent() {
            fs::create_dir_all(parent).map_err(storage)?;
        }
        let limit = max_bytes(reference.kind);
        let kept = match fs::symlink_metadata(&part) {
            Ok(metadata) if metadata.file_type().is_file() => metadata.len(),
            Ok(_) => {
                return Err(DownloadError::Storage(
                    "the partial download is not a regular file".to_string(),
                ));
            }
            Err(_) => 0,
        };
        let reply = self
            .transport
            .get(&HttpRequest {
                url: &reference.url,
                bearer: None,
                range_start: (kept > 0).then_some(kept),
            })
            .map_err(DownloadError::Transient)?;
        let mut written = match reply.status {
            200 => 0,
            206 if kept > 0 => kept,
            404 | 410 => return Err(DownloadError::NotFound),
            416 => {
                // The kept bytes no longer match what the provider has.
                fs::remove_file(&part).map_err(storage)?;
                return Err(DownloadError::Transient(
                    "the partial download was out of date and will restart".to_string(),
                ));
            }
            429 => {
                return Err(DownloadError::RateLimited {
                    retry_after_seconds: reply.retry_after_seconds,
                });
            }
            300..=399 => {
                return Err(DownloadError::NotAllowed(
                    "the provider redirected the download".to_string(),
                ));
            }
            500..=599 => {
                return Err(DownloadError::Transient(format!(
                    "the provider answered HTTP {}",
                    reply.status
                )));
            }
            status => return Err(DownloadError::Refused { status }),
        };
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(written > 0)
            .truncate(written == 0)
            .open(&part)
            .map_err(storage)?;
        let mut body = reply.body;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(DownloadError::Cancelled);
            }
            let read = match body.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => {
                    let _ = file.flush();
                    return Err(DownloadError::Interrupted {
                        bytes_kept: written,
                    });
                }
            };
            written += read as u64;
            if written > limit {
                drop(file);
                fs::remove_file(&part).map_err(storage)?;
                return Err(DownloadError::TooLarge { limit });
            }
            file.write_all(&buffer[..read]).map_err(storage)?;
        }
        file.sync_all().map_err(storage)?;
        drop(file);

        let mut head = [0u8; 16];
        let head_len = fs::File::open(&part)
            .and_then(|mut file| file.read(&mut head))
            .map_err(storage)?;
        let Some(extension) = accepted_extension(reference.kind, &head[..head_len]) else {
            fs::remove_file(&part).map_err(storage)?;
            return Err(DownloadError::WrongKind);
        };
        let destination = part.with_extension(extension);
        // Link, never rename: an existing destination is left exactly as it is.
        match fs::hard_link(&part, &destination) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(error)),
        }
        fs::remove_file(&part).map_err(storage)?;
        Ok(destination)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDownload {
    pub key: GameKey,
    pub provider: Provider,
    pub reference: AssetReference,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub not_before_unix_seconds: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedDownload {
    pub key: GameKey,
    pub provider: Provider,
    pub reference: AssetReference,
    pub reason: String,
    pub at_unix_seconds: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadQueueState {
    #[serde(default)]
    pub pending: Vec<PendingDownload>,
    #[serde(default)]
    pub failed: Vec<FailedDownload>,
}

impl DownloadQueueState {
    fn same(
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> impl Fn(&GameKey, Provider, &AssetReference) -> bool {
        let (key, reference) = (key.clone(), reference.clone());
        move |other_key, other_provider, other_reference| {
            *other_key == key && other_provider == provider && *other_reference == reference
        }
    }

    pub fn is_pending(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        let same = Self::same(key, provider, reference);
        self.pending
            .iter()
            .any(|item| same(&item.key, item.provider, &item.reference))
    }

    pub fn has_failed(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        let same = Self::same(key, provider, reference);
        self.failed
            .iter()
            .any(|item| same(&item.key, item.provider, &item.reference))
    }

    /// Adds a download unless it is already waiting or known to be
    /// impossible. Returns whether it was added.
    pub fn enqueue(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        if self.is_pending(key, provider, reference) || self.has_failed(key, provider, reference) {
            return false;
        }
        self.pending.push(PendingDownload {
            key: key.clone(),
            provider,
            reference: reference.clone(),
            attempts: 0,
            not_before_unix_seconds: 0,
            last_error: None,
        });
        true
    }

    pub fn remember_failure(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        reason: String,
        now_unix_seconds: u64,
    ) {
        if self.has_failed(key, provider, reference) {
            return;
        }
        if self.failed.len() >= MAX_REMEMBERED_FAILURES {
            self.failed.remove(0);
        }
        self.failed.push(FailedDownload {
            key: key.clone(),
            provider,
            reference: reference.clone(),
            reason,
            at_unix_seconds: now_unix_seconds,
        });
    }

    /// Forgets remembered failures for one game so they can be tried again.
    pub fn forget_failures(&mut self, key: &GameKey) -> usize {
        let before = self.failed.len();
        self.failed.retain(|item| item.key != *key);
        before - self.failed.len()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueRunReport {
    pub completed: usize,
    pub failed: usize,
    /// Kept for a later run (temporary failure, rate limit, not yet due).
    pub deferred: usize,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadQueue {
    path: PathBuf,
}

impl DownloadQueue {
    pub fn new(engine_root: &Path) -> Self {
        Self {
            path: engine_root.join(QUEUE_FILE_NAME),
        }
    }

    pub fn load(&self) -> Result<DownloadQueueState, String> {
        Ok(super::read_json(&self.path, MAX_QUEUE_BYTES)?.unwrap_or_default())
    }

    pub fn save(&self, state: &DownloadQueueState) -> Result<(), String> {
        super::write_json(&self.path, state)
    }

    /// Works through the waiting downloads that are due, at most `limit` of
    /// them. The queue file is saved after every item, so stopping at any
    /// point loses nothing.
    pub fn run(
        &self,
        downloader: &AssetDownloader<'_>,
        now_unix_seconds: u64,
        limit: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<QueueRunReport, String> {
        let mut state = self.load()?;
        let mut report = QueueRunReport::default();
        let mut index = 0;
        let mut attempted = 0;
        while index < state.pending.len() && attempted < limit {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                report.cancelled = true;
                break;
            }
            if state.pending[index].not_before_unix_seconds > now_unix_seconds {
                index += 1;
                continue;
            }
            attempted += 1;
            let item = state.pending[index].clone();
            match downloader.download(&item.key, item.provider, &item.reference, cancel) {
                Ok(_) => {
                    state.pending.remove(index);
                    report.completed += 1;
                }
                Err(DownloadError::Cancelled) => {
                    report.cancelled = true;
                    break;
                }
                Err(error) if error.is_permanent() => {
                    state.pending.remove(index);
                    state.remember_failure(
                        &item.key,
                        item.provider,
                        &item.reference,
                        error.detail(),
                        now_unix_seconds,
                    );
                    report.failed += 1;
                }
                Err(DownloadError::RateLimited {
                    retry_after_seconds,
                }) => {
                    let until = now_unix_seconds
                        + retry_after_seconds.unwrap_or(DEFAULT_RATE_LIMIT_PAUSE_SECONDS);
                    for pending in &mut state.pending {
                        if pending.provider == item.provider {
                            pending.not_before_unix_seconds =
                                pending.not_before_unix_seconds.max(until);
                        }
                    }
                    state.pending[index].last_error =
                        Some("the provider asked EmuWiz to slow down".to_string());
                    index += 1;
                }
                Err(error) => {
                    let pending = &mut state.pending[index];
                    // A dropped connection that kept bytes is progress, not
                    // a failed attempt.
                    if !matches!(error, DownloadError::Interrupted { bytes_kept } if bytes_kept > 0)
                    {
                        pending.attempts += 1;
                    }
                    pending.last_error = Some(error.detail());
                    if pending.attempts >= MAX_ATTEMPTS {
                        state.pending.remove(index);
                        state.remember_failure(
                            &item.key,
                            item.provider,
                            &item.reference,
                            format!("gave up after {MAX_ATTEMPTS} attempts: {}", error.detail()),
                            now_unix_seconds,
                        );
                        report.failed += 1;
                    } else {
                        pending.not_before_unix_seconds =
                            now_unix_seconds + 60 * 4u64.pow(pending.attempts);
                        index += 1;
                    }
                }
            }
            self.save(&state)?;
        }
        report.deferred = state.pending.len();
        self.save(&state)?;
        Ok(report)
    }
}

#[cfg(test)]
pub(crate) fn test_png(extra: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(std::iter::repeat_n(7u8, extra));
    bytes
}

#[cfg(test)]
mod tests {
    use super::super::http::UreqEngineTransport;
    use super::super::http::test_server::{Response, TestServer};
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn key() -> GameKey {
        GameKey::from_path(Path::new("/games/a.sfc"))
    }

    fn reference(origin: &str, path: &str, kind: AssetKind) -> AssetReference {
        AssetReference {
            kind,
            url: format!("{origin}{path}"),
        }
    }

    #[test]
    fn a_download_is_cached_and_never_requested_twice() {
        let server = TestServer::start(|_| Response::ok(test_png(100)));
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        let path = downloader
            .download(&key(), Provider::LibretroThumbnails, &asset, None)
            .unwrap();
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(fs::read(&path).unwrap(), test_png(100));
        assert!(path.starts_with(root.path().join("assets/libretro-thumbnails")));
        let again = downloader
            .download(&key(), Provider::LibretroThumbnails, &asset, None)
            .unwrap();
        assert_eq!(again, path);
        assert_eq!(server.paths().len(), 1);
        assert_eq!(
            cache.cached(&key(), Provider::LibretroThumbnails, &asset),
            Some(path)
        );
    }

    #[test]
    fn a_dropped_download_resumes_from_the_bytes_already_kept() {
        let body = test_png(5000);
        let served = body.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |request| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                let mut response = Response::ok(served.clone());
                response.cut_after = Some(1000);
                return response;
            }
            let start: usize = request
                .header("range")
                .and_then(|range| range.strip_prefix("bytes="))
                .and_then(|range| range.strip_suffix('-'))
                .and_then(|start| start.parse().ok())
                .expect("the second request must ask for a range");
            let mut response = Response::ok(served[start..].to_vec());
            response.status = 206;
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        let first = downloader.download(&key(), Provider::TheGamesDb, &asset, None);
        let Err(DownloadError::Interrupted { bytes_kept }) = first else {
            panic!("expected an interrupted download, got {first:?}");
        };
        assert!(bytes_kept > 0 && bytes_kept <= 1000, "{bytes_kept}");
        assert!(cache.cached(&key(), Provider::TheGamesDb, &asset).is_none());
        let path = downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].header("range"),
            Some(format!("bytes={bytes_kept}-").as_str())
        );
    }

    #[test]
    fn a_server_that_ignores_the_range_restarts_the_file_cleanly() {
        let body = test_png(3000);
        let served = body.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |_| {
            let mut response = Response::ok(served.clone());
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                response.cut_after = Some(500);
            }
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        assert!(
            downloader
                .download(&key(), Provider::TheGamesDb, &asset, None)
                .is_err()
        );
        let path = downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
    }

    #[test]
    fn wrong_content_missing_files_and_oversized_files_are_permanent_failures() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/html" => Response::ok(b"<html>not an image</html>".to_vec()),
            "/big" => Response::ok(test_png(MAX_IMAGE_BYTES as usize + 10)),
            "/moved" => Response::status(302),
            _ => Response::status(404),
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        for (path, expected) in [
            ("/html", DownloadError::WrongKind),
            ("/missing", DownloadError::NotFound),
            (
                "/big",
                DownloadError::TooLarge {
                    limit: MAX_IMAGE_BYTES,
                },
            ),
        ] {
            let asset = reference(&server.origin, path, AssetKind::CoverFront);
            let error = downloader
                .download(&key(), Provider::TheGamesDb, &asset, None)
                .unwrap_err();
            assert_eq!(error, expected, "{path}");
            assert!(error.is_permanent());
            assert!(cache.cached(&key(), Provider::TheGamesDb, &asset).is_none());
            assert!(
                !cache
                    .part_path(&key(), Provider::TheGamesDb, &asset)
                    .exists()
            );
        }
        let moved = reference(&server.origin, "/moved", AssetKind::CoverFront);
        assert!(matches!(
            downloader.download(&key(), Provider::TheGamesDb, &moved, None),
            Err(DownloadError::NotAllowed(_))
        ));
    }

    #[test]
    fn an_address_off_the_approved_hosts_is_refused_without_a_request() {
        struct Never;
        impl EngineTransport for Never {
            fn get(&self, _: &HttpRequest<'_>) -> Result<super::super::http::HttpReply, String> {
                panic!("no request may be made");
            }
        }
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let downloader = AssetDownloader::new(&cache, &Never);
        for (provider, url) in [
            (Provider::TheGamesDb, "https://example.org/a.png"),
            (Provider::TheGamesDb, "http://cdn.thegamesdb.net/a.png"),
            (
                Provider::TheGamesDb,
                "https://thumbnails.libretro.com/a.png",
            ),
            (Provider::Romm, "https://cdn.thegamesdb.net/a.png"),
            (Provider::SteamGridDb, "https://10.0.0.1/a.png"),
        ] {
            let asset = AssetReference {
                kind: AssetKind::CoverFront,
                url: url.to_string(),
            };
            assert!(
                matches!(
                    downloader.download(&key(), provider, &asset, None),
                    Err(DownloadError::NotAllowed(_))
                ),
                "{url}"
            );
        }
    }

    #[test]
    fn content_is_recognised_by_its_bytes_for_each_kind() {
        assert_eq!(
            accepted_extension(AssetKind::CoverFront, &test_png(4)),
            Some("png")
        );
        assert_eq!(
            accepted_extension(AssetKind::Logo, b"\xff\xd8\xff\xe0rest"),
            Some("jpg")
        );
        assert_eq!(
            accepted_extension(AssetKind::Screenshot, b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some("webp")
        );
        assert_eq!(
            accepted_extension(AssetKind::Video, b"\x00\x00\x00\x20ftypisom"),
            Some("mp4")
        );
        assert_eq!(
            accepted_extension(AssetKind::Manual, b"%PDF-1.7"),
            Some("pdf")
        );
        assert_eq!(accepted_extension(AssetKind::CoverFront, b"%PDF-1.7"), None);
        assert_eq!(accepted_extension(AssetKind::Video, &test_png(4)), None);
        assert_eq!(accepted_extension(AssetKind::CoverFront, b"<svg"), None);
    }

    #[test]
    fn the_queue_finishes_what_it_can_remembers_what_it_cannot_and_survives_a_restart() {
        let fail_once = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fail_once);
        let server = TestServer::start(move |request| match request.path.as_str() {
            "/good.png" => Response::ok(test_png(10)),
            "/flaky.png" => {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    Response::status(503)
                } else {
                    Response::ok(test_png(20))
                }
            }
            _ => Response::status(404),
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let queue = DownloadQueue::new(root.path());
        let good = reference(&server.origin, "/good.png", AssetKind::CoverFront);
        let flaky = reference(&server.origin, "/flaky.png", AssetKind::Screenshot);
        let gone = reference(&server.origin, "/gone.png", AssetKind::Logo);
        let mut state = queue.load().unwrap();
        for asset in [&good, &flaky, &gone] {
            assert!(state.enqueue(&key(), Provider::TheGamesDb, asset));
        }
        assert!(
            !state.enqueue(&key(), Provider::TheGamesDb, &good),
            "no duplicates"
        );
        queue.save(&state).unwrap();

        let report = queue.run(&downloader, 1_000, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (1, 1, 1)
        );

        // A new queue object reads the saved file: this is the restart.
        let queue = DownloadQueue::new(root.path());
        let state = queue.load().unwrap();
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending[0].attempts, 1);
        assert!(state.has_failed(&key(), Provider::TheGamesDb, &gone));
        // Not due yet: nothing is requested.
        let before = server.paths().len();
        let report = queue.run(&downloader, 1_001, 10, None).unwrap();
        assert_eq!((report.completed, report.deferred), (0, 1));
        assert_eq!(server.paths().len(), before);
        // Due: it completes.
        let report = queue.run(&downloader, 1_000 + 3_600, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (1, 0, 0)
        );
        assert!(cache.cached(&key(), Provider::TheGamesDb, &flaky).is_some());

        // A known-impossible download is not queued again until forgotten.
        let mut state = queue.load().unwrap();
        assert!(!state.enqueue(&key(), Provider::TheGamesDb, &gone));
        assert_eq!(state.forget_failures(&key()), 1);
        assert!(state.enqueue(&key(), Provider::TheGamesDb, &gone));
    }

    #[test]
    fn a_rate_limit_pauses_every_waiting_download_of_that_provider() {
        let server = TestServer::start(|_| {
            let mut response = Response::status(429);
            response
                .headers
                .push(("Retry-After".to_string(), "120".to_string()));
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let queue = DownloadQueue::new(root.path());
        let mut state = DownloadQueueState::default();
        for path in ["/a.png", "/b.png", "/c.png"] {
            state.enqueue(
                &key(),
                Provider::SteamGridDb,
                &reference(&server.origin, path, AssetKind::CoverFront),
            );
        }
        queue.save(&state).unwrap();
        let report = queue.run(&downloader, 500, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (0, 0, 3)
        );
        assert_eq!(
            server.paths().len(),
            1,
            "one request, then the provider is left alone"
        );
        let state = queue.load().unwrap();
        assert!(
            state
                .pending
                .iter()
                .all(|item| item.not_before_unix_seconds == 620)
        );
        assert!(state.pending.iter().all(|item| item.attempts == 0));
    }

    #[test]
    fn cancelling_stops_before_any_request() {
        let server = TestServer::start(|_| Response::ok(test_png(10)));
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let cancel = AtomicBool::new(true);
        let asset = reference(&server.origin, "/a.png", AssetKind::CoverFront);
        assert_eq!(
            downloader.download(&key(), Provider::TheGamesDb, &asset, Some(&cancel)),
            Err(DownloadError::Cancelled)
        );
        assert!(server.paths().is_empty());
    }
}
