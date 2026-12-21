//! An OS file lock (`flock`) with a time limit. One of the two modules with `unsafe`.

#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt; // `mode`, `custom_flags`
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// An exclusive lock on a file, released when dropped (and by the system if the process
/// dies, so a crash never leaves a stale lock).
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// Takes the lock on `path` (made, owner-only, when absent), waiting up to `wait`.
    /// `ErrorKind::TimedOut` when someone else holds it for that long. A path that is a
    /// symbolic link is refused (`O_NOFOLLOW`).
    pub fn acquire(path: &Path, wait: Duration) -> io::Result<FileLock> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let started = Instant::now();
        loop {
            // SAFETY: `fd` is the open descriptor of `file`, which outlives the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(FileLock { file });
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EWOULDBLOCK) => {}
                Some(libc::EINTR) => continue,
                _ => return Err(err),
            }
            if started.elapsed() >= wait {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "cache lock busy"));
            }
            sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: as above; closing the file would release it too.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
