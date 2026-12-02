//! Published cheat addresses and codes (N64 GameShark, DS Action Replay)
//! mapped to the finder's internal offsets, and back.
//!
//! The finder, the write gate and the cheat store work in internal offsets:
//! the byte's position in the memory RetroArch registers for the running game
//! (`core_ram`). Published codes use the console's own CPU addresses, and the
//! first byte of a code line is often an operation, not part of an address.
//! This module is the only place the two meet: it translates at the edges
//! (what people type, what is shown, what is imported) and never changes what
//! is stored.
//!
//! Code lines are classified by the existing parsers in `patch_manager`
//! (`decode_n64_gameshark`, `ds_action_replay_line_to_ir`); only plain
//! 8-, 16- and 32-bit writes into the machine's main RAM become finder
//! writes. Anything else (conditions, activators, boot codes, pointers,
//! loops, copies) is refused with the reason, never approximated, and a code
//! with any such line is refused whole.

use crate::cheat_finder::core_ram;
use crate::patch_manager::{
    CheatOperation, DsActionReplayClassification, N64CheatOpcode, N64CheatRegion,
    N64CheatRevisionEvidence, decode_n64_gameshark, ds_action_replay_line_to_ir,
};

/// A window of the console's address space that shows internal offsets
/// `0..len` of the bound RAM, starting at `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    start: u32,
    len: u32,
}

impl Window {
    fn offset(self, address: u32) -> Option<u32> {
        address
            .checked_sub(self.start)
            .filter(|&off| off < self.len)
    }
}

/// How one machine's published addresses relate to its internal offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Published {
    /// `core_ram::Binding::system`.
    pub system: &'static str,
    /// What people call the address in a code ("GameShark", ...).
    pub format: &'static str,
    /// The window shown, first one is used for display.
    windows: &'static [Window],
}

/// N64: RDRAM is seen by the CPU at 0x80000000 (KSEG0, cached) and at
/// 0xA0000000 (KSEG1, uncached); both are the same bytes. 8 MiB with the
/// Expansion Pak, as the binding registers it.
const N64: Published = Published {
    system: "nintendo_64",
    format: "GameShark",
    windows: &[
        Window {
            start: 0x8000_0000,
            len: 0x80_0000,
        },
        Window {
            start: 0xA000_0000,
            len: 0x80_0000,
        },
    ],
};

/// NDS: 4 MiB main RAM at 0x02000000 (ARM9 view). The mirrors above
/// 0x02400000 are not accepted: a code that uses them is unusual enough to
/// deserve a look.
const NDS: Published = Published {
    system: "nds",
    format: "Action Replay",
    windows: &[Window {
        start: 0x0200_0000,
        len: 0x40_0000,
    }],
};

const ALL: &[Published] = &[N64, NDS];

/// The published-address rule for a finder profile, if its machine has one.
pub fn for_profile(profile_id: &str) -> Option<&'static Published> {
    let system = core_ram::binding(profile_id)?.system;
    ALL.iter().find(|p| p.system == system)
}

impl Published {
    /// The console address people see for internal offset `offset`.
    pub fn published(&self, offset: u32) -> Option<u32> {
        let w = self.windows[0];
        (offset < w.len).then(|| w.start + offset)
    }

    /// The internal offset for a console address, if it is in a window.
    pub fn offset(&self, address: u32) -> Option<u32> {
        self.windows.iter().find_map(|w| w.offset(address))
    }
}

/// What a typed address means for this profile: published addresses are
/// translated, anything else is taken as an internal offset (whose reach the
/// machine's own checks decide). Windows never overlap internal offsets
/// (tested), so the two can never be confused.
pub fn to_internal(profile_id: &str, address: u32) -> u32 {
    for_profile(profile_id)
        .and_then(|p| p.offset(address))
        .unwrap_or(address)
}

/// `0x33b21d (GameShark 8033B21D)` where the machine has published
/// addresses, `0x33b21d` otherwise.
pub fn label(profile_id: &str, offset: u32) -> String {
    match for_profile(profile_id).and_then(|p| Some((p, p.published(offset)?))) {
        Some((p, a)) => format!("{offset:#06x} ({} {a:08X})", p.format),
        None => format!("{offset:#06x}"),
    }
}

/// One plain write taken from a published code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeWrite {
    pub offset: u32,
    /// The stored type: `u8`, `u16le`/`u16be`, `u32le`/`u32be` (the
    /// machine's own byte order).
    pub ty: &'static str,
    pub value: u32,
    /// The line it came from, as typed.
    pub line: String,
}

impl CodeWrite {
    pub fn width(&self) -> u32 {
        super::cheat_store::type_width(self.ty).unwrap_or(1)
    }
}

/// A published code (one or more lines) as finder writes. The whole code is
/// accepted or refused: a code whose lines are only partly understood is
/// never half applied.
pub fn code_writes(profile_id: &str, text: &str) -> Result<Vec<CodeWrite>, String> {
    let Some(p) = for_profile(profile_id) else {
        return Err("this machine has no published cheat code format here".into());
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Err("no code lines".into());
    }
    if lines.len() > MAX_LINES {
        return Err(format!("more than {MAX_LINES} code lines"));
    }
    let writes = match p.system {
        "nintendo_64" => n64(p, &lines)?,
        "nds" => nds(p, &lines)?,
        _ => return Err("no code format for this machine".into()),
    };
    if writes.is_empty() {
        return Err("the code changes nothing".into());
    }
    Ok(writes)
}

const MAX_LINES: usize = super::cheat_store::MAX_OPS;

fn refuse(line: &str, why: &str) -> String {
    format!("\"{line}\": {why}")
}

/// N64 GameShark: `80XXXXXX 00YY` writes byte YY at 0x80XXXXXX, `A0XXXXXX
/// 00YY` the same byte through the uncached view; `81XXXXXX YYYY`/`A1...`
/// write the 16-bit YYYY big-endian at an even address. `D0`-`D3`
/// conditions, `F0`-`FF`/`EE`/`DE` boot or enabler codes and `5000` repeats
/// are refused.
fn n64(p: &Published, lines: &[&str]) -> Result<Vec<CodeWrite>, String> {
    let mut out = Vec::new();
    for &line in lines {
        let canon: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let top = canon
            .get(..2)
            .and_then(|t| u8::from_str_radix(t, 16).ok())
            .ok_or_else(|| refuse(line, "not a GameShark line (XXXXXXXX YYYY)"))?;
        // The existing decoder knows 80/81; A0/A1 address the same RDRAM
        // through KSEG1 and are decoded as their 80/81 twins.
        let as_decoded = match top {
            0xA0 => format!("80{}", &canon[2..]),
            0xA1 => format!("81{}", &canon[2..]),
            _ => canon.clone(),
        };
        let r = decode_n64_gameshark(
            "code",
            &as_decoded,
            N64CheatRevisionEvidence::Unknown,
            N64CheatRegion::Unknown,
        );
        let [code] = r.codes.as_slice() else {
            return Err(refuse(line, "not a GameShark line (XXXXXXXX YYYY)"));
        };
        match (&code.opcode, &code.ir_operation) {
            (N64CheatOpcode::Write8, Some(CheatOperation::Write8 { address, value })) => {
                let window = if top == 0xA0 {
                    0xA000_0000
                } else {
                    0x8000_0000
                };
                let console = window | (*address as u32 & 0x00FF_FFFF);
                let offset = p
                    .offset(console)
                    .ok_or_else(|| refuse(line, "the address is outside the 8 MiB of RDRAM"))?;
                let hi = u16::from_str_radix(canon.get(9..11).unwrap_or("??"), 16);
                if hi != Ok(0) {
                    return Err(refuse(line, "an 8-bit write's value must be 00YY"));
                }
                out.push(CodeWrite {
                    offset,
                    ty: "u8",
                    value: u32::from(*value),
                    line: line.into(),
                });
            }
            (N64CheatOpcode::Write16, Some(CheatOperation::Write16 { address, value })) => {
                let window = if top == 0xA1 {
                    0xA000_0000
                } else {
                    0x8000_0000
                };
                let console = window | (*address as u32 & 0x00FF_FFFF);
                if !console.is_multiple_of(2) {
                    return Err(refuse(line, "a 16-bit write must be at an even address"));
                }
                let offset = p
                    .offset(console)
                    .filter(|o| p.offset(console + 1) == Some(o + 1))
                    .ok_or_else(|| refuse(line, "the address is outside the 8 MiB of RDRAM"))?;
                out.push(CodeWrite {
                    offset,
                    ty: "u16be",
                    value: u32::from(*value),
                    line: line.into(),
                });
            }
            (N64CheatOpcode::ConditionalEqual16 | N64CheatOpcode::ConditionalNotEqual16, _) => {
                return Err(refuse(
                    line,
                    "a condition (button or value activator), not a plain write",
                ));
            }
            (N64CheatOpcode::MasterOrEnabler, _) => {
                return Err(refuse(
                    line,
                    "an enabler or boot code for GameShark hardware, not a plain write",
                ));
            }
            _ => {
                return Err(refuse(
                    line,
                    "not a plain write (repeat, pointer or unknown code type)",
                ));
            }
        }
    }
    Ok(out)
}

/// DS Action Replay: `0XXXXXXX`, `1XXXXXXX`, `2XXXXXXX` write 32-, 16- and
/// 8-bit little-endian values at 0x0XXXXXXX (aligned, all inside main RAM).
/// A final `D2000000 00000000` (end of code) is accepted after plain writes
/// only; conditions, pointers, loops and copies are refused with the
/// classifier's own reasons.
fn nds(p: &Published, lines: &[&str]) -> Result<Vec<CodeWrite>, String> {
    let mut out = Vec::new();
    for (i, &line) in lines.iter().enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.len() == 2 && words[0].eq_ignore_ascii_case("D2000000") && words[1] == "00000000" {
            if i + 1 == lines.len() {
                continue;
            }
            return Err(refuse(line, "end-of-code in the middle of a code"));
        }
        match ds_action_replay_line_to_ir(line) {
            DsActionReplayClassification::DirectWrite(op) => {
                let (address, ty, value, width) = match op {
                    CheatOperation::Write8 { address, value } => {
                        (address, "u8", u32::from(value), 1)
                    }
                    CheatOperation::Write16 { address, value } => {
                        (address, "u16le", u32::from(value), 2)
                    }
                    CheatOperation::Write32 { address, value } => (address, "u32le", value, 4),
                    _ => return Err(refuse(line, "not a plain write")),
                };
                let offset = u32::try_from(address)
                    .ok()
                    .and_then(|a| Some((p.offset(a)?, p.offset(a + width - 1)?)))
                    .filter(|(first, last)| last - first == width - 1)
                    .map(|(first, _)| first)
                    .ok_or_else(|| refuse(line, "the address is outside the 4 MiB of main RAM"))?;
                out.push(CodeWrite {
                    offset,
                    ty,
                    value,
                    line: line.into(),
                });
            }
            DsActionReplayClassification::Unsupported(u) => {
                return Err(refuse(line, &u.reason));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
