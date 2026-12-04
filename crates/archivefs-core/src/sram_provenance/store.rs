use super::*;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
const LIMIT: usize = 4096;
const SETTINGS: &str = "settings";
/// A session receipt that records a save again under a settings file that
/// changed since the save's earlier record (possible since S4). It is a
/// kind an EmuWiz from before S4 does not read: that version would take two
/// records of one save with different settings files for a conflict and
/// stop tracking every game.
pub(super) const LATER: &str = "receipt";
/// What one exact settings file (path and SHA-256) says about saves
/// (`settings_check::effective`), sealed when EmuWiz saw that file.
#[derive(Serialize, Deserialize)]
struct SettingsSeen {
    version: u32,
    path: PathBuf,
    sha256: String,
    effective: String,
}
pub(super) struct KnownSettings(BTreeMap<(PathBuf, String), String>);
impl KnownSettings {
    /// Gives a scope recorded without the value the one sealed for its
    /// exact settings file, if any. A scope that has one is left alone.
    pub fn fill(&self, scope: &mut Scope) {
        if scope.effective_settings.is_none() {
            scope.effective_settings = self
                .0
                .get(&(
                    scope.configuration.path.clone(),
                    scope.configuration.sha256.clone(),
                ))
                .cloned();
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Sealed {
    payload: String,
    mac: String,
}
pub(super) struct Store {
    pub root: PathBuf,
    key: Vec<u8>,
    _directory: File,
}
impl Store {
    pub fn open(root: &Path, create: bool) -> Result<Self, String> {
        use std::os::fd::AsRawFd;
        let directory = open_directory(root, create)?;
        let m = directory.metadata().map_err(|e| e.to_string())?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err("Association metadata directory is not private".into());
        }
        // This internal path is pinned by the retained directory fd. It is
        // never accepted as a cartridge, save or imported evidence path.
        let root = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let path = root.join("capture.key");
        if create && !path.exists() {
            let mut key = [0; 32];
            SystemRandom::new()
                .fill(&mut key)
                .map_err(|_| "Capture key generation failed")?;
            let mut temp = tempfile::NamedTempFile::new_in(&root).map_err(|e| e.to_string())?;
            temp.write_all(&key)
                .and_then(|_| temp.as_file().sync_all())
                .map_err(|e| e.to_string())?;
            match temp.persist_noclobber(&path) {
                Ok(_) => {
                    directory.sync_all().map_err(|e| e.to_string())?;
                }
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let (key_obj, mut file) = metadata_object(&path)?;
        if key_obj.stamp.mode & 0o077 != 0
            || key_obj.stamp.uid != unsafe { libc::geteuid() }
            || key_obj.stamp.size != 32
        {
            return Err("Capture key is unavailable or unsafe".into());
        }
        use std::io::Seek;
        file.rewind().map_err(|e| e.to_string())?;
        let mut key = Vec::new();
        file.read_to_end(&mut key).map_err(|e| e.to_string())?;
        Ok(Self {
            root: root.to_path_buf(),
            key,
            _directory: directory,
        })
    }
    pub fn revalidate_key(&self) -> Result<(), String> {
        let m = self._directory.metadata().map_err(|e| e.to_string())?;
        if m.mode() & 0o077 != 0 || m.uid() != unsafe { libc::geteuid() } {
            return Err("Capture metadata privacy changed".into());
        }
        let (_, mut file) = metadata_object(&self.root.join("capture.key"))?;
        use std::io::Seek;
        file.rewind().map_err(|e| e.to_string())?;
        let mut key = Vec::new();
        file.read_to_end(&mut key).map_err(|e| e.to_string())?;
        if key != self.key {
            return Err("Capture seal key changed during session".into());
        }
        Ok(())
    }
    pub fn publish(&self, name: &str, receipt: &Receipt) -> Result<(), String> {
        self.publish_sealed(name, receipt)
    }
    /// Writes `value` sealed with the capture key under a new `name`; an
    /// existing file of that name is never replaced.
    pub fn publish_sealed<T: Serialize>(&self, name: &str, value: &T) -> Result<(), String> {
        let payload = serde_json::to_string(value).map_err(|e| e.to_string())?;
        let tag = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, &self.key),
            payload.as_bytes(),
        );
        let value = serde_json::to_vec(&Sealed {
            payload,
            mac: hex(tag.as_ref()),
        })
        .map_err(|e| e.to_string())?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root).map_err(|e| e.to_string())?;
        tmp.write_all(&value)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        tmp.persist_noclobber(self.root.join(name))
            .map_err(|e| e.to_string())?;
        File::open(&self.root)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn receipts(&self) -> Result<Vec<Receipt>, String> {
        Ok(self.receipts_dated()?.into_iter().map(|(r, _)| r).collect())
    }
    /// Each verified receipt with the time its sealed file was written
    /// (seconds since the epoch).
    pub fn receipts_dated(&self) -> Result<Vec<(Receipt, i64)>, String> {
        let mut receipts: Vec<(Receipt, i64)> = self.sealed("json")?;
        receipts.extend(self.sealed::<Receipt>(LATER)?);
        if receipts.iter().any(|(r, _)| r.version != 1) {
            return Err("Unsupported association version".into());
        }
        // S4 migration (owner 2026-12-04): a record made before settings
        // were compared by what they say about saves gets that value when
        // its exact settings file (same path, same SHA-256) was later seen
        // and sealed. The receipt itself is never rewritten.
        // Unreadable or too many settings records upgrade nothing: those
        // receipts keep the exact-file comparison.
        if let Ok(known) = self.known_settings() {
            for (receipt, _) in &mut receipts {
                known.fill(&mut receipt.context.scope);
                for origin in &mut receipt.origins {
                    known.fill(&mut origin.context.scope);
                }
            }
        }
        // An observed save that continues a confirmation stands only while
        // that confirmation does. If the confirmations cannot be read, none
        // is taken to stand.
        let standing = adopt::standing(self).unwrap_or_default();
        for origin in receipts.iter_mut().flat_map(|(r, _)| &mut r.origins) {
            if origin
                .continues_adopted
                .as_ref()
                .is_some_and(|id| !standing.contains(id))
            {
                origin.state = OriginState::NeedsReview;
                origin.explanation = CONFIRMATION_WITHDRAWN.into();
            }
        }
        Ok(receipts)
    }
    /// Seals what the settings file of `scope`, exactly as it is now, says
    /// about saves, once per file content. Nothing when it has no such
    /// value or it is already sealed.
    pub fn remember_settings(&self, scope: &Scope) -> Result<(), String> {
        let Some(effective) = &scope.effective_settings else {
            return Ok(());
        };
        let configuration = &scope.configuration;
        let name = format!(
            "{}.{SETTINGS}",
            &sha(format!("{}\n{}", configuration.path.display(), configuration.sha256).as_bytes())
                [..32]
        );
        if self.root.join(&name).exists() {
            return Ok(());
        }
        // Only a receipt recorded without the value, with exactly this
        // settings file, needs it; otherwise nothing is kept.
        let lacks = |s: &Scope| {
            s.effective_settings.is_none()
                && s.configuration.path == configuration.path
                && s.configuration.sha256 == configuration.sha256
        };
        let mut recorded = self.sealed::<Receipt>("json")?;
        recorded.extend(self.sealed::<Receipt>(LATER)?);
        if !recorded.iter().any(|(r, _)| {
            lacks(&r.context.scope) || r.origins.iter().any(|o| lacks(&o.context.scope))
        }) {
            return Ok(());
        }
        // The Saves page and a launch may both get here; either one's
        // record is the same record.
        if self.root.join(&name).exists() {
            return Ok(());
        }
        let published = self.publish_sealed(
            &name,
            &SettingsSeen {
                version: 1,
                path: configuration.path.clone(),
                sha256: configuration.sha256.clone(),
                effective: effective.clone(),
            },
        );
        if published.is_err() && self.root.join(&name).exists() {
            return Ok(());
        }
        published
    }
    pub fn known_settings(&self) -> Result<KnownSettings, String> {
        let mut known = BTreeMap::new();
        for (seen, _) in self.sealed::<SettingsSeen>(SETTINGS)? {
            if seen.version != 1 {
                return Err("Unsupported settings record version".into());
            }
            known.insert((seen.path, seen.sha256), seen.effective);
        }
        Ok(KnownSettings(known))
    }
    /// Every sealed file with this extension, verified against the capture
    /// key, with the time it was written (seconds since the epoch). One
    /// unreadable, unsafe or unverifiable file refuses them all.
    pub fn sealed<T: serde::de::DeserializeOwned>(
        &self,
        extension: &str,
    ) -> Result<Vec<(T, i64)>, String> {
        let mut found = Vec::new();
        let mut count = 0;
        for e in fs::read_dir(&self.root).map_err(|e| e.to_string())? {
            let path = e.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|s| s.to_str()) != Some(extension) {
                continue;
            }
            count += 1;
            if count > LIMIT {
                return Err("Association metadata limit reached; no guesses were made".into());
            }
            let (obj, mut f) = metadata_object(&path)?;
            if obj.stamp.size > 256 * 1024 || obj.stamp.mode & 0o077 != 0 {
                return Err("Unsafe capture receipt".into());
            }
            use std::io::Seek;
            f.rewind().map_err(|e| e.to_string())?;
            let signed: Sealed =
                serde_json::from_reader(f).map_err(|_| "Malformed association evidence")?;
            let mac = unhex(&signed.mac)?;
            hmac::verify(
                &hmac::Key::new(hmac::HMAC_SHA256, &self.key),
                signed.payload.as_bytes(),
                &mac,
            )
            .map_err(|_| "Association signature mismatch")?;
            let value: T =
                serde_json::from_str(&signed.payload).map_err(|_| "Invalid association payload")?;
            found.push((value, obj.stamp.modified));
        }
        Ok(found)
    }
}
fn metadata_object(path: &Path) -> Result<(Object, File), String> {
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    if !f.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Metadata must be a regular file".into());
    }
    if f.metadata().map_err(|e| e.to_string())?.len() > 256 * 1024 {
        return Err("Capture metadata exceeds bounds".into());
    }
    object_file(path, f)
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}
fn unhex(v: &str) -> Result<Vec<u8>, String> {
    if v.len() != 64 {
        return Err("Invalid association seal".into());
    }
    v.as_bytes()
        .chunks_exact(2)
        .map(|c| {
            std::str::from_utf8(c)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or_else(|| "Invalid association seal".into())
        })
        .collect()
}
pub(super) fn session_id() -> Result<String, String> {
    let mut b = [0; 16];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| "Session ID generation failed")?;
    Ok(hex(&b))
}
