//! The reader: one profile's reading of its usage as a state machine.
//!
//! Port of cl_audit's `ReaderMachine`. Events in (a tick, a refresh asked for, the folder's
//! sign-in looked at, a sign-in read, the usage endpoint's answer or failure, the account
//! lookup's answer, a renewal's start and end), actions out (read the sign-in, look its
//! account up, fetch the usage, ask Claude Code, save the record, tick again). No clock, no
//! sign-in store, no network and no files: `now` comes with every event, and the token never
//! comes in (a sign-in is known by its key, a short hash the host makes). The host keeps the
//! timers, does the reading and performs the actions in the order given.
//!
//! The rules, as cl_audit's reader always had them:
//!
//! - the kept sign-in is read again only when needed: none yet, a refresh asked for, or one
//!   expired, rejected or about to expire (then at most every `keptSignInRetry`; one not found
//!   or in an unknown form every `signInRetry`);
//! - the folder signed in to another account: everything of the old account goes (numbers,
//!   kept sign-in, plan, renewal note) and the new sign-in is read at once; answers asked for
//!   before are the old account's;
//! - whose numbers they are: the account looked up for the token they were read with. A
//!   reading whose token's account is not known yet is held; at the second such reading it
//!   shows as "account not confirmed"; a token once confirmed keeps its account through a
//!   lookup outage;
//! - a direct read that fails (busy, another HTTP code, an odd reply, a network error that is
//!   not "offline") asks Claude Code for the same numbers at once; only when that fails too
//!   does the failure apply. A failure of that ask never asks again;
//! - the endpoint busy (429): a backoff from 120 s, doubled each time to 600 s, the whole wait
//!   to the next try at most `busyWaitCap` (10 minutes, a longer interval of the profile's own
//!   is kept); a rejected sign-in (401/403) is expired, and a renewal is considered;
//! - a full limit whose reset has passed is read again at once (at most every 60 s);
//! - no plan: the profile reply's plan facts say the account has neither Max nor Pro and no
//!   paid organisation type, or they do not settle it while Claude Code answered with no
//!   limits for the folder's sign-in. Never from a busy answer alone. Then no usage is read at
//!   the interval's pace: the profile is looked at about every hour.

use crate::claude::plan::{PlanFacts, PlanVerdict};
use crate::identity::same_organization;
use crate::limits::{is_full, reset_passed};
use crate::model::{Credits, Seat, Source, Usage};
use crate::time::{wire, Epoch, DISTANT_FUTURE, DISTANT_PAST};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The reader's intervals: cl_audit's values by default; `poll` is the profile's read interval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Timing {
    pub poll: f64,
    /// No sign-in yet, or one in an unknown form: looked for again this often.
    pub sign_in_retry: f64,
    /// A rejected or expired sign-in is read again at most this often.
    pub kept_sign_in_retry: f64,
    /// A token that expires within this is read again.
    pub expires_soon: f64,
    /// A full limit past its reset is read again at most this often.
    pub reset_reread_floor: f64,
    /// The endpoint busy: the backoff starts here, doubles, and stops at the cap.
    pub backoff_floor: f64,
    pub backoff_cap: f64,
    /// The whole wait to the next try (the interval plus the backoff) is at most this; a longer
    /// interval of the profile's own is kept.
    pub busy_wait_cap: f64,
    /// The account lookup failing: tried again after this, doubled each time, at most the cap.
    pub lookup_retry: f64,
    pub lookup_cap: f64,
    /// An account with no plan is looked at this often.
    pub no_plan_recheck: f64,
    /// A profile look that failed while there is no plan is tried again after this.
    pub no_plan_retry: f64,
    /// The profile is looked at again for a failed read Claude Code had no limits for at most
    /// this often.
    pub plan_check_floor: f64,
    /// Right after the folder signed in to another account, the store can still hold the old
    /// sign-in: within this window a sign-in whose account is not the folder's is read again, at
    /// most `new_sign_in_retries` times, `new_sign_in_step` more seconds apart each time.
    pub new_sign_in_window: f64,
    pub new_sign_in_retries: u32,
    pub new_sign_in_step: f64,
    /// At most one automatic renewal per this long.
    pub renew_spacing: f64,
    /// How the host names the usage endpoint as a source (its numbers carry no credits of their
    /// own when it gave none).
    pub endpoint_source: Source,
}

impl Timing {
    /// cl_audit's values for a read interval of `poll` seconds.
    pub fn new(poll: f64, endpoint_source: Source) -> Timing {
        Timing {
            poll,
            sign_in_retry: 60.0,
            kept_sign_in_retry: 600.0,
            expires_soon: 60.0,
            reset_reread_floor: 60.0,
            backoff_floor: 120.0,
            backoff_cap: 600.0,
            busy_wait_cap: 600.0,
            lookup_retry: 60.0,
            lookup_cap: 1800.0,
            no_plan_recheck: 3600.0,
            no_plan_retry: 300.0,
            plan_check_floor: 600.0,
            new_sign_in_window: 300.0,
            new_sign_in_retries: 4,
            new_sign_in_step: 15.0,
            renew_spacing: 1800.0,
            endpoint_source,
        }
    }
}

/// How a profile's last read went. Kept in the status record as its words (`ok`,
/// `rateLimited`, `failed("HTTP 500")`), so the names are data: they must not change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum FetchState {
    Idle,
    Ok,
    NoLogin,
    Expired,
    Denied,
    Unreadable,
    RateLimited,
    Failed(String),
    /// The account has no Claude plan (ended, or none): signed in, nothing to read.
    NoPlan,
}

impl FetchState {
    /// The record's word for it.
    pub fn word(&self) -> String {
        match self {
            FetchState::Idle => "idle".into(),
            FetchState::Ok => "ok".into(),
            FetchState::NoLogin => "noLogin".into(),
            FetchState::Expired => "expired".into(),
            FetchState::Denied => "denied".into(),
            FetchState::Unreadable => "unreadable".into(),
            FetchState::RateLimited => "rateLimited".into(),
            FetchState::NoPlan => "noPlan".into(),
            FetchState::Failed(why) => format!("failed(\"{}\")", escape(why)),
        }
    }

    /// The state's kind: the word, and `failed` for any failed reason.
    pub fn kind(&self) -> &'static str {
        match self {
            FetchState::Idle => "idle",
            FetchState::Ok => "ok",
            FetchState::NoLogin => "noLogin",
            FetchState::Expired => "expired",
            FetchState::Denied => "denied",
            FetchState::Unreadable => "unreadable",
            FetchState::RateLimited => "rateLimited",
            FetchState::NoPlan => "noPlan",
            FetchState::Failed(_) => "failed",
        }
    }
}

/// The reason as Swift's `"\(state)"` writes the text inside `failed("...")`: a quote, a
/// backslash and an apostrophe get a backslash, a line break, return, tab and NUL are
/// `\n` `\r` `\t` `\0`, any other control character is `\u{XX}` (upper case hex). Everything
/// else, accented letters and invisible format characters included, is left as it is. (Rust's
/// `{:?}` differs: it leaves the apostrophe alone and writes `\u{1b}` in lower case.)
fn escape(why: &str) -> String {
    let mut out = String::with_capacity(why.len());
    for c in why.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{{{:X}}}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// A sign-in as read, without its token: what the reader decides on. A member it does not have
/// (a `token`, say) is refused by name, so that a host that hands one over by mistake is told
/// rather than silently trusted to have it dropped. The variants without fields are written
/// `NotFound {}`, not `NotFound`: serde drops the members of a unit variant in an internally
/// tagged enum unread, whatever `deny_unknown_fields` says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SignInRead {
    Token {
        key: String,
        expires_at: Option<Epoch>,
        plan: Option<String>,
    },
    /// No sign-in for the folder: no item, or one Claude Code emptied.
    NotFound {},
    /// The read was refused or timed out.
    Denied {},
    /// An item is there, but its text is not a sign-in in a known form.
    Unreadable {},
}

impl SignInRead {
    /// The state a read that gave no token puts the profile in.
    fn failure(&self) -> FetchState {
        match self {
            SignInRead::Denied {} => FetchState::Denied,
            SignInRead::Unreadable {} => FetchState::Unreadable,
            _ => FetchState::NoLogin,
        }
    }

    /// No sign-in, or one in an unknown form: a sign-in may be on its way.
    fn waits(&self) -> bool {
        matches!(self, SignInRead::NotFound {} | SignInRead::Unreadable {})
    }
}

/// The endpoint's answer, or why there is none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum Failure {
    /// 401 or 403: the sign-in was rejected (expired).
    SignInRejected,
    /// 429: busy.
    RateLimited,
    /// No sign-in to ask with, or the folder's sign-in changed while Claude Code was asked.
    SignInGone,
    Http(i64),
    /// No answer (the network's own words).
    Network(String),
    /// A 200 whose body is not a usage answer.
    UnexpectedReply,
    /// Only for Claude Code's ask: it answered, successfully, with no limits at all, for a
    /// folder that has a sign-in. Supporting evidence that the account has no plan.
    NoLimits,
}

/// The word of a read that failed for lack of a connection.
pub const OFFLINE: &str = "offline";

/// What the host asks the endpoint (or the lookup) with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub key: String,
    pub generation: u32,
    pub asked: Epoch,
}

/// What happened. In JSON an event is an object whose `event` member names it (`tick`,
/// `signInRead`, `usageAnswer`...) and whose other members are the variant's fields in
/// camelCase; a time is seconds since 1970. An event without fields is written `ReadNow {}`,
/// not `ReadNow`, so that it too refuses a member it does not have (as on [`SignInRead`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Event {
    /// The periodic tick: the status line file's numbers (if it has fresh ones), and whether
    /// the profile's folder is there to read.
    Tick {
        now: Epoch,
        status_line: Option<Usage>,
        folder_there: bool,
    },
    /// The folder's sign-in record looked at: `changed` when it names another account than the
    /// last look; `seen` the last account it named.
    FolderLooked {
        changed: bool,
        seen: Option<Seat>,
        now: Epoch,
    },
    /// The profile's settings as they are now.
    Profile {
        linked: Option<Seat>,
        poll: f64,
    },
    /// The profile was linked to another account.
    Relinked {
        folder_moved: bool,
        now: Epoch,
    },
    /// The profile's folder changed.
    FolderMoved {
        now: Epoch,
    },
    /// Read at the next tick, whatever the schedule.
    ReadNow {},
    /// Refresh now: read the sign-in again and fetch now, and write the record.
    RefreshRequested {},
    /// What was saved last, adopted at the start.
    Adopt {
        usage: Usage,
        login_email: Option<String>,
        owner: Option<String>,
        plan: Option<String>,
        renew_note: Option<String>,
        owner_account: Option<String>,
        owner_organization: Option<String>,
    },
    /// The sign-in read for `generation` came back.
    SignInRead {
        read: SignInRead,
        generation: u32,
        now: Epoch,
    },
    /// The folder's sign-in record changed while no sign-in could be read: read it now, at most
    /// every `floor`.
    SignInRecordChanged {
        now: Epoch,
        floor: f64,
    },
    /// The usage endpoint's answer; `None`: it gave none and nothing changes.
    UsageAnswer {
        usage: Option<Usage>,
        key: Option<String>,
        asked: Epoch,
        generation: u32,
        now: Epoch,
    },
    UsageFailed {
        failure: Failure,
        asked: Epoch,
        generation: u32,
        now: Epoch,
        key: Option<String>,
    },
    /// The account lookup's answer for `key` (`email` `None`: it failed).
    LookupAnswer {
        email: Option<String>,
        key: String,
        asked: Epoch,
        generation: u32,
        expected: Option<String>,
        now: Epoch,
        account: Option<String>,
        organization: Option<String>,
    },
    /// The token `key`'s account is known.
    AccountFound {
        email: String,
        key: String,
        expected: Option<String>,
        now: Epoch,
        account: Option<String>,
        organization: Option<String>,
    },
    LookupFailed {
        now: Epoch,
    },
    /// The profile reply's plan facts for the sign-in `key` (`None`: the look failed).
    PlanLooked {
        facts: Option<PlanFacts>,
        key: String,
        asked: Epoch,
        generation: u32,
        now: Epoch,
    },
    /// What was saved last said there is no plan, since `since`.
    AdoptNoPlan {
        since: Epoch,
    },
    /// Numbers to take (as a good reading's).
    Numbers {
        usage: Usage,
        now: Epoch,
    },
    RenewRefused {
        note: String,
    },
    RenewStarted {
        note: String,
    },
    RenewEnded {
        note: String,
        generation: u32,
    },
    /// The record was written.
    Written {},
    /// The profile was removed: nothing more is read or saved.
    Stop {},
}

/// What the host must do, in the order given.
// (a short-lived command value: boxing the one reading it can carry would only hide it)
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Action {
    /// Read the sign-in, then hand it back as `SignInRead` with this generation.
    ReadSignIn { generation: u32 },
    /// Keep the sign-in just read, its token included (the host holds the token).
    KeepSignIn,
    /// Drop the kept sign-in and its token.
    ForgetSignIn,
    /// Look up the account of the kept sign-in.
    LookUp(Request),
    /// Fetch the usage with the kept sign-in.
    FetchUsage(Request),
    /// Look at the profile reply for the kept sign-in's plan: answered as `PlanLooked`.
    LookUpPlan(Request),
    /// The account has no plan from now on: no alerts, no planned read.
    NoPlanBegan { since: Epoch },
    /// A plan is seen again: normal reads from now on.
    PlanBack,
    /// The direct read failed: ask Claude Code for the same numbers at once and hand its answer
    /// back as `UsageAnswer` (or its failure as `UsageFailed`) with this request's key,
    /// generation and time. Never asked for the failure of this ask itself.
    AskThroughClaude(Request),
    /// An automatic renewal may be due.
    ConsiderRenew,
    /// Numbers taken (a good reading): the host's alerts for them.
    NumbersTaken {
        usage: Usage,
        credits_before: Option<Credits>,
        now: Epoch,
    },
    /// Plan a read at this time (a full limit's reset), or cancel the planned one.
    PlanResetRead { at: Option<Epoch> },
    /// The folder signed in to another account.
    StartedOver,
    /// Linked to another account it does not read yet: look at the folder afresh.
    LookAfresh,
    /// The sign-in read still names the old account: it is read again soon.
    SignInNotThereYet,
    /// The folder's record changed while no sign-in could be read: it is read now.
    RecordChanged,
    /// Save the record (written when it changed, or when `rewrite_due`).
    Save,
    /// Tick again now.
    Tick,
}

/// How a sign-in or a reading's account relates to the account the profile is linked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Belongs {
    /// The profile is linked to no account (or none is expected): nothing to compare.
    NotLinked,
    /// What was read names no account.
    Unknown,
    Same,
    Other,
}

impl Belongs {
    /// The contract's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Belongs::NotLinked => "notLinked",
            Belongs::Unknown => "unknown",
            Belongs::Same => "same",
            Belongs::Other => "other",
        }
    }
}

/// What names an account: a seat (the folder's record), or an address.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Clue {
    Seat(Option<Seat>),
    Address(Option<String>),
}

/// A reading held until its token's account is known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Held {
    pub usage: Usage,
    pub key: String,
}

#[allow(clippy::large_enum_variant)]
enum Outcome {
    Answer(Option<Usage>),
    Failed(Failure),
}

/// One profile's reader: its state is private, read through the getters, and the whole of it
/// goes to JSON and back with [`ReaderMachine::snapshot`] and [`ReaderMachine::restore`], so a
/// host that must not keep it in memory (a server, between two calls) can keep the text.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderMachine {
    timing: Timing,
    // the profile
    linked: Option<Seat>,
    /// The last account the folder's record named (the sign-in watch).
    seen: Option<Seat>,
    // the numbers and whose they are
    usage: Option<Usage>,
    credits_at: Option<Epoch>,
    state: FetchState,
    plan: Option<String>,
    login_email: Option<String>,
    login_account: Option<String>,
    login_organization: Option<String>,
    profile_for: Option<String>,
    /// The account the numbers were read for; `None` while it is not known, and for a status
    /// line file (which names none).
    numbers_owner: Option<String>,
    numbers_account: Option<String>,
    numbers_organization: Option<String>,
    numbers_key: Option<String>,
    held: Option<Held>,
    /// Readings in a row held for the key being held.
    held_reads: u32,
    /// The numbers are a reading whose account could not be confirmed.
    unconfirmed: bool,
    owner_by_key: BTreeMap<String, String>,
    account_by_key: BTreeMap<String, String>,
    organization_by_key: BTreeMap<String, String>,
    lookup_fails: u32,
    #[serde(with = "wire")]
    next_lookup: Epoch,
    // the plan
    no_plan_since: Option<Epoch>,
    plan_facts: Option<PlanFacts>,
    plan_key: Option<String>,
    #[serde(with = "wire")]
    plan_checked_at: Epoch,
    claude_no_limits_key: Option<String>,
    #[serde(with = "wire")]
    next_plan_check: Epoch,
    // the sign-in and the schedule
    kept: Option<SignInRead>,
    #[serde(with = "wire")]
    last_login_read: Epoch,
    #[serde(with = "wire")]
    expired_line_at: Epoch,
    login_rejected: bool,
    force_login_read: bool,
    #[serde(with = "wire")]
    next_fetch: Epoch,
    backoff: f64,
    in_flight: bool,
    asked_key: Option<String>,
    falling_back_from: Option<Failure>,
    #[serde(with = "wire")]
    last_asked: Epoch,
    /// The next save writes the record even when nothing changed.
    rewrite_due: bool,
    stopped: bool,
    /// When the folder signed in to another account: older answers and status lines are the
    /// old account's.
    sign_in_changed_at: Option<Epoch>,
    sign_in_retries: u32,
    unsettled_key: Option<String>,
    /// Bumped when the folder or the account read changes: an answer asked for before is
    /// dropped. It wraps (only equality is asked of it).
    generation: u32,
    // renewing
    renew_note: Option<String>,
    renewing: bool,
}

impl ReaderMachine {
    /// A reader for a profile linked to `linked`, first fetching at `first_fetch`.
    pub fn new(timing: Timing, linked: Option<Seat>, first_fetch: Epoch) -> ReaderMachine {
        ReaderMachine {
            timing,
            linked,
            seen: None,
            usage: None,
            credits_at: None,
            state: FetchState::Idle,
            plan: None,
            login_email: None,
            login_account: None,
            login_organization: None,
            profile_for: None,
            numbers_owner: None,
            numbers_account: None,
            numbers_organization: None,
            numbers_key: None,
            held: None,
            held_reads: 0,
            unconfirmed: false,
            owner_by_key: BTreeMap::new(),
            account_by_key: BTreeMap::new(),
            organization_by_key: BTreeMap::new(),
            lookup_fails: 0,
            next_lookup: DISTANT_PAST,
            no_plan_since: None,
            plan_facts: None,
            plan_key: None,
            plan_checked_at: DISTANT_PAST,
            claude_no_limits_key: None,
            next_plan_check: DISTANT_PAST,
            kept: None,
            last_login_read: DISTANT_PAST,
            expired_line_at: DISTANT_PAST,
            login_rejected: false,
            force_login_read: false,
            next_fetch: first_fetch,
            backoff: 0.0,
            in_flight: false,
            asked_key: None,
            falling_back_from: None,
            last_asked: DISTANT_PAST,
            rewrite_due: false,
            stopped: false,
            sign_in_changed_at: None,
            sign_in_retries: 0,
            unsettled_key: None,
            generation: 0,
            renew_note: None,
            renewing: false,
        }
    }

    /// The reader's whole state as JSON, for a host that keeps it between calls. Restore it
    /// with [`ReaderMachine::restore`]; the form is this crate's own and changes with it, so it
    /// is for keeping, not for reading by other programs.
    pub fn snapshot(&self) -> Value {
        // (a plain tree of numbers, texts and flags: it always serialises)
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The reader after its program was restarted: what was under way is not any more. A read
    /// in flight (and the Claude Code ask behind it) is forgotten, the answers still to come
    /// are the old generation's and are dropped, a renewal is not running, and the next tick
    /// reads again, the sign-in first (the token was held by the program that is gone). The
    /// numbers, the state and whose they are stay. Without this, a snapshot taken mid-read
    /// waits forever for an answer nobody will give.
    pub fn resume(&mut self) {
        self.in_flight = false;
        self.asked_key = None;
        self.falling_back_from = None;
        self.renewing = false;
        self.force_login_read = true;
        self.next_fetch = DISTANT_PAST;
        self.next_plan_check = DISTANT_PAST;
        self.generation = self.generation.wrapping_add(1);
    }

    /// A reader from a [`ReaderMachine::snapshot`]. Fails, with the reason in words, on
    /// anything that is not one.
    pub fn restore(snapshot: &Value) -> Result<ReaderMachine, String> {
        ReaderMachine::deserialize(snapshot).map_err(|e| e.to_string())
    }

    // -- what the host may ask of the state ------------------------------------------------------

    /// The intervals in use.
    pub fn timing(&self) -> &Timing {
        &self.timing
    }
    /// The account the profile is linked to, when it is.
    pub fn linked(&self) -> Option<&Seat> {
        self.linked.as_ref()
    }
    /// The last account the folder's record named.
    pub fn seen(&self) -> Option<&Seat> {
        self.seen.as_ref()
    }
    /// The numbers held now, whose they are is [`ReaderMachine::numbers_owner`].
    pub fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }
    /// When the credits of the numbers were read.
    pub fn credits_at(&self) -> Option<Epoch> {
        self.credits_at
    }
    /// How the last read went.
    pub fn state(&self) -> &FetchState {
        &self.state
    }
    /// The sign-in's plan word.
    pub fn plan(&self) -> Option<&str> {
        self.plan.as_deref()
    }
    /// The address of the account the kept sign-in belongs to.
    pub fn login_email(&self) -> Option<&str> {
        self.login_email.as_deref()
    }
    /// That account's id.
    pub fn login_account(&self) -> Option<&str> {
        self.login_account.as_deref()
    }
    /// That account's organisation id.
    pub fn login_organization(&self) -> Option<&str> {
        self.login_organization.as_deref()
    }
    /// The key of the sign-in whose account is known.
    pub fn profile_for(&self) -> Option<&str> {
        self.profile_for.as_deref()
    }
    /// The address of the account the numbers were read for; `None` while it is not known,
    /// and for a status line file (which names none).
    pub fn numbers_owner(&self) -> Option<&str> {
        self.numbers_owner.as_deref()
    }
    /// The id of the account the numbers were read for.
    pub fn numbers_account(&self) -> Option<&str> {
        self.numbers_account.as_deref()
    }
    /// That account's organisation id.
    pub fn numbers_organization(&self) -> Option<&str> {
        self.numbers_organization.as_deref()
    }
    /// The key of the sign-in the numbers were read with.
    pub fn numbers_key(&self) -> Option<&str> {
        self.numbers_key.as_deref()
    }
    /// The address the account lookup gave, by sign-in key (for `reader.inspect` only).
    pub(crate) fn owner_by_key(&self) -> &BTreeMap<String, String> {
        &self.owner_by_key
    }
    /// The account id the lookup gave, by sign-in key (for `reader.inspect` only).
    pub(crate) fn account_by_key(&self) -> &BTreeMap<String, String> {
        &self.account_by_key
    }
    /// The organisation id the lookup gave, by sign-in key (for `reader.inspect` only).
    pub(crate) fn organization_by_key(&self) -> &BTreeMap<String, String> {
        &self.organization_by_key
    }
    /// The time of the last status line reading taken in while the state was expired (for
    /// `reader.inspect` only).
    pub(crate) fn expired_line_at(&self) -> Epoch {
        self.expired_line_at
    }
    /// The sign-in key the read under way was asked with (for `reader.inspect` only).
    pub(crate) fn asked_key(&self) -> Option<&str> {
        self.asked_key.as_deref()
    }
    /// A reading held until its sign-in's account is known.
    pub fn held(&self) -> Option<&Held> {
        self.held.as_ref()
    }
    /// How many readings in a row were held for the key held.
    pub fn held_reads(&self) -> u32 {
        self.held_reads
    }
    /// The numbers are a reading whose account could not be confirmed.
    pub fn unconfirmed(&self) -> bool {
        self.unconfirmed
    }
    /// How many account lookups in a row failed.
    pub fn lookup_fails(&self) -> u32 {
        self.lookup_fails
    }
    /// The earliest time to look an account up again (`DISTANT_PAST`: now).
    pub fn next_lookup(&self) -> Epoch {
        self.next_lookup
    }
    /// Since when the account has had no plan.
    pub fn no_plan_since(&self) -> Option<Epoch> {
        self.no_plan_since
    }
    /// The last plan facts of the profile reply.
    pub fn plan_facts(&self) -> Option<&PlanFacts> {
        self.plan_facts.as_ref()
    }
    /// The key of the sign-in the plan facts are for.
    pub fn plan_key(&self) -> Option<&str> {
        self.plan_key.as_deref()
    }
    /// When the plan facts were read.
    pub fn plan_checked_at(&self) -> Epoch {
        self.plan_checked_at
    }
    /// The earliest time to look at the profile again while there is no plan.
    pub fn next_plan_check(&self) -> Epoch {
        self.next_plan_check
    }
    /// The sign-in as last read (without its token).
    pub fn kept(&self) -> Option<&SignInRead> {
        self.kept.as_ref()
    }
    /// When the sign-in was last read.
    pub fn last_login_read(&self) -> Epoch {
        self.last_login_read
    }
    /// The endpoint rejected the kept sign-in.
    pub fn login_rejected(&self) -> bool {
        self.login_rejected
    }
    /// The sign-in is read at the next tick whatever the schedule.
    pub fn force_login_read(&self) -> bool {
        self.force_login_read
    }
    /// The earliest time of the next read (`DISTANT_PAST`: now).
    pub fn next_fetch(&self) -> Epoch {
        self.next_fetch
    }
    /// The busy backoff in seconds (0: none).
    pub fn backoff(&self) -> f64 {
        self.backoff
    }
    /// A read is under way.
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }
    /// The failure of the direct read that Claude Code is being asked about.
    pub fn falling_back_from(&self) -> Option<&Failure> {
        self.falling_back_from.as_ref()
    }
    /// When the last read was asked.
    pub fn last_asked(&self) -> Epoch {
        self.last_asked
    }
    /// The next save writes the record even when nothing changed.
    pub fn rewrite_due(&self) -> bool {
        self.rewrite_due
    }
    /// The profile was removed.
    pub fn stopped(&self) -> bool {
        self.stopped
    }
    /// When the folder last signed in to another account.
    pub fn sign_in_changed_at(&self) -> Option<Epoch> {
        self.sign_in_changed_at
    }
    /// How many times the sign-in was read again since that change.
    pub fn sign_in_retries(&self) -> u32 {
        self.sign_in_retries
    }
    /// Counts the changes of folder or account: an answer asked for under another generation
    /// is dropped. It wraps; compare it only for equality.
    pub fn generation(&self) -> u32 {
        self.generation
    }
    /// The sign-in key Claude Code last said "no limits" for (supporting evidence of no plan).
    pub fn claude_no_limits_key(&self) -> Option<&str> {
        self.claude_no_limits_key.as_deref()
    }
    /// What the last renewal said.
    pub fn renew_note(&self) -> Option<&str> {
        self.renew_note.as_deref()
    }
    /// A renewal is under way.
    pub fn renewing(&self) -> bool {
        self.renewing
    }

    /// The endpoint did not answer the last time (an error, or busy).
    pub fn failing(&self) -> bool {
        matches!(self.state, FetchState::Failed(_) | FetchState::RateLimited)
    }

    /// The folder is signed in to another account than the profile's.
    pub fn on_other_account(&self) -> bool {
        self.belongs(&Clue::Seat(self.seen.clone()), None) == Belongs::Other
    }

    /// The one "is it another account" rule: what a clue names, against the profile's account
    /// (the linked seat, by the one owner rule: the ids in any case), or against an expected
    /// address (any case).
    pub fn belongs(&self, clue: &Clue, expected: Option<&str>) -> Belongs {
        match clue {
            Clue::Seat(s) => {
                let Some(linked) = &self.linked else {
                    return Belongs::NotLinked;
                };
                let Some(s) = s else { return Belongs::Unknown };
                if s.same_account(linked) {
                    Belongs::Same
                } else {
                    Belongs::Other
                }
            }
            Clue::Address(a) => {
                let Some(expected) = expected else {
                    return Belongs::NotLinked;
                };
                let Some(a) = a else { return Belongs::Unknown };
                if a.to_lowercase() == expected.to_lowercase() {
                    Belongs::Same
                } else {
                    Belongs::Other
                }
            }
        }
    }

    /// A renewal may run in the folder as it is now: a profile linked to no account, or one
    /// signed in to the profile's own.
    pub fn renews_in(&self, folder_now: Option<&Seat>) -> bool {
        matches!(
            self.belongs(&Clue::Seat(folder_now.cloned()), None),
            Belongs::NotLinked | Belongs::Same
        )
    }

    /// An automatic renewal may run now: Renew on, none under way, the folder not on another
    /// account as last seen nor now, and the last attempt `renew_spacing` ago or more.
    pub fn may_renew_by_itself(
        &self,
        auto_renew: bool,
        folder_now: Option<&Seat>,
        last_attempt: Option<Epoch>,
        now: Epoch,
    ) -> bool {
        if !auto_renew || self.renewing || self.on_other_account() || !self.renews_in(folder_now) {
            return false;
        }
        !last_attempt.is_some_and(|t| now - t < self.timing.renew_spacing)
    }

    /// The folder's record may be watched for a sign-in: nothing under way, and the last read
    /// found none (or one in an unknown form).
    pub fn watches_sign_in(&self) -> bool {
        !self.stopped
            && !self.in_flight
            && self.kept.as_ref().is_some_and(SignInRead::waits)
            && matches!(self.state, FetchState::NoLogin | FetchState::Unreadable)
    }

    /// The kept sign-in is read again only when needed.
    pub fn needs_sign_in_read(&self, now: Epoch) -> bool {
        let usable = match &self.kept {
            Some(SignInRead::Token { expires_at, .. }) => {
                !self.login_rejected
                    && expires_at.unwrap_or(DISTANT_FUTURE) > now + self.timing.expires_soon
            }
            _ => false,
        };
        let wait = match &self.kept {
            None => 0.0,
            Some(k) if k.waits() => self.timing.sign_in_retry,
            Some(_) => self.timing.kept_sign_in_retry,
        };
        self.force_login_read || (!usable && now - self.last_login_read >= wait)
    }

    /// A limit read as full whose reset time has passed: the numbers are out of date.
    pub fn reset_passed(u: &Usage, now: Epoch) -> bool {
        (is_full(u.five_hour) && reset_passed(u.five_hour_resets, now))
            || (is_full(u.weekly) && reset_passed(u.weekly_resets, now))
    }

    /// When to read again for a full limit's reset: 2 s after the first full limit resets.
    pub fn reset_read_at_for(u: &Usage, now: Epoch) -> Option<Epoch> {
        [
            (u.five_hour, u.five_hour_resets),
            (u.weekly, u.weekly_resets),
        ]
        .iter()
        .filter_map(|(p, r)| if is_full(*p) { *r } else { None })
        .filter(|r| *r > now)
        .fold(None, |best: Option<Epoch>, r| {
            Some(best.map_or(r, |b| b.min(r)))
        })
        .map(|r| r + 2.0)
    }

    /// The read planned for the numbers kept now.
    pub fn reset_read_at(&self, now: Epoch) -> Option<Epoch> {
        if self.stopped {
            return None;
        }
        self.usage
            .as_ref()
            .and_then(|u| Self::reset_read_at_for(u, now))
    }

    // -- events ------------------------------------------------------------------------------

    /// Handle an event; the actions come back in the order the host performs them.
    pub fn handle(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Tick {
                now,
                status_line,
                folder_there,
            } => self.tick(now, status_line, folder_there),
            Event::FolderLooked { changed, seen, now } => {
                self.seen = seen;
                if changed {
                    self.start_over(now)
                } else {
                    vec![]
                }
            }
            Event::Profile { linked, poll } => {
                self.linked = linked;
                self.timing.poll = poll;
                vec![]
            }
            Event::Relinked { folder_moved, now } => {
                let reads_new_already = !folder_moved
                    && self.belongs(&Clue::Seat(self.seen.clone()), None) == Belongs::Same;
                if folder_moved {
                    self.generation = self.generation.wrapping_add(1);
                }
                let mut out = Vec::new();
                if !reads_new_already {
                    out.extend(self.start_over(now));
                    out.push(Action::LookAfresh);
                }
                out.push(Action::Tick);
                out
            }
            Event::FolderMoved { now } => {
                self.login_email = None;
                self.login_account = None;
                self.login_organization = None;
                self.profile_for = None;
                self.next_fetch = DISTANT_PAST;
                self.kept = None;
                self.forget_numbers_owner();
                self.forget_plan();
                self.generation = self.generation.wrapping_add(1);
                self.sign_in_changed_at = Some(now);
                vec![Action::ForgetSignIn]
            }
            Event::ReadNow {} => {
                self.next_fetch = DISTANT_PAST;
                self.next_plan_check = DISTANT_PAST;
                vec![]
            }
            Event::RefreshRequested {} => {
                self.next_fetch = DISTANT_PAST;
                self.force_login_read = true;
                self.rewrite_due = true;
                self.next_plan_check = DISTANT_PAST;
                vec![]
            }
            Event::Adopt {
                usage,
                login_email,
                owner,
                plan,
                renew_note,
                owner_account,
                owner_organization,
            } => {
                self.usage = Some(usage);
                self.login_email = login_email;
                self.numbers_owner = owner;
                self.plan = plan;
                self.renew_note = renew_note;
                self.numbers_account = if self.numbers_owner.is_none() {
                    None
                } else {
                    owner_account
                };
                self.numbers_organization = if self.numbers_account.is_none() {
                    None
                } else {
                    owner_organization
                };
                vec![]
            }
            Event::SignInRead {
                read,
                generation,
                now,
            } => {
                if generation != self.generation {
                    self.in_flight = false;
                    self.next_fetch = DISTANT_PAST;
                    return vec![Action::Tick];
                }
                self.kept = Some(read.clone());
                self.last_login_read = now;
                self.login_rejected = false;
                self.force_login_read = false;
                let mut out = vec![Action::KeepSignIn];
                out.extend(self.ask(&read, generation, now));
                out
            }
            Event::SignInRecordChanged { now, floor } => {
                if now - self.last_login_read < floor {
                    return vec![];
                }
                self.force_login_read = true;
                self.next_fetch = DISTANT_PAST;
                self.next_plan_check = DISTANT_PAST;
                vec![Action::RecordChanged, Action::Tick]
            }
            Event::UsageAnswer {
                usage,
                key,
                asked,
                generation,
                now,
            } => self.answered(Outcome::Answer(usage), key, asked, generation, now),
            Event::UsageFailed {
                failure,
                asked,
                generation,
                now,
                key,
            } => self.answered(Outcome::Failed(failure), key, asked, generation, now),
            Event::LookupAnswer {
                email,
                key,
                asked,
                generation,
                expected,
                now,
                account,
                organization,
            } => {
                if generation != self.generation {
                    return vec![];
                }
                if self.sign_in_changed_at.is_some_and(|at| asked < at) {
                    return vec![];
                }
                let mut out = match &email {
                    Some(e) => self.found(e, account, organization, &key, expected.as_deref(), now),
                    None => {
                        self.lookup_failed(now);
                        vec![]
                    }
                };
                // no plan: this lookup was the hourly look (its plan facts follow as PlanLooked
                // when the reply had them); a failed one ends it here, tried again soon
                if self.state == FetchState::NoPlan {
                    self.in_flight = false;
                    if email.is_none() {
                        self.next_plan_check = now + self.timing.no_plan_retry;
                    }
                }
                out.push(Action::Save);
                out
            }
            Event::PlanLooked {
                facts,
                key,
                asked,
                generation,
                now,
            } => self.plan_looked(facts, &key, asked, generation, now),
            Event::AdoptNoPlan { since } => {
                if self.stopped || self.state != FetchState::Idle || self.usage.is_some() {
                    return vec![];
                }
                self.state = FetchState::NoPlan;
                self.no_plan_since = Some(since);
                self.next_plan_check = DISTANT_PAST;
                vec![]
            }
            Event::AccountFound {
                email,
                key,
                expected,
                now,
                account,
                organization,
            } => self.found(
                &email,
                account,
                organization,
                &key,
                expected.as_deref(),
                now,
            ),
            Event::LookupFailed { now } => {
                self.lookup_failed(now);
                vec![]
            }
            Event::Numbers { usage, now } => self.take(usage, now),
            Event::RenewRefused { note } => {
                if self.stopped {
                    return vec![];
                }
                self.renew_note = Some(note);
                vec![Action::Save]
            }
            Event::RenewStarted { note } => {
                if self.stopped {
                    return vec![];
                }
                self.renewing = true;
                self.renew_note = Some(note);
                vec![Action::Save]
            }
            Event::RenewEnded { note, generation } => {
                if self.stopped {
                    return vec![];
                }
                self.renewing = false;
                if generation != self.generation {
                    return vec![];
                }
                self.renew_note = Some(note);
                self.next_fetch = DISTANT_PAST;
                self.next_plan_check = DISTANT_PAST;
                self.force_login_read = true;
                vec![Action::Tick]
            }
            Event::Written {} => {
                self.rewrite_due = false;
                vec![]
            }
            Event::Stop {} => {
                self.stopped = true;
                vec![Action::PlanResetRead { at: None }]
            }
        }
    }

    fn forget_numbers_owner(&mut self) {
        self.numbers_owner = None;
        self.numbers_account = None;
        self.numbers_organization = None;
        self.numbers_key = None;
        self.held = None;
        self.held_reads = 0;
        self.unconfirmed = false;
    }

    // -- the steps -----------------------------------------------------------------------------

    fn tick(&mut self, now: Epoch, status_line: Option<Usage>, folder_there: bool) -> Vec<Action> {
        if self.stopped {
            return vec![];
        }
        let mut out = Vec::new();
        // (no plan: a status line written since the first day and the last profile look is Claude
        // Code reading limits, so there is a plan: its numbers end "no plan". One older than
        // those is the last plan's, not believed)
        let no_plan_seen = self
            .no_plan_since
            .unwrap_or(DISTANT_PAST)
            .max(self.plan_checked_at);
        let line_at = status_line.as_ref().map_or(DISTANT_PAST, |l| l.fetched_at);
        if self.state != FetchState::NoPlan || line_at > no_plan_seen {
            if let Some(mut local) = status_line {
                let newer_than_ours =
                    local.fetched_at > self.usage.as_ref().map_or(DISTANT_PAST, |u| u.fetched_at);
                let after_change =
                    local.fetched_at > self.sign_in_changed_at.unwrap_or(DISTANT_PAST);
                if newer_than_ours && after_change {
                    // the status line has only the two limits: the model limits and credits stay
                    // as the endpoint last gave them
                    local.scoped = self
                        .usage
                        .as_ref()
                        .map(|u| u.scoped.clone())
                        .unwrap_or_default();
                    local.credits = self.usage.as_ref().and_then(|u| u.credits.clone());
                    local.no_five_hour = self.usage.as_ref().is_some_and(|u| u.no_five_hour);
                    if local.no_five_hour {
                        local.five_hour = None;
                        local.five_hour_resets = None;
                    }
                    self.usage = Some(local.clone());
                    self.forget_numbers_owner_keep_held();
                    if self.state == FetchState::Expired {
                        self.expired_line_at = local.fetched_at;
                    }
                    if self.state == FetchState::NoPlan {
                        out.extend(self.take(local, now));
                    }
                }
            }
        }
        // the kept sign-in expired (or was rejected), and Claude Code wrote its status line since
        // it was read: Claude Code is working, so it has renewed its own sign-in
        if self.state == FetchState::Expired
            && self.expired_line_at > self.last_login_read
            && now - self.last_login_read >= self.timing.sign_in_retry
            && !self.force_login_read
        {
            self.force_login_read = true;
            self.next_fetch = DISTANT_PAST;
        }
        if let Some(u) = &self.usage {
            if Self::reset_passed(u, now)
                && !self.failing()
                && now - self.last_asked >= self.timing.reset_reread_floor
            {
                self.next_fetch = DISTANT_PAST;
            }
        }
        // no plan: no usage reads at the interval's pace; the profile is looked at about hourly
        if self.state == FetchState::NoPlan {
            if now >= self.next_plan_check && folder_there {
                out.extend(self.check_plan(now));
            }
            out.push(Action::Save);
            return out;
        }
        if now >= self.next_fetch && folder_there {
            out.extend(self.fetch(now));
        }
        out.push(Action::Save);
        out
    }

    /// (a status line names no account: whose these are is not known; `held` and the count of
    /// held readings are not touched here)
    fn forget_numbers_owner_keep_held(&mut self) {
        self.numbers_owner = None;
        self.numbers_account = None;
        self.numbers_organization = None;
        self.numbers_key = None;
    }

    /// The profile's plan facts forgotten, and with them "no plan": another account, or another
    /// folder.
    fn forget_plan(&mut self) {
        self.no_plan_since = None;
        self.plan_facts = None;
        self.plan_key = None;
        self.plan_checked_at = DISTANT_PAST;
        self.claude_no_limits_key = None;
        self.next_plan_check = DISTANT_PAST;
        if self.state == FetchState::NoPlan {
            self.state = FetchState::Idle;
        }
    }

    /// While there is no plan: the sign-in is read when needed, then only the profile is asked.
    fn check_plan(&mut self, now: Epoch) -> Vec<Action> {
        if self.in_flight {
            return vec![];
        }
        self.next_plan_check = now + self.timing.no_plan_recheck;
        self.in_flight = true;
        if self.needs_sign_in_read(now) {
            return vec![Action::ReadSignIn {
                generation: self.generation,
            }];
        }
        let read = self.kept.clone().unwrap_or(SignInRead::NotFound {});
        self.ask(&read, self.generation, now)
    }

    /// What the plan facts of `key`'s sign-in say, with what Claude Code said: begins "no plan"
    /// or ends it (a plan seen). Numbers read for the sign-in outrank a profile reply that raced
    /// them (state `Ok`).
    fn judge_plan(&mut self, now: Epoch) -> Vec<Action> {
        let (Some(facts), Some(key)) = (self.plan_facts.clone(), self.plan_key.clone()) else {
            return vec![];
        };
        match facts.verdict() {
            PlanVerdict::Paid => {
                if self.state != FetchState::NoPlan {
                    self.no_plan_since = None;
                    return vec![];
                }
                self.no_plan_since = None;
                self.state = FetchState::Idle;
                self.next_fetch = DISTANT_PAST;
                self.backoff = 0.0;
                self.rewrite_due = true;
                vec![Action::PlanBack, Action::Tick]
            }
            v @ (PlanVerdict::None | PlanVerdict::Unclear) => {
                let evidence = v == PlanVerdict::None
                    || self.claude_no_limits_key.as_deref() == Some(key.as_str());
                if !evidence || self.state == FetchState::Ok {
                    return vec![];
                }
                if self.state == FetchState::NoPlan {
                    self.next_plan_check = now + self.timing.no_plan_recheck;
                    return vec![];
                }
                let since = self.no_plan_since.unwrap_or(now);
                self.no_plan_since = Some(since);
                self.state = FetchState::NoPlan;
                self.backoff = 0.0;
                self.held = None;
                self.held_reads = 0;
                self.usage = None;
                self.credits_at = None;
                self.in_flight = false;
                self.next_plan_check = now + self.timing.no_plan_recheck;
                self.next_fetch = self.next_plan_check;
                self.rewrite_due = true;
                vec![
                    Action::NoPlanBegan { since },
                    Action::PlanResetRead { at: None },
                ]
            }
        }
    }

    fn plan_looked(
        &mut self,
        facts: Option<PlanFacts>,
        key: &str,
        asked: Epoch,
        gen: u32,
        now: Epoch,
    ) -> Vec<Action> {
        let checking = self.state == FetchState::NoPlan; // the hourly look ends here
        if checking {
            self.in_flight = false;
        }
        if self.stopped || gen != self.generation {
            return if checking { vec![Action::Tick] } else { vec![] };
        }
        if self.sign_in_changed_at.is_some_and(|at| asked < at) {
            return vec![];
        }
        if let Some(SignInRead::Token { key: k, .. }) = &self.kept {
            if k != key {
                return vec![]; // the sign-in moved on since it was asked for
            }
        }
        // a reply for a sign-in that is not the folder's yet (right after a switch the store can
        // hold the old account's): its plan is the old account's, so it counts as a look that
        // failed
        let facts = if self.unsettled_key.as_deref() == Some(key) {
            None
        } else {
            facts
        };
        let Some(facts) = facts else {
            // the look failed: a profile with no plan looks again soon (not at the hour)
            if checking {
                self.next_plan_check = now + self.timing.no_plan_retry;
            }
            return vec![Action::Save];
        };
        self.plan_facts = Some(facts);
        self.plan_key = Some(key.to_string());
        self.plan_checked_at = now;
        let mut out = self.judge_plan(now);
        out.push(Action::Save);
        out
    }

    /// The folder signed in to another account: the kept sign-in, the numbers and the alert
    /// marks are the old account's.
    fn start_over(&mut self, now: Epoch) -> Vec<Action> {
        self.kept = None;
        self.force_login_read = true;
        self.login_rejected = false;
        self.login_email = None;
        self.login_account = None;
        self.login_organization = None;
        self.profile_for = None;
        self.plan = None;
        self.renew_note = None;
        self.usage = None;
        self.credits_at = None;
        self.state = FetchState::Idle;
        self.backoff = 0.0;
        self.forget_plan();
        self.forget_numbers_owner();
        self.sign_in_changed_at = Some(now);
        self.sign_in_retries = 0;
        self.generation = self.generation.wrapping_add(1); // answers under way are the old account's
        self.next_fetch = DISTANT_PAST;
        vec![Action::ForgetSignIn, Action::StartedOver]
    }

    /// The wait to the next try: the interval, plus the backoff while the endpoint is busy,
    /// that sum at most `busy_wait_cap` (never under the interval itself).
    fn wait(&self) -> f64 {
        self.timing
            .poll
            .max((self.timing.poll + self.backoff).min(self.timing.busy_wait_cap))
    }

    fn fetch(&mut self, now: Epoch) -> Vec<Action> {
        if self.in_flight {
            return vec![];
        }
        self.last_asked = now;
        self.next_fetch = now + self.wait();
        self.in_flight = true;
        if self.needs_sign_in_read(now) {
            return vec![Action::ReadSignIn {
                generation: self.generation,
            }];
        }
        let read = self.kept.clone().unwrap_or(SignInRead::NotFound {});
        self.ask(&read, self.generation, now)
    }

    fn ask(&mut self, read: &SignInRead, gen: u32, now: Epoch) -> Vec<Action> {
        if self.stopped {
            self.in_flight = false;
            return vec![];
        }
        let SignInRead::Token {
            key,
            expires_at,
            plan,
        } = read
        else {
            self.in_flight = false;
            self.rewrite_due = true; // a read's answer: written, changed or not
            if self.state == FetchState::NoPlan {
                self.no_plan_since = None; // (no sign-in to look at any more: not "no plan" now)
            }
            self.state = read.failure();
            // signed out: nothing to renew, so what the last renewal said is no help now
            if *read == (SignInRead::NotFound {}) {
                self.renew_note = None;
            }
            // no sign-in yet (or one it cannot read): look again soon, not at the next interval
            if read.waits() {
                self.next_fetch = now + self.timing.sign_in_retry;
            }
            return vec![Action::Save];
        };
        self.plan = plan.clone();
        self.asked_key = Some(key.clone());
        // no plan: only the profile is asked, and the account looked up with it when it is not
        // known yet. A lapsed sign-in is an expired one, the first day kept
        if self.state == FetchState::NoPlan {
            if expires_at.is_some_and(|e| e < now) {
                self.in_flight = false;
                self.rewrite_due = true;
                self.state = FetchState::Expired;
                return vec![Action::Save, Action::ConsiderRenew];
            }
            let req = Request {
                key: key.clone(),
                generation: gen,
                asked: now,
            };
            if self.profile_for.as_deref() != Some(key.as_str())
                && !self.owner_by_key.contains_key(key)
                && now >= self.next_lookup
            {
                return vec![Action::LookUp(req)];
            }
            return vec![Action::LookUpPlan(req)];
        }
        if expires_at.is_some_and(|e| e < now) {
            self.in_flight = false;
            self.rewrite_due = true;
            self.state = FetchState::Expired;
            return vec![Action::Save, Action::ConsiderRenew];
        }
        let mut out = Vec::new();
        // the token's account: looked up once per token (a confirmed one keeps its owner), again
        // with backoff while it fails
        if self.profile_for.as_deref() != Some(key.as_str())
            && !self.owner_by_key.contains_key(key)
            && now >= self.next_lookup
        {
            out.push(Action::LookUp(Request {
                key: key.clone(),
                generation: gen,
                asked: now,
            }));
        }
        out.push(Action::FetchUsage(Request {
            key: key.clone(),
            generation: gen,
            asked: now,
        }));
        out
    }

    /// A direct read's failure Claude Code is asked about at once: busy, another HTTP code, a
    /// reply that is not a usage answer, a network error. Not "no internet" and not a rejected
    /// sign-in.
    pub fn tries_claude_code_after(failure: &Failure) -> bool {
        match failure {
            Failure::SignInRejected | Failure::SignInGone | Failure::NoLimits => false,
            Failure::Network(why) => why != OFFLINE,
            Failure::RateLimited | Failure::Http(_) | Failure::UnexpectedReply => true,
        }
    }

    fn answered(
        &mut self,
        result: Outcome,
        key: Option<String>,
        asked: Epoch,
        gen: u32,
        now: Epoch,
    ) -> Vec<Action> {
        let direct = self.falling_back_from.take(); // set: this is Claude Code's answer, asked after that direct failure
        self.in_flight = false;
        if self.stopped {
            return vec![];
        }
        // asked for a folder or account it no longer reads, or with the old account's sign-in
        if gen != self.generation {
            self.next_fetch = DISTANT_PAST;
            return vec![Action::Tick];
        }
        if self.sign_in_changed_at.is_some_and(|at| asked < at) {
            self.next_fetch = DISTANT_PAST;
            return vec![];
        }
        // the direct read failed: Claude Code is asked for the numbers at once, the read still
        // under way (only a direct failure asks; the failure of that ask ends here)
        if direct.is_none() && self.state != FetchState::NoPlan {
            if let Outcome::Failed(failure) = &result {
                if Self::tries_claude_code_after(failure) {
                    if let Some(ask_key) = key.clone().or_else(|| self.asked_key.clone()) {
                        self.falling_back_from = Some(failure.clone());
                        self.in_flight = true;
                        return vec![Action::AskThroughClaude(Request {
                            key: ask_key,
                            generation: gen,
                            asked,
                        })];
                    }
                }
            }
        }
        self.rewrite_due = true; // a read's answer: written, changed or not
        let mut result = result;
        let mut said_no_limits = false;
        if let Some(direct) = direct {
            // Claude Code's ask failed, or said nothing: the direct failure stands
            if matches!(result, Outcome::Answer(None)) {
                result = Outcome::Failed(direct.clone());
            }
            if matches!(result, Outcome::Failed(Failure::NoLimits)) {
                said_no_limits = true;
            }
            if matches!(result, Outcome::Failed(_)) {
                result = Outcome::Failed(direct);
            }
        }
        let mut out = Vec::new();
        match result {
            Outcome::Answer(answer) => {
                if let Some(u) = answer {
                    // an empty answer: nothing changes; else it replaces the numbers
                    out = self.reading(u, key.as_deref(), now);
                }
            }
            Outcome::Failed(_) if self.state == FetchState::NoPlan => {
                // no plan: a failed read says nothing more (the profile is looked at, by the hour)
            }
            Outcome::Failed(failure) => match failure {
                Failure::NoLimits => {} // (only ever an ask's, handled above)
                Failure::Network(why) => self.state = FetchState::Failed(why),
                Failure::UnexpectedReply => {
                    self.state = FetchState::Failed("unexpected reply".into())
                }
                Failure::SignInGone => {
                    self.state = FetchState::Failed("the sign-in to ask with is gone".into())
                }
                Failure::SignInRejected => {
                    self.state = FetchState::Expired;
                    self.login_rejected = true;
                    out = vec![Action::ConsiderRenew];
                }
                Failure::RateLimited => {
                    self.state = FetchState::RateLimited;
                    self.backoff = (self.backoff * 2.0)
                        .max(self.timing.backoff_floor)
                        .min(self.timing.backoff_cap);
                    self.next_fetch = now + self.wait();
                }
                Failure::Http(code) => self.state = FetchState::Failed(format!("HTTP {code}")),
            },
        }
        // Claude Code answered, successfully, with no limits while the folder has this sign-in:
        // supporting evidence for "no plan", judged with the profile's plan facts (looked at
        // again when they are older than the floor)
        if said_no_limits {
            if let Some(k) = key.clone().or_else(|| self.asked_key.clone()) {
                self.claude_no_limits_key = Some(k.clone());
                if self.plan_key.as_deref() == Some(k.as_str())
                    && self.plan_facts.is_some()
                    && now - self.plan_checked_at < self.timing.plan_check_floor
                {
                    out.extend(self.judge_plan(now));
                } else {
                    out.push(Action::LookUpPlan(Request {
                        key: k,
                        generation: gen,
                        asked: now,
                    }));
                }
            }
        }
        out.push(Action::Save);
        out
    }

    /// Whose a good reading is: the account of the key it was read with; never the folder's
    /// record. A key whose account is not known yet: held (neither shown nor alerted) until its
    /// lookup comes back; the numbers before it, whose account is known, stay meanwhile. A key
    /// confirmed before keeps its account (a lookup outage never blanks or freezes it). At the
    /// second reading still without an account, the numbers show as "account not confirmed".
    fn reading(&mut self, u: Usage, key: Option<&str>, now: Epoch) -> Vec<Action> {
        if let Some(key) = key {
            let known = if self.profile_for.as_deref() == Some(key) {
                self.login_email.clone()
            } else {
                self.owner_by_key.get(key).cloned()
            };
            if let Some(known) = known {
                let own = self.profile_for.as_deref() == Some(key);
                self.held = None;
                self.held_reads = 0;
                self.unconfirmed = false;
                self.numbers_key = Some(key.to_string());
                self.numbers_owner = Some(known);
                self.numbers_account = if own {
                    self.login_account.clone()
                } else {
                    self.account_by_key.get(key).cloned()
                };
                self.numbers_organization = if own {
                    self.login_organization.clone()
                } else {
                    self.organization_by_key.get(key).cloned()
                };
                return self.take(u, now);
            }
            // (a key already shown as not confirmed stays shown so, read after read)
            if !(self.unconfirmed && self.numbers_key.as_deref() == Some(key)) {
                self.held_reads = if self.held.as_ref().is_some_and(|h| h.key == key) {
                    self.held_reads.saturating_add(1)
                } else {
                    1
                };
                if self.held_reads < 2 {
                    self.held = Some(Held {
                        usage: u,
                        key: key.to_string(),
                    });
                    self.state = FetchState::Ok;
                    return vec![];
                }
            }
            self.held = None;
            self.numbers_key = Some(key.to_string());
            self.numbers_owner = None;
            self.numbers_account = None;
            self.numbers_organization = None;
            self.unconfirmed = true;
            self.take(u, now)
        } else {
            self.held = None;
            self.numbers_key = None;
            self.numbers_owner = None;
            self.numbers_account = None;
            self.numbers_organization = None;
            self.unconfirmed = false;
            self.take(u, now)
        }
    }

    /// A good reading kept: its credits carried on, the state ok, no backoff; the host's alerts,
    /// then the read at its reset.
    fn take(&mut self, mut u: Usage, now: Epoch) -> Vec<Action> {
        let before = self.usage.as_ref().and_then(|x| x.credits.clone());
        let read_now = u.credits.is_some();
        // a status line file has no credits: keep the last ones the endpoint gave (Claude
        // Code's answer, like the status line's, names no credits when it has none: the last
        // ones carry on)
        u.credits = carry_credits(u.credits.take(), before.as_ref(), now).or_else(|| {
            if u.source == self.timing.endpoint_source {
                None
            } else {
                before.clone()
            }
        });
        // (when they were read: this reading's time when it gave them, else the carried ones' own)
        self.credits_at = if u.credits.is_none() {
            None
        } else if read_now {
            Some(u.fetched_at)
        } else {
            self.credits_at
        };
        self.usage = Some(u.clone());
        self.state = FetchState::Ok;
        self.backoff = 0.0;
        // numbers are a plan: no "no plan" any more (the facts of a profile reply that lagged
        // are not believed over them)
        let was_no_plan = self.no_plan_since.is_some();
        self.no_plan_since = None;
        self.claude_no_limits_key = None;
        let mut out = Vec::new();
        if was_no_plan {
            out.push(Action::PlanBack);
        }
        out.push(Action::NumbersTaken {
            usage: u,
            credits_before: before,
            now,
        });
        out.push(Action::PlanResetRead {
            at: self.reset_read_at(now),
        });
        out
    }

    /// The account of the key came back: it is the sign-in's address, and the account of the
    /// numbers read with that key. A reading held for it is taken now; numbers shown as
    /// "account not confirmed" are its own from now on.
    fn found(
        &mut self,
        email: &str,
        account: Option<String>,
        organization: Option<String>,
        key: &str,
        expected: Option<&str>,
        now: Epoch,
    ) -> Vec<Action> {
        let account = account.filter(|a| !a.is_empty());
        let organization = if account.is_none() {
            None
        } else {
            organization.filter(|o| !o.is_empty())
        };
        self.login_email = Some(email.to_string());
        self.login_account = account.clone();
        self.login_organization = organization.clone();
        self.profile_for = Some(key.to_string());
        let mut out = self.check_new_sign_in(email, organization.as_deref(), expected, now);
        self.unsettled_key = if out.is_empty() {
            None
        } else {
            Some(key.to_string())
        }; // (a plan reply for this key, answered with it, is another account's)
        self.owner_by_key.insert(key.to_string(), email.to_string());
        match &account {
            Some(a) => {
                self.account_by_key.insert(key.to_string(), a.clone());
            }
            None => {
                self.account_by_key.remove(key);
            }
        }
        match &organization {
            Some(o) => {
                self.organization_by_key.insert(key.to_string(), o.clone());
            }
            None => {
                self.organization_by_key.remove(key);
            }
        }
        self.lookup_fails = 0;
        self.next_lookup = DISTANT_PAST;
        if let Some(h) = self.held.clone().filter(|h| h.key == key) {
            self.held = None;
            self.held_reads = 0;
            self.numbers_key = Some(key.to_string());
            self.numbers_owner = Some(email.to_string());
            self.numbers_account = account;
            self.numbers_organization = organization;
            out.extend(self.take(h.usage, now));
        } else if self.numbers_key.as_deref() == Some(key) {
            self.numbers_owner = Some(email.to_string());
            self.numbers_account = account;
            self.numbers_organization = organization; // the numbers read with this key: its account's
            if self.unconfirmed {
                if let Some(u) = self.usage.clone() {
                    self.unconfirmed = false;
                    out.extend(self.take(u, now));
                }
            }
        }
        out
    }

    /// Right after the folder signed in to another account, the store can still hold the old
    /// sign-in: when the sign-in's account is not the one the folder's record names, it is read
    /// again a few times. Another account is another address, or (one login's personal and Team
    /// seats share the address) another organisation than the one the folder's record named
    /// last, when both are known.
    fn check_new_sign_in(
        &mut self,
        email: &str,
        organization: Option<&str>,
        expected: Option<&str>,
        now: Epoch,
    ) -> Vec<Action> {
        let other_seat = organization.is_some_and(|o| {
            self.seen
                .as_ref()
                .and_then(|s| s.organization.as_deref())
                .is_some_and(|so| !so.is_empty() && !same_organization(Some(o), Some(so)))
        });
        let Some(at) = self.sign_in_changed_at else {
            return vec![];
        };
        if !(now - at < self.timing.new_sign_in_window
            && self.sign_in_retries < self.timing.new_sign_in_retries)
        {
            return vec![];
        }
        if !(self.belongs(&Clue::Address(Some(email.to_string())), expected) == Belongs::Other
            || other_seat)
        {
            return vec![];
        }
        self.sign_in_retries = self.sign_in_retries.saturating_add(1);
        self.force_login_read = true;
        self.next_fetch = now + self.timing.new_sign_in_step * f64::from(self.sign_in_retries);
        vec![Action::SignInNotThereYet]
    }

    /// The account lookup failed: tried again later, a little later each time.
    fn lookup_failed(&mut self, now: Epoch) {
        self.lookup_fails = self.lookup_fails.saturating_add(1);
        // (the doubling is long past the cap by the 30th failure: the exponent stops there, so
        // a count near the top of a u32 never wraps through an i32)
        let doublings = self.lookup_fails.min(60) as i32 - 1;
        let wait = (self.timing.lookup_retry * 2f64.powi(doublings)).min(self.timing.lookup_cap);
        self.next_lookup = now + wait;
    }
}

/// The new reading's credits keeping when the amount last went up: `spent_at` is now when the
/// amount rose by more than a thousandth since the old reading, else the old one's.
pub fn carry_credits(new: Option<Credits>, old: Option<&Credits>, now: Epoch) -> Option<Credits> {
    let mut c = new?;
    let went_up = match (c.used, old.and_then(|o| o.used)) {
        (Some(n), Some(o)) => n.exceeds_by_more_than_a_milli(o),
        _ => false,
    };
    c.spent_at = if went_up {
        Some(now)
    } else {
        old.and_then(|o| o.spent_at)
    };
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_records_words_are_swifts_descriptions() {
        assert_eq!(FetchState::Idle.word(), "idle");
        assert_eq!(FetchState::RateLimited.word(), "rateLimited");
        assert_eq!(FetchState::NoLogin.word(), "noLogin");
        assert_eq!(
            FetchState::Failed("HTTP 500".into()).word(),
            r#"failed("HTTP 500")"#
        );
    }

    #[test]
    fn a_failed_reason_is_escaped_like_swifts_description() {
        // each line checked against `"\(State.failed(s))"` in Swift on a Mac
        let word = |s: &str| FetchState::Failed(s.into()).word();
        assert_eq!(word("a\"b"), r#"failed("a\"b")"#);
        assert_eq!(word("a\\b"), r#"failed("a\\b")"#);
        assert_eq!(word("a\nb"), r#"failed("a\nb")"#);
        assert_eq!(word("a\tb"), r#"failed("a\tb")"#);
        assert_eq!(word("a\rb"), r#"failed("a\rb")"#);
        assert_eq!(word("a\u{0}b"), r#"failed("a\0b")"#);
        assert_eq!(word("a\u{1b}b"), r#"failed("a\u{1B}b")"#);
        assert_eq!(word("a\u{7f}b"), r#"failed("a\u{7F}b")"#);
        assert_eq!(word("a'b"), r#"failed("a\'b")"#);
        // all four at once, as a server's error text could carry them
        assert_eq!(
            word("say \"hi\" \\ then\n\tgo"),
            r#"failed("say \"hi\" \\ then\n\tgo")"#
        );
        // letters of any script and invisible format characters are not touched
        assert_eq!(word("é\u{200b}x"), "failed(\"é\u{200b}x\")");
    }
}
