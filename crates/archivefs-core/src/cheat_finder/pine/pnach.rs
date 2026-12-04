//! A cheat found in a PCSX2 session, as a PNACH cheat for normal play.
//!
//! Nothing is written here: this only turns a [`SavedCheat`] into the
//! [`ManagedPnachCheat`] the existing PNACH support installs, launches
//! with and removes (`patch_manager::pcsx2_pnach`). One saved cheat is one
//! managed block with the cheat's own id.
//!
//! PCSX2 applies a `patch=1` line every frame, which is what a frozen
//! value is. A value that was only set once in a session has no meaning
//! at the start of normal play (the game sets it again as it loads), so it
//! is refused in plain words; the person freezes it first.

use super::EE_RAM;
use crate::cheat_finder::cheat_store::{KIND_FREEZE, SavedCheat, Stage};
use crate::patch_manager::{ManagedPnachCheat, PnachPatchLine};

/// One change as a PNACH line. PlayStation 2 values are little-endian.
fn line(address: u32, ty: &str, value: u32) -> Result<PnachPatchLine, String> {
    let (word, width, digits) = match ty {
        "u8" => ("byte", 1u32, 2),
        "u16le" => ("short", 2, 4),
        "u32le" => ("word", 4, 8),
        "u16be" | "u32be" => {
            return Err("PlayStation 2 values are little-endian; this cheat is not".into());
        }
        other => return Err(format!("{other} values cannot be written as a PCSX2 cheat")),
    };
    if !address.checked_add(width).is_some_and(|end| end <= EE_RAM) {
        return Err("this cheat's address is outside the PlayStation 2's main memory".into());
    }
    if width < 4 && value >> (8 * width) != 0 {
        return Err("this cheat's value does not fit its size".into());
    }
    PnachPatchLine::parse(&format!(
        "patch=1,EE,{address:08X},{word},{value:0digits$X}"
    ))
    .map_err(|e| format!("{e:?}"))
}

/// `cheat` as a managed PNACH cheat, every change of it together.
pub fn to_pnach(cheat: &SavedCheat) -> Result<ManagedPnachCheat, String> {
    if cheat.kind != KIND_FREEZE {
        return Err(
            "only a frozen value can be used in normal play: freeze it in Cheat Finder, see it \
             work, and save it again"
                .into(),
        );
    }
    if cheat.stage != Stage::BehaviourVerified {
        return Err("only a cheat you have seen working can be used in normal play".into());
    }
    let mut patch_lines = vec![line(cheat.address, &cheat.ty, cheat.value)?];
    for op in &cheat.more {
        patch_lines.push(line(op.address, &op.ty, op.value)?);
    }
    Ok(ManagedPnachCheat {
        id: cheat.id.clone(),
        name: cheat.name.clone(),
        description: (!cheat.description.is_empty()).then(|| cheat.description.clone()),
        patch_lines,
    })
}

#[cfg(test)]
#[path = "pnach_tests.rs"]
mod tests;
