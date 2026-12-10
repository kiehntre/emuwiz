//! Starting a Flatpak emulator so that it cannot reach the player's own
//! profile, whatever the emulator does with its environment.
//!
//! The method, all of it together (measured 2026-12-04 on RPCS3, PCSX2 and
//! xemu; owner rule of the same day):
//!
//! 1. `HOME` of the `flatpak` process is the session's scratch home (the
//!    session sets it). Flatpak then maps the application's own data
//!    folder to `<scratch home>/.var/app/<id>`; the player's
//!    `~/.var/app/<id>` does not exist inside the sandbox.
//! 2. `FLATPAK_USER_DIR` names the player's real installation, since a
//!    `--user` application could not be found from the scratch home.
//! 3. The host and home filesystems are taken away
//!    (`--nofilesystem=host:reset`, `--nofilesystem=home`).
//! 4. Only what the session needs is granted: paths read-write inside
//!    scratch, and named files or folders read-only.
//! 5. Before the game boots, a [`Preflight`] runs a shell in the very same
//!    sandbox and proves it: the application data folder is in scratch,
//!    scratch can be written, and nothing in `absent` (the player's
//!    profile, original saves) exists or can be written. The session does
//!    not start the emulator unless that proof succeeds.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{LaunchPlan, Preflight};

/// What the sandbox may see of the machine's devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Devices {
    /// The application's own permissions (normal play: the controller).
    AsInstalled,
    /// Graphics only: no input devices at all.
    GraphicsOnly,
    /// None.
    Hidden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatpakApp {
    /// The `flatpak` program.
    pub flatpak: PathBuf,
    /// The player's real installation, e.g. `~/.local/share/flatpak`.
    pub user_dir: PathBuf,
    /// The application is in the system-wide installation, not `user_dir`.
    pub system: bool,
    /// For example `net.pcsx2.PCSX2`.
    pub app_id: String,
    /// The exact tested deployment, when the emulator pins one.
    pub commit: Option<String>,
    /// Granted read-write. Each must be inside the session's scratch.
    pub read_write: Vec<PathBuf>,
    /// Granted read-only: the game, and originals a session reads through
    /// an overlay.
    pub read_only: Vec<PathBuf>,
    pub devices: Devices,
    /// The player's own profile folders and saves: the proof step requires
    /// each to be absent from the sandbox or not writable there.
    pub must_not_write: Vec<PathBuf>,
    /// `NAME=value` set inside the sandbox.
    pub inside_environment: Vec<(String, PathBuf)>,
    /// Further `flatpak run` options (tests: software rendering).
    pub extra_options: Vec<OsString>,
}

fn plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// A path as a single-quoted shell word.
fn quoted(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not text", path.display()))?;
    if text.contains(['\'', '\n', '\0']) {
        return Err(format!("{} cannot be checked safely", path.display()));
    }
    Ok(format!("'{text}'"))
}

impl FlatpakApp {
    /// Where Flatpak maps the application's own data folder.
    pub fn app_data(&self, scratch: &Path) -> PathBuf {
        scratch
            .join("home")
            .join(".var")
            .join("app")
            .join(&self.app_id)
    }

    fn options(&self, scratch: &Path) -> Result<Vec<OsString>, String> {
        if !plain(&self.app_id) || !self.app_id.contains('.') {
            return Err("the Flatpak application id is not a plain id".into());
        }
        if let Some(commit) = &self.commit
            && (commit.len() != 64 || !commit.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("the tested deployment is not a commit id".into());
        }
        let installation = if self.system { "--system" } else { "--user" };
        let mut options: Vec<OsString> = vec!["run".into(), installation.into()];
        if let Some(commit) = &self.commit {
            options.push(format!("--commit={commit}").into());
        }
        options.extend([
            OsString::from("--nofilesystem=host:reset"),
            "--nofilesystem=home".into(),
            "--die-with-parent".into(),
            "--unshare=network".into(),
            "--nosocket=session-bus".into(),
        ]);
        let grant = |path: &Path, mode: &str| {
            let mut option = OsString::from("--filesystem=");
            option.push(path);
            option.push(mode);
            option
        };
        for path in &self.read_write {
            if !(path == scratch || path.starts_with(scratch))
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(format!(
                    "{} is outside the session folder and cannot be granted for writing",
                    path.display()
                ));
            }
            options.push(grant(path, ""));
        }
        for path in &self.read_only {
            if !path.is_absolute() {
                return Err(format!("{} is not an absolute path", path.display()));
            }
            options.push(grant(path, ":ro"));
        }
        match self.devices {
            Devices::AsInstalled => {}
            Devices::GraphicsOnly => {
                options.extend(["--nodevice=all".into(), "--device=dri".into()]);
            }
            Devices::Hidden => options.push("--nodevice=all".into()),
        }
        for (name, value) in &self.inside_environment {
            if !plain(name) {
                return Err(format!("{name:?} is not a plain variable name"));
            }
            let mut option = OsString::from(format!("--env={name}="));
            option.push(value);
            options.push(option);
        }
        options.extend(self.extra_options.iter().cloned());
        Ok(options)
    }

    /// The proof of point 5, as a shell script run inside the sandbox. It
    /// prints [`PROVEN`] and nothing else when everything holds.
    fn proof_script(&self, scratch: &Path) -> Result<String, String> {
        let mut script = String::from("set -eu\n");
        // The application data folder Flatpak mapped must be the scratch one.
        script.push_str(&format!(
            "case \"$XDG_CONFIG_HOME\" in {}/*) ;; *) echo not-scratch; exit 1;; esac\n",
            quoted(&self.app_data(scratch))?
        ));
        script.push_str(
            "t=\"$XDG_CONFIG_HOME/.emuwiz-proof\"; : > \"$t\"; test -f \"$t\"; rm -f \"$t\"\n",
        );
        for path in &self.read_write {
            let q = quoted(path)?;
            script.push_str(&format!("test -d {q} && test -w {q}\n"));
        }
        for path in self.read_only.iter().chain(&self.must_not_write) {
            let q = quoted(path)?;
            script.push_str(&format!(
                "if test -e {q} && test -w {q}; then echo writable; exit 1; fi\n"
            ));
        }
        // With devices withheld, no input device may be reachable (a test
        // session must never see the player's live controller).
        if self.devices != Devices::AsInstalled {
            script.push_str(
                "if test -e /dev/input || test -e /dev/uinput; then echo input; exit 1; fi\n",
            );
        }
        script.push_str(&format!("printf %s {PROVEN}\n"));
        Ok(script)
    }

    /// The launch plan for `arguments` (the emulator's own), with the
    /// proof step the session runs first.
    pub fn plan(
        &self,
        scratch: &Path,
        arguments: Vec<OsString>,
        sockets: Vec<PathBuf>,
    ) -> Result<LaunchPlan, String> {
        let options = self.options(scratch)?;
        let environment = vec![(
            OsString::from("FLATPAK_USER_DIR"),
            self.user_dir.clone().into_os_string(),
        )];
        let mut proof = options.clone();
        proof.extend([
            OsString::from("--command=sh"),
            self.app_id.clone().into(),
            "-c".into(),
            self.proof_script(scratch)?.into(),
        ]);
        let mut run = options;
        run.push(self.app_id.clone().into());
        run.extend(arguments);
        Ok(LaunchPlan {
            program: self.flatpak.clone(),
            arguments: run,
            environment,
            sockets,
            preflight: Some(Preflight {
                arguments: proof,
                expect: PROVEN.into(),
            }),
        })
    }
}

/// What the proof step prints when the sandbox is as required.
pub const PROVEN: &str = "emuwiz-scratch-profile-proven";

#[cfg(test)]
#[path = "flatpak_tests.rs"]
mod tests;
