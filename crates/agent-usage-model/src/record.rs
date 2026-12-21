//! The status file: what a reader last saw for a profile, decoded and judged.
//!
//! Port of cl_audit's `StatusRecord` and `StatusCodec` for the keys the contract promises (see
//! `contract/usage-file.md`). The file has no version key: it is a record when it is a JSON
//! object with a string `state`. Keys it does not know are skipped; keys it knows but that are
//! of the wrong type make the whole file "not a record" (cl_audit's own rule; a lenient reader
//! may skip just that key, this one does not). All times are epoch seconds.
//!
//! Not modelled (private to cl_audit's screens, never part of the contract): `waiting`,
//! `claudeStatus`, `limitMarks`, `renewNote`, `renewing`, `offersWeekResets`, `problem`.

use crate::decimal::Decimal;
use crate::headline::{self, Ages, Answer, Owner};
use crate::identity::AccountIdentity;
use crate::json::{
    self, required_flag, required_num, strict_flag, strict_num, strict_str, Obj, WrongType,
};
use crate::limits::{self, grey_after_seconds};
use crate::model::{Credits, ScopedLimit, Usage};
use crate::time::Epoch;
use serde_json::Value;

/// What the account answer decided, as written into the record. Only what the headline uses is
/// kept in full; the rest is read for its type and dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedAccount {
    /// The active account's id (lower case); `None`: none known.
    pub account: Option<String>,
    /// Its address, where one is known on this Mac.
    pub email: Option<String>,
    /// The Claude app's sign-in decided it.
    pub from_app: bool,
    /// The account the numbers were read for: its address, or `account <8>`.
    pub numbers_for: Option<String>,
    /// The numbers are not the active account's.
    pub differs: bool,
    /// An account is in use and its numbers may show.
    pub lit: bool,
    pub at: Epoch,
    /// Claude Code's folder account's id, where known.
    pub code_account: Option<String>,
    /// Claude Code's account as its rows and lines name it.
    pub code_name: Option<String>,
    /// The folder has signed in to another account since the numbers were read.
    pub read_stale: bool,
    /// The split is a switch waiting for the Claude app.
    pub switch_waits: bool,
}

/// What a reader last saw for a profile. No secrets.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusRecord {
    pub login_email: Option<String>,
    pub expected_email: Option<String>,
    /// What the last read ended in: `idle`, `ok`, `noLogin`, `expired`, `denied`,
    /// `unreadable`, `rateLimited`, `noPlan`, or `failed("<reason>")`.
    pub state: String,
    pub five_hour: Option<f64>,
    pub weekly: Option<f64>,
    /// When the numbers were read: the only time to judge age by.
    pub updated_at: Option<Epoch>,
    pub five_hour_resets: Option<Epoch>,
    pub weekly_resets: Option<Epoch>,
    pub plan: Option<String>,
    pub source: Option<String>,
    pub scoped: Option<Vec<ScopedLimit>>,
    pub credits: Option<Credits>,
    /// When the credits were read.
    pub credits_at: Option<Epoch>,
    pub no_five_hour: Option<bool>,
    pub resolved: Option<ResolvedAccount>,
    pub numbers_owner: Option<String>,
    pub numbers_account: Option<String>,
    pub numbers_organization: Option<String>,
    pub owner_unconfirmed: Option<bool>,
    pub next_try: Option<Epoch>,
    pub no_plan_since: Option<Epoch>,
}

// -- decoding --------------------------------------------------------------------------------

fn decode_credits(v: &Value) -> Result<Credits, WrongType> {
    let Value::Object(m) = v else {
        return Err(WrongType);
    };
    let amount = |key: &str| -> Result<Option<Decimal>, WrongType> {
        match m.get(key) {
            None | Some(Value::Null) => Ok(None),
            // a number, but not one an amount can be (too many places, not finite): the amount
            // is unknown, which is not a file of the wrong type
            Some(Value::Number(n)) => Ok(Decimal::from_json(n)),
            Some(_) => Err(WrongType),
        }
    };
    Ok(Credits {
        enabled: required_flag(m, "enabled")?,
        used: amount("used")?,
        cap: amount("cap")?,
        currency: strict_str(m, "currency")?,
        out: required_flag(m, "out")?,
        spent_at: strict_num(m, "spentAt")?,
    })
}

fn decode_scoped(v: &Value) -> Result<Vec<ScopedLimit>, WrongType> {
    let Value::Array(a) = v else {
        return Err(WrongType);
    };
    a.iter()
        .map(|x| {
            let Value::Object(m) = x else {
                return Err(WrongType);
            };
            Ok(ScopedLimit {
                name: json::required_str(m, "name")?,
                percent: strict_num(m, "percent")?,
                resets_at: strict_num(m, "resets")?,
            })
        })
        .collect()
}

fn decode_resolved(v: &Value) -> Result<ResolvedAccount, WrongType> {
    let Value::Object(m) = v else {
        return Err(WrongType);
    };
    // the keys the headline does not use are read for their type only, as cl_audit's decoder does
    strict_str(m, "line")?;
    strict_str(m, "clash")?;
    strict_str(m, "clashID")?;
    strict_str(m, "codeOrganization")?;
    strict_flag(m, "recordTooLarge")?;
    strict_flag(m, "codeUsageLine")?;
    strict_flag(m, "splitLine")?;
    Ok(ResolvedAccount {
        account: strict_str(m, "account")?,
        email: strict_str(m, "email")?,
        from_app: required_flag(m, "fromApp")?,
        numbers_for: strict_str(m, "numbersFor")?,
        differs: required_flag(m, "differs")?,
        lit: required_flag(m, "lit")?,
        at: required_num(m, "at")?,
        code_account: strict_str(m, "codeAccount")?,
        code_name: strict_str(m, "codeName")?,
        read_stale: strict_flag(m, "readStale")?.unwrap_or(false),
        switch_waits: strict_flag(m, "switchWaits")?.unwrap_or(false),
    })
}

/// A key that may be absent or `null`; present, it is decoded by `f`.
fn optional<T>(
    m: &Obj,
    key: &str,
    f: impl Fn(&Value) -> Result<T, WrongType>,
) -> Result<Option<T>, WrongType> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => f(v).map(Some),
    }
}

impl StatusRecord {
    /// A record with a state and nothing else.
    pub fn new(state: impl Into<String>) -> StatusRecord {
        StatusRecord {
            login_email: None,
            expected_email: None,
            state: state.into(),
            five_hour: None,
            weekly: None,
            updated_at: None,
            five_hour_resets: None,
            weekly_resets: None,
            plan: None,
            source: None,
            scoped: None,
            credits: None,
            credits_at: None,
            no_five_hour: None,
            resolved: None,
            numbers_owner: None,
            numbers_account: None,
            numbers_organization: None,
            owner_unconfirmed: None,
            next_try: None,
            no_plan_since: None,
        }
    }

    /// The record in a status file's JSON, or `None` when it is not one (not an object, no
    /// string `state`, or a known key of the wrong type, such as a date written as text). Only
    /// drawable numbers are kept (`drawable`, judged at `now`).
    pub fn decode(file: &Value, now: Epoch) -> Option<StatusRecord> {
        Self::decode_strict(file, now).ok()
    }

    fn decode_strict(file: &Value, now: Epoch) -> Result<StatusRecord, WrongType> {
        let Value::Object(m) = file else {
            return Err(WrongType);
        };
        // read for their type only (never part of the contract)
        strict_str(m, "renewNote")?;
        strict_str(m, "problem")?;
        strict_flag(m, "renewing")?;
        strict_flag(m, "offersWeekResets")?;
        let r = StatusRecord {
            login_email: strict_str(m, "loginEmail")?,
            expected_email: strict_str(m, "expectedEmail")?,
            state: json::required_str(m, "state")?,
            five_hour: strict_num(m, "fiveHour")?,
            weekly: strict_num(m, "weekly")?,
            updated_at: strict_num(m, "updatedAt")?,
            five_hour_resets: strict_num(m, "fiveHourResets")?,
            weekly_resets: strict_num(m, "weeklyResets")?,
            plan: strict_str(m, "plan")?,
            source: strict_str(m, "source")?,
            scoped: optional(m, "scoped", decode_scoped)?,
            credits: optional(m, "credits", decode_credits)?,
            credits_at: strict_num(m, "creditsAt")?,
            no_five_hour: strict_flag(m, "noFiveHour")?,
            resolved: optional(m, "resolved", decode_resolved)?,
            numbers_owner: strict_str(m, "numbersOwner")?,
            numbers_account: strict_str(m, "numbersAccount")?,
            numbers_organization: strict_str(m, "numbersOrganization")?,
            owner_unconfirmed: strict_flag(m, "ownerUnconfirmed")?,
            next_try: strict_num(m, "nextTry")?,
            no_plan_since: strict_num(m, "noPlanSince")?,
        };
        Ok(r.drawable(now))
    }

    /// Only numbers a view can draw: a percent outside 0-1,000 or a time more than 100 years
    /// from `now` is left out, as if not read. A broken or hostile record never traps a view.
    pub fn drawable(mut self, now: Epoch) -> StatusRecord {
        let percent = |p: Option<f64>| p.filter(|x| x.is_finite() && (0.0..=1000.0).contains(x));
        let time = |t: Option<Epoch>| t.filter(|x| (x - now).abs() < 100.0 * 365.0 * 86400.0);
        self.five_hour = percent(self.five_hour);
        self.weekly = percent(self.weekly);
        self.five_hour_resets = time(self.five_hour_resets);
        self.weekly_resets = time(self.weekly_resets);
        self.updated_at = time(self.updated_at);
        self.next_try = time(self.next_try);
        self.no_plan_since = time(self.no_plan_since);
        if let Some(list) = &mut self.scoped {
            for s in list {
                s.percent = percent(s.percent);
                s.resets_at = time(s.resets_at);
            }
        }
        self
    }

    // -- the state ---------------------------------------------------------------------------

    /// The account has no plan (the reader's state `noPlan`).
    pub fn no_plan(&self) -> bool {
        self.state == "noPlan"
    }

    /// Signed in: not expired and not signed out.
    pub fn signed_in(&self) -> bool {
        self.state != "expired" && self.state != "noLogin"
    }

    /// The reading's own account: `numbersOwner`, else the sign-in's own address.
    pub fn reading_owner(&self) -> Option<&str> {
        self.numbers_owner
            .as_deref()
            .or(self.login_email.as_deref())
    }

    /// The sign-in is on another account than the folder names (both addresses known, any case).
    pub fn mismatch(&self) -> bool {
        match (&self.login_email, &self.expected_email) {
            (Some(a), Some(b)) => a.to_lowercase() != b.to_lowercase(),
            _ => false,
        }
    }

    /// No numbers at all (the state and the account answer stay).
    pub fn drop_numbers(&mut self) {
        self.five_hour = None;
        self.weekly = None;
        self.five_hour_resets = None;
        self.weekly_resets = None;
        self.scoped = None;
        self.credits = None;
        self.credits_at = None;
    }

    /// What may be shown of the record now: a limit whose reset time has passed has no percent
    /// and no reset; an expired sign-in, or none, or no plan, shows no numbers at all. When they
    /// were read (`updatedAt`) stays.
    pub fn current(&self, now: Epoch) -> StatusRecord {
        let mut s = self.clone();
        (s.five_hour, s.five_hour_resets) = limits::current(s.five_hour, s.five_hour_resets, now);
        (s.weekly, s.weekly_resets) = limits::current(s.weekly, s.weekly_resets, now);
        if let Some(list) = &mut s.scoped {
            for l in list {
                (l.percent, l.resets_at) = limits::current(l.percent, l.resets_at, now);
            }
        }
        if !s.signed_in() || s.no_plan() {
            s.drop_numbers();
        }
        if s.no_plan() {
            s.plan = None;
            s.no_five_hour = None;
        }
        s
    }

    /// The numbers the record carries, as a [`Usage`] (`None` without any or without a read
    /// time); `source` names where they came from when the record does not.
    pub fn usage(&self, source: &str) -> Option<Usage> {
        let at = self.updated_at?;
        if self.five_hour.is_none() && self.weekly.is_none() {
            return None;
        }
        Some(Usage {
            five_hour: self.five_hour,
            five_hour_resets: self.five_hour_resets,
            weekly: self.weekly,
            weekly_resets: self.weekly_resets,
            fetched_at: at,
            source: self.source.clone().unwrap_or_else(|| source.to_string()),
            scoped: self.scoped.clone().unwrap_or_default(),
            credits: self.credits.clone(),
            no_five_hour: self.no_five_hour == Some(true),
        })
    }

    /// The credits were read longer ago than the grey threshold for the profile's read
    /// interval. A record without the time is not judged.
    pub fn credits_old(&self, poll_minutes: i64, now: Epoch) -> bool {
        match (&self.credits, self.credits_at) {
            (Some(_), Some(at)) => now - at > grey_after_seconds(poll_minutes),
            _ => false,
        }
    }

    // -- the headline --------------------------------------------------------------------------

    /// Whose the numbers are, as the record says it.
    pub fn owner(&self) -> Owner {
        let reading = self
            .reading_owner()
            .map(|e| AccountIdentity::address(Some(e)));
        let Some(r) = &self.resolved else {
            return Owner {
                reading,
                unconfirmed: self.owner_unconfirmed == Some(true),
                ..Owner::default()
            };
        };
        let identity = |account: Option<&str>, name: Option<&str>| AccountIdentity {
            account: account.map(str::to_string),
            email: name.filter(|n| n.contains('@')).map(str::to_string),
            organization: None,
            organization_name: None,
        };
        let label = r
            .numbers_for
            .as_deref()
            .filter(|n| n.contains('@'))
            .map(|n| identity(None, Some(n)));
        Owner {
            in_use: r
                .from_app
                .then(|| identity(r.account.as_deref(), r.email.as_deref())),
            sign_in: r
                .code_name
                .as_deref()
                .or(r.numbers_for.as_deref())
                .map(|n| identity(r.code_account.as_deref(), Some(n))),
            reading,
            label,
            differs: Some(r.differs),
            elsewhere: false,
            switch_waits: r.switch_waits,
            read_stale: r.read_stale,
            unconfirmed: self.owner_unconfirmed == Some(true),
        }
    }

    /// The headline's answer for this record, with the profile's `ages`.
    pub fn headline(&self, now: Epoch, ages: &Ages) -> Answer {
        headline::of(&self.owner(), self.signed_in(), self.updated_at, now, ages)
    }

    /// The record with only what the headline answer lets show.
    pub fn shown(&self, a: &Answer, split: bool, now: Epoch) -> StatusRecord {
        let mut out = self.clone();
        if !a.read_time() {
            out.updated_at = None;
        }
        if !a.plan(split) {
            out.plan = None;
        }
        if !(a.numbers(split) || a.dated_full_only(split)) {
            out.drop_numbers();
            return out;
        }
        if !a.numbers(split) {
            out.credits = None;
        }
        let limit = |p: Option<f64>, r: Option<Epoch>| -> (Option<f64>, Option<Epoch>) {
            a.limit(p, r, self.updated_at, split, now)
                .map_or((None, None), |l| (l.percent, l.resets))
        };
        (out.five_hour, out.five_hour_resets) = limit(self.five_hour, self.five_hour_resets);
        (out.weekly, out.weekly_resets) = limit(self.weekly, self.weekly_resets);
        out.scoped = self.scoped.as_ref().map(|list| {
            list.iter()
                .map(|l| {
                    let (percent, resets_at) = limit(l.percent, l.resets_at);
                    ScopedLimit {
                        name: l.name.clone(),
                        percent,
                        resets_at,
                    }
                })
                .collect()
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn needs_a_string_state() {
        assert!(StatusRecord::decode(&json!({}), 0.0).is_none());
        assert!(StatusRecord::decode(&json!({"state": 3}), 0.0).is_none());
        assert!(StatusRecord::decode(&json!({"state": "ok"}), 0.0).is_some());
    }

    #[test]
    fn a_date_written_as_text_is_not_a_record() {
        assert!(StatusRecord::decode(
            &json!({"state": "ok", "updatedAt": "2027-01-15T07:59:00Z"}),
            0.0
        )
        .is_none());
    }

    #[test]
    fn absurd_percent_is_left_out() {
        let r = StatusRecord::decode(&json!({"state": "ok", "fiveHour": -1, "weekly": 1200}), 0.0)
            .unwrap();
        assert_eq!((r.five_hour, r.weekly), (None, None));
    }
}
