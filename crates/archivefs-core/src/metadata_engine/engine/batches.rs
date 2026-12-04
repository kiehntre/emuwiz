//! Working through a library larger than one batch.
//!
//! A run takes the next batch of games (200 unless the caller asks for
//! another size; it is a default, not a maximum) and scrapes it as one bulk
//! run. The saved *pass* remembers the last game of the last finished batch,
//! so the next batch, in this run or a later one, starts after it instead of
//! picking the same first games again. Games that already have a stored
//! result are skipped, so nobody is asked about them twice. When no game is
//! left after the saved position the pass is complete, and the next run
//! starts a new pass from the beginning (which then reaches only games that
//! still have no result, for example because a provider was paused). A run
//! with `all_batches` that began part-way through a pass goes on into that
//! new pass once, so it ends with every selected game worked through. No
//! game is scraped twice in one run.
//!
//! The scraper's rate-limit pauses hold across batches: within a run the
//! same scraper works every batch, and with
//! [`Scraper::with_saved_pauses`] they also hold into the next run.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{BulkItem, BulkJobState, ScrapeRequest, Scraper, bulk_job_path};

/// Games per batch unless the caller chooses another size.
pub const DEFAULT_BATCH_SIZE: usize = 200;
pub const PASS_FILE_NAME: &str = "scrape-pass.json";
const MAX_PASS_BYTES: u64 = 64 * 1024;

/// How far a pass through the selected games has come.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrapePass {
    /// Identifies what is being worked through: a pass only continues the
    /// same selection.
    pub selection: String,
    /// The name of the last game of the last finished batch.
    pub after: Option<String>,
    pub batches: usize,
    pub games: usize,
}

pub fn pass_path(engine_root: &Path) -> PathBuf {
    engine_root.join(PASS_FILE_NAME)
}

/// One run over a library.
pub struct LibraryRun<'r, G> {
    /// Every selected game, in any order.
    pub games: &'r [G],
    /// A stable, unique name per game (its path): the order of the pass.
    pub name: &'r dyn Fn(&G) -> String,
    /// Whether the game already has a stored result.
    pub done: &'r dyn Fn(&G) -> bool,
    /// Builds the bulk item for a game; called only for games in a batch.
    pub item: &'r mut dyn FnMut(&G) -> BulkItem,
    /// The caller's description of the selection (platform filter, options
    /// that change what may be sent). A different selection starts a new pass.
    pub selection: &'r str,
    pub batch_size: usize,
    /// Games to skip at the start of the first batch.
    pub offset: usize,
    /// Include games that already have a result (`--again`, refresh mode).
    pub again: bool,
    /// Keep going batch by batch until the pass is complete. Otherwise one
    /// batch is done and the next run continues.
    pub all_batches: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryRunReport {
    /// Batches finished in this run.
    pub batches: usize,
    /// Games worked on in this run.
    pub games: usize,
    pub lookups: usize,
    pub downloaded: usize,
    pub queued: usize,
    pub suggestions: usize,
    pub errors: usize,
    /// Cancelled or interrupted inside a batch; the same run continues it.
    pub stopped: bool,
    /// No selected game is left after the saved position.
    pub pass_complete: bool,
}

fn selection_fingerprint(selection: &str, again: bool, request: &ScrapeRequest) -> String {
    let mut digest = Sha256::new();
    digest.update(selection.as_bytes());
    digest.update([0, u8::from(again)]);
    digest.update(format!("{:?}{:?}", request.want_fields, request.want_assets).as_bytes());
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Scraper<'_> {
    /// Scrapes the next batch of `run.games`, or every remaining batch with
    /// `run.all_batches`. See the module documentation.
    pub fn run_library<G>(
        &self,
        run: LibraryRun<'_, G>,
        request: &ScrapeRequest,
        engine_root: &Path,
        now: &dyn Fn() -> u64,
        cancel: Option<&AtomicBool>,
        progress: &mut dyn FnMut(usize, &BulkJobState),
    ) -> Result<LibraryRunReport, String> {
        let LibraryRun {
            games,
            name,
            done,
            item,
            selection,
            batch_size,
            mut offset,
            again,
            all_batches,
        } = run;
        let batch_size = batch_size.max(1);
        let selection = selection_fingerprint(selection, again, request);
        let path = pass_path(engine_root);
        let mut pass = match super::super::read_json::<ScrapePass>(&path, MAX_PASS_BYTES)? {
            Some(saved) if saved.selection == selection => saved,
            _ => ScrapePass {
                selection,
                after: None,
                batches: 0,
                games: 0,
            },
        };
        let mut order: Vec<(String, usize)> = games
            .iter()
            .enumerate()
            .map(|(index, game)| (name(game), index))
            .collect();
        order.sort();
        // Games scraped in this run are not scraped again by it.
        let mut attempted: HashSet<usize> = HashSet::new();
        let wanted = |attempted: &HashSet<usize>, index: usize| {
            !attempted.contains(&index) && (again || !done(&games[index]))
        };
        let mut may_wrap = all_batches && pass.after.is_some();
        let mut report = LibraryRunReport::default();
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                report.stopped = true;
                break;
            }
            let start = match &pass.after {
                Some(after) => order.partition_point(|(game, _)| game <= after),
                None => 0,
            };
            let batch: Vec<&(String, usize)> = order[start..]
                .iter()
                .filter(|entry| wanted(&attempted, entry.1))
                .skip(offset)
                .take(batch_size)
                .collect();
            offset = 0;
            if batch.is_empty() {
                if may_wrap {
                    may_wrap = false;
                    pass.after = None;
                    super::super::write_json(&path, &pass)?;
                    continue;
                }
                report.pass_complete = true;
                break;
            }
            let batch: Vec<(String, usize)> = batch.into_iter().cloned().collect();
            let items: Vec<BulkItem> = batch.iter().map(|entry| item(&games[entry.1])).collect();
            attempted.extend(batch.iter().map(|entry| entry.1));
            let number = pass.batches + 1;
            let state = self.run_bulk(
                &items,
                request,
                &bulk_job_path(engine_root),
                now,
                cancel,
                &mut |state| progress(number, state),
            )?;
            report.lookups += state.lookups;
            report.downloaded += state.downloaded;
            report.queued += state.queued;
            report.suggestions += state.suggestions;
            report.errors += state.errors;
            if !state.finished {
                report.stopped = true;
                break;
            }
            report.batches += 1;
            report.games += items.len();
            let last = batch.last().map(|entry| entry.0.clone());
            pass.after = last;
            pass.batches += 1;
            pass.games += items.len();
            let next = pass
                .after
                .as_ref()
                .map(|after| order.partition_point(|(game, _)| game <= after))
                .unwrap_or(0);
            if !order[next..]
                .iter()
                .any(|entry| wanted(&attempted, entry.1))
            {
                if may_wrap {
                    may_wrap = false;
                    pass.after = None;
                    super::super::write_json(&path, &pass)?;
                    continue;
                }
                report.pass_complete = true;
                break;
            }
            super::super::write_json(&path, &pass)?;
            if !all_batches {
                break;
            }
        }
        if report.pass_complete {
            // The next run starts a new pass from the beginning.
            pass.after = None;
            pass.batches = 0;
            pass.games = 0;
            super::super::write_json(&path, &pass)?;
        }
        Ok(report)
    }
}
