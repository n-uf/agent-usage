//! The files of the v2 exchange (`contract/v2/README.md`, "Files"): one record per seat and
//! product under the root of whoever wrote it.
//!
//! ```text
//! <root>/readings/v2/<product>/<vendor>/<rest of the seat key>.json
//! ```
//!
//! - **An owner writes only under its own root**, and a reader never makes a folder: an app that
//!   was removed is not brought back by another one looking for its readings.
//! - Every segment of the path comes from a value that passed its grammar (a slug, a
//!   [`SeatKey`]), so no path is ever built from unchecked text.
//! - Below the root every folder must be a plain one of this user's that others cannot write
//!   to, and files are opened without following a link.
//! - A write is a temporary file in the same folder, flushed and renamed over the target, so a
//!   reader sees the old record or the new one. A record of a newer format is left alone.

use crate::paths::{make_private_below, own_folder, without_slash};
use agent_usage_model::v2::{
    seat::is_slug, CheckOutcome, RecordError, RecordV2, SeatKey, MAX_RECORD_BYTES, SCHEMA_VERSION,
};
use serde_json::Value;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Where records are, under a root.
const READINGS: &str = "readings/v2";

/// A temporary file older than this was left by a process that died mid-write.
const STALE_TMP: Duration = Duration::from_secs(600);

/// Why a record was not written. The words hold no path.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreError {
    /// The record breaks the contract.
    Invalid(RecordError),
    /// There is a record of a newer format: a newer program's, which this one must not erase.
    NewerFormat,
    /// The folder or the file could not be used.
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Invalid(e) => write!(f, "invalid record: {e}"),
            StoreError::NewerFormat => f.write_str("a record of a newer format is there"),
            StoreError::Io(e) => write!(f, "store: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> StoreError {
        StoreError::Io(e.to_string())
    }
}

/// The folders below the root and the file's name.
fn location(seat_key: &SeatKey, product: &str) -> Result<(String, String), StoreError> {
    if !is_slug(product) {
        return Err(StoreError::Invalid(RecordError::Bad("product")));
    }
    Ok((
        format!("{READINGS}/{product}/{}", seat_key.vendor()),
        format!("{}.json", seat_key.file_stem()),
    ))
}

/// The file a record is kept in.
pub fn record_path(root: &Path, seat_key: &SeatKey, product: &str) -> Result<PathBuf, StoreError> {
    let (folders, file) = location(seat_key, product)?;
    Ok(root.join(folders).join(file))
}

/// The record under `root`, or `None`: none, not readable, of another version, filed under
/// another name, or in a place that is not safe to read. Makes nothing.
pub fn read_record(root: &Path, seat_key: &SeatKey, product: &str) -> Option<RecordV2> {
    if !root.is_absolute() {
        return None;
    }
    let (folders, file) = location(seat_key, product).ok()?;
    let mut path = without_slash(root);
    own_folder(&path).ok()?;
    for part in folders.split('/') {
        path.push(part);
        own_folder(&path).ok()?;
    }
    let record = RecordV2::from_value(&read_json(&path.join(file))?).ok()?;
    (record.seat_key == *seat_key && record.product == product).then_some(record)
}

/// The products and seats that `root` has a file for, by the files' names alone: whether a file is a
/// record is [`read_record`]'s to say. Names that are not the contract's, and folders that are not
/// safe to read, are left out. Makes nothing.
pub(crate) fn record_names(root: &Path) -> Vec<(String, SeatKey)> {
    // the names in a plain folder of this user's
    fn names(dir: &Path) -> Vec<String> {
        if own_folder(dir).is_err() {
            return Vec::new();
        }
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        entries
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    }
    let mut out = Vec::new();
    if !root.is_absolute() {
        return out;
    }
    let mut readings = without_slash(root);
    if own_folder(&readings).is_err() {
        return out;
    }
    for part in READINGS.split('/') {
        readings.push(part);
        if own_folder(&readings).is_err() {
            return out;
        }
    }
    for product in names(&readings).into_iter().filter(|p| is_slug(p)) {
        let vendors = readings.join(&product);
        for vendor in names(&vendors).into_iter().filter(|v| is_slug(v)) {
            for file in names(&vendors.join(&vendor)) {
                let key = file
                    .strip_suffix(".json")
                    .and_then(|stem| SeatKey::parse(&format!("{vendor}/{stem}")).ok());
                out.extend(key.map(|k| (product.clone(), k)));
            }
        }
    }
    out
}

/// A file's JSON: a regular file of this user's of a sane size, opened without following a link
/// or waiting on a pipe.
fn read_json(path: &Path) -> Option<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != crate::process::effective_uid()
        || meta.mode() & 0o022 != 0
        || meta.len() > MAX_RECORD_BYTES as u64
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    // it may grow while it is read
    file.take(MAX_RECORD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_RECORD_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// The record as others may read it: that the source gave nothing just now, and not that it was
/// this user's own access that failed ([`CheckOutcome::is_local`]).
fn for_others(record: &RecordV2) -> RecordV2 {
    let mut shared = record.clone();
    for c in &mut shared.checks {
        if c.outcome.is_local() {
            c.outcome = CheckOutcome::Unavailable;
            c.failure_stage = None;
        }
    }
    shared
}

/// Writes `record` under its owner's `root` (made, owner-only, when absent), an outcome about
/// this user's own access as `unavailable`. `still_true` is asked last, with the new file complete
/// beside the old one: the account may have been switched while it was written. `Ok(false)`: it
/// said no, and nothing changed.
///
/// Call with the owner's write lock held ([`crate::reader_v2`] does).
pub fn write_record(
    root: &Path,
    record: &RecordV2,
    still_true: &dyn Fn() -> bool,
) -> Result<bool, StoreError> {
    record.validate().map_err(StoreError::Invalid)?;
    if !root.is_absolute() {
        return Err(StoreError::Io("the root is not absolute".into()));
    }
    let mut text = for_others(record).to_value().to_string();
    text.push('\n');
    if text.len() > MAX_RECORD_BYTES {
        return Err(StoreError::Invalid(RecordError::Bad("size")));
    }
    let root = without_slash(root);
    if fs::symlink_metadata(&root).is_err() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
    }
    own_folder(&root)?;
    let (folders, file) = location(&record.seat_key, &record.product)?;
    let dir = make_private_below(&root, &folders)?;
    let path = dir.join(file);
    if let Some(there) = read_json(&path) {
        let version = there.get("schemaVersion").and_then(Value::as_i64);
        if version.is_some_and(|v| v > SCHEMA_VERSION) {
            return Err(StoreError::NewerFormat);
        }
    }
    remove_stale_temporaries(&dir);
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp.{}.{n}", std::process::id()));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if !still_true() {
            return Ok(false);
        }
        // (a link in the target's place is replaced, not followed)
        fs::rename(&tmp, &path)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn remove_stale_temporaries(dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > STALE_TMP);
        if old && e.file_name().to_string_lossy().starts_with(".tmp.") {
            let _ = fs::remove_file(e.path());
        }
    }
}
