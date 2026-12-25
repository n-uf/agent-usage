//! The v2 calls as JSON, a request object in and a result object out: what the C ABI's
//! `au_v2_*`, `au_providers`, `au_discover` and `au_claude_folder_identity` do, and what the
//! command does under its arguments. As in [`crate::wire`], a call that cannot be made is a
//! [`WireError`], and an attempt that failed is a result that says so.

use crate::clock::{Clock, ElapsedClock};
use crate::paths::real_home_dir;
use crate::providers;
use crate::reader_v2::{self, Collected, Degraded, ObserveError, RefreshPolicy, Roots};
use crate::store_v2::StoreError;
use crate::wire::{flag, number, object, required_number, required_text, seconds, text, WireError};
use agent_usage_model::v2::seat::is_slug;
use agent_usage_model::v2::{
    self, named_seat_key, seat_key, seat_key_verified, Freshness, RecordV2, RefreshDisposition,
    SeatKey, SeatKeyError, Timestamp,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

type Request = Map<String, Value>;

// -- reading a request -------------------------------------------------------------------------

/// An absolute path. Its text is not repeated in the error.
fn path(m: &Request, key: &str) -> Result<Option<PathBuf>, WireError> {
    match text(m, key)? {
        None => Ok(None),
        Some(s) if Path::new(s).is_absolute() && !s.contains('\0') => Ok(Some(PathBuf::from(s))),
        Some(_) => Err(WireError::bad_input(format!(
            "\"{key}\" is not an absolute path"
        ))),
    }
}

fn required<T>(v: Option<T>, key: &str) -> Result<T, WireError> {
    v.ok_or_else(|| WireError::bad_input(format!("\"{key}\" is required")))
}

/// `home`, or the person's own from the user database (never `$HOME`).
fn home(m: &Request) -> Result<PathBuf, WireError> {
    match path(m, "home")? {
        Some(p) => Ok(p),
        None => real_home_dir().map_err(|_| WireError {
            kind: "internal",
            message: "the home folder is not known; give \"home\"".into(),
        }),
    }
}

fn roots(m: &Request) -> Result<Roots, WireError> {
    let peers = match m.get("peerRoots") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .ok_or_else(|| {
                        WireError::bad_input(
                            "\"peerRoots\" holds something that is no absolute path",
                        )
                    })
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(WireError::bad_input("\"peerRoots\" is not a list")),
    };
    Ok(Roots {
        owner: path(m, "ownerRoot")?,
        peers,
    })
}

fn key_error(e: SeatKeyError) -> WireError {
    WireError::bad_input(format!("seat key: {e}"))
}

fn seat(m: &Request) -> Result<SeatKey, WireError> {
    SeatKey::parse(required_text(m, "seatKey")?).map_err(key_error)
}

fn product(m: &Request) -> Result<&str, WireError> {
    let p = required_text(m, "product")?;
    if is_slug(p) {
        Ok(p)
    } else {
        Err(WireError::bad_input("\"product\" is not a name"))
    }
}

fn max_age(m: &Request) -> Result<u64, WireError> {
    let s = number(m, "maxAgeSecs")?.unwrap_or(300.0);
    if (0.0..=31_536_000.0).contains(&s) {
        Ok(s as u64)
    } else {
        Err(WireError::bad_input("\"maxAgeSecs\" is out of range"))
    }
}

fn timestamp(now: f64) -> Result<Timestamp, WireError> {
    Timestamp::from_epoch(now).ok_or_else(|| WireError::bad_input("\"now\" is out of range"))
}

// -- the calls -----------------------------------------------------------------------------------

/// The providers in this build: `{"providers": [{"vendor", "product", "source", "passive",
/// "verifiedIdentity"}]}`.
pub fn providers() -> Value {
    let all = providers::compiled().into_iter();
    json!({"providers": all.map(|p| p.to_value()).collect::<Vec<_>>()})
}

/// `{"home"?}` to `{"sources": [{..., "folder": "~/.claude-work", "seatKey": ...|null}]}`. Looks
/// at files, starts nothing.
pub fn discover(req: &Value) -> Result<Value, WireError> {
    let home = home(object(req)?)?;
    let found = providers::discover(&home);
    Ok(json!({"sources": found.iter().map(|d| d.to_value(&home)).collect::<Vec<_>>()}))
}

/// `{"kind": "account", "vendor", "accountId", "organizationId"?}`, `{"kind": "local", "vendor",
/// "product", "profile", "machineId"?}` or `{"kind": "named", "vendor", "slug"}` to
/// `{"seatKey"}`. `kind` is `account` when absent. An account's key is refused without the
/// organization where the vendor always has one, unless `"allowMissingOrganization"` says the
/// key is only for comparing and never for publishing.
pub fn seat_key_v2(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let vendor = required_text(m, "vendor")?;
    let key = match text(m, "kind")?.unwrap_or("account") {
        "account" => {
            let make = if flag(m, "allowMissingOrganization", false)? {
                seat_key
            } else {
                seat_key_verified
            };
            make(
                vendor,
                required_text(m, "accountId")?,
                text(m, "organizationId")?,
            )
        }
        "local" => return local_seat_key(req),
        "named" => named_seat_key(vendor, required_text(m, "slug")?),
        _ => return Err(WireError::bad_input("\"kind\" is not one")),
    };
    Ok(json!({"seatKey": key.map_err(key_error)?.as_str()}))
}

/// `{"vendor", "product", "profile", "machineId"?}` to `{"seatKey"}`: the `local-` key of a
/// product's profile ([`v2::local_seat_key`]), on this machine when no `machineId` is given. The
/// profile `default` gives the key the providers have for a product's usual folder. The machine's
/// id is in no answer.
pub fn local_seat_key(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let vendor = required_text(m, "vendor")?;
    let machine = match text(m, "machineId")? {
        Some(id) => Some(id.to_string()),
        None => crate::paths::machine_id(),
    };
    let key = v2::local_seat_key(
        &required(machine, "machineId")?,
        vendor,
        required_text(m, "product")?,
        required_text(m, "profile")?,
    );
    Ok(json!({"seatKey": key.map_err(key_error)?.as_str()}))
}

/// `{"now", "seatKey", "product", "maxAgeSecs"?, "ownerRoot"?, "peerRoots"?}` to a result
/// (`contract/v2/result.schema.json`). Files only: no lock, no vendor, nothing made.
pub fn peek(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let as_of = timestamp(required_number(m, "now")?)?;
    let (roots, seat) = (roots(m)?, seat(m)?);
    let result = reader_v2::peek(&roots, &seat, product(m)?, as_of, max_age(m)?);
    Ok(result.to_value())
}

/// `{"now", "peerRoots", "ownerRoot"?, "maxAgeSecs"?}` to `{"asOf", "seats": [{"vendor", "product",
/// "seatKey", "ageSeconds": n|null, "freshness": "fresh"|"stale"|null}]}`: the verified seats that
/// the peers have records of ([`reader_v2::list_peer_seats`]), by product and then key. `ageSeconds`
/// is that of their newest reading, `null` where only checks are known. An `ownerRoot` that is
/// also among the peers is left out. Files only: no lock, no vendor, no sign-in looked at.
pub fn list_peer_seats(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let as_of = timestamp(required_number(m, "now")?)?;
    required(m.get("peerRoots"), "peerRoots")?;
    let (roots, max_age) = (roots(m)?, max_age(m)?);
    let seats = reader_v2::list_peer_seats(&roots, as_of, max_age);
    let seats = seats.iter().map(|s| {
        let age = s.result.newest_age();
        json!({
            "vendor": s.seat_key.vendor(),
            "product": s.product,
            "seatKey": s.seat_key.as_str(),
            "ageSeconds": age,
            "freshness": age.map(|a| Freshness::of(a, max_age).as_str()),
        })
    });
    Ok(json!({"asOf": as_of.to_string(), "seats": seats.collect::<Vec<_>>()}))
}

/// `{"seatKey", "product", "quotaDomain"?}` to `{"path", "directory"}`: the file a [`refresh`] of
/// that seat locks ([`reader_v2::refresh_lock_path`]) and the folder it is in, which is made,
/// owner-only, when absent.
pub fn lock_path(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let (seat, product) = (seat(m)?, product(m)?);
    let domain = text(m, "quotaDomain")?;
    if domain.is_some_and(|d| !is_slug(d)) {
        return Err(WireError::bad_input("\"quotaDomain\" is not a name"));
    }
    let unusable = |why: &str| WireError {
        kind: "internal",
        message: format!("the lock folder cannot be used: {why}"),
    };
    let path = reader_v2::refresh_lock_path(&seat, product, domain)
        .map_err(|e| unusable(&e.to_string()))?;
    let directory = path.parent().and_then(Path::to_str);
    match (path.to_str(), directory) {
        (Some(path), Some(directory)) => Ok(json!({"path": path, "directory": directory})),
        _ => Err(unusable("its name is not UTF-8")),
    }
}

/// `{"now", "ownerRoot", "record", "identity"}` to `{"published": true}` or `{"published":
/// false, "reason"}`. `identity` says how the host knows whose the record is, and is looked at
/// again right before the write:
///
/// - `{"verifiedSeatKey"}`: the host verified it itself; it must be the record's;
/// - `{"claudeConfigDir": path|null, "home"?}`: the folder's record must name it.
pub fn observe(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let clock = ElapsedClock::starting_at(required_number(m, "now")?);
    let owner = required(path(m, "ownerRoot")?, "ownerRoot")?;
    let record = required(m.get("record"), "record")?;
    let record = RecordV2::from_value_strict(record)
        .map_err(|e| WireError::bad_input(format!("\"record\": {e}")))?;
    let identity = object(required(m.get("identity"), "identity")?)
        .map_err(|_| WireError::bad_input("\"identity\" is not an object"))?;
    let check: Box<dyn Fn() -> bool> = if let Some(k) = text(identity, "verifiedSeatKey")? {
        let same = k == record.seat_key.as_str();
        Box::new(move || same)
    } else if identity.contains_key("claudeConfigDir") {
        folder_check(identity, &record.seat_key)?
    } else {
        return Err(WireError::bad_input(
            "\"identity\" needs \"verifiedSeatKey\" or \"claudeConfigDir\"",
        ));
    };
    let lock_root = path(m, "lockRoot")?;
    let done = reader_v2::observe_with(lock_root.as_deref(), &owner, &record, &check, &clock);
    Ok(match done {
        Ok(()) => json!({"published": true}),
        Err(e) => json!({"published": false, "reason": match e {
            ObserveError::IdentityChanged => "identity_changed",
            ObserveError::Store(StoreError::NewerFormat) => "newer_format",
            ObserveError::Store(StoreError::Invalid(_)) => "invalid_record",
            _ => "store_unavailable",
        }}),
    })
}

#[cfg(feature = "provider-claude")]
fn folder_check(identity: &Request, seat: &SeatKey) -> Result<Box<dyn Fn() -> bool>, WireError> {
    let dir = path(identity, "claudeConfigDir")?;
    let folder = providers::claude::ClaudeFolder::new(home(identity)?, dir.as_deref());
    let seat = seat.clone();
    Ok(Box::new(move || folder.still_on(&seat)))
}

#[cfg(not(feature = "provider-claude"))]
fn folder_check(_: &Request, _: &SeatKey) -> Result<Box<dyn Fn() -> bool>, WireError> {
    Err(unsupported())
}

fn unsupported() -> WireError {
    WireError {
        kind: "unsupported",
        message: "this build does not have that provider".into(),
    }
}

/// The seat a Claude Code folder is signed in to: `{"configDir": path|null, "home"?}` to
/// `{"seatKey": ...|null, "problem": ...|null}`. From the folder's own record: neither the ids
/// nor the address in it are in the answer.
pub fn claude_folder_identity(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    #[cfg(feature = "provider-claude")]
    {
        let dir = path(m, "configDir")?;
        let folder = providers::claude::ClaudeFolder::new(home(m)?, dir.as_deref());
        Ok(match folder.seat_key() {
            Ok(k) => json!({"seatKey": k.as_str(), "problem": null}),
            Err(e) => json!({"seatKey": null, "problem": e.code()}),
        })
    }
    #[cfg(not(feature = "provider-claude"))]
    {
        let _ = m;
        Err(unsupported())
    }
}

/// Asks a source once.
pub type Ask = Box<dyn FnOnce(&dyn Clock) -> Collected>;

/// A source a refresh may ask: how to ask it, whose its answers are, and whether that still
/// holds.
pub struct SourceRequest {
    pub product: &'static str,
    pub source: &'static str,
    /// The seat to refresh; `None`: it could not be verified, so the reading stays the caller's.
    pub seat_key: Option<SeatKey>,
    pub ask: Ask,
    pub still_true: Box<dyn Fn() -> bool>,
}

/// `{"kind": "claude_code", "claude": path, "configDir": path|null, "home"?}`, `{"kind":
/// "codex_sessions", "folder"?, "home"?}` or `{"kind": "antigravity_cli", "agy": path, "home"?}`.
///
/// The source gets `timeout`, and no more than is left until `deadline` when it is asked: the wait
/// for another program's refresh comes out of the same time.
pub fn source_request(
    req: &Value,
    timeout: Duration,
    deadline: Option<Instant>,
) -> Result<SourceRequest, WireError> {
    let m = object(req).map_err(|_| WireError::bad_input("\"source\" is not an object"))?;
    let left = move || {
        deadline.map_or(timeout, |d| {
            timeout.min(d.saturating_duration_since(Instant::now()))
        })
    };
    let _ = &left;
    match required_text(m, "kind")? {
        #[cfg(feature = "provider-claude")]
        "claude_code" => {
            use providers::claude::{ClaudeFolder, ClaudeSource, PROVIDER};
            let dir = path(m, "configDir")?;
            let folder = ClaudeFolder::new(home(m)?, dir.as_deref());
            let mut source =
                ClaudeSource::new(folder.clone(), required(path(m, "claude")?, "claude")?);
            let seat_key = folder.seat_key().ok();
            let expected = seat_key.clone();
            Ok(SourceRequest {
                product: PROVIDER.product,
                source: PROVIDER.source,
                seat_key,
                ask: Box::new(move |clock| {
                    source.timeout = left();
                    source.collect(clock)
                }),
                still_true: Box::new(move || expected.as_ref().is_some_and(|k| folder.still_on(k))),
            })
        }
        #[cfg(feature = "provider-codex")]
        "codex_sessions" => {
            use providers::codex::{self, PROVIDER};
            let home = home(m)?;
            let folder = path(m, "folder")?.unwrap_or_else(|| codex::usual_folder(&home));
            Ok(SourceRequest {
                product: PROVIDER.product,
                source: PROVIDER.source,
                seat_key: codex::seat_key(&folder),
                ask: Box::new(move |clock| codex::collect(&folder, clock)),
                still_true: Box::new(|| true),
            })
        }
        #[cfg(feature = "provider-antigravity")]
        "antigravity_cli" => {
            use providers::antigravity::{self, AntigravitySource, PROVIDER};
            let home = home(m)?;
            let mut source = AntigravitySource::new(required(path(m, "agy")?, "agy")?, &home);
            Ok(SourceRequest {
                product: PROVIDER.product,
                source: PROVIDER.source,
                seat_key: antigravity::seat_key(&home),
                ask: Box::new(move |clock| {
                    source.timeout = left();
                    source.collect(clock)
                }),
                still_true: Box::new(|| true),
            })
        }
        kind if ["claude_code", "codex_sessions", "antigravity_cli"].contains(&kind) => {
            Err(unsupported())
        }
        _ => Err(WireError::bad_input("\"kind\" is not a source")),
    }
}

/// `{"now", "ownerRoot", "peerRoots"?, "maxAgeSecs"?, "manual"?, "waitSecs"?, "timeoutSecs"?,
/// "source"?, "seatKey"?, "product"?, "quotaDomain"?}` to a result with `published` and maybe
/// `degraded` beside it.
///
/// `source` ([`source_request`]) names the seat and the product. If `seatKey` or `product` is
/// given too and is another, nothing is asked. Without a `source` those two are required, and the
/// answer is what is known, with `refresh: "no_source"`.
pub fn refresh(req: &Value) -> Result<Value, WireError> {
    let m = object(req)?;
    let now = required_number(m, "now")?;
    let as_of = timestamp(now)?;
    let clock = ElapsedClock::starting_at(now);
    let roots = roots(m)?;
    let max_age = max_age(m)?;
    let timeout = seconds(m, "timeoutSecs", 30.0)?;
    let Some(source) = m.get("source").filter(|v| !v.is_null()) else {
        let mut result = reader_v2::peek(&roots, &seat(m)?, product(m)?, as_of, max_age);
        result.refresh = RefreshDisposition::NoSource;
        return Ok(result.to_value());
    };
    let source = source_request(source, timeout, None)?;
    if text(m, "product")?.is_some_and(|p| p != source.product) {
        return Err(WireError::bad_input("\"product\" is not the source's"));
    }
    let policy = RefreshPolicy {
        max_age_secs: max_age,
        manual: flag(m, "manual", false)?,
        wait: seconds(m, "waitSecs", 30.0)?,
        quota_domain: text(m, "quotaDomain")?.map(str::to_string),
        lock_root: path(m, "lockRoot")?,
        ..RefreshPolicy::new(source.source)
    };
    if let Some(wanted) = text(m, "seatKey")? {
        let wanted = SeatKey::parse(wanted).map_err(key_error)?;
        if source.seat_key.as_ref() != Some(&wanted) {
            // the folder is on another account than the caller thinks: neither seat is touched
            let mut result = reader_v2::peek(&roots, &wanted, source.product, as_of, max_age);
            result.refresh = RefreshDisposition::Failed;
            let mut v = result.to_value();
            v["published"] = json!(false);
            v["degraded"] = json!("identity_changed");
            return Ok(v);
        }
    }
    run_refresh(source, &roots, &policy, &clock)
}

/// Refreshes one source: over the exchange when its seat is known, for this caller only when it
/// is not.
pub fn run_refresh(
    source: SourceRequest,
    roots: &Roots,
    policy: &RefreshPolicy,
    clock: &dyn Clock,
) -> Result<Value, WireError> {
    let Some(seat) = source.seat_key else {
        let got = (source.ask)(clock);
        let as_of = timestamp(clock.now())?;
        // any key will do: it is in no file and not in the result
        let key = v2::local_seat_key(
            "none",
            got_vendor(source.product),
            source.product,
            "unverified",
        )
        .map_err(key_error)?;
        let result = reader_v2::unverified(&got, &key, source.product, as_of, policy.max_age_secs);
        let mut v = result.to_value();
        v["published"] = json!(false);
        if got.identity_changed {
            v["degraded"] = json!(Degraded::IdentityChanged.as_str());
        }
        return Ok(v);
    };
    let owner = required(roots.owner.as_deref(), "ownerRoot")?;
    reader_v2::refresh(
        owner,
        &roots.peers,
        &seat,
        source.product,
        policy,
        clock,
        &*source.still_true,
        || (source.ask)(clock),
    )
    .map(|r| r.to_value())
    .map_err(|e| WireError::bad_input(e.to_string()))
}

fn got_vendor(product: &str) -> &'static str {
    providers::compiled()
        .into_iter()
        .find(|p| p.product == product)
        .map_or("unknown", |p| p.vendor)
}
