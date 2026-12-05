//! The narrow, pure bridge from EmuWiz's existing authoritative identity/
//! content evidence to the data shapes [`crate::launch::planning`] already
//! requires.
//!
//! [`planning::build_launch_plan`] is deliberately generic over
//! [`planning::CanonicalIdentityStatus`] and [`planning::LaunchContentRef`]
//! rather than over any one identity/content evidence type this crate
//! produces - see that module's own doc comment. Something still has to
//! turn [`crate::game_identity::GameIdentityReport`] and
//! [`crate::ArchiveRecord`] (the structures the rest of EmuWiz already
//! trusts) into those two shapes, and that conversion belongs in core, not
//! guessed field-by-field in the GUI. This module is exactly that
//! conversion and nothing else.
//!
//! # What this module is not
//!
//! - It never resolves, fuses, or widens identity itself - every fact it
//!   emits already carried [`crate::game_identity::IdentityStatus::Verified`]
//!   on the source report. It only *routes* what the identity layer already
//!   decided into the launch planner's vocabulary.
//! - It never mounts an archive, reads a file, or inspects an inner member.
//!   [`launch_content_ref_from_archive_record`] takes an already-resolved
//!   inner member path as a plain `Option<&Path>` parameter when the caller
//!   has one; this module never derives one itself.
//! - It never starts a process, builds a RetroArch command line, or writes
//!   an ES-DE export - see [`crate::launch::retroarch_command`] and
//!   [`crate::launch::es_de_export`] for those, both entirely untouched by
//!   this module.
//!
//! # Why [`GameIdentityReport`] rather than [`crate::platform_evidence_fusion::identity_orchestrator::IdentityResult`]
//!
//! [`planning::ResolvedIdentity`] needs both a platform id and an opaque,
//! already-verified per-game key (a serial, a disc/title ID, a content
//! hash). [`GameIdentityReport`] is exactly that shape: a per-file report
//! whose [`IdentityEvidence`] entries already carry a
//! [`IdentityStatus::Verified`]/[`IdentityConfidence`] pair per candidate
//! key, gated by the same identity layer the rest of the codebase already
//! trusts. `IdentityResult` (`platform_evidence_fusion::identity_orchestrator`)
//! resolves a different, upstream question - *which platform* a bag of raw
//! structural evidence belongs to - and never produces an opaque per-game
//! key at all, so it cannot by itself populate [`ResolvedIdentity::game_key`].
//! Nothing here rules out a future caller using `IdentityResult` to help
//! decide *whether* to trust a `GameIdentityReport` in the first place; that
//! is a caller-side decision this bridge does not need to make to stay
//! narrow and honest about what it is given.

use std::path::{Path, PathBuf};

use crate::game_identity::{
    GameIdentityReport, IdentityConfidence, IdentityEvidence, IdentityKind, IdentityPlatform,
    IdentityStatus,
};
use crate::launch::input_projection::VerifiedIdentityFact;
use crate::launch::planning::{
    CanonicalIdentityStatus, LaunchContainerKind, LaunchContentKind, LaunchContentRef,
    ResolvedIdentity,
};
use crate::{ArchiveKind, ArchiveRecord, MountState};

// ---------------------------------------------------------------------------
// Identity conversion
// ---------------------------------------------------------------------------

/// Which [`IdentityKind`] values are genuine, opaque per-game identity
/// facts - as opposed to display/format metadata that happens to also carry
/// [`IdentityStatus::Verified`] (see [`IdentityKind::LooseRomTitle`]'s own
/// doc comment: "not content identity"). Only kinds in this list can ever
/// contribute to [`ResolvedIdentity::game_key`] or a [`VerifiedIdentityFact`] -
/// this is the one place that distinction is made, so nothing downstream
/// has to re-derive it.
pub(crate) fn is_identity_conferring(kind: IdentityKind) -> bool {
    matches!(
        kind,
        IdentityKind::Ps1Serial
            | IdentityKind::AmigaWHDLoad
            | IdentityKind::Ps2Serial
            | IdentityKind::PspDiscId
            | IdentityKind::Ps3TitleId
            | IdentityKind::Ps4TitleId
            | IdentityKind::Ps4ContentId
            | IdentityKind::SaturnProductNumber
            | IdentityKind::DreamcastProductCode
            | IdentityKind::SegaCdProductCode
            | IdentityKind::Pcsx2ExecutableCrc
            | IdentityKind::DolphinGameId
            | IdentityKind::LooseRomSha256
            | IdentityKind::LooseRomCanonicalSha256
            | IdentityKind::MameMachineName
            | IdentityKind::XbeTitleId
            | IdentityKind::XexTitleId
            | IdentityKind::XexMediaId
            | IdentityKind::ScummVmGameId
            | IdentityKind::ThreeDoDiscId
            | IdentityKind::PcfxDiscHash
            | IdentityKind::TosecWholeFileMatch
    )
}

/// Every genuinely verified, identity-conferring `(kind, value)` pair on
/// `report` - filtered to [`IdentityStatus::Verified`] status,
/// [`is_identity_conferring`] kinds, and never
/// [`IdentityConfidence::FilenameOnly`] confidence (defense in depth: no
/// current detector marks an identity-conferring kind `Verified` at
/// `FilenameOnly` confidence, but this bridge never trusts that invariant
/// silently - a filename can never promote itself into verified identity
/// here, regardless of what status a caller-supplied report claims).
fn verified_identity_values(report: &GameIdentityReport) -> Vec<(IdentityKind, String)> {
    report
        .evidence
        .iter()
        .filter(|evidence: &&IdentityEvidence| {
            evidence.status == IdentityStatus::Verified
                && evidence.confidence != IdentityConfidence::FilenameOnly
                && is_identity_conferring(evidence.kind)
        })
        .filter_map(|evidence| Some((evidence.kind, evidence.value.clone()?)))
        .collect()
}

fn verified_standalone_pbp_digest(report: &GameIdentityReport) -> Option<&str> {
    let mut evidence = report.evidence.iter().filter(|item| {
        item.kind == IdentityKind::PspStandalonePbp && item.status == IdentityStatus::Verified
    });
    let fact = evidence.next()?;
    if evidence.next().is_some() || fact.confidence != IdentityConfidence::ExactBytes {
        return None;
    }
    let value = fact.value.as_deref()?;
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(value)
}

/// Whether `resolved` contains two different verified values for the same
/// [`IdentityKind`] - the one shape of genuine, provable conflict this
/// bridge can see without fabricating a broader heuristic: the identity
/// layer itself asserted two incompatible `Verified` answers to the same
/// question.
fn has_conflicting_values(resolved: &[(IdentityKind, String)]) -> bool {
    resolved.iter().any(|(kind, value)| {
        resolved
            .iter()
            .any(|(other_kind, other_value)| other_kind == kind && other_value != value)
    })
}

fn find_value(resolved: &[(IdentityKind, String)], kind: IdentityKind) -> Option<&str> {
    resolved
        .iter()
        .find(|(candidate, _)| *candidate == kind)
        .map(|(_, value)| value.as_str())
}

/// Matches [`crate::platform::Platform::id`]'s existing values for exactly
/// the platforms [`GameIdentityReport`] can identify - never invented here.
pub fn launch_platform_id(platform: IdentityPlatform) -> Option<&'static str> {
    match platform {
        IdentityPlatform::PlayStation => Some("PSX"),
        IdentityPlatform::Amiga => Some("Amiga"),
        IdentityPlatform::PlayStation2 => Some("PS2"),
        IdentityPlatform::Psp => Some("PSP"),
        IdentityPlatform::PlayStation3 => Some("PS3"),
        IdentityPlatform::PlayStation4 => Some("PS4"),
        IdentityPlatform::Saturn => Some("Saturn"),
        IdentityPlatform::Dreamcast => Some("Dreamcast"),
        IdentityPlatform::SegaCd => Some("Sega CD"),
        IdentityPlatform::GameCube => Some("GameCube"),
        IdentityPlatform::Wii => Some("Wii"),
        IdentityPlatform::MegaDrive => Some("MegaDrive"),
        IdentityPlatform::Snes => Some("SNES"),
        IdentityPlatform::Nes => Some("NES"),
        IdentityPlatform::GameBoy => Some("Game Boy"),
        IdentityPlatform::GameBoyColor => Some("Game Boy Color"),
        IdentityPlatform::GameBoyAdvance => Some("Game Boy Advance"),
        IdentityPlatform::VirtualBoy => Some("Virtual Boy"),
        IdentityPlatform::N64 => Some("N64"),
        IdentityPlatform::Commodore64 | IdentityPlatform::Vic20 => None,
        IdentityPlatform::Xbox => Some("Xbox"),
        IdentityPlatform::Xbox360 => Some("Xbox360"),
        IdentityPlatform::ScummVM => Some("ScummVM"),
        IdentityPlatform::ThreeDo => Some("3DO"),
        IdentityPlatform::Pcfx => Some("PC-FX"),
        IdentityPlatform::PcEngineCd => Some("PC Engine CD"),
        IdentityPlatform::NeoGeoCd => Some("Neo Geo CD"),
        IdentityPlatform::Ngp => Some("Neo Geo Pocket"),
        IdentityPlatform::Ngpc => Some("Neo Geo Pocket Color"),
        IdentityPlatform::GameGear => Some("GameGear"),
        IdentityPlatform::MasterSystem => Some("MasterSystem"),
        IdentityPlatform::Sega32x => Some("Sega 32X"),
        IdentityPlatform::ColecoVision => Some("ColecoVision"),
        // Stored libraries use `TurboGrafx-16` for HuCards; `PC Engine` is an
        // equivalent registry id (EQUIVALENT_PLATFORM_IDS) and CD stays separate.
        IdentityPlatform::TurboGrafx16 => Some("TurboGrafx-16"),
        IdentityPlatform::Atari2600 => Some("Atari2600"),
        IdentityPlatform::Atari5200 => Some("Atari5200"),
        IdentityPlatform::Atari7800 => Some("Atari7800"),
        IdentityPlatform::Atari8Bit => Some("Atari 8-bit"),
        IdentityPlatform::AtariLynx => Some("Atari Lynx"),
        IdentityPlatform::AtariJaguar => Some("Atari Jaguar"),
        IdentityPlatform::AtariST => Some("AtariST"),
        IdentityPlatform::AmstradCpc => Some("Amstrad CPC"),
        IdentityPlatform::Arcade => Some("Arcade"),
        // `report.platform` was never determined at all - there is no
        // platform id to hand `ResolvedIdentity` without inventing one.
        // Modern Nintendo platforms are catalogue foundations only; no
        // launch identity kind exists for them yet.
        IdentityPlatform::PokemonMini
        | IdentityPlatform::WataraSupervision
        | IdentityPlatform::Enterprise
        | IdentityPlatform::WiiU
        | IdentityPlatform::ThreeDS
        | IdentityPlatform::Switch
        | IdentityPlatform::Other => None,
    }
}

/// Builds the `(platform_id, game_key, facts)` triple for one platform from
/// its already-verified `(kind, value)` pairs, or `None` when `platform`'s
/// own identity-conferring kind was never actually verified (e.g. a report
/// whose only verified evidence belongs to a different platform than
/// `report.platform` claims - should not happen given how
/// [`GameIdentityReport`] is built, but this bridge never assumes it and
/// fails closed to [`CanonicalIdentityStatus::Unknown`] instead of guessing).
fn resolved_identity_for_platform(
    platform: IdentityPlatform,
    resolved: &[(IdentityKind, String)],
) -> Option<(&'static str, String, Vec<VerifiedIdentityFact>)> {
    let platform_id = launch_platform_id(platform)?;
    match platform {
        IdentityPlatform::PlayStation => {
            let serial = find_value(resolved, IdentityKind::Ps1Serial)?;
            Some((
                platform_id,
                serial.to_string(),
                vec![VerifiedIdentityFact::Ps1Serial(serial.to_string())],
            ))
        }
        IdentityPlatform::Amiga => {
            let identity = find_value(resolved, IdentityKind::AmigaWHDLoad)?;
            Some((
                platform_id,
                identity.to_string(),
                vec![VerifiedIdentityFact::AmigaIdentity(identity.to_string())],
            ))
        }
        IdentityPlatform::PlayStation2 => {
            let serial = find_value(resolved, IdentityKind::Ps2Serial);
            let crc = find_value(resolved, IdentityKind::Pcsx2ExecutableCrc);
            let game_key = serial.or(crc)?.to_string();
            let mut facts = Vec::new();
            if let Some(serial) = serial {
                facts.push(VerifiedIdentityFact::Ps2Serial(serial.to_string()));
            }
            if let Some(crc) = crc {
                facts.push(VerifiedIdentityFact::Ps2ExecutableCrc(crc.to_string()));
            }
            Some((platform_id, game_key, facts))
        }
        IdentityPlatform::Psp => {
            let disc_id = find_value(resolved, IdentityKind::PspDiscId)?;
            Some((
                platform_id,
                disc_id.to_string(),
                vec![VerifiedIdentityFact::PspDiscId(disc_id.to_string())],
            ))
        }
        IdentityPlatform::PlayStation4 => {
            // TITLE_ID remains the game key; CONTENT_ID stays a separate fact
            // in the source report/typed shadPS4 binding. No filename fallback.
            let title_id = find_value(resolved, IdentityKind::Ps4TitleId)?;
            Some((platform_id, title_id.to_string(), Vec::new()))
        }
        IdentityPlatform::PlayStation3 => {
            let title_id = find_value(resolved, IdentityKind::Ps3TitleId)?;
            Some((
                platform_id,
                title_id.to_string(),
                vec![VerifiedIdentityFact::Ps3TitleId(title_id.to_string())],
            ))
        }
        IdentityPlatform::Saturn => {
            let product_number = find_value(resolved, IdentityKind::SaturnProductNumber)?;
            Some((
                platform_id,
                product_number.to_string(),
                vec![VerifiedIdentityFact::SaturnProductCode(
                    product_number.to_string(),
                )],
            ))
        }
        IdentityPlatform::Dreamcast => {
            let product_code = find_value(resolved, IdentityKind::DreamcastProductCode)?;
            Some((
                platform_id,
                product_code.to_string(),
                vec![VerifiedIdentityFact::DreamcastProductCode(
                    product_code.to_string(),
                )],
            ))
        }
        IdentityPlatform::SegaCd => {
            let product_code = find_value(resolved, IdentityKind::SegaCdProductCode)?;
            Some((
                platform_id,
                product_code.to_string(),
                vec![VerifiedIdentityFact::SegaCdProductCode(
                    product_code.to_string(),
                )],
            ))
        }
        IdentityPlatform::GameCube => {
            let game_id = find_value(resolved, IdentityKind::DolphinGameId)?;
            Some((
                platform_id,
                game_id.to_string(),
                vec![VerifiedIdentityFact::GameCubeGameId(game_id.to_string())],
            ))
        }
        IdentityPlatform::Wii => {
            let game_id = find_value(resolved, IdentityKind::DolphinGameId)?;
            Some((
                platform_id,
                game_id.to_string(),
                vec![VerifiedIdentityFact::WiiGameId(game_id.to_string())],
            ))
        }
        IdentityPlatform::MegaDrive
        | IdentityPlatform::Snes
        | IdentityPlatform::Nes
        | IdentityPlatform::GameBoy
        | IdentityPlatform::GameBoyColor
        | IdentityPlatform::GameBoyAdvance
        | IdentityPlatform::VirtualBoy
        | IdentityPlatform::Ngp
        | IdentityPlatform::Ngpc => {
            // A verified full-file SHA-256 is a genuine opaque game key, but
            // `VerifiedIdentityFact` has no cartridge-hash variant - no
            // adapter-request projector reads a generic hash today, so
            // fabricating one here would be an unused, unverifiable variant.
            // The resolved identity itself is still real and reported.
            let sha256 = find_value(resolved, IdentityKind::LooseRomSha256)?;
            Some((platform_id, sha256.to_string(), Vec::new()))
        }
        IdentityPlatform::N64 => {
            // Prefer the byte-order-normalized canonical hash as the game
            // key when it exists: unlike the generic loose-ROM platforms
            // above, N64 dumps of the *same* game legitimately differ in
            // physical byte order (z64/v64/n64), and using the physical
            // hash here would wrongly treat those as different games. Falls
            // back to the physical hash when the header couldn't be
            // recognized/normalized (see `push_n64_canonical_evidence`) -
            // the resolved identity is still real, just not order-
            // independent in that case. No `VerifiedIdentityFact` variant
            // exists for either generic cartridge hash, so facts stay empty
            // exactly like the group above.
            let canonical = find_value(resolved, IdentityKind::LooseRomCanonicalSha256);
            let physical = find_value(resolved, IdentityKind::LooseRomSha256);
            let game_key = canonical.or(physical)?.to_string();
            Some((platform_id, game_key, Vec::new()))
        }
        IdentityPlatform::Xbox360 => {
            // `VerifiedIdentityFact::XboxTitleId` names the original Xbox,
            // not the 360 - a distinct platform this bridge must not
            // conflate. No 360-specific variant exists, so facts stay empty
            // even though the resolved identity itself is real.
            let title_id = find_value(resolved, IdentityKind::XexTitleId);
            let media_id = find_value(resolved, IdentityKind::XexMediaId);
            let game_key = title_id.or(media_id)?.to_string();
            Some((platform_id, game_key, Vec::new()))
        }
        IdentityPlatform::Xbox => {
            // The one platform this bridge conflates least: `IdentityKind::XbeTitleId`
            // is Xbox-only (see its own doc comment), and
            // `VerifiedIdentityFact::XboxTitleId` genuinely names this
            // platform - unlike Xbox 360 above, a real fact variant exists.
            let title_id = find_value(resolved, IdentityKind::XbeTitleId)?;
            Some((
                platform_id,
                title_id.to_string(),
                vec![VerifiedIdentityFact::XboxTitleId(title_id.to_string())],
            ))
        }
        IdentityPlatform::ScummVM => {
            let game_id = find_value(resolved, IdentityKind::ScummVmGameId)?;
            Some((
                platform_id,
                game_id.to_string(),
                vec![VerifiedIdentityFact::ScummVmGameId(game_id.to_string())],
            ))
        }
        IdentityPlatform::ThreeDo => {
            let disc_id = find_value(resolved, IdentityKind::ThreeDoDiscId)?;
            Some((
                platform_id,
                disc_id.to_string(),
                vec![VerifiedIdentityFact::ThreeDoDiscId(disc_id.to_string())],
            ))
        }
        IdentityPlatform::Pcfx => {
            let disc_hash = find_value(resolved, IdentityKind::PcfxDiscHash)?;
            Some((
                platform_id,
                disc_hash.to_string(),
                vec![VerifiedIdentityFact::PcfxDiscHash(disc_hash.to_string())],
            ))
        }
        IdentityPlatform::GameGear
        | IdentityPlatform::MasterSystem
        | IdentityPlatform::Sega32x
        | IdentityPlatform::ColecoVision
        | IdentityPlatform::TurboGrafx16
        | IdentityPlatform::Atari2600
        | IdentityPlatform::Atari5200
        | IdentityPlatform::Atari7800
        | IdentityPlatform::Atari8Bit
        | IdentityPlatform::AtariLynx
        | IdentityPlatform::AtariJaguar => {
            let sha256 = find_value(resolved, IdentityKind::LooseRomSha256)?;
            Some((platform_id, sha256.to_string(), Vec::new()))
        }
        // Atari ST and Amstrad CPC images carry nothing that names their
        // game: only an exact TOSEC whole-file match of that system's
        // catalogue resolves them (`GameIdentityReport::apply_tosec_disk_identity`).
        IdentityPlatform::AtariST => {
            let key = find_value(resolved, IdentityKind::TosecWholeFileMatch)?;
            crate::dat::tosec_disk_identity::TosecDiskPlatform::AtariSt
                .owns_game_key(key)
                .then(|| {
                    (
                        platform_id,
                        key.to_string(),
                        vec![VerifiedIdentityFact::AtariStTitle(key.to_string())],
                    )
                })
        }
        IdentityPlatform::AmstradCpc => {
            let key = find_value(resolved, IdentityKind::TosecWholeFileMatch)?;
            crate::dat::tosec_disk_identity::TosecDiskPlatform::AmstradCpc
                .owns_game_key(key)
                .then(|| (platform_id, key.to_string(), Vec::new()))
        }
        IdentityPlatform::Arcade => {
            let machine = find_value(resolved, IdentityKind::MameMachineName)?;
            Some((platform_id, machine.to_string(), Vec::new()))
        }
        // PC Engine CD's IPL boot-record carries no serial/title, so there
        // is no resolvable game key here - exact identity is DAT/hash-driven.
        // The platform is still known (via `launch_platform_id`), so a
        // launcher can pick an emulator; identity simply stays `Unknown`.
        IdentityPlatform::PcEngineCd => None,
        // Neo Geo CD's IPL.TXT load manifest carries no serial/title, so
        // there is no resolvable game key here - exact identity is
        // DAT/hash-driven. The platform is still known (via
        // `launch_platform_id`), so a launcher can pick an emulator;
        // identity simply stays `Unknown`.
        IdentityPlatform::NeoGeoCd => None,
        // These catalogue platforms have no structural identity parser or
        // launch identity kind yet, so they remain deliberately unresolved.
        IdentityPlatform::PokemonMini
        | IdentityPlatform::WataraSupervision
        | IdentityPlatform::Enterprise
        | IdentityPlatform::WiiU
        | IdentityPlatform::ThreeDS
        | IdentityPlatform::Switch
        | IdentityPlatform::Commodore64
        | IdentityPlatform::Vic20 => None,
        IdentityPlatform::Other => None,
    }
}

/// Converts `report` - the existing authoritative per-file identity report -
/// into the [`CanonicalIdentityStatus`]/[`VerifiedIdentityFact`] shapes
/// [`crate::launch::planning::build_launch_plan`] and
/// [`crate::launch::input_projection`] already require.
///
/// - At least one genuinely verified, identity-conferring fact for
///   `report.platform`, with no conflicting value for the same fact kind ->
///   [`CanonicalIdentityStatus::Resolved`] plus every [`VerifiedIdentityFact`]
///   an adapter projector can read (may be empty for a platform with no
///   matching fact variant - see [`resolved_identity_for_platform`]'s own
///   notes).
/// - Two different verified values for the same identity-conferring kind ->
///   [`CanonicalIdentityStatus::Conflicting`] - the identity layer asserted
///   two incompatible answers, never silently resolved to one winner.
/// - No genuinely verified, identity-conferring evidence at all (missing,
///   ambiguous, candidate-only, or `report.platform` never determined) ->
///   [`CanonicalIdentityStatus::Unknown`].
///
/// Never promotes [`IdentityKind::LooseRomTitle`]/[`IdentityKind::LooseRomFormat`]
/// (filename/extension-derived display metadata, `Verified` status
/// notwithstanding - see their own construction site's doc comment) or any
/// [`IdentityConfidence::FilenameOnly`] evidence into identity.
pub fn canonical_identity_from_game_report(
    report: &GameIdentityReport,
) -> (CanonicalIdentityStatus, Vec<VerifiedIdentityFact>) {
    let resolved = verified_identity_values(report);
    if resolved.is_empty() {
        return (CanonicalIdentityStatus::Unknown, Vec::new());
    }
    if has_conflicting_values(&resolved) {
        return (CanonicalIdentityStatus::Conflicting, Vec::new());
    }
    match resolved_identity_for_platform(report.platform, &resolved) {
        Some((platform_id, game_key, facts)) => (
            CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: platform_id.to_string(),
                game_key,
            }),
            {
                let mut facts = facts;
                // This evidence is intentionally excluded from the canonical
                // identity key: it authorizes only the exact PBP container.
                if report.platform == IdentityPlatform::Psp
                    && report.format == crate::game_identity::IdentityImageFormat::Pbp
                    && let Some(hash) = verified_standalone_pbp_digest(report)
                {
                    facts.push(VerifiedIdentityFact::PspStandalonePbpSha256(
                        hash.to_string(),
                    ));
                }
                facts
            },
        ),
        None => (CanonicalIdentityStatus::Unknown, Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// Content conversion
// ---------------------------------------------------------------------------

/// Converts `record` - the existing authoritative archive/mount state - into
/// a [`LaunchContentRef`].
///
/// `resolved_member_path` is the exact, already-resolved runnable path
/// inside a mounted archive, when a caller genuinely has one (this bridge
/// never derives, guesses, or reads one itself - see the module doc
/// comment). It is only ever honored when `record.mount_state` is actually
/// [`MountState::Mounted`]; a caller-supplied path against a record that is
/// not actually mounted is treated as if none had been supplied, never
/// trusted at face value.
///
/// - `record`'s archive is loose/direct content
///   ([`ArchiveKind::is_mount_input`] is `false` - a [`ArchiveKind::DirectGameImage`]
///   or [`ArchiveKind::MegaDriveRom`]) -> `record`'s own path *is* the exact
///   runnable content path; `resolved_path` is `Some`, `requires_mount` is
///   `false`.
/// - `record`'s archive is a container (zip/7z/rar) -> `requires_mount` is
///   always `true`, and the *outer* archive path is never used as
///   `resolved_path` - only `resolved_member_path`, and only when the
///   record is actually [`MountState::Mounted`]. A mounted archive with no
///   resolved inner member, or a container that has not been mounted at
///   all, both leave `resolved_path` `None` - honestly unresolved, not
///   silently pointed at the container itself.
/// Whether a catalogued CUE sheet still passes the strict inspector. This is
/// reached on every redraw, so an accepted sheet's answer is reused while the
/// sheet, every file it references and its folder are each the same object
/// (a few metadata reads). A refusal is never reused: it is re-inspected, so
/// adding the missing file is seen at once. Launch preflight always
/// re-inspects authoritatively.
fn cue_bin_release_ok(cue: &Path) -> bool {
    type Fingerprint = crate::identity_source::hashing::FileFingerprint;
    type Key = (Vec<Option<Fingerprint>>, Option<std::time::SystemTime>);
    type Accepted = std::collections::HashMap<PathBuf, (Vec<PathBuf>, Key)>;
    // Shared between threads, and never locked while a disk is waited for.
    static ACCEPTED: std::sync::LazyLock<std::sync::Mutex<Accepted>> =
        std::sync::LazyLock::new(Default::default);
    let accepted = || {
        ACCEPTED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let key_of = |files: &[PathBuf]| -> Key {
        (
            files
                .iter()
                .map(|file| Fingerprint::observe(file))
                .collect(),
            cue.parent()
                .and_then(|parent| std::fs::metadata(parent).ok())
                .and_then(|metadata| metadata.modified().ok()),
        )
    };
    let held = accepted().get(cue).cloned();
    let reused = held.is_some_and(|(files, seen)| {
        let now = key_of(&files);
        now.0.iter().all(Option::is_some) && now == seen
    });
    if reused {
        return true;
    }
    let Ok(companions) = crate::ingestion::disc_sheet::inspect_listed_sheet(cue) else {
        accepted().remove(cue);
        return false;
    };
    let mut files = vec![cue.to_path_buf()];
    files.extend(companions);
    // Remembered only when the files were the same objects just before and
    // just after a confirming inspection, so a change racing the first
    // inspection is never stored as current.
    let key = key_of(&files);
    let confirmed = crate::ingestion::disc_sheet::inspect_listed_sheet(cue).is_ok();
    if !confirmed || key_of(&files) != key {
        accepted().remove(cue);
        return confirmed;
    }
    let mut cache = accepted();
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(cue.to_path_buf(), (files, key));
    true
}

/// Start of the provenance and blocker text when a CUE/BIN disc failed its
/// structural inspection; the rest names the file the inspector found at fault.
pub const CUE_BIN_REFUSED_PREFIX: &str = "CUE/BIN disc cannot be launched: ";

/// The runnable content for an archive of `kind` at `path` that is never
/// mounted (loose/direct content), or `None` for a mount input. This is the
/// one per-kind rule, shared by live records and by callers that only hold
/// a persisted catalogue row for the same path.
pub fn launch_content_ref_for_unmounted(
    kind: ArchiveKind,
    path: &Path,
) -> Option<LaunchContentRef> {
    if kind.is_mount_input() {
        return None;
    }
    let archive_kind = kind;
    let archive_path = path;
    {
        let kind = match archive_kind {
            ArchiveKind::MegaDriveRom => Some(LaunchContentKind::Cartridge),
            ArchiveKind::DirectGameImage
                if archive_path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("vb")
                            || extension.eq_ignore_ascii_case("vboy")
                    }) =>
            {
                Some(LaunchContentKind::Cartridge)
            }
            // These direct files are only a *content-shape* hint here. They
            // do not establish a platform or game identity: adapter planners
            // still require their own verified identity and format evidence
            // before they can offer a launch action.
            ArchiveKind::DirectGameImage
                if archive_path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("iso")
                            || extension.eq_ignore_ascii_case("pbp")
                    }) =>
            {
                Some(LaunchContentKind::OpticalDisc)
            }
            ArchiveKind::ArcadeSetDirectory => Some(LaunchContentKind::ExtractedArcadeSet),
            // One extracted disc-game folder (PS3, PS4): handed to its
            // emulator whole, as the folder it is. A content-shape hint
            // only; the adapter still verifies the game inside.
            ArchiveKind::GameDirectory => Some(LaunchContentKind::OpticalDisc),
            // `DirectGameImage` covers more than one real platform/format;
            // this bridge does not know which without guessing.
            _ => None,
        };
        // An invalid compound release has no runnable content. Downgrading
        // its sheet to PlainFile made the shared planner advertise Ready
        // even though DuckStation's command builder would later refuse it.
        let is_cue = archive_kind == ArchiveKind::DirectGameImage
            && archive_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
                });
        if is_cue && let Some(reason) = crate::ingestion::disc_sheet::launch_withheld(archive_path)
        {
            return Some(LaunchContentRef {
                kind: Some(LaunchContentKind::OpticalDisc),
                container: None,
                resolved_path: None,
                requires_mount: false,
                provenance: format!("{CUE_BIN_REFUSED_PREFIX}{reason}"),
            });
        }
        let cue_bin = is_cue && cue_bin_release_ok(archive_path);
        if is_cue && !cue_bin {
            // Say what the inspection found (which track is missing, shared or
            // unsafe), never a guess; fall back to the general wording when
            // the disc passes on a second look (a change racing the check).
            let provenance = match crate::ingestion::disc_sheet::inspect_listed_sheet(archive_path) {
                Err(refusal) => format!(
                    "{CUE_BIN_REFUSED_PREFIX}{refusal}. Recheck its sheet and companion tracks"
                ),
                Ok(_) => "CUE/BIN disc is incomplete, ambiguous, or unsafe; recheck its sheet and companion tracks".into(),
            };
            return Some(LaunchContentRef {
                kind: Some(LaunchContentKind::OpticalDisc),
                container: None,
                resolved_path: None,
                requires_mount: false,
                provenance,
            });
        }
        Some(LaunchContentRef {
            kind: if cue_bin {
                Some(LaunchContentKind::OpticalDisc)
            } else {
                kind
            },
            // The compound PlayStation marker is for DuckStation's reviewed
            // route only. Other systems' emulators take the sheet's own path;
            // it is offered only while every file it names is in place.
            container: Some(
                if cue_bin && crate::ingestion::disc_sheet::play_station_rules(archive_path) {
                    LaunchContainerKind::CueBin
                } else {
                    LaunchContainerKind::PlainFile
                },
            ),
            resolved_path: Some(archive_path.to_path_buf()),
            requires_mount: false,
            provenance: "loose/direct content: the archive record's own path is the runnable \
                         file"
                .to_string(),
        })
    }
}

/// The launch content for a ZIP whose identity report proves exactly one
/// verified cartridge ROM member. The plan treats it as a direct file so
/// readiness can be Ready, but the ZIP is never handed to an emulator:
/// RetroArch launch extracts the member to a private temporary file after
/// re-verifying identity (see `stage_zip_cartridge_for_launch`). `None` for
/// anything else, which keeps the ordinary mount-required route.
pub fn launch_content_ref_for_zipped_cartridge(
    report: &GameIdentityReport,
) -> Option<LaunchContentRef> {
    use crate::game_identity::IdentityImageFormat;
    if report.format != IdentityImageFormat::ZipContainingCartridgeRom
        || !report.complete
        || report
            .verified_value(IdentityKind::LooseRomSha256)
            .is_none()
    {
        return None;
    }
    Some(LaunchContentRef {
        kind: Some(LaunchContentKind::Cartridge),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(report.archive_path.clone()),
        requires_mount: false,
        provenance: ZIPPED_CARTRIDGE_PROVENANCE.to_string(),
    })
}

/// Provenance text marking content that must be extracted before launch.
pub const ZIPPED_CARTRIDGE_PROVENANCE: &str = "zipped cartridge: its single verified ROM member is extracted to a private temporary file when you press Play";

/// Provenance text marking content Play mounts read-only (nothing unpacked).
pub const MOUNTED_ARCHIVE_PROVENANCE: &str =
    "archived game: the archive is mounted read-only when you press Play; nothing is unpacked";

/// Content served from a temporary place for one launch: RetroArch only, and
/// only with save folders of its own.
pub fn is_staged_provenance(provenance: &str) -> bool {
    matches!(
        provenance,
        ZIPPED_CARTRIDGE_PROVENANCE | MOUNTED_ARCHIVE_PROVENANCE
    )
}

/// The launch content of an archive the caller found mountable for its
/// system ([`crate::archive_mount_stage::mounted_member_fits`]).
pub fn launch_content_ref_for_mounted_archive(path: &Path) -> LaunchContentRef {
    let disc = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    LaunchContentRef {
        kind: Some(if disc {
            LaunchContentKind::OpticalDisc
        } else {
            LaunchContentKind::Cartridge
        }),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(path.to_path_buf()),
        requires_mount: false,
        provenance: MOUNTED_ARCHIVE_PROVENANCE.to_string(),
    }
}

pub fn launch_content_ref_from_archive_record(
    record: &ArchiveRecord,
    resolved_member_path: Option<&Path>,
) -> LaunchContentRef {
    let archive = &record.mount_plan.archive;

    // A record whose last inspection did not finish carries a detector
    // assignment that may be stale: no runnable content until a rescan.
    if super::evidence_freshness::EvidenceFreshness::from_health(record.health).is_incomplete() {
        return LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: None,
            requires_mount: false,
            provenance: format!(
                "{}{}",
                super::evidence_freshness::INSPECTION_INCOMPLETE_PROVENANCE,
                super::evidence_freshness::INSPECTION_INCOMPLETE_REASON
            ),
        };
    }

    if let Some(content) = launch_content_ref_for_unmounted(archive.kind, &archive.path) {
        return content;
    }

    let genuinely_mounted = record.mount_state == MountState::Mounted;
    let resolved_path: Option<PathBuf> = resolved_member_path
        .filter(|_| genuinely_mounted)
        .map(Path::to_path_buf);

    let provenance = match (genuinely_mounted, resolved_path.is_some()) {
        (true, true) => {
            "archive is mounted and a specific inner member has been resolved".to_string()
        }
        (true, false) => {
            "archive is mounted, but no specific inner member has been resolved yet".to_string()
        }
        (false, _) => "archive container has not been mounted".to_string(),
    };

    LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::Archive),
        resolved_path,
        requires_mount: true,
        provenance,
    }
}

#[cfg(test)]
mod tests;
