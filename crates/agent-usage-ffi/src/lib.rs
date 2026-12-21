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
use agent_usage_collect::transport::{
    HttpRequest, HttpResponse, Transport, TransportError, MAX_BODY,
};
use agent_usage_collect::wire::{self, WireError};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::{offset_of, size_of};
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

// -- the host's transport ----------------------------------------------------------------------

/// Where the host puts the answer to an HTTP request. Opaque to C; valid only inside the
/// [`AuHttpCb`] it was given to.
pub struct AuHttpSink {
    answer: Option<Result<HttpResponse, TransportError>>,
    max_body: usize,
}

/// One GET, as the library asks the host to make it. Every pointer is valid only for the
/// duration of the callback.
#[repr(C)]
pub struct AuHttpRequest {
    /// `sizeof(AuHttpRequest)` of this library's header; a host built on an older header sees
    /// only the fields its own struct has.
    pub size: u32,
    /// The URL (always `https`).
    pub url: *const c_char,
    /// Header names and values, alternating (`name`, `value`, `name`, `value`, ...), ended by
    /// `NULL`. None of them is secret: the token is in `bearer`.
    pub headers: *const *const c_char,
    /// The bearer token, to send as `Authorization: Bearer <bearer>`; valid only during the
    /// callback. Never log it, never keep it: the library overwrites its copy when the callback
    /// returns. `NULL` when the request carries none.
    pub bearer: *const c_char,
    /// The request's whole time limit, seconds.
    pub timeout_secs: f64,
    /// A reply body longer than this many bytes is cut (the library does not read more).
    pub max_body: usize,
}

/// The host's HTTP: makes the request in `req` with its own network stack (so system proxies,
/// PAC files and the user's own certificate authorities apply) and answers it with
/// [`au_http_respond`] or [`au_http_fail`] on `sink` **before the callback returns**. It is
/// called on the thread that called into the library: block it until the reply is in
/// (a semaphore is fine) and never on the host's main thread. Follow redirects only to `https`
/// on the same host (the token goes nowhere else); an answer that is a redirect to elsewhere
/// is given as it is.
pub type AuHttpCb = Option<
    unsafe extern "C" fn(ctx: *mut c_void, req: *const AuHttpRequest, sink: *mut AuHttpSink),
>;

/// The host's side of a call: its `ctx` and its two callbacks. `size` is `sizeof(AuHost)` of
/// the header the host was built with: a field past it is read as absent (`NULL`), so a host
/// built on an older header keeps working.
#[repr(C)]
pub struct AuHost {
    pub size: u32,
    /// Handed to both callbacks.
    pub ctx: *mut c_void,
    /// Where tokens come from; `NULL`: no sign-in.
    pub credential: AuCredentialCb,
    /// The transport; `NULL`: the library's own (only in a build with the `http` feature),
    /// else the call answers `noTransport`.
    pub http: AuHttpCb,
}

/// The host's reply. `status` 100..=599; `body` (copied, so the host may free it at once) of
/// `len` bytes, cut at the request's `max_body`. A second answer to the same sink is ignored.
///
/// # Safety
/// `sink` is the pointer the callback was given (or `NULL`), `body` is `NULL` or points to `len`
/// readable bytes.
#[no_mangle]
pub unsafe extern "C" fn au_http_respond(
    sink: *mut AuHttpSink,
    status: i32,
    body: *const u8,
    len: usize,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the sink is ours, handed out for the callback's duration.
        let Some(sink) = (unsafe { sink.as_mut() }) else {
            return;
        };
        if sink.answer.is_some() {
            return;
        }
        let status = match u16::try_from(status) {
            Ok(s) if (100..=599).contains(&s) => s,
            _ => {
                sink.answer = Some(Err(TransportError::Other("bad status".into())));
                return;
            }
        };
        let len = if body.is_null() {
            0
        } else {
            len.min(sink.max_body)
        };
        let bytes = if len == 0 {
            Vec::new()
        } else {
            // SAFETY: `body` points to at least `len` readable bytes (the caller's contract).
            unsafe { std::slice::from_raw_parts(body, len) }.to_vec()
        };
        sink.answer = Some(Ok(HttpResponse {
            status,
            body: bytes,
        }));
    }));
}

/// The host could not get a reply. `kind`: 0 no connection (offline: no network, a lost
/// connection, cellular data not allowed), 1 timed out, 2 anything else. `words` (may be
/// `NULL`): a few words that say why, **never** the URL, a header or the token; at most 64
/// characters are kept. A second answer to the same sink is ignored.
///
/// # Safety
/// `sink` is the pointer the callback was given (or `NULL`), `words` is `NULL` or a
/// NUL-terminated string valid for the call.
#[no_mangle]
pub unsafe extern "C" fn au_http_fail(sink: *mut AuHttpSink, kind: i32, words: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `au_http_respond`.
        let Some(sink) = (unsafe { sink.as_mut() }) else {
            return;
        };
        if sink.answer.is_some() {
            return;
        }
        // SAFETY: the caller's contract.
        let said = unsafe { text(words, "words") }.unwrap_or("request failed");
        let said: String = said
            .chars()
            .take(64)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        sink.answer = Some(Err(match kind {
            0 => TransportError::Offline,
            1 => TransportError::Other("timed out".into()),
            _ if said.trim().is_empty() => TransportError::Other("request failed".into()),
            _ => TransportError::Other(said),
        }));
    }));
}

/// The collector's [`Transport`] over the host's callback.
struct CallbackTransport {
    cb: unsafe extern "C" fn(*mut c_void, *const AuHttpRequest, *mut AuHttpSink),
    ctx: *mut c_void,
}

// SAFETY: the callback is called on the thread that calls into this library, and only for the
// duration of that call; whether `ctx` may be used there is the host's promise by passing it.
unsafe impl Send for CallbackTransport {}

fn c_string(s: &str, what: &str) -> Result<CString, TransportError> {
    CString::new(s).map_err(|_| TransportError::Other(format!("{what} has a NUL")))
}

impl Transport for CallbackTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = c_string(&req.url, "url")?;
        let mut owned: Vec<CString> = Vec::new();
        for (k, v) in &req.headers {
            owned.push(c_string(k, "header")?);
            owned.push(c_string(v, "header")?);
        }
        let mut headers: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        headers.push(std::ptr::null());
        // the token in a buffer of ours, overwritten when the callback returns
        let mut bearer: Option<Vec<u8>> = match &req.bearer {
            Some(t) if t.expose().as_bytes().contains(&0) => {
                return Err(TransportError::Other("token has a NUL".into()))
            }
            Some(t) => {
                let mut b = t.expose().as_bytes().to_vec();
                b.push(0);
                Some(b)
            }
            None => None,
        };
        let request = AuHttpRequest {
            size: size_of::<AuHttpRequest>() as u32,
            url: url.as_ptr(),
            headers: headers.as_ptr(),
            bearer: bearer
                .as_ref()
                .map_or(std::ptr::null(), |b| b.as_ptr().cast::<c_char>()),
            timeout_secs: req.timeout.as_secs_f64(),
            max_body: MAX_BODY,
        };
        let mut sink = AuHttpSink {
            answer: None,
            max_body: MAX_BODY,
        };
        // SAFETY: the host's callback, with its own context; `request` and `sink` are valid
        // for the call, and the host promised to answer before returning.
        unsafe { (self.cb)(self.ctx, &request, &mut sink) };
        if let Some(b) = bearer.as_mut() {
            b.iter_mut().for_each(|x| *x = 0);
            std::hint::black_box(&*b);
        }
        sink.answer
            .unwrap_or_else(|| Err(TransportError::Other("the host gave no reply".into())))
    }
}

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

/// One direct read of a profile's usage from Anthropic's endpoints, with the token the host
/// gives through `host.credential` and the network the host gives through `host.http`. See
/// `agent_usage_collect::wire::claude_read` for the request and result; the request needs
/// `"now"`, and may name a shared `"cache"` folder and key so that several processes read once.
///
/// The result's `outcome` is `ok`, `noSignIn`, `denied`, `unreadable`, `busyElsewhere`, or how
/// the read failed (`signInRejected`, `busy`, `http`, `offline`, `network`, `unexpectedReply`).
/// `nextTry` and `backoffSecs` carry the busy backoff (pass `backoffSecs` back next time).
///
/// With no `host.http` (or no `host`) the library's own `ureq` transport is used when it was
/// built with the `http` feature (the macOS library is not); otherwise the call is
/// `{"error": ..., "kind": "noTransport"}`.
///
/// # Safety
/// `request_json` is a NUL-terminated string valid for the call. `host` is `NULL` or points to
/// an [`AuHost`] valid for the call, whose callbacks may be called with its `ctx` during it.
#[no_mangle]
pub unsafe extern "C" fn au_claude_read(
    request_json: *const c_char,
    host: *const AuHost,
) -> *mut c_char {
    guarded(|| {
        // SAFETY: the caller's contract.
        let req = unsafe { json_arg(request_json, "request_json")? };
        // SAFETY: the caller's contract.
        let (ctx, credential, http) = unsafe { host_parts(host) };
        let transport: Result<Box<dyn Transport>, WireError> = match http {
            Some(cb) => Ok(Box::new(CallbackTransport { cb, ctx })),
            #[cfg(feature = "http")]
            None => wire::default_transport(),
            #[cfg(not(feature = "http"))]
            None => Err(WireError {
                kind: "noTransport",
                message: "no http callback was given, and this library has no transport of its own"
                    .into(),
            }),
        };
        wire::claude_read_with(
            &req,
            &CallbackCredentials {
                cb: credential,
                ctx,
            },
            transport,
        )
    })
}

/// The fields of an [`AuHost`] this library knows, as far as the host's `size` says it has
/// them (a field past it is absent).
///
/// # Safety
/// `host` is `NULL` or points to at least `size` readable bytes, `size` being its first field.
unsafe fn host_parts(
    host: *const AuHost,
) -> (
    *mut c_void,
    AuCredentialCb,
    Option<unsafe extern "C" fn(*mut c_void, *const AuHttpRequest, *mut AuHttpSink)>,
) {
    if host.is_null() {
        return (std::ptr::null_mut(), None, None);
    }
    // SAFETY: `size` is the first field, always there.
    let size = unsafe { std::ptr::addr_of!((*host).size).read() } as usize;
    let has = |offset: usize, len: usize| size >= offset + len;
    // SAFETY: each field is read only when `size` says the host's struct has it.
    unsafe {
        let ctx = if has(offset_of!(AuHost, ctx), size_of::<*mut c_void>()) {
            std::ptr::addr_of!((*host).ctx).read()
        } else {
            std::ptr::null_mut()
        };
        let credential = if has(offset_of!(AuHost, credential), size_of::<AuCredentialCb>()) {
            std::ptr::addr_of!((*host).credential).read()
        } else {
            None
        };
        let http = if has(offset_of!(AuHost, http), size_of::<AuHttpCb>()) {
            std::ptr::addr_of!((*host).http).read()
        } else {
            None
        };
        (ctx, credential, http)
    }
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
        // SAFETY: valid string; no host.
        let p = unsafe { au_claude_read(req.as_ptr(), std::ptr::null()) };
        let v = take(p);
        assert_eq!(v["kind"], "badInput");
    }

    fn take(p: *mut c_char) -> Value {
        assert!(!p.is_null());
        // SAFETY: returned by this library.
        let v = serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap();
        // SAFETY: returned by this library, freed once.
        unsafe { au_free(p) };
        v
    }

    /// A request as the fake host saw it: url, headers, bearer, timeout, max body.
    type Seen = (String, Vec<String>, Option<String>, f64, usize);

    /// What the fake host saw and what it answers.
    #[derive(Default)]
    struct Host {
        seen: Vec<Seen>,
        answer: Option<(i32, String)>,
        fail: Option<(i32, Option<&'static str>)>,
        silent: bool,
    }

    unsafe extern "C" fn host_credential(ctx: *mut c_void, sink: *mut AuCredentialSink) {
        let _ = ctx;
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

    unsafe extern "C" fn host_http(
        ctx: *mut c_void,
        req: *const AuHttpRequest,
        sink: *mut AuHttpSink,
    ) {
        // SAFETY: the tests pass a `Host` as ctx and the library passes a valid request.
        let (host, req) = unsafe { (&mut *ctx.cast::<Host>(), &*req) };
        // SAFETY: valid NUL-terminated strings for the call.
        let url = unsafe { CStr::from_ptr(req.url) }
            .to_str()
            .unwrap()
            .to_string();
        let mut headers = Vec::new();
        let mut p = req.headers;
        // SAFETY: NULL-ended array of C strings.
        unsafe {
            while !(*p).is_null() {
                headers.push(CStr::from_ptr(*p).to_str().unwrap().to_string());
                p = p.add(1);
            }
        }
        let bearer = (!req.bearer.is_null())
            // SAFETY: valid for the call.
            .then(|| {
                unsafe { CStr::from_ptr(req.bearer) }
                    .to_str()
                    .unwrap()
                    .to_string()
            });
        host.seen
            .push((url.clone(), headers, bearer, req.timeout_secs, req.max_body));
        if host.silent {
            return;
        }
        if let Some((kind, words)) = host.fail {
            let words = words.map(|w| CString::new(w).unwrap());
            // SAFETY: our sink; a NULL or valid string.
            unsafe {
                au_http_fail(
                    sink,
                    kind,
                    words.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
                )
            };
            return;
        }
        let (status, body) = host.answer.clone().unwrap_or_else(|| {
            let body = if url.ends_with("/usage") {
                r#"{"five_hour": {"utilization": 41, "resets_at": "2027-01-15T10:00:00Z"}}"#
            } else {
                "{}"
            };
            (200, body.to_string())
        });
        // SAFETY: our sink; the body is valid for its length.
        unsafe { au_http_respond(sink, status, body.as_ptr(), body.len()) };
    }

    fn read_with(host: &mut Host, request: &str, http: bool) -> Value {
        let req = CString::new(request).unwrap();
        let h = AuHost {
            size: size_of::<AuHost>() as u32,
            ctx: (host as *mut Host).cast(),
            credential: Some(host_credential),
            http: if http { Some(host_http) } else { None },
        };
        // SAFETY: valid request and host for the call.
        take(unsafe { au_claude_read(req.as_ptr(), &h) })
    }

    #[test]
    fn a_read_goes_through_the_hosts_transport_with_the_token_only_in_bearer() {
        let mut host = Host::default();
        let v = read_with(&mut host, r#"{"now": 1800000000, "timeoutSecs": 12}"#, true);
        assert_eq!(v["outcome"], "ok");
        assert_eq!(v["usage"]["fiveHour"], 41.0);
        assert_eq!(host.seen.len(), 1);
        let (url, headers, bearer, timeout, max_body) = &host.seen[0];
        assert!(
            url.starts_with("https://") && url.ends_with("/usage"),
            "{url}"
        );
        assert_eq!(bearer.as_deref(), Some("sk-sample-token-not-real"));
        assert_eq!(*timeout, 12.0);
        assert_eq!(*max_body, 1 << 20);
        // names and values alternate, and the token is in none of them
        assert_eq!(headers.len() % 2, 0);
        assert!(headers.iter().any(|h| h.eq_ignore_ascii_case("user-agent")));
        assert!(headers.iter().all(|h| !h.contains("sk-sample")));
        assert!(!v.to_string().contains("sk-sample"));
    }

    #[test]
    fn the_hosts_failures_are_the_reads_failures() {
        for (kind, words, outcome) in [
            (0, None, "offline"),
            (1, Some("whatever"), "network"),
            (2, Some("tls problem"), "network"),
            (2, None, "network"),
        ] {
            let mut host = Host {
                fail: Some((kind, words)),
                ..Host::default()
            };
            let v = read_with(&mut host, r#"{"now": 1800000000}"#, true);
            assert_eq!(v["outcome"], outcome, "{kind} {words:?}");
            if kind == 1 {
                assert_eq!(v["failure"]["message"], "timed out");
            }
            if (kind, words) == (2, Some("tls problem")) {
                assert_eq!(v["failure"]["message"], "tls problem");
            }
        }
    }

    #[test]
    fn a_host_that_does_not_answer_or_answers_oddly_is_a_network_failure() {
        let mut host = Host {
            silent: true,
            ..Host::default()
        };
        let v = read_with(&mut host, r#"{"now": 1800000000}"#, true);
        assert_eq!(v["outcome"], "network");
        for status in [0, 99, 600, -1] {
            let mut host = Host {
                answer: Some((status, "{}".into())),
                ..Host::default()
            };
            let v = read_with(&mut host, r#"{"now": 1800000000}"#, true);
            assert_eq!(v["outcome"], "network", "status {status}");
        }
        // an HTTP status is an answer
        let mut host = Host {
            answer: Some((429, "{}".into())),
            ..Host::default()
        };
        assert_eq!(
            read_with(&mut host, r#"{"now": 1800000000}"#, true)["outcome"],
            "busy"
        );
    }

    #[cfg(not(feature = "http"))]
    #[test]
    fn without_a_transport_of_the_hosts_and_without_the_feature_the_call_says_so() {
        let mut host = Host::default();
        let v = read_with(&mut host, r#"{"now": 1800000000}"#, false);
        assert_eq!(v["kind"], "noTransport");
        assert!(host.seen.is_empty());
        let req = CString::new(r#"{"now": 1800000000}"#).unwrap();
        // SAFETY: valid request; NULL host.
        let v = take(unsafe { au_claude_read(req.as_ptr(), std::ptr::null()) });
        assert_eq!(v["kind"], "noTransport");
        // but a bad request is still a bad request
        let req = CString::new("{}").unwrap();
        // SAFETY: as above.
        let v = take(unsafe { au_claude_read(req.as_ptr(), std::ptr::null()) });
        assert_eq!(v["kind"], "badInput");
    }

    #[cfg(not(feature = "http"))]
    #[test]
    fn a_host_struct_from_an_older_header_has_only_the_fields_it_says() {
        // a host built before `http` existed: `size` ends after `credential`
        let mut host = Host::default();
        let req = CString::new(r#"{"now": 1800000000}"#).unwrap();
        let h = AuHost {
            size: (offset_of!(AuHost, credential) + size_of::<AuCredentialCb>()) as u32,
            ctx: (&mut host as *mut Host).cast(),
            credential: Some(host_credential),
            http: Some(host_http),
        };
        // SAFETY: valid request and host.
        let v = take(unsafe { au_claude_read(req.as_ptr(), &h) });
        assert!(host.seen.is_empty(), "the field past `size` was used");
        assert_eq!(v["kind"], "noTransport");
    }

    #[test]
    fn the_body_is_cut_at_max_body_and_a_second_answer_is_ignored() {
        let mut sink = AuHttpSink {
            answer: None,
            max_body: 4,
        };
        let body = b"0123456789";
        // SAFETY: a sink of ours and a valid body.
        unsafe {
            au_http_respond(&mut sink, 200, body.as_ptr(), body.len());
            au_http_respond(&mut sink, 500, body.as_ptr(), 1);
            au_http_fail(&mut sink, 0, std::ptr::null());
        }
        let got = sink.answer.unwrap().unwrap();
        assert_eq!(got.status, 200);
        assert_eq!(got.body, b"0123");
        // NULL sinks and NULL bodies are harmless
        // SAFETY: NULL is allowed.
        unsafe {
            au_http_respond(std::ptr::null_mut(), 200, std::ptr::null(), 5);
            au_http_fail(std::ptr::null_mut(), 0, std::ptr::null());
        }
    }
}
