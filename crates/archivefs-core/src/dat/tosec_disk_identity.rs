//! Launch identity for one loose Atari ST or Amstrad CPC disk/tape image,
//! proven by an exact whole-file match in a TOSEC catalogue for that system.
//!
//! Like an Amiga ADF (see [`super::amiga_adf_identity`], whose single-medium
//! rules this module reuses), an `.st`, `.stx`, `.msa`, `.dsk` or `.cdt` file
//! carries nothing that names its game. Its only launch identity is the
//! catalogue entry its own bytes matched exactly. The pure rules live here;
//! the database side (`Database::tosec_disk_launch_identity`) supplies only
//! current, saved, content-hash evidence. Filenames never contribute.
//!
//! What is required, all of it:
//! - an exact SHA-256, SHA-1 or MD5 whole-file match recorded by a DAT audit
//!   of a catalogue that is still configured with the same bytes and whose
//!   complete, digest-bound entry list was saved;
//! - every catalogue name of that DAT is a confident TOSEC classification of
//!   exactly this platform's system (`Atari ST`, `Amstrad CPC`); content
//!   evidence from a catalogue of any other or unclassifiable system refuses,
//!   because the same container format is shared between machines;
//! - no other current content evidence naming another entry;
//! - the matched entry lists exactly one file of a format this platform
//!   reads, and the catalogue proves it a complete single-medium release
//!   (explicit `(Disk 1 of 1)`, or TOSEC's single-medium convention in a
//!   published `<System> - Games - [FMT]` catalogue with no numbered sibling).
//!   Multi-disk and multi-side entries are never implied.
//!
//! The launch key is the matched hash prefixed by the platform (for example
//! `tosec-st-sha1:<hex>`); the entry title is display-only.

use crate::dat::amiga_adf_identity::{AmigaAdfIdentityRefusal, StandaloneEvidence, normalise};
use crate::dat::model::DatEcosystem;
use crate::dat::tosec_release_pack::{TosecFriendlyCategory, classify_tosec_catalogue_name};
use crate::game_identity::IdentityPlatform;
use std::path::Path;

/// The platforms whose loose disk/tape images take this identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TosecDiskPlatform {
    AtariSt,
    AmstradCpc,
}

impl TosecDiskPlatform {
    pub const ALL: [Self; 2] = [Self::AtariSt, Self::AmstradCpc];

    /// The canonical platform id (`crate::canonical_platform_for_alias`).
    pub fn canonical_platform_id(self) -> &'static str {
        match self {
            Self::AtariSt => "AtariST",
            Self::AmstradCpc => "Amstrad CPC",
        }
    }

    /// The exact TOSEC system segment of this platform's catalogues.
    pub fn tosec_system(self) -> &'static str {
        match self {
            Self::AtariSt => "Atari ST",
            Self::AmstradCpc => "Amstrad CPC",
        }
    }

    pub fn identity_platform(self) -> IdentityPlatform {
        match self {
            Self::AtariSt => IdentityPlatform::AtariST,
            Self::AmstradCpc => IdentityPlatform::AmstradCpc,
        }
    }

    pub fn label(self) -> &'static str {
        self.tosec_system()
    }

    /// Lower-case file extensions this identity accepts.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::AtariSt => &["st", "stx", "msa"],
            Self::AmstradCpc => &["dsk", "cdt"],
        }
    }

    fn key_prefix(self) -> &'static str {
        match self {
            Self::AtariSt => "tosec-st",
            Self::AmstradCpc => "tosec-cpc",
        }
    }

    /// Whether `path` has one of this platform's extensions.
    pub fn accepts_path(self, path: &Path) -> bool {
        extension(path).is_some_and(|extension| self.extensions().contains(&extension.as_str()))
    }

    /// Whether `game_key` is a launch key minted by this module for this platform.
    pub fn owns_game_key(self, game_key: &str) -> bool {
        game_key
            .strip_prefix(self.key_prefix())
            .is_some_and(|rest| rest.starts_with('-') && rest.contains(':'))
    }
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

/// A verified, single-medium disk or tape launch identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TosecDiskLaunchIdentity {
    pub platform: TosecDiskPlatform,
    /// Opaque launch key: the matched content hash, e.g. `tosec-st-sha1:<hex>`.
    pub game_key: String,
    pub source_id: String,
    pub source_revision: String,
    pub catalogue_sha256: String,
    /// The catalogue entry name the bytes matched. Display-only.
    pub entry_name: String,
    pub matched_algorithm: String,
    pub matched_value: String,
    /// Kept apart from the hash: why the medium counts as a whole game.
    pub standalone: StandaloneEvidence,
}

/// Why a disk or tape image has no launch identity. Every variant fails closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TosecDiskIdentityRefusal {
    NotInLibrary,
    /// Not one of the platform's disk/tape extensions.
    UnsupportedFormat,
    /// The library assigns this file to another platform.
    OtherPlatform(String),
    /// The file changed, moved or disappeared since it was scanned or audited.
    FileChanged,
    /// No current exact SHA-256/SHA-1/MD5 match from a configured catalogue.
    NoCurrentMatch,
    /// Saved DAT evidence concerns this file but is not an exact strong match.
    WeakEvidenceOnly,
    /// Current content evidence names more than one entry, or is ambiguous.
    Conflicting(Vec<String>),
    /// Content evidence comes from a catalogue of another (or an
    /// unclassifiable) system.
    ForeignCatalogue(String),
    /// The catalogue that matched is no longer configured, or changed.
    CatalogueStale,
    InventoryMissing,
    InventoryStale,
    EntryNotInInventory,
    NotSingleRom(usize),
    DiskNumbered(String),
    CompletenessUnknown,
    NumberedSiblings(String),
    NotStandaloneGame(String),
}

impl TosecDiskIdentityRefusal {
    /// Whether a local, explicitly unverified media route may proceed after
    /// this refusal. Only "in the library, and no saved DAT evidence concerns
    /// it" permits it; any catalogue evidence (a match, a conflict, a
    /// numbered disk, a stale catalogue) blocks the local route. Exhaustive
    /// on purpose: a new refusal must be classified here.
    pub fn permits_local_media(&self) -> bool {
        match self {
            Self::NoCurrentMatch => true,
            Self::NotInLibrary
            | Self::UnsupportedFormat
            | Self::OtherPlatform(_)
            | Self::FileChanged
            | Self::WeakEvidenceOnly
            | Self::Conflicting(_)
            | Self::ForeignCatalogue(_)
            | Self::CatalogueStale
            | Self::InventoryMissing
            | Self::InventoryStale
            | Self::EntryNotInInventory
            | Self::NotSingleRom(_)
            | Self::DiskNumbered(_)
            | Self::CompletenessUnknown
            | Self::NumberedSiblings(_)
            | Self::NotStandaloneGame(_) => false,
        }
    }

    /// Whether a labelled-unverified route that does not rely on a library
    /// record (such as Hatari's local media route, which proves the platform
    /// from the file and its folder) may proceed. As
    /// [`Self::permits_local_media`], plus a file the library does not hold:
    /// catalogue evidence is saved per library item, so such a file can have
    /// none. Never a reason to call the file verified.
    pub fn permits_unverified_fallback(&self) -> bool {
        self.permits_local_media() || matches!(self, Self::NotInLibrary)
    }

    /// Plain words for the person looking at the game.
    pub fn reason(&self) -> String {
        match self {
            Self::NotInLibrary => "This file is not in the library catalogue; scan it first.".into(),
            Self::UnsupportedFormat => {
                "This file format is not one EmuWiz verifies against TOSEC for this system.".into()
            }
            Self::OtherPlatform(platform) => format!(
                "The library assigns this file to {platform}, so it is not checked as this system."
            ),
            Self::FileChanged => {
                "The file changed since it was checked; scan and verify it again.".into()
            }
            Self::NoCurrentMatch => {
                "No configured TOSEC DAT verified this file by an exact hash.".into()
            }
            Self::WeakEvidenceOnly => {
                "The DAT only weakly matches this file (no exact SHA-256, SHA-1 or MD5 match), so EmuWiz cannot tell what it is.".into()
            }
            Self::Conflicting(names) => format!(
                "The DAT evidence for this file disagrees ({}); EmuWiz will not choose.",
                names.join(", ")
            ),
            Self::ForeignCatalogue(name) => format!(
                "This file's hash is also catalogued under '{name}', which is not this system's TOSEC catalogue, so its system is ambiguous."
            ),
            Self::CatalogueStale => {
                "The DAT that verified this file is no longer configured or has changed; verify again.".into()
            }
            Self::InventoryMissing => {
                "The DAT that verified this file has no complete validated entry list; validate the DAT.".into()
            }
            Self::InventoryStale => {
                "The DAT's saved entry list is from another version; validate the DAT again.".into()
            }
            Self::EntryNotInInventory => {
                "The matched DAT entry is not in the DAT's saved entry list; validate the DAT again.".into()
            }
            Self::NotSingleRom(count) => format!(
                "The matched DAT entry lists {count} files, not one image of this format, so EmuWiz cannot prove a single-medium game."
            ),
            Self::CompletenessUnknown => {
                "The DAT verifies this file but does not establish that it is the whole game, so EmuWiz cannot rule out other disks or sides.".into()
            }
            Self::DiskNumbered(group) => format!(
                "The DAT names this file as part of a set ({group}); multi-disk and multi-side games cannot be started this way."
            ),
            Self::NotStandaloneGame(what) => format!(
                "The DAT marks this file as {what}, not a game that runs on its own."
            ),
            Self::NumberedSiblings(name) => format!(
                "The DAT also lists numbered disks or sides of this title (for example {name}), so EmuWiz cannot prove it is a single-medium game."
            ),
        }
    }
}

impl From<AmigaAdfIdentityRefusal> for TosecDiskIdentityRefusal {
    fn from(refusal: AmigaAdfIdentityRefusal) -> Self {
        use AmigaAdfIdentityRefusal as A;
        match refusal {
            A::NotInLibrary => Self::NotInLibrary,
            A::NotAdf => Self::UnsupportedFormat,
            A::NotAmiga => Self::OtherPlatform("another system".into()),
            A::FileChanged => Self::FileChanged,
            A::NoCurrentMatch => Self::NoCurrentMatch,
            A::WeakEvidenceOnly => Self::WeakEvidenceOnly,
            A::Conflicting(names) => Self::Conflicting(names),
            A::CatalogueStale => Self::CatalogueStale,
            A::InventoryMissing => Self::InventoryMissing,
            A::InventoryStale => Self::InventoryStale,
            A::EntryNotInInventory => Self::EntryNotInInventory,
            A::NotSingleRom(count) => Self::NotSingleRom(count),
            A::DiskNumbered(group) => Self::DiskNumbered(group),
            A::CompletenessUnknown => Self::CompletenessUnknown,
            A::NumberedSiblings(name) => Self::NumberedSiblings(name),
            A::NotStandaloneGame(what) => Self::NotStandaloneGame(what),
        }
    }
}

/// `Ok` when every catalogue name is a confident TOSEC classification of
/// exactly `platform`'s system; otherwise the first name that is not. An
/// empty list is refused: nothing says which system the DAT catalogues.
pub fn catalogue_system_matches(
    platform: TosecDiskPlatform,
    catalogue_names: &[String],
) -> Result<(), String> {
    if catalogue_names.is_empty() {
        return Err("an unnamed catalogue".into());
    }
    for name in catalogue_names {
        let classification = classify_tosec_catalogue_name(name);
        if !classification.confident || classification.system != platform.tosec_system() {
            return Err(name.clone());
        }
    }
    Ok(())
}

/// Whether the matched catalogue is one published TOSEC
/// `<System> - Games - [FMT]` catalogue for `platform` whose format token is
/// the medium's own extension, so an unmarked entry denotes a single medium.
/// Merged, renamed, derived or other-revision files do not qualify.
pub fn tosec_single_medium_convention(
    platform: TosecDiskPlatform,
    medium_extension: &str,
    ecosystems: [Option<DatEcosystem>; 2],
    catalogue_names: &[String],
    dat_path: &str,
    revision: &str,
) -> bool {
    let tosec = ecosystems
        .iter()
        .all(|ecosystem| *ecosystem == Some(DatEcosystem::Tosec));
    let games = match catalogue_names {
        [name] => {
            let classification = classify_tosec_catalogue_name(name);
            let lower = normalise(name);
            let expected = format!(
                "{} - games - [{}]",
                platform.tosec_system().to_ascii_lowercase(),
                medium_extension.to_ascii_lowercase()
            );
            classification.confident
                && classification.system == platform.tosec_system()
                && classification.category == TosecFriendlyCategory::Games
                && classification.qualifier.is_none()
                && lower == normalise(&expected)
        }
        _ => false,
    };
    let file_name = Path::new(dat_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let published =
        !revision.trim().is_empty() && file_name.contains(&format!("(TOSEC-v{}", revision.trim()));
    tosec && games && published
}

/// Applies the catalogue-only single-medium rules to the matched entry.
pub fn prove_single_medium<'a>(
    platform: TosecDiskPlatform,
    entry_name: &str,
    rom_count: usize,
    rom_name: Option<&str>,
    catalogue_names: impl IntoIterator<Item = &'a str>,
    tosec_convention: bool,
) -> Result<StandaloneEvidence, TosecDiskIdentityRefusal> {
    let rom_ok = rom_name.is_some_and(|name| platform.accepts_path(Path::new(name)));
    crate::dat::amiga_adf_identity::prove_single_medium(
        entry_name,
        rom_count,
        rom_ok,
        catalogue_names,
        tosec_convention,
    )
    .map_err(TosecDiskIdentityRefusal::from)
}

/// The opaque launch key for a matched hash, e.g. `tosec-st-sha1:<hex>`.
pub fn tosec_disk_game_key(platform: TosecDiskPlatform, algorithm: &str, value: &str) -> String {
    let algorithm: String = algorithm
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    format!(
        "{}-{algorithm}:{}",
        platform.key_prefix(),
        value.trim().to_ascii_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use TosecDiskIdentityRefusal as R;
    use TosecDiskPlatform::{AmstradCpc, AtariSt};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn only_this_systems_confident_tosec_catalogues_match() {
        assert_eq!(
            catalogue_system_matches(AtariSt, &names(&["Atari ST - Games - [ST]"])),
            Ok(())
        );
        assert_eq!(
            catalogue_system_matches(AmstradCpc, &names(&["Amstrad CPC - Games - [DSK]"])),
            Ok(())
        );
        for (platform, list) in [
            (AtariSt, names(&["Amstrad CPC - Games - [DSK]"])),
            (AmstradCpc, names(&["Atari ST - Games - [ST]"])),
            // MS-DOS shares raw FAT12 images with the ST.
            (AtariSt, names(&["IBM PC Compatibles - Games - [IMG]"])),
            (
                AtariSt,
                names(&["Atari ST - Games - [ST]", "Amstrad CPC - Games - [DSK]"]),
            ),
            (AtariSt, names(&["random dat"])),
            (AtariSt, Vec::new()),
        ] {
            assert!(
                catalogue_system_matches(platform, &list).is_err(),
                "{platform:?} {list:?}"
            );
        }
    }

    #[test]
    fn the_single_medium_convention_needs_a_published_games_catalogue_of_the_same_format() {
        use DatEcosystem::{NoIntro, Tosec};
        let st = names(&["Atari ST - Games - [ST]"]);
        let file = "/dats/Atari ST - Games - [ST] (TOSEC-v2025-01-30_CM).dat";
        assert!(tosec_single_medium_convention(
            AtariSt,
            "st",
            [Some(Tosec), Some(Tosec)],
            &st,
            file,
            "2025-01-30"
        ));
        assert!(!tosec_single_medium_convention(
            AtariSt,
            "stx",
            [Some(Tosec), Some(Tosec)],
            &st,
            file,
            "2025-01-30"
        ));
        assert!(!tosec_single_medium_convention(
            AtariSt,
            "st",
            [Some(NoIntro), Some(Tosec)],
            &st,
            file,
            "2025-01-30"
        ));
        assert!(!tosec_single_medium_convention(
            AtariSt,
            "st",
            [Some(Tosec), Some(Tosec)],
            &st,
            "/dats/derived.dat",
            "2025-01-30"
        ));
        assert!(!tosec_single_medium_convention(
            AtariSt,
            "st",
            [Some(Tosec), Some(Tosec)],
            &names(&["Atari ST - Applications - [ST]"]),
            file,
            "2025-01-30"
        ));
        assert!(tosec_single_medium_convention(
            AmstradCpc,
            "cdt",
            [Some(Tosec), Some(Tosec)],
            &names(&["Amstrad CPC - Games - [CDT]"]),
            "/d/Amstrad CPC - Games - [CDT] (TOSEC-v2024-06-01_CM).dat",
            "2024-06-01"
        ));
    }

    #[test]
    fn multi_disk_and_multi_side_entries_are_never_implied() {
        let set = [
            "Dungeon Master (1987)(FTL)(Disk 1 of 2)",
            "Dungeon Master (1987)(FTL)(Disk 2 of 2)",
        ];
        for name in set {
            assert!(matches!(
                prove_single_medium(AtariSt, name, 1, Some(&format!("{name}.st")), set, true),
                Err(R::DiskNumbered(_))
            ));
        }
        let tape = "Game (1985)(Ocean)(Side A)";
        assert!(matches!(
            prove_single_medium(AmstradCpc, tape, 1, Some("Game.cdt"), [tape], true),
            Err(R::DiskNumbered(_))
        ));
        // An unmarked crack of a title the catalogue also lists as a set.
        let crack = "Dungeon Master (1987)(FTL)[cr Medway Boys]";
        assert!(matches!(
            prove_single_medium(
                AtariSt,
                crack,
                1,
                Some("x.st"),
                [crack, set[0], set[1]],
                true
            ),
            Err(R::NumberedSiblings(_))
        ));
    }

    #[test]
    fn a_single_medium_entry_is_proven_only_with_the_right_format_and_evidence() {
        let name = "Xenon (1988)(Melbourne House)";
        assert_eq!(
            prove_single_medium(AtariSt, name, 1, Some("Xenon.st"), [name], true),
            Ok(StandaloneEvidence::TosecSingleMedium)
        );
        assert_eq!(
            prove_single_medium(AtariSt, name, 1, Some("Xenon.st"), [name], false),
            Err(R::CompletenessUnknown)
        );
        assert_eq!(
            prove_single_medium(AtariSt, name, 1, Some("Xenon.dsk"), [name], true),
            Err(R::NotSingleRom(1))
        );
        assert_eq!(
            prove_single_medium(AtariSt, name, 2, Some("Xenon.st"), [name], true),
            Err(R::NotSingleRom(2))
        );
        let explicit = "Xenon (1988)(Melbourne House)(Disk 1 of 1)";
        assert_eq!(
            prove_single_medium(AmstradCpc, explicit, 1, Some("x.DSK"), [explicit], false),
            Ok(StandaloneEvidence::ExplicitDisk1Of1)
        );
    }

    /// The existing catalogue recognition (which forms single catalogues and
    /// catalogue sets per system) already names these systems, so their DATs
    /// verify through the shared `verified_single_match` path.
    #[test]
    fn existing_catalogue_recognition_names_both_systems() {
        use crate::dat::catalogue_recognition::recognise_catalogue;
        for (name, platform) in [
            ("Atari ST - Games - [ST]", "AtariST"),
            ("Atari ST - Games - [STX]", "AtariST"),
            ("Amstrad CPC - Games - [DSK]", "Amstrad CPC"),
            ("Amstrad CPC - Games - [CDT]", "Amstrad CPC"),
        ] {
            let recognition = recognise_catalogue(Some(name), Some(DatEcosystem::Tosec));
            assert!(recognition.is_for(platform), "{name}: {recognition:?}");
        }
        assert_eq!(
            crate::canonical_platform_for_alias(AmstradCpc.canonical_platform_id()),
            Some("Amstrad CPC")
        );
        assert_eq!(
            crate::canonical_platform_for_alias(AtariSt.canonical_platform_id()),
            Some("AtariST")
        );
        assert_eq!(
            IdentityPlatform::from_catalogue(Some("Amstrad CPC")),
            IdentityPlatform::AmstradCpc
        );
    }

    #[test]
    fn keys_are_platform_scoped_hashes_and_only_no_evidence_permits_local_media() {
        let key = tosec_disk_game_key(AtariSt, "SHA-1", " ABCDEF ");
        assert_eq!(key, "tosec-st-sha1:abcdef");
        assert!(AtariSt.owns_game_key(&key));
        assert!(!AmstradCpc.owns_game_key(&key));
        assert!(!AtariSt.owns_game_key("media-sha256:abcdef"));
        assert_eq!(
            tosec_disk_game_key(AmstradCpc, "MD5", "AA"),
            "tosec-cpc-md5:aa"
        );
        assert!(R::NoCurrentMatch.permits_local_media());
        for refusal in [
            R::CatalogueStale,
            R::ForeignCatalogue("x".into()),
            R::Conflicting(vec![]),
            R::DiskNumbered("Disk 1 of 2".into()),
            R::WeakEvidenceOnly,
            R::FileChanged,
        ] {
            assert!(!refusal.permits_local_media(), "{refusal:?}");
        }
        assert!(AtariSt.accepts_path(Path::new("/g/Game.MSA")));
        assert!(!AtariSt.accepts_path(Path::new("/g/Game.dsk")));
        assert!(AmstradCpc.accepts_path(Path::new("/g/Game.cdt")));
    }
}
