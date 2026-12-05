//! Reading a kept file's bytes for viewing (e.g. a hex view): only the exact
//! bytes the snapshot recorded, never through a link, never more than the
//! caller allows, and checked against the manifest before they are returned.

use super::{SaveSnapshot, safe_join};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadArtifactError {
    /// The snapshot has no file at that index.
    NoSuchFile,
    /// Larger than the caller's limit; nothing is returned, never a part.
    TooLarge {
        size_bytes: u64,
        max_bytes: u64,
    },
    /// The kept file is not exactly what the snapshot recorded.
    NotVerified(String),
    Io(String),
}

impl std::fmt::Display for ReadArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSuchFile => write!(f, "the snapshot has no such file"),
            Self::TooLarge {
                size_bytes,
                max_bytes,
            } => write!(
                f,
                "the file is {size_bytes} bytes, more than the {max_bytes} bytes that can be shown"
            ),
            Self::NotVerified(why) => write!(f, "the kept file could not be verified: {why}"),
            Self::Io(why) => write!(f, "the kept file could not be read: {why}"),
        }
    }
}

/// The bytes of file `index` in `snapshot`, verified against its manifest.
pub fn read_artifact(
    snapshot: &SaveSnapshot,
    index: usize,
    max_bytes: u64,
) -> Result<Vec<u8>, ReadArtifactError> {
    let artifact = snapshot
        .manifest
        .artifacts
        .get(index)
        .ok_or(ReadArtifactError::NoSuchFile)?;
    let too_large = |size_bytes| ReadArtifactError::TooLarge {
        size_bytes,
        max_bytes,
    };
    if artifact.size_bytes > max_bytes {
        return Err(too_large(artifact.size_bytes));
    }
    let path = safe_join(
        &snapshot.storage_path.join("files"),
        &artifact.relative_path,
    )
    .map_err(|e| ReadArtifactError::NotVerified(e.to_string()))?;
    let io = |e: std::io::Error| ReadArtifactError::Io(format!("{}: {e}", path.display()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() {
        return Err(ReadArtifactError::NotVerified("not a plain file".into()));
    }
    if metadata.len() > max_bytes {
        return Err(too_large(metadata.len()));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large(bytes.len() as u64));
    }
    let sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if bytes.len() as u64 != artifact.size_bytes || !sha.eq_ignore_ascii_case(&artifact.sha256) {
        return Err(ReadArtifactError::NotVerified(
            "its bytes differ from the snapshot's record".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_snapshots::{
        EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest,
        create_snapshot,
    };
    use std::fs;

    fn kept(dir: &std::path::Path, bytes: &[u8]) -> SaveSnapshot {
        let save = dir.join("game.srm");
        fs::write(&save, bytes).unwrap();
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: save,
                emulator: Some("RetroArch".into()),
                profile: None,
                artifact_type: SaveArtifactType::Sram,
                provenance: SaveProvenance::EmulatorProfile,
            },
            game_identity: Some("g".into()),
            platform: None,
            storage_root: dir.join("snapshots"),
            available_space_bytes: None,
            snapshot_id: Some("s".into()),
            now_unix_seconds: Some(1),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    }

    #[test]
    fn only_the_recorded_bytes_within_the_limit_are_returned() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = kept(dir.path(), b"battery save");
        assert_eq!(read_artifact(&snapshot, 0, 64).unwrap(), b"battery save");
        assert_eq!(
            read_artifact(&snapshot, 0, 4),
            Err(ReadArtifactError::TooLarge {
                size_bytes: 12,
                max_bytes: 4
            })
        );
        assert_eq!(
            read_artifact(&snapshot, 1, 64),
            Err(ReadArtifactError::NoSuchFile)
        );
        let kept_file = snapshot
            .storage_path
            .join("files")
            .join(&snapshot.manifest.artifacts[0].relative_path);
        // Changed after it was kept: refused, not shown.
        fs::write(&kept_file, b"battery savX").unwrap();
        assert!(matches!(
            read_artifact(&snapshot, 0, 64),
            Err(ReadArtifactError::NotVerified(_))
        ));
        // Replaced by a link to the right bytes: never followed.
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, b"battery save").unwrap();
        fs::remove_file(&kept_file).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &kept_file).unwrap();
        assert!(read_artifact(&snapshot, 0, 64).is_err());
    }
}
