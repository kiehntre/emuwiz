//! Phase 2 W2: Set value, Read again, Restore original, per-session undo,
//! "Did the game change?" and saved cheats (design rev 3 §5.1, §6, §8,
//! §9, §11). Fuse 48K only.
//!
//! **Tier A, for the reviewer.** Nothing here builds write text or touches
//! the link: every change is one [`FinderSession::write_once`] (session
//! binding, gate, read-only identity pre-check, one atomic batch, read-back,
//! fail closed). A refusal or a stopped write is an ordinary reply, never an
//! error, so a refused write never ends the session. Saved cheats are only
//! records: `apply` is the person's own click, through the same path.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::SystemTime;

use archivefs_memscan::MemoryBackend;
use serde_json::json;

use super::cheat_store::{self, CheatStore, GameKey, SavedCheat, Stage};
use super::finder::Reply;
use super::kept_log;
use super::retroarch_stdin::link::BATCH_TIMEOUT;
use super::retroarch_stdin::session::FinderSession;
use super::script::{Command, Name, Seen};
use super::write::{
    Order, SessionState, Value, WriteKind, WriteRequest, profile_may_write, write_allowlist,
};
use super::write_op::WriteOutcome;

/// What the first change at a place found there.
#[derive(Debug, Clone)]
struct Original {
    bytes: Vec<u8>,
    at: SystemTime,
}

/// One change this session made (the undo list).
#[derive(Debug, Clone)]
struct Done {
    address: u32,
    before: Vec<u8>,
    value: Value,
}

/// The session's workshop state.
pub struct Workshop {
    profile_id: &'static str,
    session_id: String,
    /// `Ok`: writes are bound to this game and machine; `Err`: why not.
    available: Result<(), String>,
    originals: BTreeMap<u32, Original>,
    undo: Vec<Done>,
    /// The last value set at each place (what `save` keeps).
    last_set: BTreeMap<u32, Value>,
    seen: BTreeMap<u32, Seen>,
    content: PathBuf,
    kept_logs: Result<PathBuf, String>,
    store_root: Result<PathBuf, String>,
    key: Option<GameKey>,
    /// True once a change was stopped: the session's lock is closed.
    stopped: Option<String>,
}

fn value_of(bytes: &[u8]) -> Option<Value> {
    match bytes {
        [b] => Some(Value::U8(*b)),
        [lo, hi] => Some(Value::U16 {
            value: u16::from_le_bytes([*lo, *hi]),
            order: Order::Little,
        }),
        _ => None,
    }
}

fn number(v: &Value) -> u32 {
    match v {
        Value::U8(b) => u32::from(*b),
        Value::U16 { value, .. } => u32::from(*value),
    }
}

fn shown(bytes: &[u8]) -> String {
    value_of(bytes).map_or_else(|| format!("{bytes:02x?}"), |v| number(&v).to_string())
}

fn ok(text: String, json: serde_json::Value) -> Result<Reply, String> {
    Ok(Reply { text, json })
}

/// A refusal: nothing was sent, the session goes on.
fn refused(event: &str, why: &str) -> Result<Reply, String> {
    ok(
        format!("Nothing was changed: {why}."),
        json!({"event": event, "written": false, "refused": why}),
    )
}

impl Workshop {
    /// Binds writing for this session when the profile may write (Fuse 48K
    /// only); any other profile gets a workshop that refuses every change.
    pub fn start(
        session: &mut FinderSession,
        profile_id: &'static str,
        session_id: String,
        content: PathBuf,
        kept_logs: Result<PathBuf, String>,
        store_root: Result<PathBuf, String>,
    ) -> Self {
        let available = if profile_may_write(profile_id) {
            session.write_binding(&session_id, profile_id)
        } else {
            Err("changing values is not available for this machine yet".into())
        };
        Self {
            profile_id,
            session_id,
            available,
            originals: BTreeMap::new(),
            undo: Vec::new(),
            last_set: BTreeMap::new(),
            seen: BTreeMap::new(),
            content,
            kept_logs,
            store_root,
            key: None,
            stopped: None,
        }
    }

    /// For the start reply: can values be changed here, and if not, why.
    pub fn availability(&self) -> serde_json::Value {
        match &self.available {
            Ok(()) => json!({"available": true}),
            Err(why) => json!({"available": false, "reason": why}),
        }
    }

    pub fn availability_line(&self) -> String {
        match &self.available {
            Ok(()) => "Changing values: available (the game must be paused; every change is \
                       checked before and read back after)."
                .into(),
            Err(why) => format!("Changing values: not available ({why})."),
        }
    }

    pub fn is_workshop(cmd: &Command) -> bool {
        matches!(
            cmd,
            Command::SetValue { .. }
                | Command::ReadAt { .. }
                | Command::RestoreOriginal { .. }
                | Command::UndoWrite
                | Command::Writes
                | Command::Seen { .. }
                | Command::Save { .. }
                | Command::Saved
                | Command::Apply(_)
        )
    }

    pub fn run(&mut self, session: &mut FinderSession, cmd: &Command) -> Result<Reply, String> {
        match *cmd {
            Command::SetValue {
                address,
                value,
                wide,
            } => {
                let v = if wide {
                    Value::U16 {
                        value,
                        order: Order::Little,
                    }
                } else {
                    Value::U8(value as u8)
                };
                self.set(session, address, v, "set")
            }
            Command::ReadAt { address, wide } => self.read(session, address, wide),
            Command::RestoreOriginal { address } => self.restore(session, address),
            Command::UndoWrite => self.undo_write(session),
            Command::Writes => Ok(self.writes()),
            Command::Seen { address, seen } => self.record_seen(address, seen),
            Command::Save { address, name } => self.save(session, address, name),
            Command::Saved => self.saved(),
            Command::Apply(n) => self.apply(session, n),
            _ => Err("not a workshop command".into()),
        }
    }

    /// Before any change: bound, not stopped, and the game confirmed paused.
    fn ready(&self, session: &mut FinderSession) -> Result<(), String> {
        if let Err(why) = &self.available {
            return Err(format!(
                "changing values is not available in this session ({why})"
            ));
        }
        if let Some(why) = &self.stopped {
            return Err(format!("changing values is off for this session ({why})"));
        }
        match session.backend().is_paused() {
            Ok(true) => Ok(()),
            Ok(false) => Err("pause the game first".into()),
            Err(e) => Err(format!("the game's state could not be read ({e})")),
        }
    }

    /// A place may be changed only where no other recorded original
    /// overlaps it with another start or width.
    fn overlap(&self, address: u32, width: u32) -> Option<u32> {
        self.originals.iter().find_map(|(&a, o)| {
            let end = a + o.bytes.len() as u32;
            let same = a == address && o.bytes.len() as u32 == width;
            (!same && a < address + width && address < end).then_some(a)
        })
    }

    fn write(
        &mut self,
        session: &mut FinderSession,
        address: u32,
        value: Value,
        kind: WriteKind,
        state: SessionState,
    ) -> Result<Vec<u8>, String> {
        let req = WriteRequest {
            session: self.session_id.clone(),
            address,
            value,
            kind,
        };
        let out = session.write_once(&req, state, Some(Order::Little), &[], true, BATCH_TIMEOUT);
        match out {
            WriteOutcome::Written(ok) => Ok(ok.before),
            WriteOutcome::Refused(r) => Err(r.0),
            WriteOutcome::NotVerified { reason, replies } => {
                let text = format!(
                    "EmuWiz Cheat Workshop: a change was not sent (identity check failed)\n\
                     session: {}\nprofile: {}\nrequest: {:?} at {address:#x}, {value:?}\n\
                     reason: {reason}\nThe write lock is closed for the rest of this session.\n\
                     replies:\n  {}\n",
                    self.session_id,
                    self.profile_id,
                    kind,
                    replies.join("\n  ")
                );
                Err(self.stop(&reason, &text))
            }
            WriteOutcome::Failed { failure, evidence } => {
                let text = evidence.render(&format!("{:?}", SystemTime::now()));
                Err(self.stop(&failure.reason, &text))
            }
        }
    }

    /// A serious failure: writing is off, the evidence is kept.
    fn stop(&mut self, reason: &str, evidence: &str) -> String {
        self.stopped = Some(reason.to_string());
        let kept = match &self.kept_logs {
            Ok(dir) => kept_log::keep_evidence(dir, &self.session_id, evidence)
                .map(|p| format!("Evidence kept in {}.", p.display()))
                .unwrap_or_else(|e| format!("The evidence could not be kept ({e}).")),
            Err(e) => format!("There is no folder for evidence ({e})."),
        };
        format!(
            "STOPPED: {reason}. Changing values is now off for the rest of this session. {kept}"
        )
    }

    fn set(
        &mut self,
        session: &mut FinderSession,
        address: u32,
        value: Value,
        event: &str,
    ) -> Result<Reply, String> {
        if let Err(why) = self.ready(session) {
            return refused(event, &why);
        }
        if let Some(other) = self.overlap(address, value.width()) {
            return refused(
                event,
                &format!("{other:#06x} was changed with another size; restore it first"),
            );
        }
        match self.write(
            session,
            address,
            value,
            WriteKind::SetOnce,
            SessionState::Active,
        ) {
            Ok(before) => {
                let original = self
                    .originals
                    .entry(address)
                    .or_insert(Original {
                        bytes: before.clone(),
                        at: SystemTime::now(),
                    })
                    .bytes
                    .clone();
                self.undo.push(Done {
                    address,
                    before: before.clone(),
                    value,
                });
                self.last_set.insert(address, value);
                self.seen.remove(&address);
                let n = number(&value);
                ok(
                    format!(
                        "Set {address:#06x} to {n}, read back {n} (it was {}; original {}). \
                         Resume the game: did it change?",
                        shown(&before),
                        shown(&original)
                    ),
                    json!({"event": event, "written": true, "address": format!("{address:#06x}"),
                           "value": n, "before": shown(&before), "original": shown(&original)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": event, "written": false, "stopped": why}),
            ),
            Err(why) => refused(event, &why),
        }
    }

    fn read(
        &mut self,
        session: &mut FinderSession,
        address: u32,
        wide: bool,
    ) -> Result<Reply, String> {
        let len = if wide { 2 } else { 1 };
        match session.backend().read(u64::from(address), len) {
            Ok(r) if r.bytes.len() == len => {
                let v = shown(&r.bytes);
                ok(
                    format!("{address:#06x} holds {v}."),
                    json!({"event": "read", "address": format!("{address:#06x}"), "value": v}),
                )
            }
            Ok(_) => refused("read", "the place could not be read whole"),
            Err(e) => refused("read", &format!("it could not be read ({e})")),
        }
    }

    fn restore(&mut self, session: &mut FinderSession, address: u32) -> Result<Reply, String> {
        let Some(original) = self.originals.get(&address).cloned() else {
            return refused(
                "restore",
                &format!("{address:#06x} was not changed in this session"),
            );
        };
        if let Err(why) = self.ready(session) {
            return refused("restore", &why);
        }
        let Some(value) = value_of(&original.bytes) else {
            return refused("restore", "the original has an unusual size");
        };
        match self.write(
            session,
            address,
            value,
            WriteKind::Restore,
            SessionState::Active,
        ) {
            Ok(_) => {
                self.originals.remove(&address);
                self.undo.retain(|d| d.address != address);
                self.last_set.remove(&address);
                let when = original
                    .at
                    .elapsed()
                    .map(|d| format!("{} s ago", d.as_secs()))
                    .unwrap_or_default();
                ok(
                    format!(
                        "Restored {address:#06x} to its original {} (recorded {when}), read back.",
                        shown(&original.bytes)
                    ),
                    json!({"event": "restore", "written": true,
                           "address": format!("{address:#06x}"), "value": shown(&original.bytes)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": "restore", "written": false, "stopped": why}),
            ),
            Err(why) => refused("restore", &why),
        }
    }

    fn undo_write(&mut self, session: &mut FinderSession) -> Result<Reply, String> {
        let Some(last) = self.undo.last().cloned() else {
            return refused("undo-write", "there is no change to take back");
        };
        if let Err(why) = self.ready(session) {
            return refused("undo-write", &why);
        }
        let Some(value) = value_of(&last.before) else {
            return refused("undo-write", "the earlier value has an unusual size");
        };
        match self.write(
            session,
            last.address,
            value,
            WriteKind::Restore,
            SessionState::Active,
        ) {
            Ok(_) => {
                self.undo.pop();
                let a = last.address;
                if self
                    .originals
                    .get(&a)
                    .is_some_and(|o| o.bytes == last.before)
                {
                    self.originals.remove(&a);
                    self.last_set.remove(&a);
                } else if let Some(prev) = self.undo.iter().rev().find(|d| d.address == a) {
                    self.last_set.insert(a, prev.value);
                }
                ok(
                    format!(
                        "Took back the change at {a:#06x}: it holds {} again, read back.",
                        shown(&last.before)
                    ),
                    json!({"event": "undo-write", "written": true,
                           "address": format!("{a:#06x}"), "value": shown(&last.before)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": "undo-write", "written": false, "stopped": why}),
            ),
            Err(why) => refused("undo-write", &why),
        }
    }

    fn writes(&self) -> Reply {
        let rows: Vec<serde_json::Value> = self
            .originals
            .iter()
            .map(|(a, o)| {
                json!({"address": format!("{a:#06x}"), "original": shown(&o.bytes),
                       "set": self.last_set.get(a).map(number)})
            })
            .collect();
        let text = if rows.is_empty() {
            "Nothing was changed in this session.".to_string()
        } else {
            self.originals
                .iter()
                .map(|(a, o)| {
                    format!(
                        "{a:#06x}: original {}, now set to {}",
                        shown(&o.bytes),
                        self.last_set
                            .get(a)
                            .map_or("?".into(), |v| number(v).to_string())
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Reply {
            text,
            json: json!({"event": "writes", "changes": rows, "undo": self.undo.len()}),
        }
    }

    fn record_seen(&mut self, address: u32, seen: Seen) -> Result<Reply, String> {
        if !self.last_set.contains_key(&address) {
            return refused(
                "seen",
                &format!("{address:#06x} was not set in this session"),
            );
        }
        self.seen.insert(address, seen);
        let text = match seen {
            Seen::Yes => "Noted: the game changed. You can save this as a cheat.",
            Seen::No => {
                "Noted: nothing changed. It is not saved as a cheat: try another value or \
                 another place, or restore the original."
            }
            Seen::Unsure => {
                "Noted: not sure. Resume the game and look again; it can be saved only \
                 after you answer yes."
            }
        };
        ok(
            text.into(),
            json!({"event": "seen", "address": format!("{address:#06x}"),
                   "seen": format!("{seen:?}").to_lowercase()}),
        )
    }

    fn store(&mut self) -> Result<(CheatStore, GameKey), String> {
        let root = self.store_root.clone()?;
        if self.key.is_none() {
            self.key = Some(GameKey::of_file(&self.content)?);
        }
        let store = CheatStore::open(&root)?;
        Ok((store, self.key.clone().unwrap_or_else(|| unreachable!())))
    }

    fn region(address: u32, profile: &str) -> String {
        write_allowlist(profile)
            .iter()
            .find(|s| s.start <= address && u64::from(address) < s.end)
            .map_or_else(
                || "unknown".into(),
                |s| format!("RAM {:#06x}-{:#06x}", s.start, s.end - 1),
            )
    }

    fn save(
        &mut self,
        session: &mut FinderSession,
        address: u32,
        name: Name,
    ) -> Result<Reply, String> {
        if let Err(why) = &self.available {
            return refused(
                "save",
                &format!("changing values is not available here ({why})"),
            );
        }
        let Some(value) = self.last_set.get(&address).copied() else {
            return refused(
                "save",
                &format!("{address:#06x} was not set in this session, so there is nothing to keep"),
            );
        };
        // Design rev 3: a cheat is named and saved only after the person
        // answered Yes to "Did the game change?" for this value. No, Not
        // sure or no answer never enables Save (owner 2026-11-27).
        let seen = self.seen.get(&address).copied();
        if seen != Some(Seen::Yes) {
            return refused(
                "save",
                &format!(
                    "{address:#06x} can be saved only after you saw it change the game: resume, \
                     look, then answer seen {address:#06x} yes (the answer so far: {})",
                    seen.map_or("none".into(), |s| format!("{s:?}").to_lowercase())
                ),
            );
        }
        let stage = Stage::BehaviourVerified;
        let n = number(&value);
        let core_sha256 = session
            .core_identity()
            .map(|c| {
                c.core_sha256()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            })
            .unwrap_or_default();
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("save", &why),
        };
        let cheat = SavedCheat {
            id: match SavedCheat::new_id() {
                Ok(id) => id,
                Err(why) => return refused("save", &why),
            },
            name: name.as_str().to_string(),
            stage,
            evidence: format!(
                "Set {address:#06x} to {n} and read back {n} in this session; asked \"Did the \
                 game change?\", the answer was yes."
            ),
            profile: self.profile_id.to_string(),
            region: Self::region(address, self.profile_id),
            address,
            ty: if value.width() == 2 { "u16le" } else { "u8" }.into(),
            value: n,
            kind: "set-once".into(),
            enabled: false,
            core_sha256,
            saved_at: cheat_store::now_secs(),
        };
        let label = cheat.memory_label();
        match store.add(&key, cheat) {
            Ok(()) => ok(
                format!(
                    "Saved \"{}\" ({label}; you saw it change the game). It is never \
                     applied by itself.",
                    name.as_str(),
                ),
                json!({"event": "save", "saved": true, "name": name.as_str(),
                       "stage": stage as u8, "label": label}),
            ),
            Err(why) => refused("save", &why),
        }
    }

    fn saved(&mut self) -> Result<Reply, String> {
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("saved", &why),
        };
        let cheats = match store.list(&key) {
            Ok(c) => c,
            Err(why) => return refused("saved", &why),
        };
        let rows: Vec<serde_json::Value> = cheats
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({"n": i + 1, "name": c.name, "label": c.memory_label(),
                       "stage": c.stage as u8, "profile": c.profile})
            })
            .collect();
        let text = if cheats.is_empty() {
            "No cheats are saved for this game.".to_string()
        } else {
            let mut t = cheats
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    format!(
                        "{}. {} ({}; {})",
                        i + 1,
                        c.name,
                        c.memory_label(),
                        if c.stage == Stage::BehaviourVerified {
                            "seen to change the game"
                        } else {
                            "memory effect only"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            t.push_str("\nSaved cheats are never applied by themselves: use apply <n>.");
            t
        };
        let mut json = json!({"event": "saved", "cheats": rows});
        if let Some(why) = store.read_only() {
            json["read_only"] = json!(why);
        }
        ok(text, json)
    }

    fn apply(&mut self, session: &mut FinderSession, n: usize) -> Result<Reply, String> {
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("apply", &why),
        };
        let cheats = match store.list(&key) {
            Ok(c) => c,
            Err(why) => return refused("apply", &why),
        };
        let Some(c) = cheats.get(n.wrapping_sub(1)) else {
            return refused("apply", &format!("there is no saved cheat {n}"));
        };
        if c.profile != self.profile_id {
            return refused("apply", "that cheat was saved for another machine");
        }
        let value = match c.ty.as_str() {
            "u16le" => Value::U16 {
                value: c.value as u16,
                order: Order::Little,
            },
            _ => Value::U8(c.value as u8),
        };
        let mut reply = self.set(session, c.address, value, "apply")?;
        if reply.json["written"] == true {
            reply.text = format!("Applied \"{}\": {}", c.name, reply.text);
            reply.json["name"] = json!(c.name);
        }
        Ok(reply)
    }

    /// R5 step 3, at Stop: puts back every original, paused, through the
    /// full write path in the `Restoring` state; the first failure stops the
    /// rest. `None` when nothing was changed. Never when the game has ended.
    pub fn restore_all(&mut self, session: &mut FinderSession) -> Option<String> {
        if self.originals.is_empty() {
            return None;
        }
        if self.stopped.is_some() {
            return Some("Changed values were not put back: changing values was off.".into());
        }
        if session.child_exited() {
            return Some("Changed values were not put back: the game had ended.".into());
        }
        let backend = session.backend();
        let paused = backend.pause().is_ok() && matches!(backend.is_paused(), Ok(true));
        if !paused {
            return Some(
                "Changed values were not put back: the pause could not be confirmed.".into(),
            );
        }
        let mut done = 0;
        let originals: Vec<(u32, Original)> = self
            .originals
            .iter()
            .map(|(a, o)| (*a, o.clone()))
            .collect();
        for (address, o) in &originals {
            let Some(value) = value_of(&o.bytes) else {
                continue;
            };
            match self.write(
                session,
                *address,
                value,
                WriteKind::Restore,
                SessionState::Restoring,
            ) {
                Ok(_) => {
                    self.originals.remove(address);
                    done += 1;
                }
                Err(why) => {
                    return Some(format!(
                        "Put back {done} of {} changed values, then stopped: {why}",
                        originals.len()
                    ));
                }
            }
        }
        Some(format!(
            "Put back all {done} changed values before closing."
        ))
    }
}
