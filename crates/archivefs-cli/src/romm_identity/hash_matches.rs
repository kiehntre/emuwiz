//! `identity source romm hash-matches`: which RomM games hold the content of
//! games EmuWiz has verified.
//!
//! Read-only. It reads the library database, the configured DAT catalogues
//! named by the chosen games and the imported RomM cache; it never contacts
//! RomM and never writes anything. A match is a report for a person, never
//! proof of identity and never a reason to change anything.
//!
//! Bounded on purpose: each game's freshness check looks at its file, so the
//! command stops after `--limit` verified games instead of walking the whole
//! library (some of which may sit on remote-backed storage).

use std::collections::HashSet;

use archivefs_core::dat::library_identity_summary::DatVerificationState;
use archivefs_core::game_identity_view::{GameIdentityView, LookupScope};
use archivefs_core::identity_source::romm::hash_match::{
    RommHashIndex, RommHashMatch, RommLookupHashes, RommPlatformAgreement,
};
use serde::Serialize;

use super::{
    Context, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT, open_cache_for_reading, reject_extra, take_number,
    take_string,
};

#[derive(Debug, Serialize)]
struct HashMatchReport {
    games_checked: usize,
    one: usize,
    several: usize,
    none: usize,
    /// Verified once, but no current verified match to look up by now.
    no_current_lookup: usize,
    games: Vec<GameMatch>,
}

#[derive(Debug, Serialize)]
struct GameMatch {
    archive_id: i64,
    name: String,
    platform: Option<String>,
    /// `whole_file` or `archive_member`.
    scope: Option<&'static str>,
    outcome: &'static str,
    romm: Vec<RommHit>,
}

#[derive(Debug, Serialize)]
struct RommHit {
    romm_id: String,
    title: Option<String>,
    romm_platform: Option<String>,
    agreed_on: &'static str,
    /// `agrees`, `differs` or `unknown`.
    platform: &'static str,
}

pub(super) fn hash_matches(
    context: &Context,
    mut args: Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let platform_filter = take_string(&mut args, "--platform")?;
    let limit = take_number(&mut args, "--limit")?
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    reject_extra(&args, "hash-matches")?;

    let database_path = context
        .database_path
        .as_ref()
        .ok_or("hash-matches needs the library database")?;
    let database = archivefs_core::Database::open_read_only(database_path)?;
    let cache = open_cache_for_reading(context)?;
    let index = RommHashIndex::of(&cache.records);

    // First the games: verified once, on the wanted platform, at most `limit`.
    let mut chosen = Vec::new();
    let mut wanted_sources = HashSet::new();
    for archive in database.load_archives()? {
        if chosen.len() >= limit {
            break;
        }
        if platform_filter
            .as_deref()
            .is_some_and(|wanted| archive.platform.as_deref() != Some(wanted))
        {
            continue;
        }
        let verified: Vec<String> = database
            .library_dat_identities_for_item(archive.id)?
            .into_iter()
            .filter(|row| {
                matches!(
                    row.verification_state,
                    DatVerificationState::VerifiedSingleMatch { .. }
                )
            })
            .map(|row| row.source.source_id)
            .collect();
        if verified.is_empty() {
            continue;
        }
        wanted_sources.extend(verified);
        chosen.push(archive);
    }

    // Then only the catalogues those games were verified against, so the
    // freshness rule is the GUI's own (GameIdentityView::load_with_lookup).
    let configured = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| {
            archivefs_core::dat::configured_catalogues::load_configured_catalogues_among(
                &path,
                Some(&wanted_sources),
            )
        })
        .unwrap_or_default();

    let mut report = HashMatchReport {
        games_checked: chosen.len(),
        one: 0,
        several: 0,
        none: 0,
        no_current_lookup: 0,
        games: Vec::new(),
    };
    for archive in &chosen {
        let view = GameIdentityView::load_with_lookup(&database, archive, &configured)?;
        let lookup = view.lookup_hashes();
        let found = lookup.map(|hashes| {
            index.find(
                &RommLookupHashes::from_lookup(hashes),
                archive.platform.as_deref(),
            )
        });
        let (outcome, hits) = match found {
            None => {
                report.no_current_lookup += 1;
                ("no_current_lookup", Vec::new())
            }
            Some(RommHashMatch::None) => {
                report.none += 1;
                ("none", Vec::new())
            }
            Some(RommHashMatch::One(hit)) => {
                report.one += 1;
                ("one", vec![hit])
            }
            Some(RommHashMatch::Several(hits)) => {
                report.several += 1;
                ("several", hits)
            }
        };
        report.games.push(GameMatch {
            archive_id: archive.id,
            name: archive
                .absolute_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            platform: archive.platform.clone(),
            scope: lookup.map(|hashes| match hashes.scope {
                LookupScope::WholeFile => "whole_file",
                LookupScope::ArchiveMember { .. } => "archive_member",
                LookupScope::ContainerFile => "container_file",
            }),
            outcome,
            romm: hits
                .into_iter()
                .map(|hit| RommHit {
                    romm_id: hit.record.provider_game_id.clone(),
                    title: hit.record.title.clone(),
                    romm_platform: hit.record.provider_platform_name.clone(),
                    agreed_on: hit.agreed_on.label(),
                    platform: match hit.platform {
                        RommPlatformAgreement::Agrees => "agrees",
                        RommPlatformAgreement::Differs { .. } => "differs",
                        RommPlatformAgreement::Unknown => "unknown",
                    },
                })
                .collect(),
        });
    }

    context.emit(&report, || render(&report))
}

fn render(report: &HashMatchReport) -> Vec<String> {
    let mut lines = vec![
        format!(
            "{} verified game(s) checked: {} in one RomM game, {} in several (duplicates), \
             {} not in RomM, {} without a current verified match",
            report.games_checked, report.one, report.several, report.none, report.no_current_lookup
        ),
        "Read-only: nothing was changed in RomM or EmuWiz. A match is not proof of identity."
            .to_string(),
    ];
    for game in &report.games {
        lines.push(format!(
            "{} [{}]: {}",
            game.name,
            game.platform.as_deref().unwrap_or("no platform"),
            game.outcome
        ));
        for hit in &game.romm {
            lines.push(format!(
                "    RomM {} {} ({}; {}, platform {})",
                hit.romm_id,
                hit.title.as_deref().unwrap_or("(no title)"),
                hit.romm_platform.as_deref().unwrap_or("?"),
                hit.agreed_on,
                hit.platform
            ));
        }
    }
    lines
}
