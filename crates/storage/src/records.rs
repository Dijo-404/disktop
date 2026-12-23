use disktop_core::domain::paths::RawPath;
use disktop_core::domain::sizes::parse_decimal_bytes;
use disktop_core::{Error, Result};
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

use crate::files::read_own_file;

pub const PRIVATE_FILE_MODE: u32 = 0o600;
pub const MAX_RECORD_BYTES: u64 = 64 * 1024 * 1024;
const SUFFIX: &str = ".json";

pub fn is_safe_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn record_file(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}{SUFFIX}"))
}

pub fn record_ids(directory: &Path) -> Result<Vec<String>> {
    let entries = match directory.read_dir() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(failed(directory))?,
    };
    let mut ids = Vec::new();
    for entry in entries {
        let name = entry.map_err(failed(directory))?.file_name();
        let id = name.to_str().and_then(|name| name.strip_suffix(SUFFIX));
        if let Some(id) = id.filter(|id| is_safe_id(id)) {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

pub fn read_record(directory: &Path, id: &str) -> Option<Value> {
    let path = is_safe_id(id).then(|| record_file(directory, id))?;
    let source = read_own_file(&path, MAX_RECORD_BYTES, false).ok()?;
    serde_json::from_str(&source).ok()
}

pub fn remove_record(directory: &Path, id: &str) -> Result<()> {
    let path = record_file(directory, id);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed(&path)(error)),
        _ => Ok(()),
    }
}

pub fn failed(path: &Path) -> impl Fn(io::Error) -> Error {
    move |error| Error::Internal(format!("{}: {error}", path.display()))
}

pub fn text(value: Option<&Value>) -> Option<String> {
    value?.as_str().map(String::from)
}

pub fn number(value: Option<&Value>) -> Option<u64> {
    parse_decimal_bytes(value?.as_str()?).ok()
}

pub fn path(value: Option<&Value>) -> Option<RawPath> {
    RawPath::from_base64(value?.as_str()?).ok()
}

pub fn list<T>(
    value: Option<&Value>,
    read: impl Fn(Option<&Value>) -> Option<T>,
) -> Option<Vec<T>> {
    let values = value?.as_array()?;
    values.iter().map(|value| read(Some(value))).collect()
}

pub fn optional<T>(
    record: &Map<String, Value>,
    key: &str,
    read: impl Fn(Option<&Value>) -> Option<T>,
) -> Option<Option<T>> {
    match record.get(key) {
        None => Some(None),
        value => read(value).map(Some),
    }
}
