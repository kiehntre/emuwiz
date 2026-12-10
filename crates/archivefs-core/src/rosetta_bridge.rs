//! Client for the ROSETTA research backend (the owner's private Python tools).
//!
//! The backend is NOT part of this repository: it lives in the person's own ROSETTA
//! collection folder and is driven through one small JSON command-line bridge
//! (`tools/rosetta_bridge.py`). Every call here starts one short-lived process, writes any
//! request body (including an optional API key) to its standard input, never to the
//! command line, and reads one JSON object back. Research itself runs in a separate,
//! detached worker the bridge starts; nothing here blocks on it, and nothing here starts
//! research unless `job_start` is called (an explicit Start press in the GUI).
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Longest a quick bridge call (listing, saving, status) may take.
/// The oldest research helper (`tools/rosetta_bridge.py` in the ROSETTA folder) this build can drive. The helper lives outside
/// this repository, so a stale copy would otherwise be used silently: version 2 is the first where `job-status --from N`
/// follows the latest job (version 1 read N as a job name and the live activity stayed empty).
pub const REQUIRED_HELPER_VERSION: u64 = 2;

/// The research helper scripts shipped inside this build (source: `tools/rosetta/`). They are the generic JSON bridge, the
/// job runner and the provider layer only: no game data, no findings and no keys. The research engine and the collection stay in
/// the person's own ROSETTA folder. "Update research tools" writes exactly these files, so the helper installs and updates
/// together with EmuWiz and a stale copy cannot linger unnoticed.
pub const HELPER_FILES: [(&str, &str); 3] = [
    (
        "rosetta_bridge.py",
        include_str!("../../../tools/rosetta/rosetta_bridge.py"),
    ),
    (
        "rosetta_job.py",
        include_str!("../../../tools/rosetta/rosetta_job.py"),
    ),
    (
        "rosetta_providers.py",
        include_str!("../../../tools/rosetta/rosetta_providers.py"),
    ),
];

/// The `BRIDGE_VERSION` of the shipped helper.
pub fn shipped_helper_version() -> Option<u64> {
    let (_, text) = HELPER_FILES[0];
    text.lines()
        .find_map(|l| l.strip_prefix("BRIDGE_VERSION = "))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// Writes `bytes` as `<dir>/<name>` without ever following a link: the destination must not be a symlink or a non-file, and the
/// data goes to a fresh temp file created exclusively (`O_EXCL | O_NOFOLLOW`, so an existing file or link there is an error, never
/// written through) which is then renamed into place (a rename replaces a name, it never writes through one).
fn write_beside(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dest = dir.join(name);
    match std::fs::symlink_metadata(&dest) {
        Ok(m) if !m.file_type().is_file() => {
            return Err(std::io::Error::other(format!(
                "{} is not a regular file; refusing to replace it",
                dest.display()
            )));
        }
        _ => {}
    }
    let temp = dir.join(format!(".{name}.new-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)?;
    let done = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temp, &dest));
    if done.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    done
}

/// Writes the shipped helper into `<collection>/tools/`, which must already be a real folder (it holds the research engine).
/// Only the three helper files are touched; a differing file that is replaced is first kept as `<name>.previous`.
/// Returns the names written. Symlinks are refused and nothing is written outside that folder.
pub fn install_helper(collection: &Path) -> Result<Vec<String>, BridgeError> {
    let tools = collection.join("tools");
    match std::fs::symlink_metadata(&tools) {
        Ok(m) if m.file_type().is_dir() => {}
        _ => {
            return Err(BridgeError::NotFound(format!(
                "{} has no tools folder; choose your ROSETTA collection folder first",
                collection.display()
            )));
        }
    }
    let mut written = Vec::new();
    for (name, text) in HELPER_FILES {
        let target = tools.join(name);
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() || !m.file_type().is_file() => {
                return Err(BridgeError::Failed(format!(
                    "{} is not a regular file; refusing to replace it",
                    target.display()
                )));
            }
            Ok(_) => {
                if std::fs::read_to_string(&target).is_ok_and(|old| old == text) {
                    continue;
                }
                let old = std::fs::read(&target)
                    .map_err(|e| BridgeError::Failed(format!("could not keep {name}: {e}")))?;
                write_beside(&tools, &format!("{name}.previous"), &old)
                    .map_err(|e| BridgeError::Failed(format!("could not keep {name}: {e}")))?;
            }
            Err(_) => {}
        }
        write_beside(&tools, name, text.as_bytes())
            .map_err(|e| BridgeError::Failed(format!("could not write {name}: {e}")))?;
        written.push(name.to_string());
    }
    Ok(written)
}

pub const QUICK: Duration = Duration::from_secs(20);
/// Longest a call that talks to a model server (test, models, capability check) may take.
pub const NETWORK: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// The collection folder has no usable bridge script.
    NotFound(String),
    /// The process could not be run, timed out, or printed something that is not JSON.
    Failed(String),
    /// The bridge answered with an `error` message (already free of secrets).
    Reported(String),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m) | Self::Failed(m) | Self::Reported(m) => f.write_str(m),
        }
    }
}
impl std::error::Error for BridgeError {}

/// One saved provider profile, as the bridge lists it. The key is never included: only
/// whether one is saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub minutes_per_game: u32,
    #[serde(default)]
    pub max_turns: u32,
    /// Result of the last capability check; `None` = not checked yet.
    #[serde(default)]
    pub tools_ok: Option<bool>,
    #[serde(default)]
    pub vision: Option<bool>,
    #[serde(default)]
    pub has_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Capability {
    pub ok: bool,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct JobStatus {
    #[serde(default)]
    pub job_id: Option<String>,
    /// `idle`, `running`, `paused` or `finished`.
    pub state: String,
    #[serde(default)]
    pub progress: Option<Value>,
    #[serde(default)]
    pub next_line: usize,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub results: Vec<Value>,
    #[serde(default)]
    pub errors: Vec<Value>,
}

/// What the person asked to research. `games` are absolute paths of plain game files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobRequest {
    pub system: String,
    /// `independent`, `documented` or `combined`.
    pub mode: String,
    pub profiles: Vec<String>,
    pub games: Vec<String>,
    /// The same budget for every model, so a comparison is fair. `None`: each profile's own budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct RosettaBridge {
    script: PathBuf,
    python: String,
}

impl RosettaBridge {
    /// Finds the bridge in a ROSETTA collection folder. The script must be a regular file
    /// (not a link), so a planted link cannot redirect what gets run.
    pub fn locate(collection: &Path) -> Result<Self, BridgeError> {
        let script = collection.join("tools").join("rosetta_bridge.py");
        match std::fs::symlink_metadata(&script) {
            Ok(meta) if meta.file_type().is_file() => Ok(Self {
                script,
                python: "python3".to_string(),
            }),
            _ => Err(BridgeError::NotFound(format!(
                "no ROSETTA research tools found in {} (expected tools/rosetta_bridge.py)",
                collection.display()
            ))),
        }
    }

    /// Uses another interpreter or wrapper (tests use a shell script as a fake bridge).
    pub fn with_interpreter(mut self, program: &str) -> Self {
        self.python = program.to_string();
        self
    }

    fn call(
        &self,
        args: &[&str],
        body: Option<&Value>,
        limit: Duration,
    ) -> Result<Value, BridgeError> {
        let mut command = Command::new(&self.python);
        if self.python == "python3" {
            command.arg("-I");
        }
        let mut child = command
            .arg(&self.script)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                BridgeError::Failed(format!("could not start the research bridge: {e}"))
            })?;
        if let Some(mut stdin) = child.stdin.take()
            && let Some(body) = body
        {
            // A broken pipe means the bridge already exited; its answer says why.
            let _ = stdin.write_all(body.to_string().as_bytes());
        }
        let mut stdout = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            text
        });
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(BridgeError::Failed(format!(
                        "the research bridge did not answer within {} seconds",
                        limit.as_secs()
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(BridgeError::Failed(e.to_string())),
            }
        }
        let text = reader.join().unwrap_or_default();
        let last = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let value: Value = serde_json::from_str(last).map_err(|_| {
            BridgeError::Failed("the research bridge printed no JSON answer".to_string())
        })?;
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return Err(BridgeError::Reported(message.to_string()));
        }
        Ok(value)
    }

    fn field<T: for<'de> Deserialize<'de>>(value: &Value, key: &str) -> Result<T, BridgeError> {
        serde_json::from_value(value.get(key).cloned().unwrap_or(Value::Null))
            .map_err(|e| BridgeError::Failed(format!("unexpected answer for {key}: {e}")))
    }

    pub fn providers(&self) -> Result<Vec<Profile>, BridgeError> {
        Self::field(&self.call(&["providers"], None, QUICK)?, "profiles")
    }

    /// `api_key`: `None` keeps the saved key, `Some("")` removes it, text replaces it.
    pub fn save_provider(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.call(
            &["provider-save"],
            Some(&json!({ "profile": profile, "api_key": api_key })),
            QUICK,
        )
        .map(|_| ())
    }

    pub fn delete_provider(&self, name: &str) -> Result<(), BridgeError> {
        self.call(&["provider-delete", name], None, QUICK)
            .map(|_| ())
    }

    fn form(profile: &Profile, api_key: Option<&str>) -> Value {
        json!({ "profile": profile, "api_key": api_key })
    }

    /// Model discovery against the configured address (works on an unsaved form).
    pub fn models(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<Vec<String>, BridgeError> {
        Self::field(
            &self.call(&["models"], Some(&Self::form(profile, api_key)), NETWORK)?,
            "models",
        )
    }

    pub fn test_connection(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<(bool, String), BridgeError> {
        let v = self.call(&["test"], Some(&Self::form(profile, api_key)), NETWORK)?;
        Ok((
            v.get("ok").and_then(Value::as_bool).unwrap_or(false),
            v.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ))
    }

    pub fn capabilities(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<Vec<(String, Capability)>, BridgeError> {
        let v = self.call(
            &["capabilities"],
            Some(&Self::form(profile, api_key)),
            NETWORK,
        )?;
        let map: serde_json::Map<String, Value> = Self::field(&v, "capabilities")?;
        map.into_iter()
            .map(|(k, c)| {
                serde_json::from_value(c)
                    .map(|c| (k, c))
                    .map_err(|e| BridgeError::Failed(e.to_string()))
            })
            .collect()
    }

    /// Refuses a research helper older than [`REQUIRED_HELPER_VERSION`] (or one that does not report a version at all).
    pub fn check_version(&self) -> Result<(), BridgeError> {
        let found = self
            .call(&["version"], None, QUICK)
            .ok()
            .and_then(|v| v.get("bridge_version").and_then(Value::as_u64));
        match found {
            Some(n) if n >= REQUIRED_HELPER_VERSION => Ok(()),
            other => Err(BridgeError::Failed(format!(
                "The research tools in your ROSETTA folder are out of date (version {}, this EmuWiz needs {REQUIRED_HELPER_VERSION} or newer). Update the tools folder from your current ROSETTA copy; nothing was started.",
                other.map_or_else(|| "unknown".to_string(), |n| n.to_string())
            ))),
        }
    }

    /// `(system id, supported, reason when not)`.
    pub fn systems(&self) -> Result<Vec<(String, bool, String)>, BridgeError> {
        let v = self.call(&["systems"], None, QUICK)?;
        let map: serde_json::Map<String, Value> = Self::field(&v, "systems")?;
        Ok(map
            .into_iter()
            .map(|(k, s)| {
                (
                    k,
                    s.get("supported").and_then(Value::as_bool).unwrap_or(false),
                    s.get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect())
    }

    /// Starts a research worker. Call only from an explicit Start press.
    pub fn job_start(&self, request: &JobRequest) -> Result<String, BridgeError> {
        let v = self.call(
            &["job-start"],
            Some(&serde_json::to_value(request).expect("plain data")),
            QUICK,
        )?;
        Self::field(&v, "job_id")
    }

    pub fn job_status(&self, from_line: usize) -> Result<JobStatus, BridgeError> {
        let from = from_line.to_string();
        let v = self.call(&["job-status", "--from", &from], None, QUICK)?;
        serde_json::from_value(v)
            .map_err(|e| BridgeError::Failed(format!("unexpected status: {e}")))
    }

    pub fn job_pause(&self) -> Result<(), BridgeError> {
        self.call(&["job-pause"], None, QUICK).map(|_| ())
    }
    pub fn job_resume(&self) -> Result<(), BridgeError> {
        self.call(&["job-resume"], None, QUICK).map(|_| ())
    }
    pub fn job_stop(&self) -> Result<(), BridgeError> {
        self.call(&["job-stop"], None, QUICK).map(|_| ())
    }

    /// Every finished research run (for comparing models).
    pub fn compare(&self) -> Result<Vec<Value>, BridgeError> {
        Self::field(&self.call(&["compare"], None, QUICK)?, "runs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake bridge: a shell script that records its arguments and standard input, then prints `reply`.
    fn fake(dir: &Path, reply: &str) -> RosettaBridge {
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        let script = dir.join("tools/rosetta_bridge.py");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > \"{d}/args.txt\"\ncat > \"{d}/stdin.txt\"\necho '{reply}'\n",
                d = dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        RosettaBridge::locate(dir)
            .unwrap()
            .with_interpreter("/bin/sh")
    }

    #[test]
    fn missing_tools_are_reported_not_run() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            RosettaBridge::locate(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
    }

    #[test]
    fn a_linked_bridge_script_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(dir.path().join("real.py"), "x").unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("real.py"),
            dir.path().join("tools/rosetta_bridge.py"),
        )
        .unwrap();
        assert!(matches!(
            RosettaBridge::locate(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
    }

    #[test]
    fn the_key_goes_to_standard_input_never_the_command_line_and_is_not_listed_back() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"ok": true}"#);
        let profile = Profile {
            name: "home".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            ..Default::default()
        };
        bridge
            .save_provider(&profile, Some("k-test-value"))
            .unwrap();
        let args = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
        let stdin = std::fs::read_to_string(dir.path().join("stdin.txt")).unwrap();
        assert_eq!(args.trim(), "provider-save");
        assert!(!args.contains("k-test-value"));
        assert!(stdin.contains("k-test-value"));
        let listed = fake(
            dir.path(),
            r#"{"profiles": [{"name": "home", "base_url": "http://x/v1", "has_key": true}]}"#,
        )
        .providers()
        .unwrap();
        assert!(listed[0].has_key);
        assert_eq!(listed[0].name, "home");
    }

    #[test]
    fn an_error_answer_is_returned_as_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"error": "snes: not supported yet"}"#);
        let request = JobRequest {
            system: "snes".into(),
            mode: "independent".into(),
            profiles: vec![],
            games: vec![],
            minutes: None,
            max_turns: None,
        };
        assert_eq!(
            bridge.job_start(&request),
            Err(BridgeError::Reported("snes: not supported yet".into()))
        );
    }

    #[test]
    fn job_status_parses_progress_lines_and_results() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(
            dir.path(),
            r#"{"job_id":"j1","state":"running","progress":{"i":1,"total":2},"next_line":3,"lines":["a","b","c"],"results":[],"errors":[]}"#,
        );
        let s = bridge.job_status(0).unwrap();
        assert_eq!(
            (s.state.as_str(), s.next_line, s.lines.len()),
            ("running", 3, 3)
        );
    }

    #[test]
    fn a_silent_or_hung_bridge_times_out_without_leaving_a_process() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(
            dir.path().join("tools/rosetta_bridge.py"),
            "#!/bin/sh\nexec sleep 30\n",
        )
        .unwrap();
        let bridge = RosettaBridge::locate(dir.path())
            .unwrap()
            .with_interpreter("/bin/sh");
        let started = Instant::now();
        let err = bridge
            .call(&["providers"], None, Duration::from_millis(300))
            .unwrap_err();
        assert!(matches!(err, BridgeError::Failed(m) if m.contains("did not answer")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn non_json_output_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), "not json");
        assert!(matches!(bridge.systems(), Err(BridgeError::Failed(_))));
    }
    #[test]
    fn a_helper_older_than_required_is_refused_and_a_current_one_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let old = fake(dir.path(), r#"{"bridge_version":1}"#);
        let err = old.check_version().unwrap_err().to_string();
        assert!(
            err.contains("out of date") && err.contains("version 1"),
            "{err}"
        );
        let dir = tempfile::tempdir().unwrap();
        let current = fake(
            dir.path(),
            &format!(r#"{{"bridge_version":{REQUIRED_HELPER_VERSION}}}"#),
        );
        assert!(current.check_version().is_ok());
    }

    #[test]
    fn a_helper_that_reports_no_version_is_treated_as_out_of_date() {
        // An old helper answers an unknown command with an error object (or nothing useful).
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"error":"unknown command"}"#);
        let err = bridge.check_version().unwrap_err().to_string();
        assert!(
            err.contains("out of date") && err.contains("unknown"),
            "{err}"
        );
    }
    #[test]
    fn the_shipped_helper_reports_the_version_this_build_requires() {
        assert_eq!(shipped_helper_version(), Some(REQUIRED_HELPER_VERSION));
    }

    #[test]
    fn install_helper_writes_only_the_three_files_and_keeps_what_it_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("rosetta_bridge.py"), "old helper").unwrap();
        std::fs::write(tools.join("local_researcher.py"), "engine, untouched").unwrap();
        let written = install_helper(dir.path()).unwrap();
        assert_eq!(written.len(), 3);
        assert_eq!(
            std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
            HELPER_FILES[0].1
        );
        assert_eq!(
            std::fs::read_to_string(tools.join("rosetta_bridge.py.previous")).unwrap(),
            "old helper"
        );
        assert_eq!(
            std::fs::read_to_string(tools.join("local_researcher.py")).unwrap(),
            "engine, untouched"
        );
        // Running it again changes nothing.
        assert!(install_helper(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn install_helper_refuses_a_missing_tools_folder_and_a_symlinked_target() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            install_helper(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let elsewhere = dir.path().join("elsewhere.py");
        std::fs::write(&elsewhere, "keep me").unwrap();
        std::os::unix::fs::symlink(&elsewhere, tools.join("rosetta_job.py")).unwrap();
        assert!(matches!(
            install_helper(dir.path()),
            Err(BridgeError::Failed(_))
        ));
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "keep me");
    }

    #[test]
    fn a_symlinked_backup_or_temp_path_is_refused_and_its_target_is_untouched() {
        for link_name in [
            "rosetta_bridge.py.previous".to_string(),
            format!(".rosetta_bridge.py.new-{}", std::process::id()),
            ".rosetta_bridge.py.new".to_string(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let tools = dir.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            std::fs::write(tools.join("rosetta_bridge.py"), "old helper").unwrap();
            let outside = dir.path().join("outside.txt");
            std::fs::write(&outside, "keep me").unwrap();
            std::os::unix::fs::symlink(&outside, tools.join(&link_name)).unwrap();
            let result = install_helper(dir.path());
            assert_eq!(
                std::fs::read_to_string(&outside).unwrap(),
                "keep me",
                "{link_name} was written through"
            );
            // the fixed `.new` name is no longer used at all, so only the other two paths must make the install fail
            if link_name != ".rosetta_bridge.py.new" {
                assert!(result.is_err(), "{link_name}");
                assert_eq!(
                    std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
                    "old helper"
                );
            }
        }
    }

    #[test]
    fn the_shipped_helper_passes_its_own_self_test() {
        // The self-test is the regression guard for `job-status --from N` (it failed on the broken helper).
        let Ok(python) = std::process::Command::new("python3")
            .arg("--version")
            .output()
        else {
            return; // no Python here: the self-test runs wherever Python exists
        };
        assert!(python.status.success());
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        install_helper(dir.path()).unwrap();
        std::fs::write(
            tools.join("test_rosetta_bridge.py"),
            include_str!("../../../tools/rosetta/test_rosetta_bridge.py"),
        )
        .unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "test_rosetta_bridge.py"])
            .current_dir(&tools)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
