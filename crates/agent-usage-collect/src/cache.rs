//! The shared cache: one secret-free file per seat or profile, under a directory the host
//! gives, with an OS file lock, so that several local processes embedding this core refresh
//! once.
//!
//! ```text
//! <dir>/<key>.json   the entry (a usage-contract status record + `cache`, see `file`)
//! <dir>/<key>.lock   the lock file (empty, never deleted)
//! ```
//!
//! - **Readers take no lock.** A write is a temporary file in the same directory, flushed and
//!   renamed over the entry, so a reader sees the old file or the new one, never half of one.
//!   [`Cache::read`] is one file read and one JSON parse (well under 5 ms).
//! - **Refreshing takes the lock.** [`Cache::refresh`] looks at the entry; when it is good
//!   enough (see [`Policy`]) it is served as it is. Otherwise the caller takes `flock` on the
//!   key's lock file, looks again (the process that held the lock has probably refreshed it),
//!   and only then fetches, writes and unlocks. N processes that all find the entry old at
//!   the same moment make one request; the other N-1 serve what it wrote. A crash releases
//!   the lock (the kernel does), so no lock goes stale.
//! - **A backoff is shared.** An entry written after a busy answer carries `nextTry`; every
//!   process honours it (unless a refresh was asked for) instead of asking again.
//! - **A lock that cannot be had is "busy elsewhere".** When another process holds the key's
//!   lock for the whole wait, [`Cache::refresh`] does not fetch on its own (that would be the
//!   duplicate request the lock exists to prevent): it serves what an entry says if one has
//!   appeared, else answers [`Served::Busy`].
//! - Files are `0600`, the directory `0700`. No token is ever written. The directory must be
//!   the host's own and nobody else's to write to: [`Cache::open`] refuses one that is a link,
//!   is not ours or is writable by group or others. Files are opened with `O_NOFOLLOW`.
//! - **The folder is the cache's alone**: give it a folder of its own, never the folder an
//!   other tool reads usage files from (cl_audit's widget reads `usage-n-uf/status`, and that
//!   folder stays what its widget reads: its files are never the cache's to replace). A write
//!   refuses to replace a file that holds JSON without a `cache` object, and a file of a newer
//!   `cache.version` than this build's.

use crate::clock::Clock;
use crate::file::{self, Entry};
use crate::lock::FileLock;
use crate::process::effective_uid;
use crate::sha256::sha256_hex;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Entries larger than this are not read (a real one is under 2 KB).
const MAX_ENTRY_BYTES: u64 = 256 * 1024;

/// A temporary file older than this is a leftover of a process that died mid-write.
const STALE_TMP: Duration = Duration::from_secs(600);

/// A clock a little ahead of another process's is not a reason to refetch: an entry up to this
/// many seconds "from the future" counts as written now.
pub const CLOCK_SKEW: f64 = 5.0;

/// When an entry is good enough to serve instead of asking again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// A good entry whose numbers were read less than this many seconds ago is served.
    pub max_age: f64,
    /// Any entry written less than this many seconds ago is served, good or failed: after a
    /// failure the next process does not hammer the endpoint at once.
    pub attempt_gap: f64,
    /// An entry whose `nextTry` is still ahead is served (the shared backoff).
    pub honour_next_try: bool,
    /// A `nextTry` further ahead than this is not believed (a wrong clock, or a file from
    /// another machine, would otherwise silence every reader): the reader's own cap on a busy
    /// wait (`Timing::busy_wait_cap`, 600 s).
    pub busy_wait_cap: f64,
    /// How long to wait for another process's refresh before answering "busy elsewhere".
    pub lock_wait: Duration,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            max_age: 60.0,
            attempt_gap: 5.0,
            honour_next_try: true,
            busy_wait_cap: 600.0,
            lock_wait: Duration::from_secs(30),
        }
    }
}

impl Policy {
    /// "Refresh now": a good entry only a moment old is still served (so two windows both
    /// asking at once make one request), nothing else is.
    pub fn forced() -> Policy {
        Policy {
            max_age: 2.0,
            attempt_gap: 2.0,
            honour_next_try: false,
            ..Policy::default()
        }
    }

    /// The entry may be served at `now`. A small negative age (another process's clock a few
    /// seconds ahead, up to [`CLOCK_SKEW`]) counts as zero; a larger one is not trusted.
    pub fn serves(&self, e: &Entry, now: f64) -> bool {
        let young = |t: f64, limit: f64| (-CLOCK_SKEW..limit).contains(&(now - t));
        let good_and_young =
            e.is_ok() && e.record.updated_at.is_some_and(|t| young(t, self.max_age));
        let waiting = self.honour_next_try
            && e.record
                .next_try
                .is_some_and(|t| t > now && t - now <= self.busy_wait_cap);
        let just_tried = young(e.written_at, self.attempt_gap);
        good_and_young || waiting || just_tried
    }
}

/// How a [`Cache::refresh`] was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Served {
    /// An entry already there (another process's, or an earlier one of ours) was good enough.
    Cache,
    /// This call fetched, and wrote the entry.
    Fetched,
    /// This call fetched but could not write the file: the numbers are its own, nothing was
    /// shared.
    FetchedUnshared,
    /// Another process held the key's lock for the whole wait and no usable entry appeared:
    /// nothing was fetched (a second request would be the duplicate the lock prevents). Ask
    /// again later.
    Busy,
}

/// What [`Cache::refresh`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct Refreshed {
    /// What was served or fetched; `None` only for [`Served::Busy`].
    pub entry: Option<Entry>,
    pub served: Served,
    /// Why the entry was not written (or the lock not had), when it was not shared.
    pub problem: Option<String>,
}

/// A cache directory.
#[derive(Clone, Debug)]
pub struct Cache {
    dir: PathBuf,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl Cache {
    /// The cache in `dir` (made, owner-only, when absent). The folder must be a plain folder
    /// (not a link) that this process's user owns and that neither group nor others can write
    /// to: otherwise `PermissionDenied`. Temporary files a process left behind when it died
    /// mid-write are removed.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Cache> {
        // (without a trailing slash: `link/` is looked at through the link, `link` is the link)
        let dir: PathBuf = dir.into().components().collect();
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let meta = fs::symlink_metadata(&dir)?;
        let refuse = |why: &str| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                why.to_string(),
            ))
        };
        if !meta.file_type().is_dir() {
            return refuse("the cache folder is a link or not a folder");
        }
        if meta.uid() != effective_uid() {
            return refuse("the cache folder belongs to another user");
        }
        if meta.mode() & 0o022 != 0 {
            return refuse("the cache folder can be written to by others");
        }
        let cache = Cache { dir };
        cache.remove_stale_temporaries();
        Ok(cache)
    }

    /// Removes `.tmp.*` files older than [`STALE_TMP`] (a write takes milliseconds).
    fn remove_stale_temporaries(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().starts_with(".tmp.") {
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age > STALE_TMP);
            if old {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file name stem for a key: letters, digits, `.`, `_` and `-` as they are, every
    /// other byte as `%xx`, a long key cut and given a hash. Two keys never share a stem.
    pub fn stem(key: &str) -> io::Result<String> {
        if key.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty cache key",
            ));
        }
        let mut out = String::new();
        for (i, b) in key.bytes().enumerate() {
            let plain = b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || (b == b'.' && i > 0);
            if plain {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02x}"));
            }
        }
        if out.len() > 120 {
            let hash = &sha256_hex(key.as_bytes())[..16];
            let mut cut = 96;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            // never cut inside a %xx
            if let Some(p) = out[..cut].rfind('%') {
                if p + 3 > cut {
                    cut = p;
                }
            }
            out = format!("{}~{hash}", &out[..cut]);
        }
        Ok(out)
    }

    /// The entry file for a key.
    pub fn path(&self, key: &str) -> io::Result<PathBuf> {
        Ok(self.dir.join(format!("{}.json", Self::stem(key)?)))
    }

    fn lock_path(&self, key: &str) -> io::Result<PathBuf> {
        Ok(self.dir.join(format!("{}.lock", Self::stem(key)?)))
    }

    /// The entry for `key`, or `None` (none yet, unreadable, another version, not a regular
    /// file, or one that says it is filed under another key). Takes no lock.
    pub fn read(&self, key: &str, now: f64) -> Option<Entry> {
        let value = read_json(&self.path(key).ok()?)?;
        let entry = file::decode(&value, now)?;
        (entry.key == key).then_some(entry)
    }

    /// Writes the entry atomically: a temporary file next to it, flushed, renamed over it.
    /// Readers see the old entry or this one. Call with the key's lock held when other
    /// processes may refresh.
    ///
    /// Refuses (`PermissionDenied`) to replace a file that is not a cache entry of this
    /// version or an older one: JSON without a `cache` object (another tool's file), or an
    /// entry of a newer `cache.version` (a newer build's, which this one cannot read and
    /// must not erase).
    pub fn write(&self, entry: &Entry) -> io::Result<()> {
        let path = self.path(&entry.key)?;
        if let Some(existing) = read_json(&path) {
            match existing.get("cache") {
                Some(c) if c.is_object() => {
                    if c.get("version").and_then(serde_json::Value::as_u64) > Some(file::VERSION) {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "the entry is a newer version's; not replaced",
                        ));
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "the file is not a cache entry (no `cache` object); not replaced",
                    ))
                }
            }
        }
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self.dir.join(format!(".tmp.{}.{n}", std::process::id()));
        let result = (|| {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            let mut text = serde_json::to_string(&file::encode(entry))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            text.push('\n');
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            fs::rename(&tmp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Takes the key's lock, waiting up to `wait`.
    pub fn lock(&self, key: &str, wait: Duration) -> io::Result<FileLock> {
        FileLock::acquire(&self.lock_path(key)?, wait)
    }

    /// Removes the entry (the lock file stays: removing a lock file others may hold open
    /// would let two processes lock two different files).
    pub fn remove(&self, key: &str) -> io::Result<()> {
        match fs::remove_file(self.path(key)?) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The entry for `key`, fetched at most once among the processes that ask at the same
    /// time: served from the cache when it is good enough under `policy`, otherwise
    /// `fetch` runs with the key's lock held and its entry is written for the others.
    /// `fetch` returns the entry as read (its key and `written_at` are set here).
    pub fn refresh<F>(&self, key: &str, policy: &Policy, clock: &dyn Clock, fetch: F) -> Refreshed
    where
        F: FnOnce() -> Entry,
    {
        self.refresh_with(key, policy, clock, |_| (fetch(), true))
    }

    /// Like [`Cache::refresh`], but `fetch` is given the entry that was there (read under the
    /// lock, for the numbers a failed read carries over) and also says whether what it read is
    /// the seat's to share: a rejected sign-in, say, is one process's own and is returned but
    /// not written. The lock is released before this returns.
    pub fn refresh_with<F>(
        &self,
        key: &str,
        policy: &Policy,
        clock: &dyn Clock,
        fetch: F,
    ) -> Refreshed
    where
        F: FnOnce(Option<&Entry>) -> (Entry, bool),
    {
        self.refresh_if(key, policy, clock, |_| true, fetch)
    }

    /// Like [`Cache::refresh_with`], with `acceptable`: an entry is served only when it is
    /// good enough under `policy` **and** `acceptable` says so (the caller's own checks: that
    /// the entry's account is the one asked for, that it is newer than what the caller holds).
    pub fn refresh_if<F>(
        &self,
        key: &str,
        policy: &Policy,
        clock: &dyn Clock,
        acceptable: impl Fn(&Entry) -> bool,
        fetch: F,
    ) -> Refreshed
    where
        F: FnOnce(Option<&Entry>) -> (Entry, bool),
    {
        let serve = |entry: Entry| Refreshed {
            entry: Some(entry),
            served: Served::Cache,
            problem: None,
        };
        let serves = |e: &Entry| acceptable(e) && policy.serves(e, clock.now());
        if let Some(e) = self.read(key, clock.now()) {
            if serves(&e) {
                return serve(e);
            }
        }
        let guard = match self.lock(key, policy.lock_wait) {
            Ok(g) => g,
            Err(e) if e.kind() != io::ErrorKind::TimedOut => {
                // the lock could not be made or taken (a folder that cannot be written to, a
                // lock file that is not a file): nobody is "busy elsewhere", so the read is
                // made, for this caller only, and the problem is said
                let previous = self.read(key, clock.now());
                if let Some(p) = &previous {
                    if serves(p) {
                        return serve(p.clone());
                    }
                }
                let (mut entry, _) = fetch(previous.as_ref());
                entry.key = key.to_string();
                entry.written_at = clock.now();
                return Refreshed {
                    entry: Some(entry),
                    served: Served::FetchedUnshared,
                    problem: Some(format!("cache lock: {e}")),
                };
            }
            Err(e) => {
                // the holder may have finished just as the wait ended
                if let Some(e2) = self.read(key, clock.now()) {
                    if serves(&e2) {
                        return serve(e2);
                    }
                }
                // someone else is reading it: a second request is not ours to make
                return Refreshed {
                    entry: None,
                    served: Served::Busy,
                    problem: Some(format!("cache lock: {e}")),
                };
            }
        };
        // the process that held the lock has probably refreshed it
        let previous = self.read(key, clock.now());
        if let Some(e) = &previous {
            if serves(e) {
                return serve(e.clone());
            }
        }
        let (mut entry, share) = fetch(previous.as_ref());
        entry.key = key.to_string();
        entry.written_at = clock.now();
        let problem = if share {
            self.write(&entry)
                .err()
                .map(|e| format!("cache write: {e}"))
        } else {
            None
        };
        drop(guard);
        Refreshed {
            entry: Some(entry),
            served: if share && problem.is_none() {
                Served::Fetched
            } else {
                Served::FetchedUnshared
            },
            problem,
        }
    }
}

/// A file's JSON: opened without following a link, a regular file of a sane size, parsed.
fn read_json(path: &Path) -> Option<serde_json::Value> {
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_are_file_safe_and_distinct() {
        assert_eq!(Cache::stem("acct-1/org-2").unwrap(), "acct-1%2forg-2");
        assert_eq!(Cache::stem(".hidden").unwrap(), "%2ehidden");
        assert_eq!(Cache::stem("a b").unwrap(), "a%20b");
        assert_ne!(Cache::stem("a/b").unwrap(), Cache::stem("a%2fb").unwrap());
        assert!(Cache::stem("").is_err());
        let long = "x".repeat(300);
        let s = Cache::stem(&long).unwrap();
        assert!(s.len() <= 120 && s.contains('~'));
        let other = format!("{}y", "x".repeat(299));
        assert_ne!(s, Cache::stem(&other).unwrap());
    }

    #[test]
    fn policy_serves_young_good_entries_backoff_and_a_just_made_attempt() {
        let p = Policy::default();
        let mut e = Entry::new("k", "ok", None, 1000.0);
        e.record.updated_at = Some(1000.0);
        assert!(p.serves(&e, 1030.0));
        assert!(!p.serves(&e, 1061.0));
        // a failure is served only within the attempt gap, or while its backoff runs
        let mut f = Entry::new("k", "rateLimited", None, 1000.0);
        assert!(p.serves(&f, 1004.0));
        assert!(!p.serves(&f, 1006.0));
        f.record.next_try = Some(1120.0);
        assert!(p.serves(&f, 1100.0));
        assert!(!p.serves(&f, 1121.0));
        assert!(!Policy::forced().serves(&f, 1100.0));
    }
}
