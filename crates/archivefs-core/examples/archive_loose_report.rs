//! Read-only report: compares listed zips with listed loose files.
//!
//! `archive_loose_report <pairs.tsv> <results.tsv>`. Each input line is
//! zip, size, mtime, loose file, size, mtime. The results file must not exist.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use archivefs_core::dat::archive::ArchiveRunBudget;
use archivefs_core::dat::archive::limits::{ArchiveLimits, MAX_ARCHIVE_RUN_LOGICAL_BYTES};
use archivefs_core::repair::StorageMap;
use archivefs_core::repair::archive_loose_duplicate::{
    ArchiveLooseOutcome, ArchiveLoosePair, ListedFile, NameAgreement, compare_archive_with_loose,
    potential_bytes,
};

fn listed(fields: &[&str]) -> ListedFile {
    ListedFile {
        path: PathBuf::from(fields[0]),
        size_bytes: fields[1].parse().expect("size"),
        modified_unix_seconds: fields[2].parse().expect("mtime"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert_eq!(args.len(), 3, "usage: <pairs.tsv> <results.tsv>");
    let pairs: Vec<ArchiveLoosePair> = std::fs::read_to_string(&args[1])
        .expect("pairs")
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 6, "bad line: {line}");
            ArchiveLoosePair {
                archive: listed(&fields[..3]),
                loose: listed(&fields[3..]),
            }
        })
        .collect();
    let mut out = std::fs::File::create_new(&args[2]).expect("results file must be new");
    writeln!(
        out,
        "outcome\tnames\tzip\tloose\tmember\tsha256_or_reason\tcontent_bytes\tzip_allocated\tloose_allocated"
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let mut budget = ArchiveRunBudget::new(MAX_ARCHIVE_RUN_LOGICAL_BYTES);
    let started = Instant::now();
    let mut results = Vec::new();
    for pair in &pairs {
        // A fresh mount table for every pair, immediately before reading it.
        let map = StorageMap::load();
        let result =
            compare_archive_with_loose(&map, pair, ArchiveLimits::default(), &cancel, &mut budget);
        let (outcome, detail, bytes) = match &result.outcome {
            ArchiveLooseOutcome::SameContents { sha256, size_bytes } => {
                ("same".to_string(), sha256.clone(), *size_bytes)
            }
            ArchiveLooseOutcome::Differs {
                archive_sha256,
                archive_bytes,
                loose_sha256,
                loose_bytes,
            } => (
                "differs".to_string(),
                format!("zip {archive_bytes} {archive_sha256}; loose {loose_bytes} {loose_sha256}"),
                *archive_bytes,
            ),
            ArchiveLooseOutcome::Unresolved { kind, reason } => {
                (format!("unresolved:{kind:?}"), reason.clone(), 0)
            }
        };
        let allocated = result
            .storage
            .as_ref()
            .map_or((0, 0), |(a, b)| (a.allocated_bytes, b.allocated_bytes));
        writeln!(
            out,
            "{outcome}\t{:?}\t{}\t{}\t{}\t{detail}\t{bytes}\t{}\t{}",
            result.names,
            pair.archive.path.display(),
            pair.loose.path.display(),
            result.member.as_deref().unwrap_or(""),
            allocated.0,
            allocated.1
        )
        .unwrap();
        results.push(result);
    }
    let elapsed = started.elapsed();
    out.sync_all().unwrap();
    let same = |names| {
        results
            .iter()
            .filter(|result| {
                result.names == names
                    && matches!(result.outcome, ArchiveLooseOutcome::SameContents { .. })
            })
            .count()
    };
    println!("pairs {}", results.len());
    println!("same, same name {}", same(NameAgreement::SameName));
    println!(
        "same, different labels (kept apart) {}",
        same(NameAgreement::DifferentLabels)
    );
    println!(
        "same, different title (kept apart) {}",
        same(NameAgreement::DifferentTitle)
    );
    println!(
        "differs {}",
        results
            .iter()
            .filter(|result| matches!(result.outcome, ArchiveLooseOutcome::Differs { .. }))
            .count()
    );
    println!(
        "unresolved {}",
        results
            .iter()
            .filter(|result| matches!(result.outcome, ArchiveLooseOutcome::Unresolved { .. }))
            .count()
    );
    println!(
        "same name, but a disc part or another type (not counted) {}",
        results
            .iter()
            .filter(|result| {
                result.names == NameAgreement::SameName
                    && matches!(result.outcome, ArchiveLooseOutcome::SameContents { .. })
                    && !result.is_potentially_redundant()
            })
            .count()
    );
    let (zips, loose) = potential_bytes(&results);
    println!(
        "potential, zips only: {zips} bytes; loose files only: {loose} bytes (one or the other, never both)"
    );
    println!("elapsed seconds {:.1}", elapsed.as_secs_f64());
}
