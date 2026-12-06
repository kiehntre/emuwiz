use super::*;
use crate::dat::rename_apply::writer_gate::tests::{add_process, fake_table};
use std::os::unix::fs::symlink;

const PEER: u32 = 4_810_002;
const HOST_ROOT: &str = "22 1 252:0 / / rw,relatime - ext4 /dev/mapper/vg-lv rw\n";

/// A process table with this process (unjailed) and one jailed EmuWiz, as
/// measured from a real `bwrap --ro-bind / / --bind S S --bind S/tmp /tmp
/// --unshare-pid` test instance (2026-12-05).
struct Fixture {
    table: tempfile::TempDir,
    ours: tempfile::TempDir,
    scratch: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let f = Self {
            table: fake_table("emuwiz", PEER, "82"),
            ours: tempfile::tempdir().unwrap(),
            scratch: PathBuf::from("/scratch/accept/run1"),
        };
        for tail in [".config/emuwiz", ".local/share/emuwiz/rename-transactions"] {
            std::fs::create_dir_all(f.ours.path().join(tail)).unwrap();
        }
        let own = std::process::id();
        add_process(f.table.path(), "emuwiz-cli", own, "83");
        for (pid, namespace) in [(own, "mnt:[4026531841]"), (PEER, "mnt:[4026539999]")] {
            let process = f.table.path().join(pid.to_string());
            std::fs::create_dir(process.join("ns")).unwrap();
            symlink(namespace, process.join("ns/mnt")).unwrap();
            symlink("/", process.join("root")).unwrap();
        }
        std::fs::write(f.own().join("mountinfo"), HOST_ROOT).unwrap();
        std::fs::create_dir(f.peer().join("fd")).unwrap();
        symlink(&f.scratch, f.peer().join("cwd")).unwrap();
        for (number, target) in [
            ("0", "/dev/null".to_string()),
            ("3", "pipe:[81234]".to_string()),
            ("4", "/memfd:wayland-cursor (deleted)".to_string()),
            (
                "5",
                format!("{}/emuwiz-data/undo-seals.sqlite3", f.scratch.display()),
            ),
        ] {
            symlink(target, f.peer().join("fd").join(number)).unwrap();
        }
        f.status("0000000000000000", "1");
        f.mounts(&f.jail(""));
        f
    }

    fn own(&self) -> PathBuf {
        self.table.path().join(std::process::id().to_string())
    }

    fn peer(&self) -> PathBuf {
        self.table.path().join(PEER.to_string())
    }

    fn status(&self, capabilities: &str, no_new_privileges: &str) {
        std::fs::write(
            self.peer().join("status"),
            format!(
                "Name:\temuwiz\nCapInh:\t0000000000000000\nCapPrm:\t{capabilities}\n\
                 CapEff:\t{capabilities}\nCapBnd:\t000001ffffffffff\n\
                 CapAmb:\t0000000000000000\nNoNewPrivs:\t{no_new_privileges}\n"
            ),
        )
        .unwrap();
    }

    fn mounts(&self, table: &str) {
        std::fs::write(self.peer().join("mountinfo"), table).unwrap();
    }

    /// The jail's mount table, with `extra` lines added.
    fn jail(&self, extra: &str) -> String {
        let s = self.scratch.display();
        format!(
            "900 899 252:0 / / ro,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             901 900 0:49 / /run/user/1000 ro,nosuid,nodev,relatime - tmpfs tmpfs rw,uid=1000\n\
             902 900 8:49 / /mnt/usbdrive ro,nosuid,nodev,relatime - ext4 /dev/sdd1 rw\n\
             903 900 252:0 {s} {s} rw,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             904 900 252:0 {s}/tmp /tmp rw,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             905 900 0:396 / /dev rw,nosuid,nodev - tmpfs tmpfs rw,mode=755\n\
             906 900 252:0 /mnt/remote /mnt/remote rw,relatime - ext4 /dev/mapper/vg-lv rw\n\
             907 900 8:33 /decypharr-mnt /mnt/decypharr rw,relatime - ext4 /dev/sdc1 rw\n\
             908 900 0:77 / /var/lib/docker/overlay2/abc/merged rw,relatime - overlay overlay \
             rw,lowerdir=/var/lib/docker/overlay2/l/A:/var/lib/docker/overlay2/l/B,\
             upperdir=/var/lib/docker/overlay2/abc/diff,workdir=/var/lib/docker/overlay2/abc/work\n\
             {extra}"
        )
    }

    fn data(&self) -> PathBuf {
        self.ours
            .path()
            .canonicalize()
            .unwrap()
            .join(".local/share/emuwiz")
    }

    fn confined_with(&self, working: &[PathBuf], between: impl FnOnce()) -> bool {
        let environment: Environment = vec![("HOME".into(), self.ours.path().into())];
        Inspector {
            table: self.table.path(),
            own_pid: std::process::id(),
            environment: &environment,
            working,
            // The fake host table has one mount.
            mount_of: &|_| Some(22),
        }
        .confined(PEER, between)
        .is_some()
    }

    fn confined(&self) -> bool {
        self.confined_with(&[], || {})
    }

    fn rw_bind(&self, of: &Path) -> String {
        format!(
            "950 900 252:0 {0} {0} rw,relatime - ext4 /dev/mapper/vg-lv rw\n",
            of.display()
        )
    }
}

#[test]
fn a_jail_that_cannot_write_here_does_not_close_the_gate() {
    // Read-only real filesystem, its own writable scratch and /tmp, writable
    // mounts of other filesystems and of unrelated folders of this one, a
    // memfd and a pipe among its descriptors.
    let f = Fixture::new();
    assert!(f.confined());
    // Whatever the inspector is (here a CLI), and with a journal folder and a
    // game folder of the work in hand outside the profile.
    let games = f.ours.path().canonicalize().unwrap().join("games");
    let journals = f.ours.path().canonicalize().unwrap().join("journals");
    std::fs::create_dir_all(&games).unwrap();
    assert!(f.confined_with(&[games, journals], || {}));
}

#[test]
fn a_writable_mount_of_anything_of_ours_closes_the_gate() {
    let f = Fixture::new();
    let data = f.data();
    let home = f.ours.path().canonicalize().unwrap();
    for (what, of) in [
        ("the data folder", data.clone()),
        ("a folder inside it", data.join("rename-transactions")),
        ("a parent of it", home.clone()),
        ("the settings folder", home.join(".config/emuwiz")),
        ("the whole filesystem", PathBuf::from("/")),
    ] {
        f.mounts(&f.jail(&f.rw_bind(&of)));
        assert!(!f.confined(), "{what}");
    }
    // The same folder shown somewhere else in the jail is still that folder.
    f.mounts(&f.jail(&format!(
        "950 900 252:0 {} /elsewhere rw,relatime - ext4 /dev/mapper/vg-lv rw\n",
        data.display()
    )));
    assert!(!f.confined());
    // The real filesystem writable at its root (no jail at all).
    f.mounts(HOST_ROOT);
    assert!(!f.confined());
    // A layered filesystem that writes into our data folder.
    f.mounts(&f.jail(&format!(
        "951 900 0:78 / /merged rw,relatime - overlay overlay rw,lowerdir=/usr,upperdir={0}/up,workdir={0}/work\n",
        data.display()
    )));
    assert!(!f.confined());
    // Read-only, the same mounts are harmless.
    f.mounts(&f.jail(&format!(
        "950 900 252:0 {0} {0} ro,relatime - ext4 /dev/mapper/vg-lv rw\n",
        data.display()
    )));
    assert!(f.confined());
}

#[test]
fn a_writable_mount_of_the_journal_or_game_folder_in_hand_closes_the_gate() {
    let f = Fixture::new();
    let home = f.ours.path().canonicalize().unwrap();
    let (games, journals) = (home.join("games"), home.join("journals"));
    std::fs::create_dir_all(&games).unwrap();
    for exposed in [&games, &journals] {
        f.mounts(&f.jail(&f.rw_bind(exposed)));
        // Not a place of the profile: only the work in hand makes it ours.
        assert!(f.confined());
        assert!(!f.confined_with(&[games.clone(), journals.clone()], || {}));
    }
    // A game inside the jail's own scratch folder is writable by the jail.
    let inside = f.scratch.join("games");
    assert!(!f.confined_with(&[inside], || {}));
}

#[test]
fn an_open_file_or_working_folder_of_ours_closes_the_gate() {
    let f = Fixture::new();
    let journal = f.data().join("rename-transactions/1-0.json");
    symlink(&journal, f.peer().join("fd/9")).unwrap();
    assert!(!f.confined());
    std::fs::remove_file(f.peer().join("fd/9")).unwrap();
    symlink(
        format!("{} (deleted)", journal.display()),
        f.peer().join("fd/9"),
    )
    .unwrap();
    assert!(!f.confined(), "a deleted file of ours still held open");
    std::fs::remove_file(f.peer().join("fd/9")).unwrap();
    assert!(f.confined());
    std::fs::remove_file(f.peer().join("cwd")).unwrap();
    symlink(f.data(), f.peer().join("cwd")).unwrap();
    assert!(!f.confined());
}

#[test]
fn the_same_namespace_another_root_or_any_power_to_remount_closes_the_gate() {
    let f = Fixture::new();
    // Rules another process cannot see (Landlock): same mount namespace.
    std::fs::remove_file(f.peer().join("ns/mnt")).unwrap();
    symlink("mnt:[4026531841]", f.peer().join("ns/mnt")).unwrap();
    assert!(!f.confined());
    std::fs::remove_file(f.peer().join("ns/mnt")).unwrap();
    symlink("mnt:[4026539999]", f.peer().join("ns/mnt")).unwrap();
    assert!(f.confined());
    // Another root: paths would not mean the same files.
    std::fs::remove_file(f.peer().join("root")).unwrap();
    symlink(f.ours.path(), f.peer().join("root")).unwrap();
    assert!(!f.confined());
    std::fs::remove_file(f.peer().join("root")).unwrap();
    symlink("/", f.peer().join("root")).unwrap();
    // It could make a read-only mount writable again.
    f.status("0000000000200000", "1");
    assert!(!f.confined());
    f.status("0000000000000000", "0");
    assert!(!f.confined());
    f.status("0000000000000000", "1");
    assert!(f.confined());
}

#[test]
fn unreadable_or_unparsable_evidence_closes_the_gate() {
    let f = Fixture::new();
    let good = f.jail("");
    for bad in [
        String::new(),
        "not a mount table\n".to_string(),
        format!("{good}960 900 252:0 / /x relatime - ext4 /dev/x rw\n"),
        format!("{good}961 900 252:0 relative /x rw - ext4 /dev/x rw\n"),
        format!("{good}962 900 252:0 / /x rw\n"),
    ] {
        f.mounts(&bad);
        assert!(!f.confined(), "{bad:?}");
    }
    f.mounts(&good);
    for missing in ["mountinfo", "status", "cwd", "ns/mnt", "root"] {
        let path = f.peer().join(missing);
        let kept = f.table.path().join("kept");
        std::fs::rename(&path, &kept).unwrap();
        assert!(!f.confined(), "{missing}");
        std::fs::rename(&kept, &path).unwrap();
    }
    assert!(f.confined());
    std::fs::rename(f.peer().join("fd"), f.table.path().join("kept")).unwrap();
    assert!(!f.confined(), "descriptors");
    std::fs::rename(f.table.path().join("kept"), f.peer().join("fd")).unwrap();
    // This process's own table unreadable.
    std::fs::remove_file(f.own().join("mountinfo")).unwrap();
    assert!(!f.confined());
}

#[test]
fn evidence_that_changes_while_it_is_read_closes_the_gate() {
    let f = Fixture::new();
    let data = f.data();
    assert!(!f.confined_with(&[], || f.mounts(&f.jail(&f.rw_bind(&data)))));
    f.mounts(&f.jail(""));
    assert!(!f.confined_with(&[], || {
        symlink("/somewhere/new", f.peer().join("fd/11")).unwrap()
    }));
    std::fs::remove_file(f.peer().join("fd/11")).unwrap();
    // Another process took the PID.
    assert!(!f.confined_with(&[], || {
        // The same PID with another start time is another process.
        let stat = f.peer().join("stat");
        let text = std::fs::read_to_string(&stat).unwrap();
        assert!(text.contains(" 82 "));
        std::fs::write(&stat, text.replace(" 82 ", " 999 ")).unwrap();
    }));
}

#[test]
fn namespace_handles_in_the_mount_tables_do_not_close_the_gate() {
    // A host running Docker keeps each container's network namespace open
    // by a bind mount whose root is `net:[…]`, not a path (measured on
    // Saltbox 2026-12-06: 37 such lines). Before, one such line made this
    // process's own table unknown and the gate closed for every jail.
    let f = Fixture::new();
    let handles = "81 30 0:4 net:[4026533422] /run/docker/netns/6c90999b8ef4 rw - nsfs nsfs rw\n\
                   82 30 0:4 net:[4026533747] /run/docker/netns/760a589f09c9 rw - nsfs nsfs rw\n";
    std::fs::write(f.own().join("mountinfo"), format!("{HOST_ROOT}{handles}")).unwrap();
    f.mounts(&f.jail(handles));
    assert!(f.confined());

    // Any other root that is not a path still makes the table unknown.
    for odd in [
        "83 30 0:4 net:[4026533422] /run/x rw - proc proc rw\n",
        "83 30 0:4 net:[12a] /run/x rw - nsfs nsfs rw\n",
        "83 30 0:4 relative/root /run/x rw - nsfs nsfs rw\n",
    ] {
        f.mounts(&f.jail(odd));
        assert!(!f.confined(), "{odd}");
    }
}
