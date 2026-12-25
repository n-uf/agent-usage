//! Reading and refreshing over the exchange: [`peek`], [`list_peer_seats`], [`observe`],
//! [`refresh`].
//!
//! - [`peek`] looks at the files and picks (`agent_usage_model::v2::select_peek_from`). No lock,
//!   no vendor, nothing made or written.
//! - [`observe`] publishes a measurement its caller already has. No vendor either.
//! - [`refresh`] asks one source, once, among all the programs of this user that want the same
//!   seat and product: whoever holds the lock asks, the others wait, look again and use what it
//!   found. A provider's busy deadline stops a manual refresh too, and there is no way round it
//!   here. A waiter whose time runs out returns what there is and starts nothing.
//!
//! The locks are in a folder every process of the user resolves alike
//! ([`crate::paths::user_temp_lock_root`]), and the system releases a dead process's.

use crate::clock::Clock;
use crate::lock::FileLock;
use crate::paths::{own_folder, user_temp_lock_root, without_slash};
use crate::process::groups::stopped_by;
use crate::store_v2::{read_record, record_names, write_record, StoreError};
use agent_usage_model::sha256::sha256_hex;
use agent_usage_model::v2::seat::is_slug;
use agent_usage_model::v2::select::{Origin, PeekInput, PeekResultV1, RefreshDisposition};
use agent_usage_model::v2::{
    select_peek_from, throttle_until, CheckOutcome, CheckV2, CreditV2, MeterState, PoolRef,
    RecordV2, SeatKey, SeatKind, Timestamp, VerifiedIdentity, WindowV2, CLOCK_SKEW_SECS,
};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where to read: this program's own root, and the roots its host allows it to look into.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub owner: Option<PathBuf>,
    pub peers: Vec<PathBuf>,
}

/// An observation this old says nothing worth keeping (days): longer than any monthly period.
const KEEP_DAYS: i64 = 40;

/// How long an owner's own short write waits for another of its own.
const WRITE_WAIT: Duration = Duration::from_secs(2);

type Records = Vec<(Origin, RecordV2)>;

/// Every record of the seat and product that `roots` hold. A key that is only this machine's
/// profile takes nothing from other programs.
fn load(roots: &Roots, seat_key: &SeatKey, product: &str) -> Records {
    let own = roots.owner.iter().map(|r| (Origin::Own, r));
    let peers = roots
        .peers
        .iter()
        .filter(|p| seat_key.kind() != SeatKind::Local && Some(*p) != roots.owner.as_ref())
        .map(|r| (Origin::Peer, r));
    own.chain(peers)
        .filter_map(|(origin, root)| Some((origin, read_record(root, seat_key, product)?)))
        .collect()
}

fn inputs(records: &Records) -> Vec<PeekInput<'_>> {
    records
        .iter()
        .map(|(origin, record)| PeekInput {
            origin: *origin,
            record,
        })
        .collect()
}

/// What is known now, from files alone.
pub fn peek(
    roots: &Roots,
    seat_key: &SeatKey,
    product: &str,
    as_of: Timestamp,
    max_age_secs: u64,
) -> PeekResultV1 {
    let records = load(roots, seat_key, product);
    select_peek_from(&inputs(&records), seat_key, product, as_of, max_age_secs)
}

/// A verified seat that some peer has readings of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerSeat {
    pub seat_key: SeatKey,
    pub product: String,
    /// What the peers together know of it now. The caller's own record is not in it.
    pub result: PeekResultV1,
}

/// The verified seats ([`SeatKind::Seat`]) in the peers' folders, by product and then key. Files
/// only: no lock, no vendor, no sign-in looked at, nothing made.
///
/// A key made on one machine or named by an operator proves no seat and is left out. So is a
/// record a reader would not take ([`read_record`]), and a seat whose records hold nothing that
/// counts at `as_of`, neither a reading nor a check. `roots.owner` is only told apart from the
/// peers: a program's own folder in its list of peers is not a peer.
pub fn list_peer_seats(roots: &Roots, as_of: Timestamp, max_age_secs: u64) -> Vec<PeerSeat> {
    let own = roots.owner.as_deref().map(without_slash);
    let peers = Roots {
        owner: None,
        peers: roots
            .peers
            .iter()
            .filter(|p| Some(without_slash(p)) != own)
            .cloned()
            .collect(),
    };
    let found: BTreeSet<(String, SeatKey)> = peers
        .peers
        .iter()
        .flat_map(|root| record_names(root))
        .filter(|(_, seat_key)| seat_key.kind() == SeatKind::Seat)
        .collect();
    found
        .into_iter()
        .map(|(product, seat_key)| PeerSeat {
            result: peek(&peers, &seat_key, &product, as_of, max_age_secs),
            seat_key,
            product,
        })
        .filter(|s| s.result.snapshot.is_some() || !s.result.checks.is_empty())
        .collect()
}

// -- publishing ------------------------------------------------------------------------------------

/// Why coordination or sharing fell short. The answer itself still stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Degraded {
    /// The lock could not be made or taken at all, so this caller asked on its own.
    LockUnavailable,
    /// The evidence could not be written.
    StoreUnavailable,
    /// A newer program's record is in the place.
    NewerFormat,
    /// The account changed before the evidence was committed. It was dropped.
    IdentityChanged,
}

impl Degraded {
    /// The word on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Degraded::LockUnavailable => "lock_unavailable",
            Degraded::StoreUnavailable => "store_unavailable",
            Degraded::NewerFormat => "newer_format",
            Degraded::IdentityChanged => "identity_changed",
        }
    }
}

/// Writes a measurement the caller already has under its own root: merged into what is there,
/// and only if `identity_check` still says, right before the new file takes the old one's place,
/// that the account is the record's. Never asks a vendor.
///
/// An outcome that is about this user's own access ([`CheckOutcome::is_local`]) is written as
/// `unavailable`.
pub fn observe(
    owner_root: &Path,
    record: &RecordV2,
    identity_check: &dyn Fn() -> bool,
    clock: &dyn Clock,
) -> Result<(), ObserveError> {
    observe_with(None, owner_root, record, identity_check, clock)
}

/// Why nothing was published.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObserveError {
    /// The account is not the record's any more.
    IdentityChanged,
    /// The clock cannot be written as a time.
    Clock,
    Store(StoreError),
}

impl std::fmt::Display for ObserveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ObserveError::IdentityChanged => f.write_str("the account changed"),
            ObserveError::Clock => f.write_str("the time is out of range"),
            ObserveError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ObserveError {}

/// [`observe`], with the lock folder given instead of the user's own (for tests).
pub fn observe_with(
    lock_root: Option<&Path>,
    owner_root: &Path,
    record: &RecordV2,
    identity_check: &dyn Fn() -> bool,
    clock: &dyn Clock,
) -> Result<(), ObserveError> {
    record
        .validate()
        .map_err(|e| ObserveError::Store(StoreError::Invalid(e)))?;
    let now = Timestamp::from_epoch(clock.now()).ok_or(ObserveError::Clock)?;
    if !identity_check() {
        return Err(ObserveError::IdentityChanged);
    }
    let (_, committed) = commit(lock_root, owner_root, record, identity_check, now);
    match committed {
        Ok(true) => Ok(()),
        Ok(false) => Err(ObserveError::IdentityChanged),
        Err(e) => Err(ObserveError::Store(e)),
    }
}

/// The user's own lock folder, or the one `given`: a plain folder of this user's as well.
fn lock_folder(given: Option<&Path>) -> io::Result<PathBuf> {
    let Some(given) = given else {
        return user_temp_lock_root();
    };
    let dir = without_slash(given);
    own_folder(&dir)?;
    Ok(dir)
}

/// The name of the lock that a refresh of `seat_key` holds while it asks. `domain` is the quota
/// domain, or the product where it has none: both are names, and so is every part of a key.
fn refresh_lock_name(seat_key: &SeatKey, domain: &str) -> String {
    format!(
        "{}.{}.{domain}.lock",
        seat_key.vendor(),
        seat_key.file_stem()
    )
}

/// The file [`refresh`] locks for a seat and product, for a program that must keep a refresh out
/// (or wait for one) with a lock of its own: an exclusive `flock` on it. Every process of this user
/// gets the same path, whatever its environment says ([`crate::paths::user_temp_lock_root`]). The
/// folder is made when absent, the file is not.
pub fn refresh_lock_path(
    seat_key: &SeatKey,
    product: &str,
    quota_domain: Option<&str>,
) -> io::Result<PathBuf> {
    let domain = quota_domain.unwrap_or(product);
    if !is_slug(product) || !is_slug(domain) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the product or the quota domain is not a name",
        ));
    }
    Ok(user_temp_lock_root()?.join(refresh_lock_name(seat_key, domain)))
}

/// The lock that writers under one root take in turn, however each of them spells the root.
fn write_lock_name(owner_root: &Path) -> String {
    let root = without_slash(owner_root);
    let hash = sha256_hex(root.as_os_str().as_encoded_bytes());
    format!("write-{}.lock", &hash[..16])
}

/// Merges `fresh` into the owner's record and writes it. Returns the merged record either way
/// (this caller's own outcomes as they are, which the file does not say: [`write_record`]).
fn commit(
    lock_root: Option<&Path>,
    owner_root: &Path,
    fresh: &RecordV2,
    identity_check: &dyn Fn() -> bool,
    now: Timestamp,
) -> (RecordV2, Result<bool, StoreError>) {
    // several processes of one owner may write one record: each reads, merges and writes in turn
    let guard = lock_folder(lock_root)
        .and_then(|dir| FileLock::acquire(&dir.join(write_lock_name(owner_root)), WRITE_WAIT));
    let before = read_record(owner_root, &fresh.seat_key, &fresh.product);
    let merged = merge(before, fresh, now);
    let written = match guard {
        Ok(_held) => write_record(owner_root, &merged, identity_check),
        Err(e) => Err(e.into()),
    };
    (merged, written)
}

/// The record with `fresh` over it. What `fresh` does not mention keeps its own time, until its
/// period is over. An observation older than the one there does not replace it, and a busy
/// deadline outlives a later failure.
fn merge(before: Option<RecordV2>, fresh: &RecordV2, now: Timestamp) -> RecordV2 {
    let mut out = fresh.clone();
    let Some(before) = before else {
        out.windows.retain(|w| keep_window(w, now));
        return out;
    };
    let sane = |t: Timestamp| t <= now.plus(CLOCK_SKEW_SECS);
    out.windows = newer(
        before.windows.into_iter().filter(|w| sane(w.observed_at)),
        out.windows,
        |w| {
            let meter = (w.id.clone(), w.scope.clone(), w.cadence.clone());
            (meter, w.unit.clone(), w.currency.clone(), w.source.clone())
        },
        |w| w.observed_at,
    );
    out.credits = newer(
        before.credits.into_iter().filter(|c| sane(c.observed_at)),
        out.credits,
        |c| {
            let balance = (c.id.clone(), c.scope.clone());
            (
                balance,
                c.unit.clone(),
                c.currency.clone(),
                c.source.clone(),
            )
        },
        |c| c.observed_at,
    );
    for c in before.checks {
        if !sane(c.checked_at) {
            continue;
        }
        match out.checks.iter_mut().find(|f| f.source == c.source) {
            None => out.checks.push(c),
            Some(f) if f.checked_at < c.checked_at => *f = c,
            Some(f) => {
                let busy = c.next_try_at.filter(|t| *t > now);
                if f.outcome != CheckOutcome::Ok && busy > f.next_try_at {
                    f.next_try_at = busy;
                    f.throttle_scope = c.throttle_scope;
                }
            }
        }
    }
    out.windows.retain(|w| keep_window(w, now));
    let oldest = now.plus(-KEEP_DAYS * 86_400);
    out.credits
        .retain(|c| c.observed_at > oldest && c.expires_at.map_or(true, |t| t > now));
    out.pool = out.pool.or(before.pool);
    // one word stands for all the measurements in the record: the weakest that any of them came with
    let is_fresh = (out.windows.iter().map(|w| fresh.windows.contains(w)))
        .chain(out.credits.iter().map(|c| fresh.credits.contains(c)));
    let (new, old): (Vec<bool>, Vec<bool>) = is_fresh.partition(|new| *new);
    out.verified_identity = match (new.is_empty(), old.is_empty()) {
        (_, true) => fresh.verified_identity,
        (true, false) => before.verified_identity,
        (false, false) => fresh.verified_identity.min(before.verified_identity),
    };
    out
}

/// For each meter of each source (what `key` says, as the selection tells meters apart), the
/// entries seen last: the old ones where nothing newer came,
/// all the new ones where something did.
fn newer<T, K: PartialEq>(
    old: impl Iterator<Item = T>,
    new: Vec<T>,
    key: impl Fn(&T) -> K,
    seen: impl Fn(&T) -> Timestamp,
) -> Vec<T> {
    let last = |of: &[T], k: &K| of.iter().filter(|x| key(x) == *k).map(&seen).max();
    let mut kept: Vec<T> = old
        .filter(|o| last(&new, &key(o)).map_or(true, |t| t < seen(o)))
        .collect();
    let replaced: Vec<K> = kept.iter().map(&key).collect();
    kept.extend(new.into_iter().filter(|n| !replaced.contains(&key(n))));
    kept
}

fn keep_window(w: &WindowV2, now: Timestamp) -> bool {
    let over = w.state == MeterState::Active && w.resets_at.is_some_and(|t| t <= now);
    !over && w.observed_at > now.plus(-KEEP_DAYS * 86_400)
}

// -- refreshing ------------------------------------------------------------------------------------

/// How a refresh may go about it.
#[derive(Clone, Debug)]
pub struct RefreshPolicy {
    /// The source `source_fn` asks: its word in the records.
    pub source: String,
    /// Evidence younger than this is enough, unless the refresh is `manual`.
    pub max_age_secs: u64,
    /// A person asked. Evidence that is there is not enough then, but a provider's busy deadline
    /// still holds.
    pub manual: bool,
    /// How long to wait for another program that is asking.
    pub wait: Duration,
    /// The name of an allowance that several products are known to share: they take one lock.
    /// `None`: the product's own.
    pub quota_domain: Option<String>,
    /// The same source is not asked twice within this (seconds), whoever asks.
    pub duplicate_floor_secs: i64,
    /// The lock folder, for tests; `None`: the one every program of this user shares.
    pub lock_root: Option<PathBuf>,
}

impl RefreshPolicy {
    /// A scheduled refresh from `source` with the contract's intervals.
    pub fn new(source: impl Into<String>) -> RefreshPolicy {
        RefreshPolicy {
            source: source.into(),
            max_age_secs: 300,
            manual: false,
            wait: Duration::from_secs(30),
            quota_domain: None,
            duplicate_floor_secs: 5,
            lock_root: None,
        }
    }
}

/// What one attempt at a source came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Collected {
    /// Whose the measurements are, when the source could show it; `None`: not attributed.
    pub seat_key: Option<SeatKey>,
    /// How the source knew that, for the record; `None`: it does not say. Of measurements alone: an
    /// attempt that gave none has none.
    pub verified_identity: Option<VerifiedIdentity>,
    /// The source saw the account change under it, or answered for another one than was asked
    /// about. Then there is no measurement, and the attempt says nothing about either seat.
    pub identity_changed: bool,
    pub windows: Vec<WindowV2>,
    pub credits: Vec<CreditV2>,
    /// The attempt's outcome. Its `checked_at` is set when it is committed.
    pub check: CheckV2,
    pub pool: Option<PoolRef>,
}

impl Collected {
    /// An attempt that gave no measurement.
    pub fn failed(check: CheckV2) -> Collected {
        Collected {
            seat_key: None,
            verified_identity: None,
            identity_changed: false,
            windows: Vec::new(),
            credits: Vec::new(),
            check,
            pool: None,
        }
    }

    /// An attempt that met another account than the one it was about.
    pub fn of_another_account(source: &str, now: Timestamp) -> Collected {
        let check = CheckV2::new(source, CheckOutcome::Unavailable, now).at_stage("identity");
        Collected {
            identity_changed: true,
            ..Collected::failed(check)
        }
    }
}

/// What a refresh returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refreshed {
    pub result: PeekResultV1,
    /// The attempt was written for others to read.
    pub published: bool,
    pub degraded: Option<Degraded>,
}

impl Refreshed {
    fn unshared(mut result: PeekResultV1, refresh: RefreshDisposition) -> Refreshed {
        result.refresh = refresh;
        Refreshed {
            result,
            published: false,
            degraded: None,
        }
    }

    /// The result's JSON with `published` and `degraded` beside it.
    pub fn to_value(&self) -> serde_json::Value {
        let mut v = self.result.to_value();
        v["published"] = self.published.into();
        if let Some(d) = self.degraded {
            v["degraded"] = d.as_str().into();
        }
        v
    }
}

/// One refresh of a seat and product: see the module's words. `identity_check` says whether the
/// seat is still the one to file under, and is asked again right before the attempt is committed.
/// `source_fn` runs at most once, with the lock held.
///
/// Three kinds of attempt are filed nowhere, neither as measurements nor as a failed check:
///
/// - the account changed, or the answer is another's: the result is what was known before, with
///   [`Degraded::IdentityChanged`];
/// - nobody can say whose the measurements are: the result is [`unverified`];
/// - this process was told to stop.
#[allow(clippy::too_many_arguments)]
pub fn refresh<F>(
    owner_root: &Path,
    peer_roots: &[PathBuf],
    seat_key: &SeatKey,
    product: &str,
    policy: &RefreshPolicy,
    clock: &dyn Clock,
    identity_check: &dyn Fn() -> bool,
    source_fn: F,
) -> io::Result<Refreshed>
where
    F: FnOnce() -> Collected,
{
    let roots = Roots {
        owner: Some(owner_root.to_path_buf()),
        peers: peer_roots.to_vec(),
    };
    let now = || {
        Timestamp::from_epoch(clock.now())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the time is out of range"))
    };
    let domain = policy.quota_domain.as_deref().unwrap_or(product);
    if !is_slug(product) || !is_slug(domain) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the product or the quota domain is not a name",
        ));
    }
    let began = now()?;
    // what is there, and whether it is enough
    let look =
        |since: Option<Timestamp>| -> io::Result<(PeekResultV1, Option<RefreshDisposition>)> {
            let at = now()?;
            let records = load(&roots, seat_key, product);
            let inputs = inputs(&records);
            let result = select_peek_from(&inputs, seat_key, product, at, policy.max_age_secs);
            let enough = enough(&inputs, &result, policy, at, since);
            Ok((result, enough))
        };
    let (result, enough) = look(None)?;
    if let Some(d) = enough {
        return Ok(Refreshed::unshared(result, d));
    }

    let name = refresh_lock_name(seat_key, domain);
    let guard = lock_folder(policy.lock_root.as_deref())
        .and_then(|dir| FileLock::acquire(&dir.join(name), policy.wait));
    let mut degraded = None;
    let _held = match guard {
        Ok(lock) => Some(lock),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            // the holder may have finished just as the wait ended; if not, it is still asking
            let (result, enough) = look(Some(began))?;
            let d = enough.unwrap_or(RefreshDisposition::InProgress);
            return Ok(Refreshed::unshared(result, d));
        }
        Err(_) => {
            degraded = Some(Degraded::LockUnavailable);
            None
        }
    };
    // whoever held the lock has probably asked
    let (result, enough) = look(Some(began))?;
    if let Some(d) = enough {
        return Ok(Refreshed::unshared(result, d));
    }

    let mut got = source_fn();
    let at = now()?;
    got.check.checked_at = at;
    // what the peers have and this caller's own record, as it is or as it would have been
    let select = |own: RecordV2, how: RefreshDisposition| {
        let peers = Roots {
            owner: None,
            peers: roots.peers.clone(),
        };
        let mut records = load(&peers, seat_key, product);
        records.push((Origin::Own, own));
        let inputs = inputs(&records);
        let result = select_peek_from(&inputs, seat_key, product, at, policy.max_age_secs);
        Refreshed::unshared(result, how)
    };
    // the caller is told what happened, and no file is
    let changed = || {
        let met = Collected::of_another_account(&policy.source, at);
        let mut attempt = RecordV2::new(seat_key.clone(), product);
        attempt.checks = vec![met.check];
        let before = read_record(owner_root, seat_key, product);
        Refreshed {
            degraded: Some(Degraded::IdentityChanged),
            ..select(merge(before, &attempt, at), RefreshDisposition::Failed)
        }
    };
    // an attempt that a signal cut short says nothing about the source
    let cancelled = || stopped_by().is_some();
    if cancelled() {
        return Ok(Refreshed::unshared(result, RefreshDisposition::Failed));
    }
    let of_another = got.seat_key.as_ref().is_some_and(|k| k != seat_key);
    if got.identity_changed || of_another || !identity_check() {
        return Ok(changed());
    }
    if got.check.outcome == CheckOutcome::Ok && got.seat_key.is_none() {
        let result = unverified(&got, seat_key, product, at, policy.max_age_secs);
        let how = result.refresh;
        return Ok(Refreshed {
            degraded,
            ..Refreshed::unshared(result, how)
        });
    }

    let mut fresh = RecordV2::new(seat_key.clone(), product);
    fresh.verified_identity = got.verified_identity;
    fresh.windows = got.windows;
    fresh.credits = got.credits;
    fresh.checks = vec![got.check];
    fresh.pool = got.pool;
    if fresh.validate().is_err() {
        // an entry the contract does not allow: nothing of the attempt is used
        fresh = RecordV2::new(seat_key.clone(), product);
        let refused = CheckV2::new(&policy.source, CheckOutcome::InvalidResponse, at);
        fresh.checks = vec![refused];
    }
    let how = if fresh.checks[0].outcome == CheckOutcome::Ok {
        RefreshDisposition::Refreshed
    } else {
        RefreshDisposition::Failed
    };
    let still_true = || !cancelled() && identity_check();
    let locks = policy.lock_root.as_deref();
    let (own, written) = commit(locks, owner_root, &fresh, &still_true, at);
    match written {
        Ok(true) => {}
        Ok(false) if cancelled() => {
            return Ok(Refreshed::unshared(result, RefreshDisposition::Failed));
        }
        Ok(false) => return Ok(changed()),
        Err(StoreError::NewerFormat) => degraded = degraded.or(Some(Degraded::NewerFormat)),
        Err(_) => degraded = degraded.or(Some(Degraded::StoreUnavailable)),
    }
    Ok(Refreshed {
        published: written == Ok(true),
        degraded,
        ..select(own, how)
    })
}

/// Why the source need not or may not be asked now.
fn enough(
    inputs: &[PeekInput],
    result: &PeekResultV1,
    policy: &RefreshPolicy,
    now: Timestamp,
    since: Option<Timestamp>,
) -> Option<RefreshDisposition> {
    let fresh = result.newest_age().is_some_and(|a| a < policy.max_age_secs);
    if fresh && !policy.manual {
        return Some(RefreshDisposition::Reused);
    }
    let seat_key = result.seat_key.as_ref()?;
    // `result.checks` already leaves out what lies in the future
    let last = result
        .checks
        .iter()
        .find(|c| c.source == policy.source)
        .map(|c| c.checked_at);
    if since.is_some_and(|began| last >= Some(began)) {
        return Some(RefreshDisposition::Reused);
    }
    if throttle_until(inputs, seat_key, &result.product, &policy.source, now).is_some() {
        return Some(RefreshDisposition::Deferred);
    }
    let just_asked = last.is_some_and(|t| now.secs_since(t) < policy.duplicate_floor_secs);
    just_asked.then_some(RefreshDisposition::Reused)
}

/// The result for measurements whose identity is not known: this caller's own, never written,
/// never compared, not for automated action.
pub fn unverified(
    got: &Collected,
    local_key: &SeatKey,
    product: &str,
    as_of: Timestamp,
    max_age_secs: u64,
) -> PeekResultV1 {
    let mut record = RecordV2::new(local_key.clone(), product);
    record.windows = got.windows.clone();
    record.credits = got.credits.clone();
    record.checks = vec![CheckV2 {
        checked_at: as_of,
        ..got.check.clone()
    }];
    let input = PeekInput {
        origin: Origin::Own,
        record: &record,
    };
    let mut result = select_peek_from(&[input], local_key, product, as_of, max_age_secs);
    result.seat_key = None;
    result.withhold_automation = true;
    result.refresh = if got.check.outcome == CheckOutcome::Ok {
        RefreshDisposition::Refreshed
    } else {
        RefreshDisposition::Failed
    };
    result
}
