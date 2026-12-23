//! The fallback: ask the installed `claude` for the numbers.
//!
//! Port of cl_audit's `ClaudeUsageAsk` and cl_kit's `ClaudeAsk` (Run/ClaudeAsk.swift). When a
//! direct read fails (busy, a server error, an odd reply), Claude Code, signed in to the same
//! profile folder, is asked for the same numbers: one `claude -p` run with stream-json in and
//! out, the profile's folder as `CLAUDE_CONFIG_DIR` (and a fresh temporary folder as its
//! working folder, never the profile's), two control requests on its input, `initialize` (its
//! account) and `get_usage` (the numbers). Nothing is sent to a model and nothing is kept: no
//! session, no tools, no MCP servers, no settings files, no slash commands, no hooks.
//! No token of ours is involved: Claude Code uses the folder's own sign-in.
//!
//! The run ends once both requests are answered (with `initialize` waited for no longer than
//! [`INITIALIZE_GRACE`] after the numbers), on `claude`'s end, or after `timeout`. Then it is
//! stopped step by step, each step `grace` after the last: its input closed (a stream-json
//! `claude` ends at the end of its input), SIGTERM to its process group, SIGKILL to its group.
//! `claude` is started with `posix_spawn` (`process::spawn`): none of the host's other
//! descriptors reach it and SIGTERM works whatever the host did to signals. A leader someone else
//! reaped is never signalled (its pid may be a stranger's). A run asks "still wanted?" once it
//! holds the gate ([`ask_if`]). At most one run at a time in this process (cl_audit's queue). The
//! executable's path is the
//! host's: nothing here searches for `claude` (see [`crate::locate`] for the file-only places
//! cl_audit knows).

use crate::clock::Clock;
use crate::environment;
use crate::locate::is_executable;
use crate::process::{self, leader, no_sigpipe, reap, signal_group, wait_ended, Leader};
use agent_usage_model::claude::usage::{self, LockedWindow};
use agent_usage_model::{Source, Usage};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{DirBuilder, File};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// `initialize`'s request id.
pub const INITIALIZE_ID: &str = "ask-1";
/// `get_usage`'s request id.
pub const USAGE_ID: &str = "ask-2";

/// `claude`'s arguments: stream-json in and out, nothing kept, nothing loaded, no tools, and
/// no hooks whatever the folder's settings, the plugins or a project would run.
pub const ARGUMENTS: [&str; 14] = [
    "-p",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--tools",
    "",
    "--setting-sources",
    "",
    "--disable-slash-commands",
    "--settings",
];
/// The value of `--settings` (the last argument).
pub const SETTINGS: &str = "{\"disableAllHooks\":true}";

/// How long `initialize`'s answer is still waited for once `get_usage` has answered.
pub const INITIALIZE_GRACE: Duration = Duration::from_secs(2);

/// The longest output line read (bytes): a longer one is dropped whole, never parsed. (cl_kit
/// reads up to 4 MB a line; a `get_usage` answer is a few kilobytes.)
pub const LINE_MAX: usize = 4 << 20;

/// What a run is told.
#[derive(Clone, Debug)]
pub struct AskConfig {
    /// The `claude` executable (an absolute path the host found).
    pub claude: PathBuf,
    /// The profile's folder as `CLAUDE_CONFIG_DIR`; `None`: Claude Code's default folder
    /// (the variable stays unset). A folder must be there and this user's own, and may be a
    /// link to such a folder ([`folder_ready`]); it is never made here.
    pub config_dir: Option<PathBuf>,
    /// The run is stopped after this long (cl_audit: 30 s).
    pub timeout: Duration,
    /// Each step of stopping it waits this long (cl_audit: 1.5 s).
    pub grace: Duration,
    /// The environment the allow-list is taken from; `None`: this process's.
    pub base_environment: Option<BTreeMap<String, String>>,
    /// How the numbers name their source (`Source::ClaudeCode`, the word "Claude Code").
    pub source: Source,
}

impl AskConfig {
    /// A run of `claude` with cl_audit's timeout, grace and source.
    pub fn new(claude: impl Into<PathBuf>) -> AskConfig {
        AskConfig {
            claude: claude.into(),
            config_dir: None,
            timeout: Duration::from_secs(30),
            grace: Duration::from_millis(1500),
            base_environment: None,
            source: Source::ClaudeCode,
        }
    }
}

/// How the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The `get_usage` answer came (an error answer counts: it said no).
    Answered,
    /// The time ran out with no answer.
    TimedOut,
    /// `claude` ended before answering.
    Exited,
    /// It could not start: not executable, the folder not there, the spawn failed.
    CouldNotStart,
}

/// How `claude` came to an end after the ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It ended before the ask stopped it.
    ByItself,
    /// It ended once its input was closed (the usual end).
    InputClosed,
    /// It ended on SIGTERM, `grace` after its input was closed.
    Terminated,
    /// It was killed (SIGKILL), `grace` after SIGTERM.
    Killed,
}

/// `initialize`'s account, as Claude Code says it (non-empty trimmed texts only; the
/// organisation by name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliAccount {
    pub email: Option<String>,
    pub organization: Option<String>,
}

/// What a run came to.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    /// The numbers, when it gave some.
    pub usage: Option<Usage>,
    /// Claude Code answered `get_usage` successfully with no limits at all (a folder whose
    /// account has no plan, or one with no sign-in). Never for a failed run or an error answer.
    pub no_limits: bool,
    /// The limits Claude Code says it refuses to go past now (`locked_reason`).
    pub locked_windows: Vec<LockedWindow>,
    /// `rate_limits_available`: whether the account has limits at all. `Some(true)` beside
    /// `no_limits` is an empty reply, `Some(false)` an account with none.
    pub rate_limits_available: Option<bool>,
    /// `initialize`'s account, when it came.
    pub account: Option<CliAccount>,
    pub end: End,
    /// How `claude` ended; `None` when it could not start.
    pub stop: Option<Stop>,
    /// Its exit status, or the signal's number when `signaled`.
    pub exit_status: Option<i32>,
    /// It ended by a signal (ours, or its own crash).
    pub signaled: bool,
}

impl Asked {
    fn failed_to_start() -> Asked {
        Asked {
            usage: None,
            no_limits: false,
            locked_windows: Vec::new(),
            rate_limits_available: None,
            account: None,
            end: End::CouldNotStart,
            stop: None,
            exit_status: None,
            signaled: false,
        }
    }
}

/// One run at a time in this process, across every profile.
static GATE: Mutex<()> = Mutex::new(());

/// The program's folder is there to run on: the default one always (`None`). Any other, and a
/// link to one, when what it resolves to is a folder of this user's that neither group nor
/// others can write to: a profile kept elsewhere and linked is one's own, a link into someone
/// else's folder is not. (`claude` is still given the path as it was, since it knows its
/// sign-in by that path.)
pub fn folder_ready(config_dir: Option<&Path>) -> bool {
    let Some(dir) = config_dir else { return true };
    std::fs::canonicalize(dir)
        .and_then(std::fs::metadata)
        .is_ok_and(|m| m.is_dir() && m.uid() == process::effective_uid() && m.mode() & 0o022 == 0)
}

/// Asks `claude` once. Blocks up to `timeout` plus the steps of stopping it: call off the
/// host's UI thread.
pub fn ask(cfg: &AskConfig, clock: &dyn Clock) -> Asked {
    ask_if(cfg, clock, || true).unwrap_or_else(Asked::failed_to_start)
}

/// Like [`ask`], but `wanted` is asked **once the run gate is held** (a run queued behind
/// another can wait a long time, and what it was for may be over by then: the profile was
/// switched, the reader stopped). `None`: no longer wanted, nothing was started.
pub fn ask_if(cfg: &AskConfig, clock: &dyn Clock, wanted: impl FnOnce() -> bool) -> Option<Asked> {
    let _one_at_a_time = GATE.lock().unwrap_or_else(|p| p.into_inner());
    if !wanted() {
        return None;
    }
    Some(run(cfg, clock))
}

/// The two request lines, in the order they are written.
pub fn request_lines() -> Vec<String> {
    vec![
        json!({"type": "control_request", "request_id": INITIALIZE_ID,
               "request": {"subtype": "initialize"}})
        .to_string(),
        json!({"type": "control_request", "request_id": USAGE_ID,
               "request": {"subtype": "get_usage", "skip_behaviors": true}})
        .to_string(),
    ]
}

/// An owner-only folder of a run's own, removed after it.
pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn make() -> std::io::Result<TempDir> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let name = format!(
            "agent-usage-ask-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(TempDir(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum Msg {
    Line(Value),
    End,
}

/// Reads `claude`'s output to its end: each line of at most `LINE_MAX` bytes that is a
/// `control_response` is handed over; every other line is dropped unparsed.
fn read_output(mut out: impl Read, tx: std::sync::mpsc::Sender<Msg>) {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut overlong = false;
    let send_line = |line: &[u8]| {
        if line.len() <= LINE_MAX && contains(line, b"control_response") {
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                let _ = tx.send(Msg::Line(v));
            }
        }
    };
    loop {
        let n = match out.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=nl).collect();
            if overlong {
                overlong = false; // the end of a line that grew past the cap goes with it
                continue;
            }
            send_line(&line[..line.len() - 1]);
        }
        if buf.len() > LINE_MAX {
            buf.clear();
            overlong = true;
        }
    }
    if !overlong && !buf.is_empty() {
        send_line(&buf);
    }
    let _ = tx.send(Msg::End);
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// `initialize`'s answer: its account (an answer with neither an account nor a model list
/// says nothing about who it is and is not an answer), or `None`.
fn initialize_account(line: &Value) -> Option<CliAccount> {
    let r = line.get("response")?;
    if line.get("type")?.as_str()? != "control_response"
        || r.get("request_id")?.as_str()? != INITIALIZE_ID
        || r.get("subtype").and_then(Value::as_str) == Some("error")
    {
        return None;
    }
    let answer = r.get("response")?.as_object()?;
    let account = answer.get("account").and_then(Value::as_object);
    if account.is_none() && !answer.get("models").is_some_and(Value::is_array) {
        return None;
    }
    let word = |k: &str| {
        account
            .and_then(|a| a.get(k))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(CliAccount {
        email: word("email"),
        organization: word("organization"),
    })
}

/// The line answers the request `id`, whatever it says.
fn answers(line: &Value, id: &str) -> bool {
    line.get("type").and_then(Value::as_str) == Some("control_response")
        && line
            .get("response")
            .and_then(|r| r.get("request_id"))
            .and_then(Value::as_str)
            == Some(id)
}

/// What came so far.
#[derive(Default)]
struct Heard {
    lines: Vec<Value>,
    account: Option<CliAccount>,
    /// `initialize` was answered, a refusal included: nothing more to wait for.
    initialize: bool,
    /// `get_usage` was.
    usage: bool,
}

impl Heard {
    fn take(&mut self, line: Value) {
        if let Some(a) = initialize_account(&line) {
            self.account = Some(a);
        }
        self.initialize |= answers(&line, INITIALIZE_ID);
        self.usage |= answers(&line, USAGE_ID);
        self.lines.push(line);
    }
}

fn run(cfg: &AskConfig, clock: &dyn Clock) -> Asked {
    if !is_executable(&cfg.claude) || !folder_ready(cfg.config_dir.as_deref()) {
        return Asked::failed_to_start();
    }
    let Ok(work) = TempDir::make() else {
        return Asked::failed_to_start();
    };
    let base = cfg
        .base_environment
        .clone()
        .unwrap_or_else(environment::current);
    let env = environment::make(&base, Some(&cfg.claude), cfg.config_dir.as_deref(), true);
    let mut args: Vec<&str> = ARGUMENTS.to_vec();
    args.push(SETTINGS);
    let Ok(child) = process::spawn(&cfg.claude, &args, &env, &work.0) else {
        return Asked::failed_to_start();
    };
    let pid = child.pid;
    let mut input = File::from(child.stdin);
    let out = File::from(child.stdout);
    no_sigpipe(input.as_raw_fd());
    let (tx, rx) = channel();
    // (a thread that cannot be made, which `thread::spawn` would panic on, must not leave the
    // child running: it is stopped and reaped here, and the ask is one that could not start)
    let Ok(reader) = thread::Builder::new().spawn(move || read_output(out, tx)) else {
        drop(input);
        signal_group(pid, libc::SIGKILL);
        wait_ended(pid, Duration::from_secs(2));
        if leader(pid) == Leader::Ended {
            signal_group(pid, libc::SIGKILL);
        }
        reap(pid);
        return Asked::failed_to_start();
    };
    // a program that ends before reading its input must not take the host with it: the write
    // fails with an error, which only means there will be no answer
    for line in request_lines() {
        if input.write_all(line.as_bytes()).is_err() || input.write_all(b"\n").is_err() {
            break;
        }
    }
    let _ = input.flush();
    let mut input = Some(input);

    // both answers are waited for: the numbers, and `initialize`'s word on whose they are, which
    // may come second. Once the numbers are there the other gets a short while more, within the
    // run's own time
    let mut until = Instant::now() + cfg.timeout;
    let mut heard = Heard::default();
    let mut output_ended = false;
    let mut timed_out = false;
    while !(heard.usage && heard.initialize) && !output_ended {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            timed_out = !heard.usage;
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Msg::Line(v)) => {
                let had_usage = heard.usage;
                heard.take(v);
                if heard.usage && !had_usage {
                    until = until.min(Instant::now() + INITIALIZE_GRACE);
                }
            }
            Ok(Msg::End) | Err(RecvTimeoutError::Disconnected) => output_ended = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    // the stop, step by step: what ends it is said. A leader that is `Gone` (reaped by someone
    // else) is never signalled: its pid may be a stranger's now (`process::signal_group`).
    let grace = cfg.grace;
    let stopped = |within: Duration| wait_ended(pid, within) != Leader::Running;
    let stop = if stopped(Duration::ZERO) || (output_ended && stopped(grace)) {
        Stop::ByItself
    } else {
        drop(input.take()); // closes its input
        if stopped(grace) {
            Stop::InputClosed
        } else {
            signal_group(pid, libc::SIGTERM);
            if stopped(grace) {
                Stop::Terminated
            } else {
                signal_group(pid, libc::SIGKILL);
                stopped(Duration::from_secs(2));
                Stop::Killed
            }
        }
    };
    // what is left of its group (a helper holding its output) goes with it, while the leader
    // is ended and not yet reaped, so the signal can never reach a pid given to someone else
    if leader(pid) == Leader::Ended {
        signal_group(pid, libc::SIGKILL);
    }
    // after a timeout, one more grace for the output to end, so a line it wrote as it ended is
    // read; a grandchild may hold the output open: never longer
    if timed_out || !output_ended {
        let until = Instant::now()
            + if timed_out {
                grace
            } else {
                Duration::from_millis(50)
            };
        while !output_ended {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Msg::Line(v)) => heard.take(v),
                Ok(Msg::End) | Err(RecvTimeoutError::Disconnected) => output_ended = true,
                Err(RecvTimeoutError::Timeout) => break,
            }
        }
    }
    drop(input);
    let status = reap(pid);
    if output_ended {
        let _ = reader.join();
    } // else: it ends when whatever holds the pipe lets go; the thread is not waited for

    let now = clock.now();
    let lines = heard.lines;
    let numbers = usage::from_claude_code(&lines, USAGE_ID, now, cfg.source.clone());
    let no_limits = numbers.is_none() && usage::claude_code_said_no_limits(&lines, USAGE_ID);
    let end = if heard.usage {
        End::Answered
    } else if output_ended && stop == Stop::ByItself {
        End::Exited
    } else if timed_out {
        End::TimedOut
    } else {
        End::Exited
    };
    Asked {
        usage: numbers,
        no_limits,
        locked_windows: usage::claude_code_locked_windows(&lines, USAGE_ID),
        rate_limits_available: usage::claude_code_limits_available(&lines, USAGE_ID),
        account: heard.account,
        end,
        stop: Some(stop),
        exit_status: status.map(|s| s.code().or_else(|| s.signal()).unwrap_or(-1)),
        signaled: status.is_some_and(|s| s.signal().is_some()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_requests_are_read_only_control_requests() {
        let lines = request_lines();
        let a: Value = serde_json::from_str(&lines[0]).unwrap();
        let b: Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(a["request"]["subtype"], "initialize");
        assert_eq!(b["request"]["subtype"], "get_usage");
        assert_eq!(b["request_id"], USAGE_ID);
    }

    #[test]
    fn initialize_names_an_account_or_a_model_list_or_nothing() {
        let line = |resp: Value| {
            json!({"type": "control_response",
                   "response": {"subtype": "success", "request_id": "ask-1", "response": resp}})
        };
        let a = initialize_account(&line(
            json!({"account": {"email": " ann@example.com ", "organization": "Side Lab"}}),
        ));
        assert_eq!(
            a,
            Some(CliAccount {
                email: Some("ann@example.com".into()),
                organization: Some("Side Lab".into())
            })
        );
        // a key or a token: models, no account: names nobody
        assert_eq!(
            initialize_account(&line(json!({"models": []}))),
            Some(CliAccount::default())
        );
        assert_eq!(initialize_account(&line(json!({"commands": []}))), None);
        let err = json!({"type": "control_response",
            "response": {"subtype": "error", "request_id": "ask-1", "error": "no"}});
        assert_eq!(initialize_account(&err), None);
    }

    #[test]
    fn a_folder_must_be_there_and_ones_own() {
        assert!(folder_ready(None));
        assert!(!folder_ready(Some(Path::new("/definitely/not/here"))));
        // the system's folder is nobody's profile (unless the tests run as root)
        assert!(!folder_ready(Some(Path::new("/"))) || process::effective_uid() == 0);
        let own = TempDir::make().unwrap();
        assert!(folder_ready(Some(&own.0)));
        assert!(folder_ready(Some(&own.0.join("."))));
        std::fs::write(own.0.join("file"), "").unwrap();
        assert!(!folder_ready(Some(&own.0.join("file"))));
    }
}
