//! The driver: runs the model's reader state machine against the machine.
//!
//! The rules and the timings are the model's ([`ReaderMachine`]): this module does not decide
//! when to read, how long to back off, whose numbers they are or when Claude Code is asked.
//! It feeds events in, performs the actions that are I/O, and turns what they produce into the
//! next events:
//!
//! | action | performed here |
//! | --- | --- |
//! | `ReadSignIn` | the host's [`Credentials::sign_in`]; the token is held, the machine gets its key |
//! | `KeepSignIn` / `ForgetSignIn` | the token just read is kept in memory / dropped |
//! | `LookUp`, `LookUpPlan` | the profile request ([`ClaudeClient::look_up_profile`]) |
//! | `FetchUsage` | the usage request, through the shared cache when there is one |
//! | `AskThroughClaude` | the `claude` fallback ([`crate::cli`]) |
//!
//! Every other action (`Save`, `NumbersTaken`, `Tick`, `ConsiderRenew`, `PlanResetRead`, ...)
//! is the host's and is returned from [`Driver::handle`] in the order the machine gave it.
//! Results are fed back to the machine in the order they were produced, after the action list
//! that asked for them (as asynchronous answers arrive in cl_audit, where a lookup and a
//! fetch started together come back one after the other).
//!
//! **The token** is held only here, in memory, as a [`Secret`], from the `SignInRead` that
//! the machine accepts (`KeepSignIn`) until `ForgetSignIn` or the driver is dropped, as
//! cl_audit's reader keeps its sign-in. It is never written to a file, a log or the cache.
//!
//! **With a cache** ([`CacheLink`]) a fetch is made once among the processes that share it
//! (see [`crate::cache`]), and the entry is the **seat's**, never the profile's:
//!
//! - The key is derived for each fetch from the seat confirmed for *this request's* sign-in:
//!   the account and organisation the profile lookup named for the token that is about to be
//!   used (`identity::seat_key`). A profile that signs in to another account therefore files
//!   and reads another entry; it can never be shown the previous account's numbers. No seat
//!   known (the lookup failed) means no cache at all for that fetch: it neither reads nor
//!   writes one.
//! - An entry is served only when its account and organisation are the seat's **and** it is
//!   not older than the numbers this reader already holds for that seat.
//! - The process that finds the entry old takes the key's lock, reads (and, when the direct
//!   read fails, asks Claude Code) while holding it, writes the entry the machine ended in
//!   as soon as it has taken the answer, and releases the lock **before** any further
//!   profile look. A process that cannot get the lock in time does not fetch on its own: it
//!   answers the machine with a failure worded [`BUSY_ELSEWHERE`] and asks again at its
//!   next interval.
//! - Only what belongs to the seat is shared (`ok`, `rateLimited`, `failed(...)`), and only
//!   once the machine has *confirmed* whose the numbers are: a reading it holds back until
//!   its account is looked up, or shows as "not confirmed", is never written. A busy or failed
//!   read keeps the previous entry's numbers and their time. A rejected or missing sign-in is
//!   one process's own and is never written.
//!
//! The first fetch after a driver starts with a machine that has already looked up the account
//! (a restored one) costs one extra profile request: the driver has to know the seat to choose
//! the entry, and only its own lookups tell it.

use crate::cache::{Cache, Policy};
use crate::cli::{self, AskConfig};
use crate::client::{ClaudeClient, Profile};
use crate::clock::{Clock, SystemClock};
use crate::credentials::{Credentials, SignIn};
use crate::file::Entry;
use crate::lock::FileLock;
use crate::secret::Secret;
use agent_usage_model::claude::reader::{
    Action, Event, Failure, FetchState, ReaderMachine, Request, OFFLINE,
};
use agent_usage_model::identity;
use agent_usage_model::Usage;
use std::collections::VecDeque;
use std::sync::Arc;

/// How the failed ask of Claude Code is worded to the machine (which only lets the direct
/// failure stand). cl_audit's `claudeFailure`.
pub const CLAUDE_FAILURE: &str = "Claude Code gave no numbers";

/// The failure the machine is given when another process holds the seat's lock for the whole
/// wait: nothing was fetched, and (as with any failure that came from the cache) Claude Code is
/// not asked either.
pub const BUSY_ELSEWHERE: &str = "busy elsewhere";

/// The most events one `handle` call works through (a guard; a real run is a handful).
const MAX_EVENTS: usize = 64;

/// The shared cache a driver uses. The key an entry is filed under is the seat's, found for
/// each fetch (see the module notes), never given here.
#[derive(Clone, Debug)]
pub struct CacheLink {
    pub cache: Cache,
    pub policy: Policy,
}

impl CacheLink {
    /// A link with the default policy.
    pub fn new(cache: Cache) -> CacheLink {
        CacheLink {
            cache,
            policy: Policy::default(),
        }
    }
}

/// A seat as the profile lookup named it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SeatIds {
    account: String,
    organization: Option<String>,
}

impl SeatIds {
    fn key(&self) -> String {
        identity::seat_key(&self.account, self.organization.as_deref())
    }

    /// The entry says its numbers are this seat's.
    fn is_in(&self, e: &Entry) -> bool {
        identity::same_account_id(Some(&self.account), e.record.numbers_account.as_deref())
            && identity::same_organization(
                self.organization.as_deref(),
                e.record.numbers_organization.as_deref(),
            )
    }
}

/// What a fetch under the seat's lock holds until its answer is written.
struct Held {
    /// Released by being dropped, when the answer is written.
    _guard: FileLock,
    seat: SeatIds,
    key: String,
    /// The entry that was there when the lock was taken: a failed read keeps its numbers.
    previous: Option<Entry>,
}

/// What the driver is told besides its machine, client and credentials.
pub struct DriverConfig {
    /// The clock the driver stamps results with (give the client the same one).
    pub clock: Arc<dyn Clock>,
    /// The `claude` fallback; `None`: no fallback (a direct failure stands).
    pub cli: Option<AskConfig>,
    /// The shared cache; `None`: every fetch goes to the endpoint.
    pub cache: Option<CacheLink>,
}

impl Default for DriverConfig {
    fn default() -> DriverConfig {
        DriverConfig {
            clock: Arc::new(SystemClock),
            cli: None,
            cache: None,
        }
    }
}

/// One profile's reader, running.
pub struct Driver {
    machine: ReaderMachine,
    client: ClaudeClient,
    creds: Box<dyn Credentials>,
    cfg: DriverConfig,
    /// The token just read, until the machine accepts it (`KeepSignIn`).
    pending: Option<(String, Secret)>,
    /// The kept sign-in's key and token.
    kept: Option<(String, Secret)>,
    /// The seat the kept sign-in's account lookup named (the sign-in's key, then the seat). A
    /// token belongs to one account for good, so it is kept as long as the sign-in is.
    kept_seat: Option<(String, SeatIds)>,
    /// The next fetch is a refresh asked for: it skips the cache's "young enough".
    force_fresh: bool,
    /// The seat's lock, held from a fetch until the machine has taken its answer.
    held: Option<Held>,
    /// What this call fetched, for the entry written when the machine has taken it.
    fetched: Option<Usage>,
    /// The failure the machine was given came from the shared cache: whoever wrote it has
    /// already asked Claude Code, so it is not asked again.
    failure_from_cache: bool,
}

impl Driver {
    /// A driver for `machine`, talking through `client`, with the sign-in from `creds`.
    pub fn new(
        machine: ReaderMachine,
        client: ClaudeClient,
        creds: Box<dyn Credentials>,
        cfg: DriverConfig,
    ) -> Driver {
        Driver {
            machine,
            client,
            creds,
            cfg,
            pending: None,
            kept: None,
            kept_seat: None,
            force_fresh: false,
            held: None,
            fetched: None,
            failure_from_cache: false,
        }
    }

    /// The machine, for what the host shows (state, numbers, whose they are), through its
    /// getters. Events go in only through [`Driver::handle`], which performs the I/O.
    pub fn machine(&self) -> &ReaderMachine {
        &self.machine
    }

    /// The next fetch skips the cache's "young enough" (a numbers entry of a moment ago is
    /// still shared, so two windows asking at once make one request): for a reset, a changed
    /// interval or a refresh the person asked for. `Event::RefreshRequested` does the same.
    pub fn force_fresh(&mut self) {
        self.force_fresh = true;
    }

    /// The periodic tick, stamped with the driver's clock.
    pub fn tick(&mut self, status_line: Option<Usage>, folder_there: bool) -> Vec<Action> {
        let now = self.cfg.clock.now();
        self.handle(Event::Tick {
            now,
            status_line,
            folder_there,
        })
    }

    /// One event in; the host's actions out. Blocks while the I/O the machine asks for is
    /// done (up to the request timeouts, and the fallback's, when it is configured): call it
    /// off the host's UI thread.
    pub fn handle(&mut self, event: Event) -> Vec<Action> {
        if matches!(event, Event::RefreshRequested {}) {
            self.force_fresh = true;
        }
        let mut queue = VecDeque::from([event]);
        let mut out = Vec::new();
        let mut handled = 0;
        while let Some(e) = queue.pop_front() {
            handled += 1;
            if handled > MAX_EVENTS {
                break;
            }
            let was_sign_in = matches!(e, Event::SignInRead { .. });
            let was_usage = matches!(e, Event::UsageAnswer { .. } | Event::UsageFailed { .. });
            let mut actions = self.machine.handle(e);
            // Looking up the account comes before reading the usage and asking Claude Code
            // (a stable sort: the machine's order is kept otherwise). The lookup's answer
            // then reaches the machine first, so a reading is never held for want of it, and
            // the seat is known when the usage is fetched.
            actions
                .sort_by_key(|a| matches!(a, Action::FetchUsage(_) | Action::AskThroughClaude(_)));
            // The machine has taken the answer of a fetch and does not ask Claude Code next:
            // that is the entry to write, and the seat's lock is released here, before the
            // profile looks (and anything else) the same actions may ask for.
            if was_usage
                && !actions
                    .iter()
                    .any(|a| matches!(a, Action::AskThroughClaude(_)))
            {
                self.finish_shared_read();
            }
            for action in actions {
                self.perform(action, &mut queue, &mut out);
            }
            if was_sign_in {
                self.pending = None; // a sign-in the machine did not keep is dropped
            }
        }
        self.finish_shared_read(); // (a guard: the lock never outlives the call)
        out
    }

    fn now(&self) -> f64 {
        self.cfg.clock.now()
    }

    fn token_for(&self, key: &str) -> Option<&Secret> {
        self.kept.as_ref().filter(|(k, _)| k == key).map(|(_, t)| t)
    }

    fn is_folders_account(&self, address: Option<&str>) -> bool {
        match self.creds.expected_email().filter(|e| !e.is_empty()) {
            None => true,
            Some(expected) => address.is_some_and(|a| a.to_lowercase() == expected.to_lowercase()),
        }
    }

    fn perform(&mut self, action: Action, queue: &mut VecDeque<Event>, out: &mut Vec<Action>) {
        match action {
            Action::ReadSignIn { generation } => {
                let found = self.creds.sign_in();
                let read = found.describe();
                if let SignIn::Token(t) = found {
                    self.pending = Some((t.key(), t.token));
                }
                queue.push_back(Event::SignInRead {
                    read,
                    generation,
                    now: self.now(),
                });
            }
            Action::KeepSignIn => {
                self.kept = self.pending.take();
                // another token is another account until a lookup says otherwise
                let key = self.kept.as_ref().map(|(k, _)| k.as_str());
                if self.kept_seat.as_ref().map(|(k, _)| k.as_str()) != key {
                    self.kept_seat = None;
                }
            }
            Action::ForgetSignIn => {
                self.kept = None;
                self.kept_seat = None;
            }
            Action::LookUp(req) => self.look_up(&req, queue),
            Action::LookUpPlan(req) => self.look_up_plan(&req, queue),
            Action::FetchUsage(req) => self.fetch_usage(&req, queue),
            Action::AskThroughClaude(req) => self.ask_through_claude(&req, queue),
            other => out.push(other),
        }
    }

    // -- the profile -----------------------------------------------------------------------

    /// The kept sign-in's profile; what it names as the seat is remembered for the sign-in.
    fn profile_for(&mut self, key: &str) -> Option<Profile> {
        let profile = self
            .token_for(key)
            .and_then(|t| self.client.look_up_profile(t))?;
        if let Some(account) = profile.account_id.clone().filter(|a| !a.is_empty()) {
            self.kept_seat = Some((
                key.to_string(),
                SeatIds {
                    account,
                    organization: profile.organization_id.clone(),
                },
            ));
        }
        Some(profile)
    }

    /// The seat the sign-in `key` belongs to: the one an earlier lookup named, else one lookup
    /// now. `None` when the lookup fails (no cache is used for that fetch).
    fn seat_for(&mut self, key: &str) -> Option<SeatIds> {
        if let Some((k, seat)) = &self.kept_seat {
            if k == key {
                return Some(seat.clone());
            }
        }
        self.profile_for(key)?;
        self.kept_seat
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, s)| s.clone())
    }

    /// The kept sign-in's account. (No kept sign-in for its key: never asked, answered as a
    /// failed lookup, tried again later.) Right after a switch the store can still hold the old
    /// sign-in: its reply names another address than the folder's and its plan is not the
    /// account's, so the plan facts count only for the folder's account.
    fn look_up(&mut self, req: &Request, queue: &mut VecDeque<Event>) {
        let profile = self.profile_for(&req.key);
        let (email, account, organization) = match &profile {
            Some(p) => (
                p.email.clone(),
                p.account_id.clone(),
                p.organization_id.clone(),
            ),
            None => (None, None, None),
        };
        queue.push_back(Event::LookupAnswer {
            email: email.clone(),
            key: req.key.clone(),
            asked: req.asked,
            generation: req.generation,
            expected: self.creds.expected_email(),
            now: self.now(),
            account,
            organization,
        });
        if let Some(plan) = profile.and_then(|p| p.plan) {
            if self.is_folders_account(email.as_deref()) {
                queue.push_back(Event::PlanLooked {
                    facts: Some(plan),
                    key: req.key.clone(),
                    asked: req.asked,
                    generation: req.generation,
                    now: self.now(),
                });
            }
        }
    }

    /// The profile reply looked at for the plan alone. Another account's reply counts as a
    /// look that failed.
    fn look_up_plan(&mut self, req: &Request, queue: &mut VecDeque<Event>) {
        let facts = self.profile_for(&req.key).and_then(|p| {
            self.is_folders_account(p.email.as_deref())
                .then_some(p.plan)
                .flatten()
        });
        queue.push_back(Event::PlanLooked {
            facts,
            key: req.key.clone(),
            asked: req.asked,
            generation: req.generation,
            now: self.now(),
        });
    }

    // -- the usage -------------------------------------------------------------------------

    fn usage_failed(&self, req: &Request, failure: Failure) -> Event {
        Event::UsageFailed {
            failure,
            asked: req.asked,
            generation: req.generation,
            now: self.now(),
            key: Some(req.key.clone()),
        }
    }

    fn usage_answer(&self, req: &Request, usage: Usage) -> Event {
        Event::UsageAnswer {
            usage: Some(usage),
            key: Some(req.key.clone()),
            asked: req.asked,
            generation: req.generation,
            now: self.now(),
        }
    }

    /// The usage, asked with the kept sign-in (no kept sign-in for its key: never asked, but
    /// answered as a failure, so the read under way ends).
    fn fetch_usage(&mut self, req: &Request, queue: &mut VecDeque<Event>) {
        if self.token_for(&req.key).is_none() {
            queue.push_back(self.usage_failed(req, Failure::SignInGone));
            return;
        }
        let fresh = std::mem::take(&mut self.force_fresh);
        self.failure_from_cache = false;
        self.fetched = None;
        let event = match self.cfg.cache.clone() {
            // the entry is the seat's: no seat known for this sign-in, no cache for this fetch
            Some(link) => match self.seat_for(&req.key) {
                Some(seat) => self.fetch_shared(&link, &seat, req, fresh),
                None => self.fetch_direct(req),
            },
            None => self.fetch_direct(req),
        };
        queue.push_back(event);
    }

    fn fetch_direct(&mut self, req: &Request) -> Event {
        let result = match self.token_for(&req.key) {
            Some(t) => self.client.fetch_usage(t),
            None => Err(Failure::SignInGone),
        };
        match result {
            Ok(u) => {
                self.fetched = Some(u.clone());
                self.usage_answer(req, u)
            }
            Err(f) => self.usage_failed(req, f),
        }
    }

    /// The numbers this reader already holds for `seat`, as a time: an entry older than that
    /// would only take the reader backwards.
    fn own_reading_at(&self, seat: &SeatIds) -> Option<f64> {
        let m = &self.machine;
        let account = m.numbers_account()?;
        let organization = m.numbers_organization();
        (identity::same_account_id(Some(account), Some(&seat.account))
            && identity::same_organization(organization, seat.organization.as_deref()))
        .then(|| m.usage().map(|u| u.fetched_at))
        .flatten()
    }

    /// Through the shared cache, the seat's entry: one that is good enough, is the seat's and
    /// is not older than the reader's own numbers is served; otherwise the seat's lock is
    /// taken and held until the machine has taken the answer, and the endpoint is asked.
    fn fetch_shared(
        &mut self,
        link: &CacheLink,
        seat: &SeatIds,
        req: &Request,
        fresh: bool,
    ) -> Event {
        let policy = if fresh { Policy::forced() } else { link.policy };
        let clock = self.cfg.clock.clone();
        let key = seat.key();
        let own = self.own_reading_at(seat);
        // (only numbers can take the reader backwards: a failure entry is news of the seat's
        // endpoint, whatever numbers it carries)
        let acceptable = |e: &Entry| {
            seat.is_in(e)
                && (!e.is_ok()
                    || e.record
                        .updated_at
                        .map_or(true, |t| own.map_or(true, |o| t >= o)))
        };
        let serving = |e: &Entry| acceptable(e) && policy.serves(e, clock.now());
        if let Some(e) = link.cache.read(&key, clock.now()) {
            if serving(&e) {
                return self.serve(req, &e);
            }
        }
        match link.cache.lock(&key, policy.lock_wait) {
            Ok(guard) => {
                // the process that held the lock has probably refreshed it
                let previous = link.cache.read(&key, clock.now());
                if let Some(e) = previous.as_ref().filter(|e| serving(e)) {
                    return self.serve(req, e);
                }
                self.held = Some(Held {
                    _guard: guard,
                    seat: seat.clone(),
                    key,
                    previous,
                });
                self.fetch_direct(req)
            }
            // a lock that could not be made (a folder that cannot be written to): nobody is
            // busy, so the read is made without the cache and nothing is written
            Err(e) if e.kind() != std::io::ErrorKind::TimedOut => self.fetch_direct(req),
            Err(_) => {
                // the holder may have finished just as the wait ended
                if let Some(e) = link.cache.read(&key, clock.now()) {
                    if serving(&e) {
                        return self.serve(req, &e);
                    }
                }
                // someone else is reading it: a second request is not ours to make, and the
                // one that holds the lock has asked Claude Code if it needed to
                self.failure_from_cache = true;
                self.usage_failed(req, Failure::Network(BUSY_ELSEWHERE.to_string()))
            }
        }
    }

    /// An entry another process wrote (or an earlier one of ours), as the answer.
    fn serve(&mut self, req: &Request, e: &Entry) -> Event {
        if e.is_ok() {
            if let Some(u) = e.usage() {
                return self.usage_answer(req, u);
            }
        }
        match failure_of_state(&e.record.state) {
            Some(f) => {
                self.failure_from_cache = true;
                self.usage_failed(req, f)
            }
            // a state that is not a failure of the read (none is ever written): ask for ourselves
            None => self.fetch_direct(req),
        }
    }

    /// The direct read failed: Claude Code, signed in to the same folder, is asked for the same
    /// numbers (cl_audit's `askThroughClaude`). Its answer goes to the machine as the direct
    /// one does, under the request's key and generation; numbers it could not give are a
    /// failure, which lets the direct failure's backoff apply.
    fn ask_through_claude(&mut self, req: &Request, queue: &mut VecDeque<Event>) {
        let holds = |d: &Driver| d.creds.kept_sign_in_holds(&req.key);
        // wanted: asked again once the run gate is held (a run queued behind another can wait
        // long, and the reader may have stopped, moved folders or signed out meanwhile)
        let wanted = |d: &Driver| {
            !d.machine.stopped() && d.machine.generation() == req.generation && holds(d)
        };
        let nothing = || Failure::Network(CLAUDE_FAILURE.to_string());
        let asked = match (&self.cfg.cli, self.failure_from_cache) {
            (Some(cfg), false) if wanted(self) => {
                cli::ask_if(cfg, &*self.cfg.clock, || wanted(self))
            }
            _ => None,
        };
        let event = match asked {
            Some(a) => match a.usage {
                Some(u) if holds(self) => {
                    self.fetched = Some(u.clone());
                    self.usage_answer(req, u)
                }
                _ if !holds(self) => self.usage_failed(req, Failure::SignInGone),
                _ if a.no_limits => self.usage_failed(req, Failure::NoLimits),
                _ => self.usage_failed(req, nothing()),
            },
            None if !holds(self) => self.usage_failed(req, Failure::SignInGone),
            None => self.usage_failed(req, nothing()),
        };
        queue.push_back(event);
    }

    // -- the shared entry --------------------------------------------------------------------

    /// The machine has taken the answer of a fetch made under the seat's lock: the entry it
    /// ended in is written for the other processes, and the lock is released.
    fn finish_shared_read(&mut self) {
        let fetched = self.fetched.take();
        let Some(held) = self.held.take() else {
            return;
        };
        if let Some(link) = self.cfg.cache.clone() {
            if let Some(entry) = self.shared_entry(&held, fetched) {
                let _ = link.cache.write(&entry);
            }
        }
        // `held` is dropped here: the seat's lock is free before anything else is asked
    }

    /// The entry to share, or `None` when what the machine ended in is not the seat's to share:
    /// a rejected or missing sign-in, or numbers whose owner the machine has not confirmed (a
    /// reading it holds until the account is looked up, or one it shows as "not confirmed").
    fn shared_entry(&self, held: &Held, fetched: Option<Usage>) -> Option<Entry> {
        let m = &self.machine;
        let seat = &held.seat;
        let now = self.now();
        let owns = m.numbers_account().is_some_and(|a| {
            identity::same_account_id(Some(a), Some(&seat.account))
                && identity::same_organization(
                    m.numbers_organization(),
                    seat.organization.as_deref(),
                )
        });
        let confirmed = owns && m.held().is_none() && !m.unconfirmed();
        // what a failed read keeps: the newer of the entry that was there and our own numbers
        // for this seat
        let carried = || -> Option<Usage> {
            let before = held
                .previous
                .as_ref()
                .filter(|p| seat.is_in(p))
                .and_then(Entry::usage);
            let own = if owns { m.usage().cloned() } else { None };
            [before, own]
                .into_iter()
                .flatten()
                .max_by(|a, b| a.fetched_at.total_cmp(&b.fetched_at))
        };
        let mut entry = match m.state() {
            FetchState::Ok if confirmed => {
                let u = fetched.or_else(|| m.usage().cloned())?;
                Entry::new(&held.key, FetchState::Ok.word(), Some(&u), now)
            }
            FetchState::RateLimited => {
                let mut e = Entry::new(
                    &held.key,
                    FetchState::RateLimited.word(),
                    carried().as_ref(),
                    now,
                );
                e.record.next_try = Some(m.next_fetch()).filter(|t| t.is_finite());
                e
            }
            failed @ FetchState::Failed(_) => {
                Entry::new(&held.key, failed.word(), carried().as_ref(), now)
            }
            // a rejected, missing or unreadable sign-in, no plan, or numbers of unconfirmed
            // ownership: one process's own
            _ => return None,
        };
        entry.record.plan = m.plan().map(str::to_string);
        entry.record.numbers_account = Some(seat.account.clone());
        entry.record.numbers_organization = seat.organization.clone();
        Some(entry)
    }
}

/// The state word a failure is shared under (`rateLimited`, `failed("HTTP 500")`, ...); `None`
/// for a failure that is one process's own (a rejected sign-in, none to ask with) and is
/// never shared.
///
/// The word is the model's ([`FetchState::word`], which escapes the reason as Swift does).
pub fn state_of_failure(f: &Failure) -> Option<String> {
    let state = match f {
        Failure::RateLimited => FetchState::RateLimited,
        Failure::Http(code) => FetchState::Failed(format!("HTTP {code}")),
        Failure::Network(why) => FetchState::Failed(why.clone()),
        Failure::UnexpectedReply => FetchState::Failed("unexpected reply".to_string()),
        _ => return None,
    };
    Some(state.word())
}

/// What [`FetchState::word`] wrote inside `failed("...")`, read back: the model escapes the
/// reason (`\"`, `\\`, `\'`, `\n`, `\r`, `\t`, `\0`, `\u{XX}`) but has no reader for it yet.
fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut hex = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        h => hex.push(h),
                    }
                }
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The failure a shared entry's state word stands for.
pub fn failure_of_state(word: &str) -> Option<Failure> {
    match word {
        "rateLimited" => Some(Failure::RateLimited),
        _ => {
            let why = word.strip_prefix("failed(\"")?.strip_suffix("\")")?;
            let why = unescape(why)?;
            let why = why.as_str();
            Some(match why {
                OFFLINE => Failure::Network(OFFLINE.to_string()),
                "unexpected reply" => Failure::UnexpectedReply,
                _ => match why
                    .strip_prefix("HTTP ")
                    .and_then(|c| c.parse::<i64>().ok())
                {
                    Some(code) => Failure::Http(code),
                    None => Failure::Network(why.to_string()),
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_words_map_back_to_failures() {
        assert_eq!(failure_of_state("rateLimited"), Some(Failure::RateLimited));
        assert_eq!(
            failure_of_state("failed(\"HTTP 502\")"),
            Some(Failure::Http(502))
        );
        assert_eq!(
            failure_of_state("failed(\"offline\")"),
            Some(Failure::Network("offline".into()))
        );
        assert_eq!(
            failure_of_state("failed(\"unexpected reply\")"),
            Some(Failure::UnexpectedReply)
        );
        assert_eq!(
            failure_of_state("failed(\"timed out\")"),
            Some(Failure::Network("timed out".into()))
        );
        assert_eq!(failure_of_state("ok"), None);
        assert_eq!(failure_of_state("expired"), None);
    }

    #[test]
    fn a_reason_with_quotes_and_controls_survives_the_model_words_escaping() {
        for why in [
            "it's \"bad\"",
            "back\\slash",
            "line\nbreak\ttab\r",
            "esc\u{1b}[0m and nul\0",
            "naïve — fine",
        ] {
            let word = state_of_failure(&Failure::Network(why.to_string())).unwrap();
            assert_eq!(
                word,
                FetchState::Failed(why.to_string()).word(),
                "the word is the model's"
            );
            assert_eq!(
                failure_of_state(&word),
                Some(Failure::Network(why.to_string())),
                "{word}"
            );
        }
    }
}
