//! `nuf-ai-usage`: the usage limits of the AI products on this machine, as JSON.
//!
//! A thin foreground command over `agent-usage-collect`: it looks at the readings that are there,
//! asks at most one bounded question per seat when told to wait, prints one JSON object and ends
//! with no child left. It reads no credential and has none to give.
//!
//! The exit code says whether the *command* worked: 0 with a well-formed answer, also when the
//! answer is that nothing is known; 64 for a wrong command line; 70 when it could not do its
//! work; 128 and the signal's number when it was told to stop.

mod args;

use agent_usage_collect::clock::{Clock, SystemClock};
use agent_usage_collect::paths::{real_home_dir, standalone_exchange_root};
use agent_usage_collect::providers::{self, Discovered};
use agent_usage_collect::reader_v2::{self, RefreshPolicy, Roots};
use agent_usage_collect::{locate, stop_with_signals, stopped_by, wire_v2};
use agent_usage_model::v2::{
    CheckOutcome, CheckV2, PeekResultV1, RefreshDisposition, SeatKey, Timestamp, RESULT_VERSION,
    SCHEMA_VERSION,
};
use args::{Command, Read};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// The version of the command's own envelope, apart from the results in it.
const OUTPUT_VERSION: u64 = 1;

const WRONG_USAGE: u8 = 64;
const FAILED: u8 = 70;

fn main() -> ExitCode {
    let args: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    let command = args
        .ok_or_else(|| "an argument is not UTF-8".to_string())
        .and_then(|a| args::parse(&a));
    let command = match command {
        Ok(c) => c,
        Err(why) => {
            eprintln!("nuf-ai-usage: {why}\n\n{}", args::USAGE);
            return ExitCode::from(WRONG_USAGE);
        }
    };
    let done = match command {
        Command::Help => print(args::USAGE.trim_end()),
        Command::Version { json: false } => {
            print(&format!("nuf-ai-usage {}", env!("CARGO_PKG_VERSION")))
        }
        Command::Version { json: true } => print(&version().to_string()),
        Command::Discover { home } => discover(home).and_then(|v| print(&v.to_string())),
        Command::Read(r) => {
            stop_when_told();
            read(&r).and_then(|v| match stopped_by() {
                Some(_) => Ok(()), // nobody waits for the answer any more
                None => print(&v.to_string()),
            })
        }
    };
    if let Some(signal) = stopped_by() {
        return ExitCode::from(128 + signal as u8);
    }
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("nuf-ai-usage: {why}");
            ExitCode::from(FAILED)
        }
    }
}

fn print(text: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|_| "the output could not be written".to_string())
}

/// A signal kills the running child at once. The run it belonged to then ends, tidies up and lets
/// `main` return; whatever else is being waited for is given two seconds.
fn stop_when_told() {
    stop_with_signals();
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(signal) = stopped_by() {
            std::thread::sleep(Duration::from_secs(2));
            std::process::exit(128 + signal);
        }
    });
}

fn version() -> Value {
    let mut v = wire_v2::providers();
    v["name"] = json!("nuf-ai-usage");
    v["version"] = json!(env!("CARGO_PKG_VERSION"));
    v["outputVersion"] = json!(OUTPUT_VERSION);
    v["resultVersion"] = json!(RESULT_VERSION);
    v["schemaVersion"] = json!(SCHEMA_VERSION);
    v
}

/// The home to look in: the one given, or the user's own from the user database. A worker runs
/// this with a throwaway `$HOME`, and that is not where anyone signed in.
fn home(given: Option<PathBuf>) -> Result<PathBuf, String> {
    given.map_or_else(
        || real_home_dir().map_err(|_| "the home folder is not known; give --home".to_string()),
        Ok,
    )
}

fn discover(given: Option<PathBuf>) -> Result<Value, String> {
    let home = home(given)?;
    let found = providers::discover(&home);
    Ok(json!({
        "outputVersion": OUTPUT_VERSION,
        "sources": found.iter().map(|d| d.to_value(&home)).collect::<Vec<_>>(),
    }))
}

// -- read ------------------------------------------------------------------------------------------

/// One product folder to report on.
struct Subject {
    product: &'static str,
    source: &'static str,
    seat_key: Option<SeatKey>,
    /// How to ask it, as `wire_v2::source_request` takes it.
    request: Value,
}

fn subjects(r: &Read, home: &Path) -> Result<Vec<Subject>, String> {
    let found = match &r.config_dir {
        Some(dir) => claude_folder(home, dir)?,
        None => providers::discover(home),
    };
    let wanted = |given: &Option<String>, have: &str| given.as_deref().map_or(true, |g| g == have);
    let mut out: Vec<Subject> = Vec::new();
    for d in found {
        if !wanted(&r.vendor, d.provider.vendor) || !wanted(&r.product, d.provider.product) {
            continue;
        }
        // two folders on one seat are one allowance
        let known = |s: &Subject| s.seat_key.is_some() && s.seat_key == d.seat_key;
        if out.iter().any(known) {
            continue;
        }
        // a tool that is not there is asked all the same: the result then says it could not start
        let tool = |given: &Option<PathBuf>, found: Option<PathBuf>, usual: &str| {
            given
                .clone()
                .or(found)
                .unwrap_or_else(|| home.join(".local/bin").join(usual))
        };
        let request = match d.provider.product {
            "claude" => json!({
                "kind": d.provider.source, "home": home, "configDir": d.folder,
                "claude": tool(&r.claude, locate::find(home), "claude"),
            }),
            "codex" => json!({"kind": d.provider.source, "home": home, "folder": d.folder}),
            _ => json!({
                "kind": d.provider.source, "home": home,
                "agy": tool(&r.agy, find_agy(home), "agy"),
            }),
        };
        out.push(Subject {
            product: d.provider.product,
            source: d.provider.source,
            seat_key: d.seat_key,
            request,
        });
    }
    Ok(out)
}

/// The folder the caller named, signed in or not: a folder without a sign-in is reported as one.
#[cfg(feature = "provider-claude")]
fn claude_folder(home: &Path, dir: &Path) -> Result<Vec<Discovered>, String> {
    use providers::claude::{ClaudeFolder, PROVIDER};
    let folder = ClaudeFolder::new(home, Some(dir));
    Ok(vec![Discovered {
        provider: PROVIDER,
        folder: folder.path(),
        seat_key: folder.seat_key().ok(),
    }])
}

#[cfg(not(feature = "provider-claude"))]
fn claude_folder(_: &Path, _: &Path) -> Result<Vec<Discovered>, String> {
    Err("--config-dir needs a build with Claude".to_string())
}

#[cfg(feature = "provider-antigravity")]
fn find_agy(home: &Path) -> Option<PathBuf> {
    providers::antigravity::find(home)
}

#[cfg(not(feature = "provider-antigravity"))]
fn find_agy(_: &Path) -> Option<PathBuf> {
    None
}

fn now() -> Result<Timestamp, String> {
    Timestamp::from_epoch(SystemClock.now()).ok_or_else(|| "the clock is not set".to_string())
}

fn read(r: &Read) -> Result<Value, String> {
    let deadline = Instant::now() + r.timeout;
    let home = home(r.home.clone())?;
    let owner = match &r.owner_root {
        Some(p) => p.clone(),
        None => standalone_exchange_root()
            .map_err(|e| format!("there is no private folder for the readings: {e}"))?,
    };
    let roots = Roots {
        owner: Some(owner),
        peers: r.peer_roots.clone(),
    };
    let mut results = Vec::new();
    // one after the other: each has the time the ones before it left
    for s in subjects(r, &home)? {
        if stopped_by().is_some() {
            break;
        }
        results.push(if r.wait {
            refresh(&s, r, &roots, deadline)?
        } else {
            peek(&s, r, &roots)?.to_value()
        });
    }
    Ok(json!({
        "outputVersion": OUTPUT_VERSION,
        "asOf": now()?.to_string(),
        "results": results,
    }))
}

/// What the files say. A folder whose account is not known has none.
fn peek(s: &Subject, r: &Read, roots: &Roots) -> Result<PeekResultV1, String> {
    let as_of = now()?;
    Ok(match &s.seat_key {
        Some(k) => reader_v2::peek(roots, k, s.product, as_of, r.max_age),
        None => PeekResultV1 {
            seat_key: None,
            product: s.product.to_string(),
            as_of,
            snapshot: None,
            checks: Vec::new(),
            refresh: RefreshDisposition::NotRequested,
            conflict: None,
            withhold_automation: true,
            pool: None,
        },
    })
}

fn refresh(s: &Subject, r: &Read, roots: &Roots, deadline: Instant) -> Result<Value, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        // the ones before it took all the time: what is known, and that it was not asked
        let mut result = peek(s, r, roots)?;
        result.refresh = RefreshDisposition::Failed;
        let mut check =
            CheckV2::new(s.source, CheckOutcome::Unavailable, result.as_of).at_stage("timeout");
        if let Some(at) = result.checks.iter().position(|c| c.source == s.source) {
            let before = result.checks.remove(at);
            (check.next_try_at, check.throttle_scope) = (before.next_try_at, before.throttle_scope);
        }
        result.checks.push(check);
        result.checks.sort_by(|a, b| a.source.cmp(&b.source));
        return Ok(result.to_value());
    }
    let policy = RefreshPolicy {
        max_age_secs: r.max_age,
        wait: left,
        ..RefreshPolicy::new(s.source)
    };
    wire_v2::source_request(&s.request, r.timeout, Some(deadline))
        .and_then(|source| wire_v2::run_refresh(source, roots, &policy, &SystemClock))
        .map_err(|e| e.message)
}
