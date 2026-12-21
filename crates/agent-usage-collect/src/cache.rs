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
//! - Files are `0600`, the directory `0700`. No token is ever written.

use crate::clock::Clock;
use crate::file::{self, Entry};
use crate::lock::FileLock;
use crate::sha256::sha256_hex;
use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Entries larger than this are not read (a real one is under 2 KB).
const MAX_ENTRY_BYTES: u64 = 256 * 1024;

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
    /// How long to wait for another process's refresh before fetching without the cache.
    pub lock_wait: Duration,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            max_age: 60.0,
            attempt_gap: 5.0,
            honour_next_try: true,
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

    /// The entry may be served at `now`.
    pub fn serves(&self, e: &Entry, now: f64) -> bool {
        let age = |t: f64| now - t;
        let good_and_young = e.is_ok()
            && e.record
                .updated_at
                .is_some_and(|t| (0.0..self.max_age).contains(&age(t)));
        let waiting = self.honour_next_try && e.record.next_try.is_some_and(|t| t > now);
        let just_tried = (0.0..self.attempt_gap).contains(&age(e.written_at));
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
    /// This call fetched but could not take the lock or write the file: nothing was shared.
    FetchedUnshared,
}

/// What [`Cache::refresh`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct Refreshed {
    pub entry: Entry,
    pub served: Served,
    /// Why the entry was not written, when it was fetched and not shared.
    pub problem: Option<String>,
}

/// A cache directory.
#[derive(Clone, Debug)]
pub struct Cache {
    dir: PathBuf,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl Cache {
    /// The cache in `dir` (made, owner-only, when absent).
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Cache> {
        let dir = dir.into();
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        Ok(Cache { dir })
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

    /// The entry for `key`, or `None` (none yet, unreadable, another version). Takes no lock.
    pub fn read(&self, key: &str, now: f64) -> Option<Entry> {
        let path = self.path(key).ok()?;
        let meta = fs::metadata(&path).ok()?;
        if meta.len() > MAX_ENTRY_BYTES {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        file::decode(&value, now)
    }

    /// Writes the entry atomically: a temporary file next to it, flushed, renamed over it.
    /// Readers see the old entry or this one. Call with the key's lock held when other
    /// processes may refresh.
    pub fn write(&self, entry: &Entry) -> io::Result<()> {
        let path = self.path(&entry.key)?;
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
        self.refresh_with(key, policy, clock, || (fetch(), true))
    }

    /// Like [`Cache::refresh`], but `fetch` also says whether what it read is the seat's to
    /// share: a rejected sign-in, say, is one process's own and is returned but not written.
    pub fn refresh_with<F>(
        &self,
        key: &str,
        policy: &Policy,
        clock: &dyn Clock,
        fetch: F,
    ) -> Refreshed
    where
        F: FnOnce() -> (Entry, bool),
    {
        let serve = |entry: Entry| Refreshed {
            entry,
            served: Served::Cache,
            problem: None,
        };
        let serves = |e: &Entry| policy.serves(e, clock.now());
        if let Some(e) = self.read(key, clock.now()) {
            if serves(&e) {
                return serve(e);
            }
        }
        let stamp = |mut entry: Entry| {
            entry.key = key.to_string();
            entry.written_at = clock.now();
            entry
        };
        let guard = match self.lock(key, policy.lock_wait) {
            Ok(g) => g,
            Err(e) => {
                // the holder may have finished just as the wait ended
                if let Some(e2) = self.read(key, clock.now()) {
                    if serves(&e2) {
                        return serve(e2);
                    }
                }
                return Refreshed {
                    entry: stamp(fetch().0),
                    served: Served::FetchedUnshared,
                    problem: Some(format!("cache lock: {e}")),
                };
            }
        };
        // the process that held the lock has probably refreshed it
        if let Some(e) = self.read(key, clock.now()) {
            if serves(&e) {
                return serve(e);
            }
        }
        let (entry, share) = fetch();
        let entry = stamp(entry);
        let problem = if share {
            self.write(&entry)
                .err()
                .map(|e| format!("cache write: {e}"))
        } else {
            None
        };
        drop(guard);
        Refreshed {
            entry,
            served: if share && problem.is_none() {
                Served::Fetched
            } else {
                Served::FetchedUnshared
            },
            problem,
        }
    }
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
