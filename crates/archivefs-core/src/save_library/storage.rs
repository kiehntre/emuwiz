//! Where a game file is kept, from the kernel's mount table and never from
//! its name. Classifying a path never touches remote storage: the walk stops
//! at the first remote or unrecognised mount, so nothing is read, mounted or
//! waited for.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

const MAX_LINKS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Storage {
    /// On a filesystem of this machine's own disks, and there now.
    Local,
    /// Cannot be told, or not there now (for example not mounted).
    Unknown,
    /// Network, or a FUSE mount such as Ratarmount or rclone.
    Remote,
}

impl Storage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Unknown => "Unknown storage",
            Self::Remote => "Ratarmount / remote-backed",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Local => "This file is on one of this computer's own disks.",
            Self::Unknown => {
                "EmuWiz cannot tell where this file is kept, or it is not there now (its storage may not be connected)."
            }
            Self::Remote => {
                "This file is on network storage or a mounted archive. Checking it reads that storage, which can be slow or unavailable."
            }
        }
    }
}

/// A path's storage and, unless local, the one mount it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub storage: Storage,
    /// Set while the path is on a mount that is not local. The kernel does
    /// not give a later mount of the same folder the same id while this one
    /// lives.
    pub mount_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    id: u64,
    parent: u64,
    point: PathBuf,
    storage: Storage,
}

/// The mount table as it was when read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mounts {
    mounts: Vec<Mount>,
}

impl Mounts {
    /// An unreadable table knows no mounts: everything is then unknown.
    pub fn live() -> Self {
        fs::read("/proc/self/mountinfo")
            .map(|table| Self::parse(&table))
            .unwrap_or_default()
    }

    pub fn parse(table: &[u8]) -> Self {
        let mounts = table
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let mut fields = line.split(|byte| *byte == b' ');
                let id = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
                let parent = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
                let point = crate::mountinfo_path_for_diagnostics(fields.nth(2)?)?;
                let mut rest = fields.skip_while(|field| *field != b"-").skip(1);
                let kind = std::str::from_utf8(rest.next()?).ok()?;
                let source = std::str::from_utf8(rest.next().unwrap_or_default()).unwrap_or("");
                Some(Mount {
                    id,
                    parent,
                    point,
                    storage: classify(kind, source),
                })
            })
            .collect();
        Self { mounts }
    }

    /// The mount `path` is on by its spelling: down from the root, each mount
    /// on the one below it, so a mount hidden by a later one does not count.
    fn on(&self, path: &Path) -> Option<&Mount> {
        let known = |id: u64| self.mounts.iter().any(|mount| mount.id == id);
        let mut mount = self.mounts.iter().find(|mount| {
            mount.point == Path::new("/") && (mount.parent == mount.id || !known(mount.parent))
        })?;
        let mut at = PathBuf::new();
        for part in path.components() {
            at.push(part);
            while let Some(above) = self
                .mounts
                .iter()
                .find(|other| other.parent == mount.id && other.id != mount.id && other.point == at)
            {
                mount = above;
            }
        }
        Some(mount)
    }

    /// Follows `path` one name at a time, looking only at names that are
    /// themselves on local storage.
    pub fn place(&self, path: &Path) -> Place {
        let unknown = Place {
            storage: Storage::Unknown,
            mount_id: None,
        };
        if !path.is_absolute() {
            return unknown;
        }
        let mut at = PathBuf::from("/");
        let mut left: Vec<OsString> = names(path);
        let mut links = 0;
        loop {
            match self.on(&at) {
                None => return unknown,
                Some(mount) if mount.storage != Storage::Local => {
                    return Place {
                        storage: mount.storage,
                        mount_id: Some(mount.id),
                    };
                }
                Some(_) => {}
            }
            let Some(name) = left.pop() else { break };
            if name == ".." {
                at.pop();
                continue;
            }
            let next = at.join(&name);
            // A mount on this very folder decides before it is looked at.
            if self
                .on(&next)
                .is_some_and(|mount| mount.storage != Storage::Local)
            {
                at = next;
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&next) else {
                return unknown;
            };
            if meta.file_type().is_symlink() {
                links += 1;
                let Ok(target) = fs::read_link(&next) else {
                    return unknown;
                };
                if links > MAX_LINKS {
                    return unknown;
                }
                if target.is_absolute() {
                    at = PathBuf::from("/");
                }
                left.extend(names(&target));
                continue;
            }
            at = next;
        }
        Place {
            storage: Storage::Local,
            mount_id: None,
        }
    }
}

/// Names of `path`, last first, so the next one is popped off the end.
fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

fn classify(kind: &str, source: &str) -> Storage {
    match kind {
        "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "f2fs" | "zfs" | "bcachefs" | "jfs"
        | "reiserfs" | "vfat" | "exfat" | "ntfs" | "ntfs3" | "fuseblk" | "hfsplus" | "iso9660"
        | "udf" | "tmpfs" | "overlay" => Storage::Local,
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "coda" | "ncpfs"
        | "glusterfs" | "lustre" | "autofs" => Storage::Remote,
        // What Ratarmount's FUSE library mounts as.
        "fuse" if source == "FuseMount" || source == "ratarmount" => Storage::Remote,
        "fuse.ratarmount" | "fuse.rclone" | "fuse.sshfs" | "fuse.s3fs" | "fuse.davfs"
        | "fuse.glusterfs" | "fuse.decypharr" | "fuse.altmount" | "fuse.archivemount"
        | "fuse.fuse-zip" | "fuse.gvfsd-fuse" => Storage::Remote,
        // Including mergerfs, whose branches can be either.
        _ => Storage::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn line(id: u64, parent: u64, point: &Path, kind: &str, source: &str) -> String {
        let point = point.to_str().unwrap().replace(' ', "\\040");
        format!("{id} {parent} 0:{id} / {point} rw,relatime shared:1 - {kind} {source} rw\n")
    }

    #[test]
    fn the_mount_decides_not_the_name_and_remote_paths_are_never_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        // A folder merely called ratarmount, and one a mount really covers.
        fs::create_dir_all(root.join("ratarmount")).unwrap();
        fs::write(root.join("ratarmount/a.chd"), b"x").unwrap();
        fs::create_dir_all(root.join("plain name")).unwrap();
        symlink(root.join("plain name/x.chd"), root.join("link.chd")).unwrap();
        symlink("loop2", root.join("loop")).unwrap();
        symlink("loop", root.join("loop2")).unwrap();
        let mut table = line(1, 1, Path::new("/"), "ext4", "/dev/a");
        table += &line(2, 1, &root.join("plain name"), "fuse", "FuseMount");
        table += &line(3, 1, &root.join("merged"), "fuse.mergerfs", "mergerfs");
        table += &line(4, 1, &root.join("odd"), "fuse", "something");
        let mounts = Mounts::parse(table.as_bytes());
        let of = |name: &str| mounts.place(&root.join(name));
        assert_eq!(of("ratarmount/a.chd").storage, Storage::Local);
        // Never looked at: there is no such file under it.
        assert_eq!(
            of("plain name/x.chd"),
            Place {
                storage: Storage::Remote,
                mount_id: Some(2)
            }
        );
        assert_eq!(of("link.chd").storage, Storage::Remote);
        assert_eq!(
            of("ratarmount/../plain name/x.chd").storage,
            Storage::Remote
        );
        assert_eq!(of("merged/a.chd").storage, Storage::Unknown);
        assert_eq!(of("odd/a.chd").storage, Storage::Unknown);
        assert_eq!(of("loop").storage, Storage::Unknown);
        // Not there, as when its mount is gone.
        assert_eq!(of("ratarmount/gone.chd").storage, Storage::Unknown);
        assert_eq!(
            mounts.place(Path::new("relative.chd")).storage,
            Storage::Unknown
        );
        // Without the mount, the same path is an ordinary absent file.
        let unmounted = Mounts::parse(line(1, 1, Path::new("/"), "ext4", "/dev/a").as_bytes());
        assert_eq!(
            unmounted.place(&root.join("plain name/x.chd")).storage,
            Storage::Unknown
        );
        assert_eq!(
            Mounts::default()
                .place(&root.join("ratarmount/a.chd"))
                .storage,
            Storage::Unknown
        );
        // The mount on top counts.
        let stacked = table.clone() + &line(9, 2, &root.join("plain name"), "ext4", "/dev/b");
        fs::write(root.join("plain name/x.chd"), b"x").unwrap();
        assert_eq!(
            Mounts::parse(stacked.as_bytes())
                .place(&root.join("plain name/x.chd"))
                .storage,
            Storage::Local
        );
        // A mount over a parent folder hides the mounts below it.
        fs::create_dir_all(root.join("plain name")).unwrap();
        let hidden = table + &line(8, 1, &root, "ext4", "/dev/c");
        assert_eq!(
            Mounts::parse(hidden.as_bytes())
                .place(&root.join("plain name/x.chd"))
                .storage,
            Storage::Local
        );
    }
}
