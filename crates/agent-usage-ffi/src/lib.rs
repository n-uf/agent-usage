//! # agent-usage-ffi
//!
//! The C ABI of `agent-usage`: `libagent_usage.a`, its headers and a module map, so a Swift app
//! can `import AgentUsage`. This crate only moves strings and a callback across the boundary and
//! never lets a panic cross it; what each call does is in `agent-usage-model` (the rules) and
//! `agent-usage-collect` (the machine side, `wire` and `wire_v2`).
//!
//! | Header | Source | In |
//! | --- | --- | --- |
//! | `agent_usage.h` | this file: the version, `au_free` and the v2 exchange | every library |
//! | `agent_usage_direct.h` | `direct.rs`: `au_eval`, the reader, a host's token and network | the feature `direct-read` |
//!
//! # The rules of the boundary
//!
//! - Every function that returns `char *` returns **a newly allocated, NUL-terminated UTF-8
//!   JSON object, never `NULL`**. The caller releases it with [`au_free`]. A call that cannot
//!   be made (a `NULL` or non-UTF-8 argument, a request that is not what the call takes, a
//!   panic inside) returns `{"error": "<words>", "kind": "<kind>"}` instead of a result.
//!   (The only way a call does not return is the process running out of memory.)
//! - [`au_version`] returns a pointer to a static string: never `NULL`, never freed.
//! - Time is always an argument (`"now"`, seconds since 1970): no call reads a clock.
//! - **The credential rule**: this library never reads a credential. Without `direct-read` it
//!   has no way to be given one either. With it, the host answers `au_credential_cb` with a token
//!   (or "none", "denied", "unreadable") through `au_credential_provide`; the token is copied,
//!   used for the request and dropped, and is in no result, log or file.
//! - Panics are caught at every entry point (`catch_unwind`); the library is built with
//!   `panic = "unwind"`, never `abort`, so that this works.
//! - Calls may block (the network, `claude`, a file lock): call them off the UI thread.
//!   They may be called from any thread; they share no state except what the files they write
//!   and the one-run-at-a-time rule for `claude` serialise.

#![deny(unsafe_op_in_unsafe_fn)]
#![allow(unsafe_code)]

#[cfg(feature = "direct-read")]
mod direct;

use agent_usage_collect::wire::WireError;
use agent_usage_collect::wire_v2;
use serde_json::Value;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// The library's version, NUL-terminated, for [`au_version`].
static VERSION: &CStr =
    match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
        Ok(v) => v,
        Err(_) => panic!("version"),
    };

/// The version of this library (`major.minor.patch`). Static: never `NULL`, never freed.
#[no_mangle]
pub extern "C" fn au_version() -> *const c_char {
    VERSION.as_ptr()
}

/// Releases a string returned by this library. `NULL` is fine. Anything else is undefined.
///
/// # Safety
/// `s` is `NULL` or a pointer this library returned that was not freed yet.
#[no_mangle]
pub unsafe extern "C" fn au_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: by the contract above, `s` came from `CString::into_raw` here.
        drop(unsafe { CString::from_raw(s) });
    }
}

// -- strings across the boundary -------------------------------------------------------------

fn out(v: &Value) -> *mut c_char {
    let text = v.to_string();
    // serde_json escapes control characters, so there is no NUL inside
    CString::new(text)
        .unwrap_or_else(|_| CString::new(r#"{"error":"internal","kind":"internal"}"#).unwrap())
        .into_raw()
}

fn out_error(e: &WireError) -> *mut c_char {
    out(&e.to_json())
}

/// Runs `f`, turning an error or a panic into the error object.
fn guarded(f: impl FnOnce() -> Result<Value, WireError>) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => out(&v),
        Ok(Err(e)) => out_error(&e),
        Err(_) => out_error(&WireError {
            kind: "internal",
            message: "internal error (a panic was caught at the boundary)".into(),
        }),
    }
}

/// A `const char *` argument as text.
///
/// # Safety
/// `p` is `NULL` or points to a NUL-terminated string valid for the call.
unsafe fn text<'a>(p: *const c_char, what: &str) -> Result<&'a str, WireError> {
    if p.is_null() {
        return Err(WireError::bad_input(format!("{what} is NULL")));
    }
    // SAFETY: not NULL, and NUL-terminated by the contract.
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|_| WireError::bad_input(format!("{what} is not UTF-8")))
}

/// A `const char *` argument as JSON.
///
/// # Safety
/// As [`text`].
unsafe fn json_arg(p: *const c_char, what: &str) -> Result<Value, WireError> {
    // SAFETY: forwarded.
    let t = unsafe { text(p, what)? };
    serde_json::from_str(t).map_err(|e| WireError::bad_input(format!("{what} is not JSON: {e}")))
}

// -- the v2 exchange -----------------------------------------------------------------------------

/// One JSON request through `call`.
///
/// # Safety
/// `request_json` is `NULL` or a NUL-terminated string valid for the call.
unsafe fn requested(
    request_json: *const c_char,
    call: fn(&Value) -> Result<Value, WireError>,
) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        call(unsafe { &json_arg(request_json, "request_json")? })
    })
}

/// The providers this library was built with: `{"providers": [{"vendor", "product", "source",
/// "passive", "verifiedIdentity"}]}`.
#[no_mangle]
pub extern "C" fn au_providers() -> *mut c_char {
    guarded(|| Ok(wire_v2::providers()))
}

/// The sign-ins and traces of use there are of those providers, from files alone: `{"home"}` in
/// (`null`: the user's own home, from the user database), `{"sources": [...]}` out. Starts
/// nothing. See `agent_usage_collect::wire_v2::discover`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_discover(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::discover) }
}

/// A seat key from a vendor's ids, a local profile or an operator's name. See
/// `agent_usage_collect::wire_v2::seat_key_v2`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_seat_key(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::seat_key_v2) }
}

/// The key of a product's profile on this machine, so that no host hashes one itself. See
/// `agent_usage_collect::wire_v2::local_seat_key`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_local_seat_key(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::local_seat_key) }
}

/// What is known of a seat now, from the exchange files alone: no lock, no vendor, nothing
/// made. Returns a result (`contract/v2/result.schema.json`). See
/// `agent_usage_collect::wire_v2::peek`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_peek(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::peek) }
}

/// The verified seats that other programs have readings of, from their exchange files alone: no
/// vendor, no lock, no sign-in looked at, nothing made. See
/// `agent_usage_collect::wire_v2::list_peer_seats`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_list_peer_seats(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::list_peer_seats) }
}

/// The file [`au_v2_refresh`] locks for a seat and product: the same for every program of this
/// user, whatever `$TMPDIR` and `$HOME` say. See `agent_usage_collect::wire_v2::lock_path`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_lock_path(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::lock_path) }
}

/// Publishes a measurement the host already has under the host's own root. Asks no vendor. See
/// `agent_usage_collect::wire_v2::observe`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_observe(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::observe) }
}

/// Asks one source at most once among all of this user's programs, or joins the one that is
/// asking. Blocks up to the wait and the source's own time. See
/// `agent_usage_collect::wire_v2::refresh`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_v2_refresh(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::refresh) }
}

/// The seat a Claude Code folder is signed in to, from the folder's own record: neither the ids
/// nor the address in it are in the answer. See
/// `agent_usage_collect::wire_v2::claude_folder_identity`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_claude_folder_identity(request_json: *const c_char) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { requested(request_json, wire_v2::claude_folder_identity) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A returned object, read and freed.
    pub(crate) fn take(p: *mut c_char) -> Value {
        assert!(!p.is_null());
        // SAFETY: returned by this library.
        let v = serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        // SAFETY: returned by this library, freed once.
        unsafe { au_free(p) };
        v
    }

    /// A v2 call with a request, or with `NULL`.
    fn v2(f: unsafe extern "C" fn(*const c_char) -> *mut c_char, request: Option<Value>) -> Value {
        let request = request.map(|r| CString::new(r.to_string()).unwrap());
        // SAFETY: `NULL` or a valid string; the result is taken and freed by `take`.
        take(unsafe { f(request.as_ref().map_or(std::ptr::null(), |r| r.as_ptr())) })
    }

    /// Whether the collector has a product. It may have more than this crate's features ask for:
    /// cargo builds one collector for all of a workspace.
    fn has(product: &str) -> bool {
        let all = take(au_providers());
        let all = all["providers"].as_array().unwrap();
        all.iter().any(|p| p["product"] == product)
    }

    #[test]
    fn every_v2_call_answers_an_object_whatever_it_is_given() {
        type Call = unsafe extern "C" fn(*const c_char) -> *mut c_char;
        let calls: [Call; 9] = [
            au_discover,
            au_v2_seat_key,
            au_v2_local_seat_key,
            au_v2_peek,
            au_v2_list_peer_seats,
            au_v2_lock_path,
            au_v2_observe,
            au_v2_refresh,
            au_claude_folder_identity,
        ];
        for f in calls {
            for request in [None, Some(json!([])), Some(json!({"home": 3, "now": "x"}))] {
                let v = v2(f, request);
                // (a build without the provider says that first)
                let unsupported = !has("claude") && v["kind"] == "unsupported";
                assert!(v["kind"] == "badInput" || unsupported, "{v}");
            }
        }
    }

    #[test]
    fn the_v2_calls_work_over_the_boundary() {
        // nothing under this folder exists, and nothing is made there
        let nowhere = "/definitely/not/here";
        let ids = json!({"vendor": "anthropic", "accountId": "acct-example",
                         "organizationId": "org-personal"});
        let key = v2(au_v2_seat_key, Some(ids))["seatKey"].clone();
        assert_eq!(key, "anthropic/s-9de432187002a1d3");
        let peek = json!({"now": 1_800_000_000, "seatKey": key, "product": "claude",
                          "peerRoots": [nowhere]});
        let v = v2(au_v2_peek, Some(peek));
        assert_eq!(
            (&v["resultVersion"], &v["snapshot"]),
            (&json!(1), &Value::Null)
        );
        let peers = json!({"now": 1_800_000_000, "peerRoots": [nowhere]});
        assert_eq!(v2(au_v2_list_peer_seats, Some(peers))["seats"], json!([]));
        let lock = v2(
            au_v2_lock_path,
            Some(json!({"seatKey": key, "product": "claude"})),
        );
        let path = lock["path"].as_str().unwrap();
        assert!(path.ends_with("/n-uf-au/v2/locks/anthropic.s-9de432187002a1d3.claude.lock"));
        let refresh = json!({"now": 1_800_000_000, "ownerRoot": nowhere, "seatKey": key,
                             "product": "claude"});
        assert_eq!(v2(au_v2_refresh, Some(refresh))["refresh"], "no_source");
        let v = v2(au_discover, Some(json!({"home": nowhere})));
        assert_eq!(v["sources"], json!([]));
        let v = v2(
            au_claude_folder_identity,
            Some(json!({"home": nowhere, "configDir": null})),
        );
        if has("claude") {
            assert_eq!(v["problem"], "no_record");
        } else {
            assert_eq!(v["kind"], "unsupported");
        }
        for (asked_for, product) in [
            (cfg!(feature = "provider-claude"), "claude"),
            (cfg!(feature = "provider-codex"), "codex"),
            (cfg!(feature = "provider-antigravity"), "antigravity"),
        ] {
            assert!(!asked_for || has(product), "{product}");
        }
    }

    #[test]
    fn a_local_key_over_the_boundary_is_the_contracts() {
        // contract/v2/fixtures/identity.json, "local"
        let codex = json!({"machineId": "machine-example", "vendor": "openai",
                           "product": "codex", "profile": "default"});
        let v = v2(au_v2_local_seat_key, Some(codex.clone()));
        assert_eq!(v, json!({"seatKey": "openai/local-db307b400c4cdc9c"}));
        // the older way to ask for it answers the same
        let mut older = codex;
        older["kind"] = json!("local");
        assert_eq!(v2(au_v2_seat_key, Some(older)), v);
        let v = v2(
            au_v2_local_seat_key,
            Some(json!({"machineId": "machine-example", "vendor": "openai", "product": "codex"})),
        );
        assert_eq!(v["kind"], "badInput");
        assert_eq!(v.get("seatKey"), None);
    }

    /// In a build of this package alone (`-p agent-usage-ffi --no-default-features --features
    /// providers`) the collector has every provider, and `direct.rs` is not compiled.
    #[cfg(all(feature = "providers", not(feature = "direct-read")))]
    #[test]
    fn the_providers_library_has_every_product() {
        for product in ["claude", "codex", "antigravity"] {
            assert!(has(product), "{product}");
        }
    }

    #[test]
    fn version_is_static_and_not_null() {
        let p = au_version();
        assert!(!p.is_null());
        // SAFETY: the static string.
        let v = unsafe { CStr::from_ptr(p) }.to_str().unwrap();
        assert_eq!(v, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn free_accepts_null() {
        // SAFETY: NULL is allowed.
        unsafe { au_free(std::ptr::null_mut()) };
    }

    #[test]
    fn a_panic_never_crosses() {
        let v = take(guarded(|| panic!("boom")));
        assert_eq!(v["kind"], "internal");
    }
}
