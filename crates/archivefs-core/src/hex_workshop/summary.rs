//! How two buffers differ, in one pass and bounded memory: what a page
//! shows, without holding every differing range (two 64 MiB files that
//! differ at every other byte have 32 million of them).

use crate::save_editor::diff::ROW;

/// Most highlighted rows kept; beyond this the count is still exact.
pub const MAX_MARKED_ROWS: usize = 1 << 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffSummary {
    /// Bytes that differ, counting a longer side's tail.
    pub bytes: usize,
    /// Separate runs of differing bytes.
    pub places: usize,
    /// Rows of [`ROW`] bytes holding a difference, ascending, at most
    /// [`MAX_MARKED_ROWS`].
    pub rows: Vec<usize>,
    /// `true` when more rows differ than `rows` holds.
    pub rows_truncated: bool,
}

pub fn summarise(left: &[u8], right: &[u8]) -> DiffSummary {
    let mut summary = DiffSummary::default();
    let longest = left.len().max(right.len());
    let common = left.len().min(right.len());
    let mut in_run = false;
    let mut at = 0;
    while at < longest {
        // Whole equal rows are skipped without looking at each byte.
        if at.is_multiple_of(ROW) && at + ROW <= common && left[at..at + ROW] == right[at..at + ROW]
        {
            in_run = false;
            at += ROW;
            continue;
        }
        let differs = left.get(at) != right.get(at);
        at += 1;
        if !differs {
            in_run = false;
            continue;
        }
        summary.bytes += 1;
        if !in_run {
            summary.places += 1;
            in_run = true;
        }
        let row = (at - 1) / ROW;
        if summary.rows.last() != Some(&row) {
            if summary.rows.len() < MAX_MARKED_ROWS {
                summary.rows.push(row);
            } else {
                summary.rows_truncated = true;
            }
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_editor::diff;

    #[test]
    fn agrees_with_the_save_editors_ranges() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..200 {
            let left: Vec<u8> = (0..next() % 300).map(|_| (next() % 3) as u8).collect();
            let right: Vec<u8> = (0..next() % 300).map(|_| (next() % 3) as u8).collect();
            let ranges = diff::ranges(&left, &right);
            let summary = summarise(&left, &right);
            assert_eq!(summary.bytes, ranges.iter().map(|r| r.len()).sum::<usize>());
            assert_eq!(summary.places, ranges.len());
            assert_eq!(summary.rows, diff::rows(&ranges));
            assert!(!summary.rows_truncated);
        }
    }

    #[test]
    fn marked_rows_are_capped_but_counts_stay_exact() {
        let len = (MAX_MARKED_ROWS + 10) * ROW;
        let left = vec![0u8; len];
        let right: Vec<u8> = (0..len).map(|at| (at % 2) as u8).collect();
        let summary = summarise(&left, &right);
        assert_eq!(summary.bytes, len / 2);
        assert_eq!(summary.places, len / 2);
        assert_eq!(summary.rows.len(), MAX_MARKED_ROWS);
        assert!(summary.rows_truncated);
    }
}
