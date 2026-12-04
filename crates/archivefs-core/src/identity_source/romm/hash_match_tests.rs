use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::identity_source::path_map::{PathMapping, PathMappings, ProviderPathKind};
use crate::identity_source::romm::normalise::{
    NormalisationReport, canonical_platform_for_romm_slug, normalise_rom,
};

const SHA1: &str = "5f110864af252462e144aa01a7a6ecb88d2a4eb1";
const MD5: &str = "a39fba5fe056ae0fb25ded19f1cdaeed";
const CRC: &str = "4a3df3ca";
const OTHER_SHA1: &str = "0000000000000000000000000000000000000001";

fn mappings() -> PathMappings {
    PathMappings::validate(
        &[PathMapping {
            provider_prefix: "roms".to_string(),
            archivefs_prefix: PathBuf::from("/tmp/romm-hash-match-tests"),
            provider_aliases: Vec::new(),
        }],
        &[],
        ProviderPathKind::ProviderRelative,
    )
    .unwrap()
}

fn record(value: Value) -> ExternalIdentityRecord {
    let mut report = NormalisationReport::default();
    normalise_rom(&value, "server", &mappings(), 1, &mut report).unwrap()
}

fn rom(id: u64, slug: &str, hashes: &[(&str, &str)], size: u64) -> ExternalIdentityRecord {
    let mut value = json!({
        "id": id,
        "platform_slug": slug,
        "fs_path": format!("roms/{slug}"),
        "fs_name": format!("Game {id}.zip"),
        "fs_size_bytes": size,
        "name": "Game"
    });
    for (field, hash) in hashes {
        value[*field] = json!(hash);
    }
    record(value)
}

fn platform(slug: &str) -> &'static str {
    canonical_platform_for_romm_slug(slug).expect("a known RomM platform")
}

fn sha1_only() -> RommLookupHashes {
    RommLookupHashes {
        sha1: Some(SHA1.to_string()),
        ..RommLookupHashes::default()
    }
}

#[test]
fn a_verified_game_finds_its_one_romm_record_by_sha1() {
    let records = vec![
        rom(1, "tg16", &[("sha1_hash", SHA1), ("crc_hash", CRC)], 10),
        rom(2, "tg16", &[("sha1_hash", OTHER_SHA1)], 10),
    ];
    let index = RommHashIndex::of(&records);
    let RommHashMatch::One(hit) = index.find(&sha1_only(), Some(platform("tg16"))) else {
        panic!("expected one match");
    };
    assert_eq!(hit.record.provider_game_id, "1");
    assert_eq!(hit.agreed_on, HashAlgorithm::Sha1);
    assert_eq!(hit.platform, RommPlatformAgreement::Agrees);
}

#[test]
fn hashes_are_compared_without_regard_to_letter_case() {
    let records = vec![rom(1, "gba", &[("sha1_hash", SHA1)], 10)];
    let index = RommHashIndex::of(&records);
    let hashes = RommLookupHashes {
        sha1: Some(SHA1.to_ascii_uppercase()),
        ..RommLookupHashes::default()
    };
    assert!(matches!(index.find(&hashes, None), RommHashMatch::One(_)));
}

#[test]
fn the_same_content_in_two_romm_games_is_reported_as_duplicates_on_their_platforms() {
    // As seen on a real server: one NES ROM filed under both `nes` and `snes`.
    let records = vec![
        rom(14638, "snes", &[("sha1_hash", SHA1)], 10),
        rom(199230, "nes", &[("sha1_hash", SHA1)], 10),
    ];
    let index = RommHashIndex::of(&records);
    let RommHashMatch::Several(hits) = index.find(&sha1_only(), Some(platform("nes"))) else {
        panic!("duplicates must not collapse to one record");
    };
    let platforms: Vec<_> = hits
        .iter()
        .map(|hit| (hit.record.provider_game_id.as_str(), hit.platform.clone()))
        .collect();
    assert_eq!(
        platforms,
        vec![
            (
                "14638",
                RommPlatformAgreement::Differs {
                    romm_platform: platform("snes").to_string()
                }
            ),
            ("199230", RommPlatformAgreement::Agrees),
        ]
    );
}

#[test]
fn several_files_of_one_romm_game_are_one_match() {
    let mut first = rom(7, "psx", &[("sha1_hash", SHA1)], 10);
    first.provider_file_id = Some("70".to_string());
    let mut second = first.clone();
    second.provider_file_id = Some("71".to_string());
    let records = vec![first, second];
    let index = RommHashIndex::of(&records);
    assert!(matches!(
        index.find(&sha1_only(), None),
        RommHashMatch::One(_)
    ));
}

#[test]
fn a_record_whose_stronger_hash_disagrees_is_never_a_match() {
    // Same CRC32, different SHA-1: a CRC collision, not the same ROM.
    let records = vec![rom(
        1,
        "nes",
        &[("sha1_hash", OTHER_SHA1), ("crc_hash", CRC)],
        10,
    )];
    let index = RommHashIndex::of(&records);
    let hashes = RommLookupHashes {
        sha1: Some(SHA1.to_string()),
        crc32: Some(CRC.to_string()),
        size_bytes: Some(10),
        ..RommLookupHashes::default()
    };
    assert_eq!(index.find(&hashes, None), RommHashMatch::None);
}

#[test]
fn a_crc32_alone_matches_only_with_an_agreeing_size() {
    let records = vec![rom(1, "nes", &[("crc_hash", CRC)], 10)];
    let index = RommHashIndex::of(&records);
    let mut hashes = RommLookupHashes {
        crc32: Some(CRC.to_string()),
        ..RommLookupHashes::default()
    };
    assert_eq!(index.find(&hashes, None), RommHashMatch::None, "no size");
    hashes.size_bytes = Some(11);
    assert_eq!(index.find(&hashes, None), RommHashMatch::None, "other size");
    hashes.size_bytes = Some(10);
    let RommHashMatch::One(hit) = index.find(&hashes, None) else {
        panic!("CRC32 with an agreeing size matches");
    };
    assert_eq!(hit.agreed_on, HashAlgorithm::Crc32);
}

#[test]
fn md5_is_used_when_romm_has_no_sha1() {
    let records = vec![rom(1, "gb", &[("md5_hash", MD5)], 10)];
    let index = RommHashIndex::of(&records);
    let hashes = RommLookupHashes {
        sha1: Some(SHA1.to_string()),
        md5: Some(MD5.to_string()),
        ..RommLookupHashes::default()
    };
    let RommHashMatch::One(hit) = index.find(&hashes, None) else {
        panic!("expected an MD5 match");
    };
    assert_eq!(hit.agreed_on, HashAlgorithm::Md5);
}

#[test]
fn a_game_without_a_usable_hash_matches_nothing() {
    let records = vec![rom(1, "gb", &[("sha1_hash", SHA1)], 10)];
    let index = RommHashIndex::of(&records);
    assert_eq!(
        index.find(&RommLookupHashes::default(), None),
        RommHashMatch::None
    );
    let malformed = RommLookupHashes {
        sha1: Some("not-a-hash".to_string()),
        ..RommLookupHashes::default()
    };
    assert_eq!(index.find(&malformed, None), RommHashMatch::None);
}

#[test]
fn platform_is_unknown_when_either_side_has_none() {
    let records = vec![rom(
        1,
        "not-a-real-platform-slug",
        &[("sha1_hash", SHA1)],
        10,
    )];
    let index = RommHashIndex::of(&records);
    let RommHashMatch::One(hit) = index.find(&sha1_only(), Some(platform("gb"))) else {
        panic!("expected one match");
    };
    assert_eq!(hit.platform, RommPlatformAgreement::Unknown);
    let RommHashMatch::One(hit) = index.find(&sha1_only(), None) else {
        panic!("expected one match");
    };
    assert_eq!(hit.platform, RommPlatformAgreement::Unknown);
}

#[test]
fn shared_lookup_hashes_of_a_zipped_game_find_its_romm_record() {
    use crate::game_identity_view::{LookupHashes, LookupScope};
    let shared = LookupHashes {
        checksums: vec![
            ("CRC32".to_string(), CRC.to_string()),
            ("SHA-1".to_string(), SHA1.to_string()),
            ("SHA-256".to_string(), "ab".repeat(32)),
        ],
        size_bytes: None,
        scope: LookupScope::ArchiveMember {
            member_name: "Barunba (Japan).pce".to_string(),
        },
    };
    let hashes = RommLookupHashes::from_lookup(&shared);
    assert_eq!(hashes.sha1.as_deref(), Some(SHA1));
    assert_eq!(hashes.crc32.as_deref(), Some(CRC));
    assert_eq!(hashes.md5, None);
    assert_eq!(hashes.size_bytes, None);
    let records = vec![rom(
        103421,
        "tg16",
        &[("sha1_hash", SHA1), ("crc_hash", CRC)],
        10,
    )];
    let index = RommHashIndex::of(&records);
    assert!(matches!(
        index.find(&hashes, Some(platform("tg16"))),
        RommHashMatch::One(_)
    ));
    // Without a size the CRC32 alone is not enough for a zipped game.
    let crc_only = RommLookupHashes {
        sha1: None,
        ..hashes
    };
    assert_eq!(index.find(&crc_only, None), RommHashMatch::None);
}

#[test]
fn owned_keys_find_the_same_record_and_nothing_in_a_different_slice() {
    let records = vec![
        rom(1, "nes", &[("sha1_hash", OTHER_SHA1)], 10),
        rom(2, "nes", &[("sha1_hash", SHA1)], 10),
    ];
    let keys = RommHashKeys::of(&records);
    let RommHashMatch::One(hit) = keys.find(&records, &sha1_only(), None) else {
        panic!("expected one match");
    };
    assert_eq!(hit.record.provider_game_id, "2");

    // Keys built for another slice must never index into this one.
    let shorter = &records[..1];
    assert_eq!(keys.find(shorter, &sha1_only(), None), RommHashMatch::None);
}

mod preferred {
    use super::*;
    use crate::identity_source::model::{ArtworkReference, MetadataProviderId};

    fn gba(id: u64) -> ExternalIdentityRecord {
        rom(id, "gba", &[("sha1_hash", SHA1)], 10)
    }

    fn with_more_to_show(mut record: ExternalIdentityRecord) -> ExternalIdentityRecord {
        record.artwork = Some(ArtworkReference {
            reference: "assets/cover.png".into(),
            small_reference: None,
            large_reference: None,
            screenshots: Vec::new(),
            manual: None,
        });
        record.synopsis = Some("A game.".into());
        record
    }

    fn igdb(mut record: ExternalIdentityRecord, id: &str) -> ExternalIdentityRecord {
        record.metadata_provider_ids = vec![MetadataProviderId {
            provider: "igdb".into(),
            id: id.into(),
        }];
        record
    }

    fn titled(mut record: ExternalIdentityRecord, title: &str) -> ExternalIdentityRecord {
        record.title = Some(title.into());
        record
    }

    /// The preferred record for a verified GBA game named `verified`.
    fn preferred_for<'r>(
        records: &'r [ExternalIdentityRecord],
        verified: &[&str],
    ) -> RommPreferredRecord<'r> {
        let verified: Vec<String> = verified.iter().map(|title| title.to_string()).collect();
        RommHashIndex::of(records)
            .find(&sha1_only(), Some(platform("gba")))
            .preferred(&verified)
    }

    fn preferred_in(records: &[ExternalIdentityRecord]) -> RommPreferredRecord<'_> {
        preferred_for(records, &["Game (USA)"])
    }

    /// (RomM id, among, platform mismatch).
    fn used(preferred: &RommPreferredRecord<'_>) -> (String, usize, bool) {
        let RommPreferredRecord::Use(shown) = preferred else {
            panic!("expected a record to use, got {preferred:?}");
        };
        (
            shown.hit.record.provider_game_id.clone(),
            shown.among,
            shown.platform_mismatch,
        )
    }

    #[test]
    fn the_one_record_on_the_games_platform_is_used() {
        assert_eq!(used(&preferred_in(&[gba(1)])), ("1".into(), 1, false));
    }

    #[test]
    fn of_agreeing_copies_the_one_with_most_to_show_is_used() {
        let records = [gba(1), with_more_to_show(gba(2)), gba(3)];
        assert_eq!(used(&preferred_in(&records)), ("2".into(), 3, false));
    }

    #[test]
    fn equal_copies_go_to_the_lowest_romm_id_in_any_order() {
        assert_eq!(used(&preferred_in(&[gba(9), gba(30)])).0, "9");
        assert_eq!(used(&preferred_in(&[gba(30), gba(9)])).0, "9");
    }

    #[test]
    fn copies_under_another_platform_are_left_out_while_a_right_one_exists() {
        let records = [
            gba(1),
            with_more_to_show(rom(2, "snes", &[("sha1_hash", SHA1)], 10)),
        ];
        assert_eq!(used(&preferred_in(&records)), ("1".into(), 1, false));
    }

    #[test]
    fn a_copy_on_the_games_platform_beats_one_with_no_known_platform() {
        let mut unknown = with_more_to_show(gba(1));
        unknown.platform_candidate = None;
        let records = [unknown, gba(2)];
        assert_eq!(used(&preferred_in(&records)), ("2".into(), 2, false));
    }

    #[test]
    fn identified_copies_naming_different_games_are_conflicting() {
        let records = [igdb(gba(1), "100"), igdb(gba(2), "200")];
        assert_eq!(preferred_in(&records), RommPreferredRecord::Conflicting);

        let records = [
            igdb(gba(1), "100"),
            titled(
                {
                    let mut other = gba(2);
                    other.metadata_provider_ids = vec![MetadataProviderId {
                        provider: "screenscraper".into(),
                        id: "7".into(),
                    }];
                    other
                },
                "Another Game",
            ),
        ];
        assert_eq!(preferred_in(&records), RommPreferredRecord::Conflicting);
    }

    #[test]
    fn a_shared_metadata_id_outweighs_a_different_title() {
        let records = [
            igdb(gba(1), "100"),
            titled(igdb(gba(2), "100"), "Game: Special Edition"),
        ];
        assert_eq!(used(&preferred_in(&records)).1, 2);
    }

    #[test]
    fn a_copy_romm_did_not_identify_never_conflicts() {
        // RomM's own copy, titled by its file name, beside the identified one.
        let records = [
            titled(gba(43665), "James Bond 007 - Nightfire # GBA.zip"),
            with_more_to_show(igdb(
                titled(gba(26539), "James Bond 007: Nightfire"),
                "248458",
            )),
        ];
        assert_eq!(used(&preferred_in(&records)), ("26539".into(), 2, false));
    }

    #[test]
    fn a_wrong_platform_copy_with_the_verified_title_is_shown_flagged() {
        let records = [titled(
            rom(5, "snes", &[("sha1_hash", SHA1)], 10),
            "Super Mario Bros. 3",
        )];
        assert_eq!(
            used(&preferred_for(
                &records,
                &["Super Mario Bros. 3 (USA) (Rev 1)"]
            )),
            ("5".into(), 1, true)
        );
    }

    #[test]
    fn a_wrong_platform_copy_with_another_title_is_never_used() {
        let records = [titled(rom(5, "snes", &[("sha1_hash", SHA1)], 10), "ZZZ")];
        assert_eq!(
            preferred_for(&records, &["Super Mario Bros. 3 (USA)"]),
            RommPreferredRecord::WrongPlatform
        );
        assert_eq!(
            preferred_for(&records, &[]),
            RommPreferredRecord::WrongPlatform,
            "no verified title, no fallback"
        );
    }

    #[test]
    fn titles_differing_only_in_a_trailing_number_do_not_agree() {
        let records = [titled(
            rom(5, "snes", &[("sha1_hash", SHA1)], 10),
            "Super Mario Bros.",
        )];
        assert_eq!(
            preferred_for(&records, &["Super Mario Bros. 3 (USA)"]),
            RommPreferredRecord::WrongPlatform
        );
    }

    #[test]
    fn no_record_is_nothing_to_use() {
        assert_eq!(preferred_in(&[]), RommPreferredRecord::None);
    }
}

#[test]
fn a_verified_chd_finds_the_romm_record_of_the_same_stored_file() {
    // RomM hashes a .chd as stored; the view offers a verified CHD's own
    // file hashes (scope ContainerFile) with the file's size.
    let records = vec![
        rom(
            1,
            "psx",
            &[("sha1_hash", SHA1), ("crc_hash", CRC)],
            1_137_473,
        ),
        rom(2, "psx", &[("sha1_hash", OTHER_SHA1)], 1_137_473),
    ];
    let index = RommHashIndex::of(&records);
    let lookup = crate::game_identity_view::LookupHashes {
        checksums: vec![
            ("CRC32".to_string(), CRC.to_string()),
            ("SHA-1".to_string(), SHA1.to_string()),
        ],
        size_bytes: Some(1_137_473),
        scope: crate::game_identity_view::LookupScope::ContainerFile,
    };
    let RommHashMatch::One(hit) = index.find(
        &RommLookupHashes::from_lookup(&lookup),
        Some(platform("psx")),
    ) else {
        panic!("expected one match");
    };
    assert_eq!(hit.record.provider_game_id, "1");
    assert_eq!(hit.agreed_on, HashAlgorithm::Sha1);
    assert_eq!(hit.platform, RommPlatformAgreement::Agrees);
    // A CRC32 alone counts only with the same size.
    let crc_only = crate::game_identity_view::LookupHashes {
        checksums: vec![("CRC32".to_string(), CRC.to_string())],
        size_bytes: Some(1),
        scope: crate::game_identity_view::LookupScope::ContainerFile,
    };
    assert!(!matches!(
        index.find(
            &RommLookupHashes::from_lookup(&crc_only),
            Some(platform("psx"))
        ),
        RommHashMatch::One(_)
    ));
}
