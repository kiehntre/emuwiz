//! The games EmuWiz downloads itself: a short list, each checked by hand
//! against a source other than Homebrew Hub. A Hub entry's own link or licence
//! note is never enough, and neither is a repository being public or not a fork.
//!
//! To add one: the developer's own page must offer the game free and lead to
//! the repository. Record that page, what it says, GitHub's numeric repository
//! id (a name can be taken over) and the licence GitHub reported.

use crate::homebrew_artifact::HomebrewProjectId;
use crate::homebrew_hub::HUB_PROVIDER_ID;

#[derive(Debug, PartialEq, Eq)]
pub struct TrustedSource {
    /// `(provider, project id)` of each listing this game has.
    pub listings: &'static [(&'static str, &'static str)],
    pub repository: &'static str,
    pub repository_id: u64,
    /// GitHub's licence id when checked. If it changes, the terms are read
    /// again before EmuWiz downloads anything more.
    pub licence: Option<&'static str>,
    pub evidence: &'static str,
    pub evidence_says: &'static str,
    pub checked_on: &'static str,
}

const CHECKED: &str = "2026-12-01";

pub const TRUSTED_SOURCES: &[TrustedSource] = &[
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "annalog")],
        repository: "mdsteele/annalog",
        repository_id: 443542548,
        licence: Some("GPL-3.0"),
        evidence: "https://mdsteele.games/annalog/",
        evidence_says: "The developer's site offers the NES ROM for download and links this repository",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "big2small")],
        repository: "mdsteele/big2small",
        repository_id: 310974295,
        licence: Some("GPL-3.0"),
        evidence: "https://mdsteele.games/big2small/",
        evidence_says: "The developer's site offers the Game Boy ROM free and links this repository",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "rhythm-land")],
        repository: "sinusoid-studios/rhythm-land",
        repository_id: 389153348,
        licence: Some("MIT"),
        evidence: "https://martendo.itch.io/rhythm-land",
        evidence_says: "The developer's page offers the game free, as open source, and links this repository",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "ucity")],
        repository: "AntonioND/ucity",
        repository_id: 55847756,
        licence: None,
        evidence: "https://www.skylyrac.net/p/2018-01-31-ucity-v1-2/",
        evidence_says: "The developer's site says the game is completely free to download and links this GitHub account",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "croom")],
        repository: "pinobatch/croom-nes",
        repository_id: 74243988,
        licence: Some("GPL-3.0"),
        evidence: "https://pineight.com/nes/",
        evidence_says: "The developer's site offers the game for download and links this GitHub account",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "thwaite")],
        repository: "pinobatch/thwaite-nes",
        repository_id: 74238123,
        licence: Some("GPL-3.0"),
        evidence: "https://pineight.com/nes/",
        evidence_says: "The developer's site offers the game for download and links this GitHub account",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[
            (HUB_PROVIDER_ID, "novathesquirrel"),
            ("emuwiz-starter", "nova-the-squirrel"),
        ],
        repository: "NovaSquirrel/NovaTheSquirrel",
        repository_id: 50272915,
        licence: Some("GPL-3.0"),
        evidence: "https://novasquirrel.com/games",
        evidence_says: "The developer's site lists the game and links this repository",
        checked_on: CHECKED,
    },
    TrustedSource {
        listings: &[(HUB_PROVIDER_ID, "glaciadungeon")],
        repository: "NotImplementedLife/GlaciaDungeon",
        repository_id: 544957441,
        licence: Some("GPL-3.0"),
        evidence: "https://notimplementedlife.itch.io/glaciadungeon",
        evidence_says: "The developer's page offers the game free and links this repository",
        checked_on: CHECKED,
    },
];

pub fn trusted_source(project: &HomebrewProjectId) -> Option<&'static TrustedSource> {
    TRUSTED_SOURCES.iter().find(|source| {
        source.listings.iter().any(|(provider, id)| {
            project.provider.as_str() == *provider && project.provider_id == *id
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_names_its_evidence_and_is_listed_once() {
        let mut seen = std::collections::BTreeSet::new();
        for source in TRUSTED_SOURCES {
            assert!(source.evidence.starts_with("https://"));
            assert!(
                !source.evidence.contains("hh.gbdev.io") && !source.evidence.contains("github.com")
            );
            assert!(source.repository_id > 0 && !source.evidence_says.is_empty());
            assert!(crate::homebrew_github::GithubRepositoryRef::parse(source.repository).is_ok());
            for listing in source.listings {
                assert!(seen.insert(listing), "{listing:?}");
            }
        }
    }
}
