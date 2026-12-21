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
//! (see [`crate::cache`]): the process that finds the entry old takes the key's lock, reads
//! (and, when the direct read fails, asks Claude Code) while holding it, and writes the entry
//! the machine ends in when its `handle` call finishes, so the others serve that instead of
//! asking again. Only a state that belongs to the seat is shared (`ok`, `rateLimited`,
//! `failed(...)`): a rejected or missing sign-in is one process's own and is never written.

use crate::cache::{Cache, Policy};
use crate::cli::{self, AskConfig};
use crate::client::{ClaudeClient, Profile};
use crate::clock::{Clock, SystemClock};
use crate::credentials::{Credentials, SignIn};
use crate::file::Entry;
use crate::lock::FileLock;
use crate::secret::Secret;
use agent_usage_model::model::Usage;
use agent_usage_model::reader::{
    Action, Event, Failure, FetchState, ReaderMachine, Request, OFFLINE,
};
use std::collections::VecDeque;
use std::sync::Arc;

/// How the failed ask of Claude Code is worded to the machine (which only lets the direct
/// failure stand). cl_audit's `claudeFailure`.
pub const CLAUDE_FAILURE: &str = "Claude Code gave no numbers";

/// The most events one `handle` call works through (a guard; a real run is a handful).
const MAX_EVENTS: usize = 64;

/// The shared cache a driver uses, and the key its entry is filed under.
#[derive(Clone, Debug)]
pub struct CacheLink {
    pub cache: Cache,
    /// The seat's key (`identity::seat_key(account, organisation)`) when the seat is known,
    /// else the profile's id. Several profiles on one seat should share one key.
    pub key: String,
    pub policy: Policy,
}

impl CacheLink {
    /// A link with the default policy.
    pub fn new(cache: Cache, key: impl Into<String>) -> CacheLink {
        CacheLink {
            cache,
            key: key.into(),
            policy: Policy::default(),
        }
    }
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
    /// The next fetch is a refresh asked for: it skips the cache's "young enough".
    force_fresh: bool,
    /// The key's lock, held from a fetch to the end of the `handle` call that made it.
    held: Option<FileLock>,
    /// What this call fetched, for the entry written at its end.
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
            force_fresh: false,
            held: None,
            fetched: None,
            failure_from_cache: false,
        }
    }

    /// The machine, for what the host shows (state, numbers, whose they are).
    pub fn machine(&self) -> &ReaderMachine {
        &self.machine
    }

    /// The machine, to read or adjust its public fields between events.
    pub fn machine_mut(&mut self) -> &mut ReaderMachine {
        &mut self.machine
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
        if matches!(event, Event::RefreshRequested) {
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
            for action in self.machine.handle(e) {
                self.perform(action, &mut queue, &mut out);
            }
            if was_sign_in {
                self.pending = None; // a sign-in the machine did not keep is dropped
            }
        }
        self.finish_shared_read();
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
            Action::KeepSignIn => self.kept = self.pending.take(),
            Action::ForgetSignIn => self.kept = None,
            Action::LookUp(req) => self.look_up(&req, queue),
            Action::LookUpPlan(req) => self.look_up_plan(&req, queue),
            Action::FetchUsage(req) => self.fetch_usage(&req, queue),
            Action::AskThroughClaude(req) => self.ask_through_claude(&req, queue),
            other => out.push(other),
        }
    }

    // -- the profile -----------------------------------------------------------------------

    fn profile_for(&self, key: &str) -> Option<Profile> {
        self.token_for(key)
            .and_then(|t| self.client.look_up_profile(t))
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
        let event = match self.cfg.cache.clone() {
            Some(link) => self.fetch_shared(&link, req, fresh),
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

    /// Through the shared cache: an entry that is good enough is served; otherwise the key's
    /// lock is taken, held to the end of this `handle` call, and the endpoint is asked.
    fn fetch_shared(&mut self, link: &CacheLink, req: &Request, fresh: bool) -> Event {
        let policy = if fresh { Policy::forced() } else { link.policy };
        let clock = self.cfg.clock.clone();
        if let Some(e) = link.cache.read(&link.key, clock.now()) {
            if policy.serves(&e, clock.now()) {
                return self.serve(req, &e);
            }
        }
        match link.cache.lock(&link.key, policy.lock_wait) {
            Ok(guard) => {
                // the process that held the lock has probably refreshed it
                if let Some(e) = link.cache.read(&link.key, clock.now()) {
                    if policy.serves(&e, clock.now()) {
                        return self.serve(req, &e);
                    }
                }
                self.held = Some(guard);
            }
            Err(_) => {
                // the holder may have finished just as the wait ended
                if let Some(e) = link.cache.read(&link.key, clock.now()) {
                    if policy.serves(&e, clock.now()) {
                        return self.serve(req, &e);
                    }
                }
                // nothing shared: ask for ourselves, write nothing
            }
        }
        self.fetch_direct(req)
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
        let wanted =
            !self.machine.stopped && self.machine.generation == req.generation && holds(self);
        let nothing = || Failure::Network(CLAUDE_FAILURE.to_string());
        let asked = match (&self.cfg.cli, self.failure_from_cache, wanted) {
            (Some(cfg), false, true) => Some(cli::ask(cfg, &*self.cfg.clock)),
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

    /// At the end of a `handle` call that fetched under the key's lock: the entry the machine
    /// ended in is written for the other processes, and the lock is released.
    fn finish_shared_read(&mut self) {
        let fetched = self.fetched.take();
        let Some(guard) = self.held.take() else {
            return;
        };
        if let Some(link) = self.cfg.cache.clone() {
            if let Some(entry) = self.shared_entry(&link.key, fetched) {
                let _ = link.cache.write(&entry);
            }
        }
        drop(guard);
    }

    fn shared_entry(&self, key: &str, fetched: Option<Usage>) -> Option<Entry> {
        let m = &self.machine;
        let now = self.now();
        let mut entry = match (&m.state, fetched) {
            // numbers this call read are what the others get, whether or not the machine has
            // taken them yet (a reading may be held until its account is looked up)
            (FetchState::Ok, Some(u)) => Entry::new(key, "ok", Some(&u), now),
            (FetchState::Ok, None) => Entry::new(key, "ok", m.usage.as_ref(), now),
            (FetchState::RateLimited, _) => {
                let mut e = Entry::new(key, "rateLimited", m.usage.as_ref(), now);
                e.record.next_try = Some(m.next_fetch).filter(|t| t.is_finite());
                e
            }
            (FetchState::Failed(why), _) => {
                Entry::new(key, format!("failed(\"{why}\")"), m.usage.as_ref(), now)
            }
            // a rejected, missing or unreadable sign-in, no plan: one process's own
            _ => return None,
        };
        entry.record.plan = m.plan.clone();
        entry.record.numbers_account = m.numbers_account.clone();
        entry.record.numbers_organization = m
            .numbers_account
            .as_ref()
            .and(m.numbers_organization.clone());
        Some(entry)
    }
}

/// The state word a failure is shared under (`rateLimited`, `failed("HTTP 500")`, ...); `None`
/// for a failure that is one process's own (a rejected sign-in, none to ask with) and is
/// never shared.
pub fn state_of_failure(f: &Failure) -> Option<String> {
    match f {
        Failure::RateLimited => Some("rateLimited".to_string()),
        Failure::Http(code) => Some(format!("failed(\"HTTP {code}\")")),
        Failure::Network(why) => Some(format!("failed(\"{why}\")")),
        Failure::UnexpectedReply => Some("failed(\"unexpected reply\")".to_string()),
        _ => None,
    }
}

/// The failure a shared entry's state word stands for.
pub fn failure_of_state(word: &str) -> Option<Failure> {
    match word {
        "rateLimited" => Some(Failure::RateLimited),
        _ => {
            let why = word.strip_prefix("failed(\"")?.strip_suffix("\")")?;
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
}
