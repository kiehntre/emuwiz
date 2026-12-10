//! Candidate-name sources for renaming. A new file name can come from several
//! places, and a verified catalogue name is only one of them: a name the
//! person typed, a find-and-replace on the current name, a template, or a
//! clean-up of the current name. None of the others needs a verified
//! catalogue identity or a master ROM root. A later source (names derived
//! from metadata or filename analysis) is one more [`NameSource`] variant.
//!
//! A source only proposes a name (the file stem; the file's own extension
//! always stays). Applying it is the one-game rename's preview, journal and
//! Undo ([`super::game_rename`]), so every safety refusal stays in one place.

use std::collections::HashMap;
use std::path::Path;

/// Where a proposed file name comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSource {
    /// Exactly this name, typed by the person.
    Typed(String),
    /// Replace `find` with `replace` in the current file stem.
    FindReplace {
        find: String,
        replace: String,
        case_sensitive: bool,
    },
    /// A template over the current name: `{name}` (current stem), `{title}`
    /// (the library title), `{platform}`, `{n}` (1, 2, 3 ... in the order the
    /// games are listed, or `{n:3}` zero-padded to 3 digits).
    Template(String),
    /// Tidy the current name: underscores to spaces, runs of spaces
    /// collapsed, trimmed.
    Cleanup,
    /// The names the saved, verified catalogue check gives the game, one
    /// candidate per catalogue (see [`catalogue_candidates`]).
    Catalogue,
    /// One candidate chosen from a list shown for the game (a catalogue name,
    /// a remote-storage catalogue name, a Hasheous suggestion). Its status
    /// decides whether it can be applied.
    Candidate(CandidateName),
}

/// What the person's game looks like to a source.
#[derive(Debug, Clone)]
pub struct NameInput<'a> {
    pub path: &'a Path,
    /// The library title (never the file name).
    pub title: &'a str,
    pub platform: &'a str,
    /// 1-based position in the list being renamed.
    pub position: usize,
}

/// One proposed name and where it came from, shown beside the old name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateName {
    /// The new file stem.
    pub stem: String,
    pub label: String,
    pub status: CandidateStatus,
}

/// Whether a candidate may be applied as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateStatus {
    /// Backed by current evidence or typed by the person: applicable.
    Applicable,
    /// A catalogue name whose file the storage cannot prove unchanged (a
    /// remote-backed file). Shown, never applied until the file is rechecked
    /// on a worker (`recheck_candidate_content`, AUTODAT) says it matches.
    RecheckRequired,
    /// A suggestion from a lookup service (Hasheous): shown and clearly
    /// labelled, never applied automatically; the person must choose it.
    SuggestionOnly,
}

impl NameSource {
    /// The proposed stem for one game, or `None` when this source has no
    /// change to offer for it (the name stays). `Err` says in plain words why
    /// the result cannot be used.
    pub fn propose(&self, input: &NameInput<'_>) -> Result<Option<CandidateName>, String> {
        let stem = input
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .ok_or("This game has no file name.")?;
        let (new, label) = match self {
            Self::Typed(text) => (text.clone(), "typed name"),
            Self::FindReplace {
                find,
                replace,
                case_sensitive,
            } => {
                if find.is_empty() {
                    return Err("Type the text to find.".into());
                }
                (
                    replace_in(&stem, find, replace, *case_sensitive),
                    "find and replace",
                )
            }
            Self::Template(template) => (expand(template, &stem, input)?, "template"),
            Self::Cleanup => (tidy(&stem), "tidied name"),
            Self::Catalogue => return Ok(None),
            Self::Candidate(candidate) => {
                return match candidate.status {
                    CandidateStatus::Applicable => {
                        check_stem(&candidate.stem)?;
                        Ok((candidate.stem != stem).then(|| candidate.clone()))
                    }
                    CandidateStatus::RecheckRequired => Err(format!(
                        "Recheck required: the name \"{}\" ({}) cannot be applied until the file is rechecked.",
                        candidate.stem, candidate.label
                    )),
                    CandidateStatus::SuggestionOnly => Err(format!(
                        "The name \"{}\" is only a suggestion ({}) and is never applied automatically. Choose it to use it.",
                        candidate.stem, candidate.label
                    )),
                };
            }
        };
        let new = new.trim().to_owned();
        if new == stem {
            return Ok(None);
        }
        check_stem(&new)?;
        Ok(Some(CandidateName {
            stem: new,
            label: label.into(),
            status: CandidateStatus::Applicable,
        }))
    }
}

/// A stem is usable as a file name.
fn check_stem(stem: &str) -> Result<(), String> {
    if stem.is_empty() {
        return Err("The new name would be empty.".into());
    }
    if stem.contains(['/', '\\']) || stem.chars().any(char::is_control) {
        return Err("A file name cannot contain / or \\ or control characters.".into());
    }
    if stem.starts_with('.') {
        return Err("A file name cannot start with a dot.".into());
    }
    Ok(())
}

fn replace_in(text: &str, find: &str, replace: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        return text.replace(find, replace);
    }
    let lower = text.to_lowercase();
    let needle = find.to_lowercase();
    // Lower-casing can change byte lengths; only trust positions when it did not.
    if lower.len() != text.len() || needle.len() != find.len() {
        return text.replace(find, replace);
    }
    let mut out = String::new();
    let mut at = 0;
    while let Some(hit) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + hit]);
        out.push_str(replace);
        at += hit + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

fn tidy(stem: &str) -> String {
    stem.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn expand(template: &str, stem: &str, input: &NameInput<'_>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or("The template has a { without a closing }.")?;
        let field = &after[..close];
        match field {
            "name" => out.push_str(stem),
            "title" => out.push_str(input.title),
            "platform" => out.push_str(input.platform),
            "n" => out.push_str(&input.position.to_string()),
            _ => match field
                .strip_prefix("n:")
                .and_then(|w| w.parse::<usize>().ok())
            {
                Some(width) if width <= 9 => out.push_str(&format!("{:0width$}", input.position)),
                _ => {
                    return Err(format!(
                        "The template field {{{field}}} is not known. Use {{name}}, {{title}}, {{platform}} or {{n}}."
                    ));
                }
            },
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Catalogue candidates for one game from the one shared freshness rule
/// ([`crate::dat::current_dat_identity::current_dat_identities`]): only rows
/// whose file is unchanged, whose catalogue is still configured and whose
/// summary is fresh and a verified single match. Several catalogues give
/// several candidates, each labelled with its catalogue, never picked
/// silently. No such row means no candidate: every other source still works.
pub fn catalogue_candidates(
    database: &crate::Database,
    archive_id: i64,
    path: &Path,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
) -> Vec<CandidateName> {
    use crate::dat::current_dat_identity::current_dat_identities;
    use crate::dat::library_identity_summary::DatProvenanceFreshness;
    let Ok(rows) = current_dat_identities(database, archive_id, path, configured) else {
        return Vec::new();
    };
    let mut out: Vec<CandidateName> = Vec::new();
    for row in rows {
        let fresh = row.summary.as_ref().is_some_and(|summary| {
            summary.is_verified() && summary.provenance_freshness == DatProvenanceFreshness::Current
        });
        if row.file_state != crate::dat::library_identity_summary::DiscFileState::Unchanged
            || !row.source_configured
            || !fresh
        {
            continue;
        }
        let Some(name) = row.persisted.canonical.canonical_dat_name.clone() else {
            continue;
        };
        if check_stem(&name).is_err() {
            continue;
        }
        let candidate = CandidateName {
            stem: name,
            label: format!("catalogue {}", row.persisted.source.source_name),
            status: CandidateStatus::Applicable,
        };
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// One game's row in a rename by rule: what it is now, what the rule would
/// make it, and the reviewed one-game rename (or why there is none).
#[derive(Debug, Clone)]
pub struct RuleRow {
    pub source: std::path::PathBuf,
    pub title: String,
    pub current: String,
    /// `None` when the rule leaves the name alone.
    pub proposed: Option<CandidateName>,
    /// Names the saved checks offer for this game, each labelled with where
    /// it comes from. Never picked silently: the person chooses one.
    pub candidates: Vec<CandidateName>,
    /// The reviewed rename, or the plain-words reason it cannot be done.
    pub preview: Result<super::game_rename::GameRenamePreview, String>,
}

/// A game offered to a rule.
#[derive(Debug, Clone)]
pub struct RuleGame {
    pub path: std::path::PathBuf,
    pub title: String,
    pub platform: String,
}

/// Previews `source` for every game, read-only. Each row is the one-game
/// rename's own preview, so it refuses exactly what the one-game rename
/// refuses (saves that cannot be told apart, a name already taken, a disc
/// list naming the file, an arcade set); two games that would get the same
/// name are refused here too, the second one.
#[allow(clippy::too_many_arguments)]
pub fn preview_by_rule(
    database: &crate::Database,
    games: &[RuleGame],
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
) -> Vec<RuleRow> {
    let mut taken: std::collections::HashSet<std::path::PathBuf> = Default::default();
    let mut rows = Vec::with_capacity(games.len());
    for (index, game) in games.iter().enumerate() {
        let current = game
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let candidates = database
            .find_archive_id_by_absolute_path(&game.path)
            .ok()
            .flatten()
            .map(|id| catalogue_candidates(database, id, &game.path, catalogues))
            .unwrap_or_default();
        // A name chosen for this one game (typed, or one of its candidates)
        // replaces the rule's result for it.
        let resolved;
        let mut catalogue_problem: Option<String> = None;
        let source = match overrides.get(&game.path) {
            Some(chosen) => chosen,
            None if matches!(source, NameSource::Catalogue) => match candidates.as_slice() {
                [one] => {
                    resolved = NameSource::Candidate(one.clone());
                    &resolved
                }
                [] => {
                    catalogue_problem = Some(
                            "No verified catalogue name for this game (it has not been checked, or the check is out of date)."
                                .into(),
                        );
                    source
                }
                _ => {
                    catalogue_problem = Some(
                        "Several catalogues name this game differently. Choose one below.".into(),
                    );
                    source
                }
            },
            None => source,
        };
        let proposed = match catalogue_problem {
            Some(problem) => Err(problem),
            None => source.propose(&NameInput {
                path: &game.path,
                title: &game.title,
                platform: &game.platform,
                position: index + 1,
            }),
        };
        let (proposed, preview) = match proposed {
            Err(reason) => (None, Err(reason)),
            Ok(None) => (None, Err("The name stays as it is.".into())),
            Ok(Some(candidate)) => {
                let file_only = || {
                    // A playlist or cue sheet renames with its whole disc set.
                    if super::disc_sets::sheet_kind(&game.path).is_some() {
                        super::game_rename::preview_disc_set_rename(
                            database,
                            &game.path,
                            &candidate.stem,
                            generation,
                            save_locations,
                        )
                    } else {
                        super::game_rename::preview_game_rename(
                            database,
                            &game.path,
                            &candidate.stem,
                            generation,
                            save_locations,
                        )
                    }
                };
                // With "also rename the folder": a game that has a folder of
                // its own to itself moves with it; any other keeps its folder,
                // and the preview says why in words.
                let preview = if with_folder {
                    match super::game_rename::preview_game_folder_rename(
                        database,
                        &game.path,
                        &candidate.stem,
                        generation,
                        save_locations,
                    ) {
                        Ok(preview) => Ok(preview),
                        Err(reason) => file_only().map(|mut preview| {
                            preview
                                .notes
                                .push(format!("Its folder is kept as it is: {reason}"));
                            preview
                        }),
                    }
                } else {
                    file_only()
                }
                .and_then(|preview| {
                    if taken.insert(preview.destination.clone()) {
                        Ok(preview)
                    } else {
                        Err(format!(
                            "Another game in this list would also be named {}. Nothing was changed.",
                            preview.new_file_name
                        ))
                    }
                });
                (Some(candidate), preview)
            }
        };
        rows.push(RuleRow {
            source: game.path.clone(),
            title: game.title.clone(),
            current,
            proposed,
            candidates,
            preview,
        });
    }
    rows
}

/// The previews a rule's reviewed rows would apply, with the person's
/// library-title choice already in them. This is what the person is shown,
/// what an approval is minted for ([`super::game_rename::approve_preview`]),
/// and what [`apply_by_rule`] applies. Rows whose preview was refused are
/// left out.
pub fn rule_previews(
    rows: &[RuleRow],
    keep_library_title: bool,
) -> Vec<super::game_rename::GameRenamePreview> {
    rows.iter()
        .filter_map(|row| row.preview.as_ref().ok().cloned())
        .map(|mut preview| {
            if keep_library_title {
                preview.keep_library_title();
            }
            preview
        })
        .collect()
}

/// Applies the approved previews as ONE journalled transaction with ONE Undo
/// in History: every game and all its saves are renamed together or not at
/// all. Returns the History transaction id. The approval must be for exactly
/// these previews (see [`rule_previews`]); they must share one library folder.
pub fn apply_by_rule(
    previews: &[super::game_rename::GameRenamePreview],
    approval: &super::game_rename::RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    save_locations: &super::game_rename::RetroArchSaveLocations,
) -> Result<String, String> {
    let refs: Vec<&super::game_rename::GameRenamePreview> = previews.iter().collect();
    super::game_rename::apply_game_rename_batch(
        &refs,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
    )
    .map(|outcome| outcome.transaction.transaction_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(path: &'a Path, position: usize) -> NameInput<'a> {
        NameInput {
            path,
            title: "My Title",
            platform: "SNES",
            position,
        }
    }

    fn stem(source: &NameSource, file: &str, position: usize) -> Option<String> {
        source
            .propose(&input(Path::new(file), position))
            .unwrap()
            .map(|c| c.stem)
    }

    #[test]
    fn find_and_replace_needs_no_catalogue_and_ignores_case_when_asked() {
        let find = |case_sensitive| NameSource::FindReplace {
            find: "final v2".into(),
            replace: "".into(),
            case_sensitive,
        };
        assert_eq!(
            stem(&find(false), "/g/zelda_FINAL V2.sfc", 1).as_deref(),
            Some("zelda_")
        );
        assert_eq!(stem(&find(true), "/g/zelda_FINAL V2.sfc", 1), None);
        assert!(
            NameSource::FindReplace {
                find: "".into(),
                replace: "x".into(),
                case_sensitive: false
            }
            .propose(&input(Path::new("/g/a.sfc"), 1))
            .is_err()
        );
    }

    #[test]
    fn templates_cleanup_and_typed_names() {
        let t = NameSource::Template("{n:3} - {title} [{platform}]".into());
        assert_eq!(
            stem(&t, "/g/a.sfc", 7).as_deref(),
            Some("007 - My Title [SNES]")
        );
        assert!(
            NameSource::Template("{bogus}".into())
                .propose(&input(Path::new("/g/a.sfc"), 1))
                .is_err()
        );
        assert_eq!(
            stem(&NameSource::Cleanup, "/g/zelda__link_past.sfc", 1).as_deref(),
            Some("zelda link past")
        );
        assert_eq!(stem(&NameSource::Cleanup, "/g/Clean Name.sfc", 1), None);
        assert!(
            NameSource::Typed("a/b".into())
                .propose(&input(Path::new("/g/a.sfc"), 1))
                .is_err()
        );
    }

    #[test]
    fn a_recheck_required_or_suggested_candidate_is_never_applicable() {
        let path = Path::new("/g/old.sfc");
        let make = |status| {
            NameSource::Candidate(CandidateName {
                stem: "New (USA)".into(),
                label: "Hasheous".into(),
                status,
            })
        };
        assert_eq!(
            make(CandidateStatus::Applicable)
                .propose(&input(path, 1))
                .unwrap()
                .map(|c| c.stem),
            Some("New (USA)".into())
        );
        let recheck = make(CandidateStatus::RecheckRequired)
            .propose(&input(path, 1))
            .unwrap_err();
        assert!(recheck.starts_with("Recheck required"), "{recheck}");
        let suggestion = make(CandidateStatus::SuggestionOnly)
            .propose(&input(path, 1))
            .unwrap_err();
        assert!(
            suggestion.contains("never applied automatically"),
            "{suggestion}"
        );
    }
}
