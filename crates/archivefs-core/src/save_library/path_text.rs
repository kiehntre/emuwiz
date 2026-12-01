//! Paths in EmuWiz's own JSON records. An ordinary path is its text, as it
//! always was. One that is not UTF-8 is `hex:` and its bytes, and so is one
//! that would otherwise read as such.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const MARK: &str = "hex:";

fn encode(path: &Path) -> String {
    match path.to_str() {
        Some(text) if !text.starts_with(MARK) => text.to_string(),
        _ => path
            .as_os_str()
            .as_bytes()
            .iter()
            .fold(MARK.to_string(), |text, byte| format!("{text}{byte:02x}")),
    }
}

/// Text that is no such record is a plain path.
fn decode(text: String) -> PathBuf {
    let bytes = text.strip_prefix(MARK).and_then(|hex| {
        let digits: Option<Vec<u8>> = hex
            .chars()
            .map(|digit| digit.to_digit(16).map(|digit| digit as u8))
            .collect();
        let digits = digits.filter(|digits| digits.len().is_multiple_of(2))?;
        Some(
            digits
                .chunks_exact(2)
                .map(|pair| pair[0] << 4 | pair[1])
                .collect(),
        )
    });
    match bytes {
        Some(bytes) => OsString::from_vec(bytes).into(),
        None => text.into(),
    }
}

pub(crate) mod one {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&encode(path))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<PathBuf, D::Error> {
        String::deserialize(from).map(decode)
    }
}

pub(crate) mod keys {
    use super::*;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer, V: Serialize>(
        map: &BTreeMap<PathBuf, V>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        to.collect_map(map.iter().map(|(path, value)| (encode(path), value)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, V: Deserialize<'de>>(
        from: D,
    ) -> Result<BTreeMap<PathBuf, V>, D::Error> {
        let map = BTreeMap::<String, V>::deserialize(from)?;
        Ok(map
            .into_iter()
            .map(|(text, value)| (decode(text), value))
            .collect())
    }
}

pub(crate) mod values {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<String, PathBuf>,
        to: S,
    ) -> Result<S::Ok, S::Error> {
        to.collect_map(map.iter().map(|(key, path)| (key, encode(path))))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        from: D,
    ) -> Result<BTreeMap<String, PathBuf>, D::Error> {
        let map = BTreeMap::<String, String>::deserialize(from)?;
        Ok(map
            .into_iter()
            .map(|(key, text)| (key, decode(text)))
            .collect())
    }
}
