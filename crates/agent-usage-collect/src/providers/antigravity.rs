//! Antigravity, through the installed `agy` (feature `provider-antigravity`): `agy usage --json`,
//! once, with no input to answer a question from and nothing that could open a browser.
//!
//! Its answer names no account, so the readings stay on this machine ([`super::local_key`]).

use super::{local_key, Discovered, Provider};
use crate::clock::Clock;
use crate::environment;
use crate::locate::is_executable;
use crate::reader_v2::Collected;
use crate::run::{run, RunEnd};
use agent_usage_model::decimal::Decimal;
use agent_usage_model::time::parse_iso;
use agent_usage_model::v2::{
    token_of, Cadence, CheckOutcome, CheckV2, MeterState, Quantities, SeatKey, TimeBasis,
    Timestamp, WindowV2,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The source's word in the records.
pub const SOURCE: &str = "antigravity_cli";

pub const PROVIDER: Provider = Provider {
    vendor: "google",
    product: "antigravity",
    source: SOURCE,
    passive: false,
    verified_identity: false,
};

/// The longest answer read. A real one is a few kilobytes.
const MAX_OUTPUT: usize = 4 << 20;

/// The command's folder in a home.
const FOLDER: &str = ".gemini/antigravity-cli";

/// The key of a home's Antigravity readings on this machine.
pub fn seat_key(home: &Path) -> Option<SeatKey> {
    local_key(PROVIDER, &home.join(FOLDER), FOLDER)
}

/// Where `agy` may be, without running anything.
pub fn find(home: &Path) -> Option<PathBuf> {
    [
        home.join(".local/bin/agy"),
        PathBuf::from("/opt/homebrew/bin/agy"),
        PathBuf::from("/usr/local/bin/agy"),
    ]
    .into_iter()
    .find(|p| is_executable(p))
}

/// Its command's folder, when the command was used here.
pub fn discover(home: &Path) -> Vec<Discovered> {
    let folder = home.join(FOLDER);
    let used = folder.is_dir();
    used.then(|| Discovered {
        provider: PROVIDER,
        seat_key: seat_key(home),
        folder,
    })
    .into_iter()
    .collect()
}

/// One ask of `agy`.
#[derive(Clone, Debug)]
pub struct AntigravitySource {
    pub agy: PathBuf,
    /// The home folder it runs with. Another one than the person's own is another profile.
    pub home: PathBuf,
    pub timeout: Duration,
    /// What the allow-listed environment is taken from; `None`: this process's.
    pub base_environment: Option<BTreeMap<String, String>>,
}

impl AntigravitySource {
    pub fn new(agy: impl Into<PathBuf>, home: impl Into<PathBuf>) -> AntigravitySource {
        AntigravitySource {
            agy: agy.into(),
            home: home.into(),
            timeout: Duration::from_secs(30),
            base_environment: None,
        }
    }

    /// Asks once.
    pub fn collect(&self, clock: &dyn Clock) -> Collected {
        let base = self
            .base_environment
            .clone()
            .unwrap_or_else(environment::current);
        let env = environment::plain(&base, &self.agy, &self.home);
        let ran = run(
            &self.agy,
            &["usage", "--json"],
            &env,
            self.timeout,
            MAX_OUTPUT,
        );
        let now = Timestamp::from_epoch(clock.now())
            .or_else(|| Timestamp::from_secs(0))
            .expect("1970 is a time");
        let failed = |outcome, stage: &str| {
            Collected::failed(CheckV2::new(SOURCE, outcome, now).at_stage(stage))
        };
        match ran.end {
            RunEnd::CouldNotStart => return failed(CheckOutcome::Unavailable, "start"),
            RunEnd::TimedOut => return failed(CheckOutcome::Unavailable, "timeout"),
            RunEnd::TooMuch => return failed(CheckOutcome::InvalidResponse, "size"),
            RunEnd::Exited { status: 0, .. } => {}
            // (what it printed is not passed on: it may name an account)
            RunEnd::Exited { .. } => return failed(CheckOutcome::Unavailable, "exit"),
        }
        let Ok(answer) = serde_json::from_slice::<Value>(&ran.output) else {
            return failed(CheckOutcome::InvalidResponse, "parse");
        };
        if answer.get("status").and_then(Value::as_str) != Some("SUCCESS") {
            return failed(CheckOutcome::Unavailable, "status");
        }
        let Some(windows) = read_groups(&answer, now) else {
            return failed(CheckOutcome::InvalidResponse, "parse");
        };
        if windows.is_empty() {
            return Collected::failed(CheckV2::new(SOURCE, CheckOutcome::Empty, now));
        }
        Collected {
            seat_key: seat_key(&self.home),
            // a key of this machine's profile: nothing here says which account it is
            verified_identity: None,
            identity_changed: false,
            windows,
            credits: Vec::new(),
            check: CheckV2::new(SOURCE, CheckOutcome::Ok, now),
            pool: None,
        }
    }
}

/// `command.data.groups[].buckets[]`: each group of models has its own windows. A bucket that
/// cannot be read is left out. `None`: no groups where they should be.
fn read_groups(answer: &Value, now: Timestamp) -> Option<Vec<WindowV2>> {
    let groups = answer.pointer("/command/data/groups")?.as_array()?;
    let mut out: Vec<WindowV2> = Vec::new();
    for g in groups {
        let Some(scope) = g.get("name").and_then(Value::as_str).and_then(group_scope) else {
            continue;
        };
        for b in g
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(w) = read_bucket(b, &scope, now) else {
                continue;
            };
            if !out.iter().any(|o| o.id == w.id && o.scope == w.scope) {
                out.push(w);
            }
        }
    }
    Some(out)
}

fn group_scope(name: &str) -> Option<String> {
    Some(match name {
        "Gemini Models" => "group:gemini".to_string(),
        "Claude and GPT models" => "group:claude-gpt".to_string(),
        other => format!("group:{}", token_of(other)?),
    })
}

/// `{"window": "5h", "remaining_fraction": 0.95, "reset_time": "..."}`: the fraction is what is
/// **left**. A bucket with no reset time was not used since the last one.
fn read_bucket(b: &Value, scope: &str, now: Timestamp) -> Option<WindowV2> {
    let (id, seconds) = match b.get("window")?.as_str()? {
        "5h" | "five_hour" => ("five_hour", 5 * 3600),
        "weekly" | "week" => ("weekly", 7 * 86_400),
        _ => return None,
    };
    let Some(Value::Number(left)) = b.get("remaining_fraction") else {
        return None;
    };
    let hundred = Decimal::new(100, 0)?;
    let remaining = Decimal::from_json(left)?.shift_up(2)?;
    let used = hundred.checked_sub(remaining)?;
    if remaining.is_negative() || used.is_negative() {
        return None;
    }
    let resets_at = match b.get("reset_time") {
        None | Some(Value::Null) => None,
        Some(t) => Some(Timestamp::from_epoch(parse_iso(t.as_str()?)?)?),
    };
    let untouched = resets_at.is_none() && remaining == hundred;
    Some(WindowV2 {
        id: id.to_string(),
        scope: scope.to_string(),
        cadence: Cadence::Rolling { seconds },
        state: if untouched {
            MeterState::Idle
        } else {
            MeterState::Active
        },
        unit: "percent".to_string(),
        currency: None,
        quantities: Quantities {
            used: Some(used),
            limit: Some(hundred),
            remaining: Some(remaining),
        },
        unlimited: false,
        refusal: None,
        resets_at,
        period_id: None,
        observed_at: now,
        time_basis: TimeBasis::Capture,
        source: SOURCE.to_string(),
    })
}
