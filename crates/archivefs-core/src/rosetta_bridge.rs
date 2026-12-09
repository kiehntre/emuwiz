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
}
