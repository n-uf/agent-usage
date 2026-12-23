//! One bounded run of a vendor's own command that prints an answer and ends: no input, no
//! shell, a process group of its own that is gone when this returns.

use crate::cli::TempDir;
use crate::locate::is_executable;
use crate::process::{leader, reap, signal_group, spawn, wait_ended, Leader};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::thread;
use std::time::Duration;

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunEnd {
    /// By itself, with this status (the signal's number when `signaled`).
    Exited {
        status: i32,
        signaled: bool,
    },
    TimedOut,
    /// It printed more than the caller takes.
    TooMuch,
    CouldNotStart,
}

/// What a run printed, and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub output: Vec<u8>,
    pub end: RunEnd,
}

/// Runs `program` (an absolute path) with exactly `env`, its input closed, in a temporary folder
/// of its own, for at most `timeout`; its output is read up to `max` bytes. Whatever it left in
/// its group is killed before this returns.
pub fn run(
    program: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    timeout: Duration,
    max: usize,
) -> Ran {
    let ended = |output, end| Ran { output, end };
    let nothing = || ended(Vec::new(), RunEnd::CouldNotStart);
    if !is_executable(program) {
        return nothing();
    }
    let Ok(work) = TempDir::make() else {
        return nothing();
    };
    let Ok(child) = spawn(program, args, env, &work.0) else {
        return nothing();
    };
    let pid = child.pid;
    drop(child.stdin); // it reads the end of its input at once: nobody will answer a question
    let out = File::from(child.stdout);
    let (tx, rx) = channel();
    let reader = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let read = out.take(max as u64 + 1).read_to_end(&mut bytes);
        let _ = tx.send(read.map(|_| bytes));
    });
    let answer = match &reader {
        Ok(_) => rx.recv_timeout(timeout),
        Err(_) => Err(RecvTimeoutError::Disconnected),
    };
    // it closed its output: a moment to end by itself, so that its status is its own
    let whole = matches!(&answer, Ok(Ok(bytes)) if bytes.len() <= max);
    let stopped = whole && wait_ended(pid, Duration::from_millis(500)) != Leader::Running;
    if !stopped {
        signal_group(pid, libc::SIGKILL);
        wait_ended(pid, Duration::from_secs(2));
    }
    if leader(pid) == Leader::Ended {
        signal_group(pid, libc::SIGKILL);
    }
    let status = reap(pid);
    let status = match status {
        Some(s) => RunEnd::Exited {
            status: s.code().or_else(|| s.signal()).unwrap_or(-1),
            signaled: s.signal().is_some(),
        },
        // a host that reaps its children by itself leaves no status to read
        None => RunEnd::Exited {
            status: 0,
            signaled: false,
        },
    };
    match answer {
        Ok(Ok(bytes)) if bytes.len() > max => ended(Vec::new(), RunEnd::TooMuch),
        Ok(Ok(bytes)) if stopped => ended(bytes, status),
        // the answer is whole though the program had to be stopped
        Ok(Ok(bytes)) => ended(
            bytes,
            RunEnd::Exited {
                status: 0,
                signaled: false,
            },
        ),
        Err(RecvTimeoutError::Timeout) => ended(Vec::new(), RunEnd::TimedOut),
        _ => nothing(),
    }
}
