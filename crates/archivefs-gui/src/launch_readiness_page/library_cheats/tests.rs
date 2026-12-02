//! Stage B real-game defect (2026-12-02, Phantasy Star): Play with cheats
//! from Game Details refused the library's own cheat as "not proven to belong
//! to this game" and asked for a tick that page does not show. Every RetroArch
//! cheat file leaves emulator, format and engine support unproven, so every
//! ticked cheat was refused.

use super::*;
use archivefs_core::launch::cheat_launch_plan::{ApplicabilityVerdict, applicability_verdict};

const SHA: &str = "e3da6c99a309929100ffffa8a460f2ac6d174e1f2ea26b7e8c334d26e4b72f43";

const MEMORY: &str = "cheats = 1\n\
    cheat0_desc = \"Lots of meseta\"\ncheat0_code = \"\"\ncheat0_enable = \"false\"\n\
    cheat0_handler = \"1\"\ncheat0_memory_search_size = \"3\"\ncheat0_cheat_type = \"1\"\n\
    cheat0_value = \"39\"\ncheat0_address = \"1249\"\ncheat0_address_bit_position = \"0\"\n";

/// The reports Play builds, for a cheat file associated with the game either
/// by the file's SHA-256 (`exact`) or by title alone.
fn reports(exact: bool) -> Vec<CheatApplicabilityReport> {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join(format!("{SHA}.cht"));
    std::fs::write(&source, MEMORY).unwrap();
    let content = root.path().join("ps.sms");
    let catalogue = [CheatPackCatalogueGame {
        game: UserCheatLibraryGame {
            game_id: "ps".into(),
            title: "ps".into(),
            platform: Some("MasterSystem".into()),
            ..UserCheatLibraryGame::default()
        },
        facts: vec![fact(IdentityKind::LooseRomSha256, SHA, &content)],
        revision: None,
    }];
    let association = CheatPackAssociation {
        title: Some("ps".into()),
        platform: Some("MasterSystem".into()),
        identities: if exact {
            vec![CheatPackIdentityRequirement {
                kind: IdentityKind::LooseRomSha256,
                value: SHA.into(),
            }]
        } else {
            Vec::new()
        },
        ..CheatPackAssociation::default()
    };
    let name = PathBuf::from(source.file_name().unwrap());
    let preview = preview_cheat_pack(
        &source,
        &catalogue,
        &BTreeMap::from([(name, association)]),
        &BTreeSet::new(),
        &CheatPackLimits::default(),
    )
    .unwrap();
    let game = preview.games.first().unwrap();
    let found = retroarch_launch_candidates(&preview, &game.key.clone());
    assert_eq!(found.candidates.len(), 1, "{:?}", found.excluded);
    found.candidates[0]
        .variants
        .iter()
        .map(|v| v.applicability.clone())
        .collect()
}

#[test]
fn a_cheat_tied_to_this_exact_file_is_reviewed_by_ticking_it_on_the_card() {
    for report in reports(true) {
        // The launch still calls it unproven (support is unknowable)...
        assert_eq!(
            applicability_verdict(&report),
            ApplicabilityVerdict::ReviewRequired
        );
        // ...and the card's tick is the review, for this exact file only.
        assert!(reviewed_on_the_card(&report), "{report:?}");
    }
}

#[test]
fn a_cheat_matched_only_by_title_still_needs_the_launch_page_review() {
    for report in reports(false) {
        assert_ne!(report.identity_match, CheatApplicabilityMatch::ExactHash);
        assert!(!reviewed_on_the_card(&report), "{report:?}");
    }
}

#[test]
fn identity_doubt_or_any_other_issue_is_never_reviewed_by_the_card() {
    let report = reports(true).remove(0);
    let mut conflicting = report.clone();
    conflicting
        .blockers
        .push(CheatApplicabilityIssue::ConflictingIdentity);
    assert!(!reviewed_on_the_card(&conflicting));
    let mut weaker = report.clone();
    weaker.identity_match = CheatApplicabilityMatch::VerifiedIdentifier;
    assert!(!reviewed_on_the_card(&weaker));
    let mut other_state = report;
    other_state.state = CheatApplicabilityState::MissingRequiredEvidence;
    assert!(!reviewed_on_the_card(&other_state));
}
