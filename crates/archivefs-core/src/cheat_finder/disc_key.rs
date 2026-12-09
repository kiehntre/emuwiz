//! Which game a disc image is, for keying saved cheats (PS1, PS2, PSP,
//! Dreamcast, GameCube; Xbox and Xbox 360 through [`super::xbox_disc_key`]).
//!
//! A whole-file hash is wrong for discs: it reads hundreds of megabytes (or
//! gigabytes, possibly from remote-backed storage), a `.cue` hashes only its
//! text, and the same game as ISO, CHD or RVZ would get different keys. The
//! disc's own identity is used instead, read by the existing bounded
//! inspector [`crate::game_identity`] (SYSTEM.CNF serial, PCSX2 executable
//! CRC, PARAM.SFO DISC_ID, IP.BIN product number, GameCube game ID with disc
//! number and revision). Only verified facts from the disc's own structures
//! count; filename or catalogue guesses never do.
//!
//! Reads stay bounded: at most [`BUDGET`] bytes through the inspector. A CHD
//! larger than that is never loaded; its header's raw-data SHA-1 (header and
//! metadata only, never hunks) keys it instead, so it is the same game only
//! in the same CHD.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::game_identity::{IdentityConfidence, IdentityKind, IdentityStatus};
use crate::safe_read::TrustedRoots;

/// The most the inspector may read for one disc.
pub const BUDGET: u64 = 64 << 20;

/// A disc's identity as cheats are keyed by it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscKey {
    /// `disc:ps2|SLUS-21041|crc=1A2B3C4D`: platform, then its facts.
    pub canonical: String,
    /// For people: what identified it.
    pub how: String,
}

impl DiscKey {
    /// SHA-256 of [`Self::canonical`], the store's game key.
    pub fn sha256(&self) -> [u8; 32] {
        Sha256::digest(self.canonical.as_bytes()).into()
    }
}

/// The disc platforms this module keys, by the finder binding's `system`.
pub fn platform_hint(system: &str) -> Option<&'static str> {
    Some(match system {
        "ps1" => "ps1",
        "ps2" => "ps2",
        "psp" => "psp",
        "dreamcast" => "dreamcast",
        "gamecube" => "gamecube",
        _ => return None,
    })
}

/// The disc key for `path` played as `system`, or why there is none.
pub fn identify(path: &Path, system: &str) -> Result<DiscKey, String> {
    // Xbox and Xbox 360 (PHOENIX 2026-12-04): keyed by the executable's own
    // headers, title and build, in [`super::xbox_disc_key`].
    match system {
        "xbox" => return super::xbox_disc_key::xbox(path),
        "xbox360" => return super::xbox_disc_key::xbox360(path),
        _ => {}
    }
    let hint = platform_hint(system).ok_or("not a disc machine")?;
    // The platform comes from the finder profile the person chose for this
    // game (an explicit assignment), never from the file name.
    let report = crate::game_identity::inspect_catalogued_game_identity_in_roots_with_budget(
        path,
        Some(hint),
        &TrustedRoots::none(),
        BUDGET,
    );
    let fact = |kind: IdentityKind| -> Option<String> {
        report
            .evidence
            .iter()
            .find(|e| {
                e.kind == kind
                    && e.status == IdentityStatus::Verified
                    && matches!(
                        e.confidence,
                        IdentityConfidence::ExactBytes | IdentityConfidence::StructuredMetadata
                    )
            })
            .and_then(|e| e.value.clone())
    };
    if let Some(key) = from_facts(system, &fact) {
        return Ok(key);
    }
    if is_chd(path) {
        return chd_key(path);
    }
    Err(format!(
        "this disc's own identity could not be read (the {hint} serial or game ID), so its \
         cheats cannot be kept"
    ))
}

fn is_chd(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("chd"))
}

fn chd_key(path: &Path) -> Result<DiscKey, String> {
    let o = crate::chd_identity::observe_chd_identity_file(path)
        .map_err(|e| format!("the CHD header could not be read ({e})"))?;
    let sha: String = o.raw_sha1.iter().map(|b| format!("{b:02x}")).collect();
    Ok(DiscKey {
        canonical: format!("disc:chd|raw-sha1={sha}"),
        how: format!("CHD data SHA-1 {sha} (from its header)"),
    })
}

/// The key from verified facts, platform by platform. Revision facts are
/// part of the key where the disc has them (PS2 executable CRC, GameCube
/// disc number and revision): cheats for one revision are not offered for
/// another.
fn from_facts(system: &str, fact: &dyn Fn(IdentityKind) -> Option<String>) -> Option<DiscKey> {
    let clean = |v: String| -> Option<String> {
        let v = v.trim().to_string();
        (!v.is_empty()
            && v.len() <= 32
            && v.chars().all(|c| c.is_ascii_graphic())
            && !v.contains('|'))
        .then_some(v)
    };
    let (canonical, how) = match system {
        "ps1" => {
            let s = clean(fact(IdentityKind::Ps1Serial)?)?;
            (format!("disc:ps1|{s}"), format!("PlayStation serial {s}"))
        }
        "ps2" => {
            let s = clean(fact(IdentityKind::Ps2Serial)?)?;
            match fact(IdentityKind::Pcsx2ExecutableCrc).and_then(clean) {
                Some(crc) => (
                    format!("disc:ps2|{s}|crc={}", crc.to_ascii_uppercase()),
                    format!("PlayStation 2 serial {s}, executable CRC {crc}"),
                ),
                None => (format!("disc:ps2|{s}"), format!("PlayStation 2 serial {s}")),
            }
        }
        "psp" => {
            let s = clean(fact(IdentityKind::PspDiscId)?)?;
            (format!("disc:psp|{s}"), format!("PSP disc ID {s}"))
        }
        "dreamcast" => {
            let s = clean(fact(IdentityKind::DreamcastProductCode)?)?;
            (
                format!("disc:dreamcast|{s}"),
                format!("Dreamcast product {s}"),
            )
        }
        "gamecube" => {
            let id = clean(fact(IdentityKind::DolphinGameId)?)?;
            let disc = fact(IdentityKind::DolphinDiscNumber).and_then(clean)?;
            let rev = fact(IdentityKind::DolphinRevision).and_then(clean)?;
            (
                format!("disc:gamecube|{id}|disc={disc}|rev={rev}"),
                format!("GameCube game {id}, disc {disc}, revision {rev}"),
            )
        }
        _ => return None,
    };
    Some(DiscKey { canonical, how })
}

#[cfg(test)]
mod tests;
