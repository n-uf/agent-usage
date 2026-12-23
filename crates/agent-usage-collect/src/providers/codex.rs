//! Codex, from the session files it already wrote (feature `provider-codex`). Passive: nothing
//! is started or asked, and the evidence is as old as the last use.
//!
//! Codex notes the limits its server sent after each turn as a dated event in
//! `<folder>/sessions/**/*.jsonl`. **The event's own time is the observation's.** Finding the
//! same event again today, or a file that was copied or touched, makes it no younger; only
//! `checkedAt` says when the files were last looked at. An event without a time is no evidence.
//!
//! Only the `rate_limits` object of such an event is read. The files hold conversations, and
//! nothing else in them is looked at or kept. The sign-in file beside them holds tokens and is
//! never opened, so the account is not known and the readings stay on this machine
//! ([`super::local_key`]).

use super::{local_key, Discovered, Provider};
use crate::clock::Clock;
use crate::reader_v2::Collected;
use agent_usage_model::decimal::Decimal;
use agent_usage_model::time::parse_iso;
use agent_usage_model::v2::{
    token_of, Cadence, CheckOutcome, CheckV2, CreditV2, MeterState, Quantities, SeatKey, TimeBasis,
    Timestamp, WindowV2, CLOCK_SKEW_SECS,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The source's word in the records.
pub const SOURCE: &str = "codex_sessions";

pub const PROVIDER: Provider = Provider {
    vendor: "openai",
    product: "codex",
    source: SOURCE,
    passive: true,
    verified_identity: false,
};

/// Folders are `sessions/<year>/<month>/<day>`; deeper is not Codex's.
const MAX_DEPTH: usize = 6;
/// How many files a scan opens at most, newest first.
const MAX_FILES: usize = 64;
/// The longest line parsed. An event with limits is under a few kilobytes.
const MAX_LINE: u64 = 1 << 20;

/// Codex's folder in a home.
const FOLDER: &str = ".codex";

/// Codex's usual folder.
pub fn usual_folder(home: &Path) -> PathBuf {
    home.join(FOLDER)
}

/// The key of a Codex folder's readings on this machine.
pub fn seat_key(folder: &Path) -> Option<SeatKey> {
    local_key(PROVIDER, folder, FOLDER)
}

/// `~/.codex`, when it was used.
pub fn discover(home: &Path) -> Vec<Discovered> {
    let folder = usual_folder(home);
    let used = folder.join("sessions").is_dir();
    used.then(|| Discovered {
        provider: PROVIDER,
        seat_key: seat_key(&folder),
        folder,
    })
    .into_iter()
    .collect()
}

/// The latest limits per allowance, with the time Codex noted them.
type Events = BTreeMap<String, (Timestamp, Map<String, Value>)>;

/// Scans a Codex folder. The windows keep the times of their events.
pub fn collect(folder: &Path, clock: &dyn Clock) -> Collected {
    let now = Timestamp::from_epoch(clock.now())
        .or_else(|| Timestamp::from_secs(0))
        .expect("1970 is a time");
    let check = |outcome| CheckV2::new(SOURCE, outcome, now);
    let sessions = folder.join("sessions");
    if !sessions.is_dir() {
        return Collected::failed(check(CheckOutcome::Unavailable).at_stage("locate"));
    }
    let mut files = Vec::new();
    session_files(&sessions, 0, &mut files);
    // newest first by when it was last written, then by name so that the order is one
    files.sort_by(|a, b| b.cmp(a));
    let mut events = Events::new();
    for (written, path) in files.into_iter().take(MAX_FILES) {
        // a file last written before the events found holds none that is newer than any of them
        let found = events.values().map(|(t, _)| t.secs()).min();
        if found.is_some_and(|t| written < t) {
            break;
        }
        scan(&path, now, &mut events);
    }
    let mut windows = Vec::new();
    let mut credits = Vec::new();
    for (name, (at, limits)) in &events {
        let scope = match name.as_str() {
            "codex" => "all".to_string(),
            other => format!("group:{other}"),
        };
        for slot in ["primary", "secondary"] {
            let window = limits.get(slot).and_then(|w| read_window(w, &scope, *at));
            windows.extend(window);
        }
        credits.extend(
            limits
                .get("credits")
                .and_then(|c| read_credits(c, &scope, *at)),
        );
    }
    if windows.is_empty() && credits.is_empty() {
        return Collected::failed(check(CheckOutcome::Empty));
    }
    Collected {
        seat_key: seat_key(folder),
        windows,
        credits,
        check: check(CheckOutcome::Ok),
        pool: None,
    }
}

fn session_files(dir: &Path, depth: usize, out: &mut Vec<(i64, PathBuf)>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // (`file_type` does not follow a link, so a scan never leaves the folder)
        let Ok(kind) = e.file_type() else { continue };
        let path = e.path();
        if kind.is_dir() && depth < MAX_DEPTH {
            session_files(&path, depth + 1, out);
        } else if kind.is_file() && path.extension().is_some_and(|x| x == "jsonl") {
            let written = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            out.push((written, path));
        }
    }
}

/// Takes the limits of each event in a file that is newer than what `events` has.
fn scan(path: &Path, now: Timestamp, events: &mut Events) {
    let Ok(file) = File::open(path) else { return };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() as u64 == MAX_LINE && line.last() != Some(&b'\n') {
            // too long to be an event with limits: the rest of it goes unread
            if skip_line(&mut reader).is_none() {
                return;
            }
            continue;
        }
        if !line.windows(13).any(|w| w == b"\"rate_limits\"") {
            continue;
        }
        let Some((name, at, limits)) = serde_json::from_slice(&line)
            .ok()
            .and_then(|v: Value| read_event(&v))
        else {
            continue;
        };
        let newer = events.get(&name).map_or(true, |(have, _)| *have <= at);
        if at <= now.plus(CLOCK_SKEW_SECS) && newer {
            events.insert(name, (at, limits));
        }
    }
}

fn skip_line(reader: &mut impl BufRead) -> Option<()> {
    loop {
        let buf = reader.fill_buf().ok()?;
        if buf.is_empty() {
            return None;
        }
        match buf.iter().position(|b| *b == b'\n') {
            Some(i) => {
                reader.consume(i + 1);
                return Some(());
            }
            None => {
                let n = buf.len();
                reader.consume(n);
            }
        }
    }
}

/// `{"timestamp", "type": "event_msg", "payload": {"type": "token_count", "rate_limits": {...}}}`:
/// the allowance's name, the event's time and the limits.
fn read_event(v: &Value) -> Option<(String, Timestamp, Map<String, Value>)> {
    if v.get("type")?.as_str()? != "event_msg" {
        return None;
    }
    let payload = v.get("payload")?;
    if payload.get("type")?.as_str()? != "token_count" {
        return None;
    }
    let limits = payload.get("rate_limits")?.as_object()?;
    let at = Timestamp::from_epoch(parse_iso(v.get("timestamp")?.as_str()?)?)?;
    let name = match limits.get("limit_id").and_then(Value::as_str) {
        Some(id) => token_of(id)?,
        None => "codex".to_string(),
    };
    Some((name, at, limits.clone()))
}

fn percent(v: Option<&Value>) -> Option<Decimal> {
    let Some(Value::Number(n)) = v else {
        return None;
    };
    Decimal::from_json(n).filter(|d| !d.is_negative())
}

/// `{"used_percent", "window_minutes", "resets_at"}`. A window that does not say how long it is
/// is left out: nothing says which meter it would be.
fn read_window(v: &Value, scope: &str, at: Timestamp) -> Option<WindowV2> {
    let minutes = v.get("window_minutes")?.as_u64().filter(|m| *m > 0)?;
    let used = percent(v.get("used_percent"))?;
    let id = match minutes {
        300 => "five_hour".to_string(),
        10_080 => "weekly".to_string(),
        m => format!("window_{m}m"),
    };
    let resets_at = v
        .get("resets_at")
        .and_then(Value::as_i64)
        .and_then(Timestamp::from_secs)
        .or_else(|| {
            // an older form counts from the event
            let left = v.get("resets_in_seconds")?.as_i64()?;
            Some(at.plus(left))
        });
    Some(WindowV2 {
        id,
        scope: scope.to_string(),
        cadence: Cadence::Rolling {
            seconds: minutes.checked_mul(60)?,
        },
        state: MeterState::Active,
        unit: "percent".to_string(),
        currency: None,
        quantities: Quantities::of_limit(used, Decimal::new(100, 0)?),
        unlimited: false,
        refusal: None,
        resets_at,
        period_id: None,
        observed_at: at,
        time_basis: TimeBasis::Source,
        source: SOURCE.to_string(),
    })
}

/// `{"has_credits", "unlimited", "balance"}`.
fn read_credits(v: &Value, scope: &str, at: Timestamp) -> Option<CreditV2> {
    let has = v.get("has_credits")?.as_bool()?;
    let unlimited = v.get("unlimited").and_then(Value::as_bool).unwrap_or(false);
    let balance = match v.get("balance") {
        Some(Value::String(s)) => Decimal::parse(s),
        n => percent(n),
    };
    Some(CreditV2 {
        id: "credits".to_string(),
        scope: scope.to_string(),
        unit: "credits".to_string(),
        currency: None,
        quantities: Quantities {
            remaining: balance.filter(|_| !unlimited),
            ..Quantities::default()
        },
        unlimited,
        enabled: Some(has),
        exhausted: None,
        expires_at: None,
        observed_at: at,
        time_basis: TimeBasis::Source,
        source: SOURCE.to_string(),
    })
}
