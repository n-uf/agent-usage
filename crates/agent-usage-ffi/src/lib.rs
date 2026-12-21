//! # agent-usage-ffi
//!
//! The C ABI of `agent-usage`: `libagent_usage.a` plus `include/agent_usage.h` and a module
//! map, so a Swift app can `import AgentUsage`. This file only moves strings and a callback
//! across the boundary and never lets a panic cross it; what each call does is in
//! `agent-usage-model` (the rules) and `agent-usage-collect` (the machine side, `wire`).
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
//! - **The credential rule**: this library never reads a credential. The host answers
//!   `au_credential_cb` with a token (or "none", "denied", "unreadable") through
//!   [`au_credential_provide`]; the token is copied, used for the request and dropped, and is
//!   in no result, log or file.
//! - Panics are caught at every entry point (`catch_unwind`); the library is built with
//!   `panic = "unwind"`, never `abort`, so that this works.
//! - Calls may block (the network, `claude`, a file lock): call them off the UI thread.
//!   They may be called from any thread; they share no state except what the cache files
//!   and the one-run-at-a-time rule for `claude` serialise.
//!
//! # `au_eval` is the contract surface
//!
//! `au_eval` runs the model's contract operations (`contract/README.md`). They are the
//! language-neutral test surface of cl_audit's rules: some fix the clock and the source
//! (`usage.parse`, `usage.claude_code`), and the reader is reachable only as the synthetic
//! `reader.script`. It is for checks and for hosts that want one rule evaluated; production
//! reading goes through the collector calls below.
//!
//! TODO(reader-handle): when `agent-usage-model` has its host API (a reader handle with JSON
//! events and actions, `snapshot`/`restore`), the stateful reader goes here as
//! `au_reader_new`, `au_reader_handle`, `au_reader_snapshot`, `au_reader_restore` and
//! `au_reader_free`, over `agent_usage_collect::Driver`. They are deliberately not written
//! against `ReaderMachine`'s public fields.

#![deny(unsafe_op_in_unsafe_fn)]
#![allow(unsafe_code)]

use agent_usage_collect::credentials::{Credentials, SignIn, TokenSignIn};
use agent_usage_collect::wire::{self, WireError};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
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

// -- au_eval ---------------------------------------------------------------------------------

/// Runs one operation of the contract (`agent_usage_model::eval`): `op` is its name
/// (`"limit.full"`), `input_json` its input object (`NULL` is `{}`).
///
/// Returns the operation's JSON result, or `{"error": ..., "kind": "unknownOp" | "badInput"}`.
/// Never `NULL`; release with [`au_free`]. This is the contract/test surface, see the crate
/// documentation.
///
/// # Safety
/// `op` and `input_json` are `NULL` or NUL-terminated strings valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_eval(op: *const c_char, input_json: *const c_char) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let op = unsafe { text(op, "op")? };
        let input = if input_json.is_null() {
            json!({})
        } else {
            // SAFETY: as above.
            unsafe { json_arg(input_json, "input_json")? }
        };
        agent_usage_model::eval(op, &input).map_err(|e| WireError {
            kind: match e {
                agent_usage_model::Error::UnknownOp(_) => "unknownOp",
                _ => "badInput",
            },
            message: e.to_string(),
        })
    })
}

// -- credentials -------------------------------------------------------------------------------

/// What the host's credential callback fills in. Opaque to C.
pub struct AuCredentialSink {
    answer: Option<SignIn>,
}

/// Answers a credential request. Call it from inside the [`AuCredentialCb`], once.
///
/// `status`: 0 a token (`token` required), 1 no sign-in, 2 the store refused or timed out,
/// 3 an item that is not in a readable form. `key` (may be `NULL`): the sign-in's short key;
/// `NULL` means the first 8 hex characters of the token's SHA-256, as cl_audit uses.
/// `expires_at`: seconds since 1970, or NaN when not known. `plan` (may be `NULL`): the plan's
/// name as the sign-in record says it. Every string is copied before this returns, so the
/// host may free or reuse its own at once. A call that is not made is "no sign-in".
///
/// # Safety
/// `sink` is the pointer the callback was given (or `NULL`); the strings are `NULL` or
/// NUL-terminated and valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_credential_provide(
    sink: *mut AuCredentialSink,
    status: i32,
    token: *const c_char,
    key: *const c_char,
    expires_at: f64,
    plan: *const c_char,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the sink is ours, handed out for the callback's duration.
        let Some(sink) = (unsafe { sink.as_mut() }) else {
            return;
        };
        let owned = |p: *const c_char| -> Option<String> {
            // SAFETY: the caller's contract.
            unsafe { text(p, "string") }.ok().map(str::to_string)
        };
        sink.answer = Some(match status {
            0 => match owned(token) {
                Some(t) if !t.is_empty() => {
                    let mut s = TokenSignIn::new(t);
                    s.key = owned(key).filter(|k| !k.is_empty());
                    s.expires_at = expires_at.is_finite().then_some(expires_at);
                    s.plan = owned(plan).filter(|p| !p.is_empty());
                    SignIn::Token(s)
                }
                _ => SignIn::Unreadable,
            },
            2 => SignIn::Denied,
            3 => SignIn::Unreadable,
            _ => SignIn::NotFound,
        });
    }));
}

/// The host's credential source: called when a call needs a token, on the calling thread,
/// with the host's `ctx`. It answers by calling [`au_credential_provide`] with `sink` before
/// it returns (it may block, for a Keychain prompt).
pub type AuCredentialCb =
    Option<unsafe extern "C" fn(ctx: *mut c_void, sink: *mut AuCredentialSink)>;

struct CallbackCredentials {
    cb: AuCredentialCb,
    ctx: *mut c_void,
}

// SAFETY: the callback is called on the thread that calls into this library, and only for the
// duration of that call; whether `ctx` may be used there is the host's promise by passing it.
unsafe impl Send for CallbackCredentials {}

impl Credentials for CallbackCredentials {
    fn sign_in(&self) -> SignIn {
        let Some(cb) = self.cb else {
            return SignIn::NotFound;
        };
        let mut sink = AuCredentialSink { answer: None };
        // SAFETY: the host's callback, with its own context and a sink valid for the call.
        unsafe { cb(self.ctx, &mut sink) };
        sink.answer.unwrap_or(SignIn::NotFound)
    }
}

// -- the collector's calls ------------------------------------------------------------------

/// One direct read of a profile's usage (and, by default, its account and plan) from
/// Anthropic's endpoints, with the token the host gives through `cb`. See
/// `agent_usage_collect::wire::claude_read` for the request and result; the request needs
/// `"now"`, and may name a shared `"cache"` folder and key so that several processes read once.
///
/// The result's `outcome` is `ok`, `noSignIn`, `denied`, `unreadable`, or how the read failed
/// (`signInRejected`, `busy`, `http`, `offline`, `network`, `unexpectedReply`).
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call. `cb` is `NULL` or a function
/// that may be called with `ctx` during this call.
#[no_mangle]
pub unsafe extern "C" fn au_claude_read(
    request_json: *const c_char,
    cb: AuCredentialCb,
    ctx: *mut c_void,
) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let req = unsafe { json_arg(request_json, "request_json")? };
        wire::claude_read(&req, &CallbackCredentials { cb, ctx }, None)
    })
}

/// The `claude` fallback: one short ask of the installed `claude` (`initialize` and
/// `get_usage` over stream-json, nothing kept, a cleaned environment, the profile's folder as
/// `CLAUDE_CONFIG_DIR`). The request names the executable (`"claude"`, an absolute path the
/// host found) and needs `"now"`; see `agent_usage_collect::wire::claude_ask`. No token is
/// involved. Blocks up to the timeout (30 s by default) and the steps of stopping `claude`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_claude_ask(request_json: *const c_char) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let req = unsafe { json_arg(request_json, "request_json")? };
        wire::claude_ask(&req)
    })
}

/// Reads a shared cache entry (no lock, no write): `{"dir", "key", "now"}` in,
/// `{"entry": <the file's JSON> | null}` out. The entry is a usage-contract status record plus
/// a `cache` object (`docs/design.md`); it holds no token.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_cache_read(request_json: *const c_char) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let req = unsafe { json_arg(request_json, "request_json")? };
        wire::cache_read(&req)
    })
}

/// The first `claude` in cl_audit's file-only places (Homebrew, /usr/local, ~/.local/bin, ...,
/// Volta, nvm): `{"home"}` in, `{"path": <text> | null}` out. Does not run anything.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_find_claude(request_json: *const c_char) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let req = unsafe { json_arg(request_json, "request_json")? };
        wire::find_claude(&req)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn call(op: &str, input: Option<&str>) -> Value {
        let op = CString::new(op).unwrap();
        let input = input.map(|i| CString::new(i).unwrap());
        // SAFETY: valid strings; the result is freed below.
        let p = unsafe {
            au_eval(
                op.as_ptr(),
                input.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            )
        };
        assert!(!p.is_null());
        // SAFETY: returned by au_eval.
        let v = serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        // SAFETY: returned by au_eval, freed once.
        unsafe { au_free(p) };
        v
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
    fn eval_answers_a_contract_case() {
        let v = call("limit.full", Some(r#"{"percent": 100, "mode": "display"}"#));
        assert_eq!(v["rounded100"], json!(true));
    }

    #[test]
    fn eval_errors_are_json_objects_never_null() {
        let e = call("no.such.op", Some("{}"));
        assert_eq!(e["kind"], "unknownOp");
        assert!(e["error"].as_str().unwrap().contains("no.such.op"));
        let e = call("limit.full", Some("{not json"));
        assert_eq!(e["kind"], "badInput");
        // NULL op
        // SAFETY: NULL is allowed.
        let p = unsafe { au_eval(std::ptr::null(), std::ptr::null()) };
        assert!(!p.is_null());
        // SAFETY: returned by au_eval.
        let v: Value =
            serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        assert_eq!(v["kind"], "badInput");
        // SAFETY: returned by au_eval, freed once.
        unsafe { au_free(p) };
    }

    #[test]
    fn free_accepts_null() {
        // SAFETY: NULL is allowed.
        unsafe { au_free(std::ptr::null_mut()) };
    }

    #[test]
    fn a_panic_never_crosses() {
        let p = guarded(|| panic!("boom"));
        // SAFETY: returned by guarded.
        let v: Value =
            serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        assert_eq!(v["kind"], "internal");
        // SAFETY: as above.
        unsafe { au_free(p) };
    }

    unsafe extern "C" fn gives_token(_ctx: *mut c_void, sink: *mut AuCredentialSink) {
        let token = CString::new("sk-sample-token-not-real").unwrap();
        // SAFETY: the sink is the one we were given.
        unsafe {
            au_credential_provide(
                sink,
                0,
                token.as_ptr(),
                std::ptr::null(),
                f64::NAN,
                std::ptr::null(),
            )
        };
    }

    unsafe extern "C" fn says_denied(_ctx: *mut c_void, sink: *mut AuCredentialSink) {
        // SAFETY: as above.
        unsafe {
            au_credential_provide(
                sink,
                2,
                std::ptr::null(),
                std::ptr::null(),
                f64::NAN,
                std::ptr::null(),
            )
        };
    }

    #[test]
    fn the_callback_answers_become_sign_ins() {
        let c = CallbackCredentials {
            cb: Some(gives_token),
            ctx: std::ptr::null_mut(),
        };
        match c.sign_in() {
            SignIn::Token(t) => {
                assert_eq!(t.token.expose(), "sk-sample-token-not-real");
                assert_eq!(t.expires_at, None);
            }
            other => panic!("{other:?}"),
        }
        let c = CallbackCredentials {
            cb: Some(says_denied),
            ctx: std::ptr::null_mut(),
        };
        assert!(matches!(c.sign_in(), SignIn::Denied));
        let c = CallbackCredentials {
            cb: None,
            ctx: std::ptr::null_mut(),
        };
        assert!(matches!(c.sign_in(), SignIn::NotFound));
    }

    #[test]
    fn a_read_without_now_is_a_bad_request_before_any_credential_is_asked() {
        let req = CString::new(r#"{"profile": false}"#).unwrap();
        // SAFETY: valid string; no callback.
        let p = unsafe { au_claude_read(req.as_ptr(), None, std::ptr::null_mut()) };
        // SAFETY: returned by au_claude_read.
        let v: Value =
            serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        assert_eq!(v["kind"], "badInput");
        // SAFETY: as above.
        unsafe { au_free(p) };
    }
}
