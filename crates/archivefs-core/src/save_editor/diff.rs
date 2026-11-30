//! Byte comparison and hex rows, shared by the hex view and the comparison.

use std::ops::Range;

pub const ROW: usize = 16;

/// Runs of differing bytes. Where one side is longer, its tail is one run.
pub fn ranges(left: &[u8], right: &[u8]) -> Vec<Range<usize>> {
    let common = left.len().min(right.len());
    let longest = left.len().max(right.len());
    let mut out: Vec<Range<usize>> = Vec::new();
    for at in (0..longest).filter(|at| *at >= common || left[*at] != right[*at]) {
        match out.last_mut() {
            Some(last) if last.end == at => last.end += 1,
            _ => out.push(at..at + 1),
        }
    }
    out
}

/// Row numbers (of [`ROW`] bytes) that hold at least one difference.
pub fn rows(ranges: &[Range<usize>]) -> Vec<usize> {
    let mut rows: Vec<usize> = ranges
        .iter()
        .flat_map(|range| range.start / ROW..=(range.end - 1) / ROW)
        .collect();
    rows.dedup();
    rows
}

/// `00000010  41 42 …  AB…`
pub fn hex_row(bytes: &[u8], row: usize) -> String {
    let start = row * ROW;
    let slice = bytes
        .get(start..bytes.len().min(start + ROW))
        .unwrap_or(&[]);
    let mut hex = String::with_capacity(ROW * 3);
    let mut text = String::with_capacity(ROW);
    for at in 0..ROW {
        match slice.get(at) {
            Some(byte) => {
                hex.push_str(&format!("{byte:02X} "));
                text.push(if (0x20..0x7F).contains(byte) {
                    char::from(*byte)
                } else {
                    '.'
                });
            }
            None => hex.push_str("   "),
        }
    }
    format!("{start:08X}  {hex} {text}")
}

/// Parses an offset or byte typed as hex, with or without `0x`.
pub fn parse_hex(text: &str) -> Option<usize> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    usize::from_str_radix(digits, 16).ok()
}
