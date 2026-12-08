//! Which Xbox or Xbox 360 game a file is, for keying saved cheats, from the
//! game's own executable headers: never by hashing the whole disc (owner
//! 2026-12-04).
//!
//! A title id alone says which game, not which build: memory addresses
//! differ between builds, so the key also holds what names the build.
//!
//! - **Xbox** (an XDVDFS disc image): `default.xbe`'s certificate (title
//!   id, version, disc number, region) and the SHA-256 of the XBE's own
//!   headers, which carry the build's signature.
//! - **Xbox 360 disc** (XDVDFS): `default.xex`'s execution information
//!   (title id, media id, version, base version, disc number) and the
//!   SHA-256 of the XEX header.
//! - **Xbox 360 package** (STFS: Xbox Live Arcade and other downloads): the
//!   package header's title id, media id, version, base version and disc
//!   number, and the SHA-256 of the signed header block.
//!
//! Equivalent copies of one build (an ISO and its trimmed XISO, a copy on
//! another disk) carry the same executable, so they get the same key.
//!
//! Reads are bounded and never depend on the image's size: the disc's
//! directory through the existing reader ([`crate::xdvdfs_traversal`]), and
//! at most [`EXECUTABLE_BUDGET`] bytes of the executable or [`STFS_BUDGET`]
//! of a package. That matters most on remote-backed storage.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::disc_key::DiscKey;
use crate::executable_signatures::{
    parse_xbe_header, parse_xex2_header, xbe_certificate_file_offset,
};
use crate::xbox360_stfs_evidence::{STFS_HEADER_PEEK_BYTES, parse_stfs_header};
use crate::xdvdfs_traversal::read_file_prefix_in_disc_image;

/// The most read of a game's executable.
pub const EXECUTABLE_BUDGET: usize = 1 << 20;
/// The most read of an Xbox 360 package's header.
pub const STFS_BUDGET: usize = 0xB000;

const XBE_SIZE_OF_HEADERS: usize = 0x108;
const CERT_TITLE_ID: usize = 0x08;
const CERT_REGION: usize = 0xA0;
const CERT_DISC: usize = 0xA8;
const CERT_VERSION: usize = 0xAC;

const XEX_HEADER_SIZE: usize = 0x08;
const XEX_HEADER_COUNT: usize = 0x14;
const XEX_TABLE: usize = 0x18;
const XEX_EXECUTION_INFO: u32 = 0x0004_0006;
/// STFS: the signed part of the header ends with the header's own SHA-1.
const STFS_SIGNED: usize = 0x344;

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The key of an original Xbox disc image.
pub fn xbox(path: &Path) -> Result<DiscKey, String> {
    let mut file = File::open(path).map_err(|e| format!("the game file could not be read: {e}"))?;
    let xbe = read_file_prefix_in_disc_image(&mut file, "default.xbe", EXECUTABLE_BUDGET)
        .map_err(|_| "this is not an Xbox disc image EmuWiz can read".to_string())?
        .ok_or("the disc has no default.xbe, so the game's build cannot be named")?;
    xbox_from_executable(&xbe)
}

/// The key from `default.xbe`'s first bytes (at most [`EXECUTABLE_BUDGET`]).
pub fn xbox_from_executable(xbe: &[u8]) -> Result<DiscKey, String> {
    let unreadable = || "the game's executable header could not be read".to_string();
    let headers = le32(xbe, XBE_SIZE_OF_HEADERS).ok_or_else(unreadable)? as usize;
    if !(XBE_SIZE_OF_HEADERS + 4..=EXECUTABLE_BUDGET).contains(&headers) || headers > xbe.len() {
        return Err(unreadable());
    }
    let cert_at = xbe_certificate_file_offset(xbe)
        .and_then(|at| usize::try_from(at).ok())
        .ok_or_else(unreadable)?;
    let certificate = xbe
        .get(cert_at..headers.min(xbe.len()))
        .filter(|c| c.len() > CERT_VERSION + 4)
        .ok_or_else(unreadable)?;
    // The existing parser must agree on the title id.
    let parsed = parse_xbe_header(xbe, Some(certificate))
        .and_then(|fact| fact.title_id)
        .ok_or_else(unreadable)?;
    let title = le32(certificate, CERT_TITLE_ID).ok_or_else(unreadable)?;
    if parsed != format!("{title:08X}") {
        return Err(unreadable());
    }
    let region = le32(certificate, CERT_REGION).ok_or_else(unreadable)?;
    let disc = le32(certificate, CERT_DISC).ok_or_else(unreadable)?;
    let version = le32(certificate, CERT_VERSION).ok_or_else(unreadable)?;
    let build = sha_hex(&xbe[..headers]);
    Ok(DiscKey {
        canonical: format!(
            "disc:xbox|{title:08X}|ver={version:08X}|disc={disc}|region={region:08X}|xbe={build}"
        ),
        how: format!(
            "Xbox title {title:08X}, version {version:08X}, disc {disc}, executable {}",
            &build[..16]
        ),
    })
}

/// The key of an Xbox 360 game: a disc image, or a package.
pub fn xbox360(path: &Path) -> Result<DiscKey, String> {
    let mut file = File::open(path).map_err(|e| format!("the game file could not be read: {e}"))?;
    let mut head = Vec::with_capacity(STFS_BUDGET);
    (&mut file)
        .take(STFS_BUDGET as u64)
        .read_to_end(&mut head)
        .map_err(|e| format!("the game file could not be read: {e}"))?;
    if let Some(key) = xbox360_package(&head) {
        return key;
    }
    let xex = read_file_prefix_in_disc_image(&mut file, "default.xex", EXECUTABLE_BUDGET)
        .map_err(|_| "this is not an Xbox 360 disc image or package EmuWiz can read".to_string())?
        .ok_or("the disc has no default.xex, so the game's build cannot be named")?;
    xbox360_from_executable(&xex)
}

/// The key from an STFS package's header; `None` when it is not one.
fn xbox360_package(head: &[u8]) -> Option<Result<DiscKey, String>> {
    let fact = parse_stfs_header(head)?;
    if head.len() < STFS_HEADER_PEEK_BYTES.max(STFS_SIGNED) {
        return Some(Err("the package header could not be read".into()));
    }
    if fact.title_id == 0 {
        return Some(Err("the package names no game".into()));
    }
    let build = sha_hex(&head[..STFS_SIGNED]);
    Some(Ok(DiscKey {
        canonical: format!(
            "pkg:xbox360|{:08X}|media={:08X}|ver={:08X}|base={:08X}|disc={}|hdr={build}",
            fact.title_id, fact.media_id, fact.version, fact.base_version, fact.disc_number
        ),
        how: format!(
            "Xbox 360 package for title {:08X}, media {:08X}, version {:08X}, header {}",
            fact.title_id,
            fact.media_id,
            fact.version,
            &build[..16]
        ),
    }))
}

/// The key from `default.xex`'s first bytes (at most [`EXECUTABLE_BUDGET`]).
pub fn xbox360_from_executable(xex: &[u8]) -> Result<DiscKey, String> {
    let unreadable = || "the game's executable header could not be read".to_string();
    let parsed = parse_xex2_header(xex).ok_or_else(unreadable)?;
    let header = be32(xex, XEX_HEADER_SIZE).ok_or_else(unreadable)? as usize;
    if !(XEX_TABLE..=EXECUTABLE_BUDGET).contains(&header) || header > xex.len() {
        return Err(unreadable());
    }
    let count = be32(xex, XEX_HEADER_COUNT).ok_or_else(unreadable)? as usize;
    let info = (0..count.min(64))
        .find_map(|n| {
            let at = XEX_TABLE + n * 8;
            (be32(xex, at)? == XEX_EXECUTION_INFO).then(|| be32(xex, at + 4))?
        })
        .map(|at| at as usize)
        .ok_or_else(unreadable)?;
    let media = be32(xex, info).ok_or_else(unreadable)?;
    let version = be32(xex, info + 4).ok_or_else(unreadable)?;
    let base = be32(xex, info + 8).ok_or_else(unreadable)?;
    let title = be32(xex, info + 12).ok_or_else(unreadable)?;
    let disc = *xex.get(info + 18).ok_or_else(unreadable)?;
    // The existing parser must agree.
    if parsed.title_id != format!("{title:08X}") || parsed.media_id != format!("{media:08X}") {
        return Err(unreadable());
    }
    let build = sha_hex(&xex[..header]);
    Ok(DiscKey {
        canonical: format!(
            "disc:xbox360|{title:08X}|media={media:08X}|ver={version:08X}|base={base:08X}|disc={disc}|xex={build}"
        ),
        how: format!(
            "Xbox 360 title {title:08X}, media {media:08X}, version {version:08X}, disc {disc}, \
             executable {}",
            &build[..16]
        ),
    })
}

#[cfg(test)]
mod tests;
