//! # agent-usage-collect
//!
//! The machine side of `agent-usage`: everything that touches the network, a process or a
//! file, so that `agent-usage-model` never has to. A host (cl_audit's Swift app through the C
//! ABI, a test, another Rust program) decides what may be touched by what it hands in.
//!
//! The v2 exchange (`contract/v2/`) is always there and needs no token:
//!
//! - [`reader_v2`]: `peek` (files only), `observe` (publish what the caller measured) and
//!   `refresh` (ask one source once among all of this user's programs);
//! - [`store_v2`]: the record files, each written only by its owner;
//! - [`paths`]: the home, the lock folder and the machine as the system knows them, whatever the
//!   environment says;
//! - [`providers`]: Claude, and by feature Codex and Antigravity. None needs a token;
//! - [`cli`]: the short ask of the installed `claude` over stream-json, behind the Claude
//!   provider;
//! - [`wire_v2`]: the same as JSON calls.
//!
//! **The feature `direct-read`** adds everything that handles a token or a request of ours. A
//! build without it does not compile these modules at all, so a program that links such a build
//! cannot read with a token, whatever it calls:
//!
//! - `Credentials`: the host supplies the token. **These crates never read a credential
//!   themselves** (no Keychain, no `security` tool, no sign-in file), never log or store one.
//! - `ClaudeClient` over a `Transport`: the usage and profile requests, outcomes classified
//!   as cl_audit's reader classifies them. The default transport (feature `http`) is `ureq`
//!   over rustls with the `ring` provider.
//! - `cache` (and `file`, its format): a secret-free, atomically written file per seat or profile
//!   with an OS file lock, so several local processes refresh once.
//! - `Driver`: runs the model's reader state machine: events in, the I/O actions performed
//!   here, the rest handed back to the host.
//!
//! Dependencies: `agent-usage-model`, `serde_json`, `libc`, and (feature `http`) `ureq`.

#![deny(unsafe_code)]

#[cfg(feature = "direct-read")]
pub mod cache;
pub mod cli;
#[cfg(feature = "direct-read")]
pub mod client;
pub mod clock;
#[cfg(feature = "direct-read")]
pub mod credentials;
#[cfg(feature = "direct-read")]
pub mod driver;
pub mod environment;
#[cfg(feature = "direct-read")]
pub mod file;
#[cfg(feature = "http")]
pub mod http;
pub mod locate;
pub mod lock;
pub mod paths;
mod process;
pub mod providers;
pub mod reader_v2;
pub mod run;
#[cfg(feature = "direct-read")]
pub mod secret;
/// SHA-256, now the model's (`agent_usage_model::sha256`); this name stays for v0.1 callers.
pub use agent_usage_model::sha256;
pub mod store_v2;
#[cfg(feature = "direct-read")]
pub mod transport;
pub mod wire;
pub mod wire_v2;

#[cfg(feature = "direct-read")]
pub use cache::Cache;
#[cfg(feature = "direct-read")]
pub use client::{ClaudeClient, ClientConfig, Profile};
pub use clock::{Clock, FixedClock, SystemClock};
#[cfg(feature = "direct-read")]
pub use credentials::{Credentials, SignIn, TokenSignIn};
#[cfg(feature = "direct-read")]
pub use driver::{CacheLink, Driver, DriverConfig};
pub use process::groups::{stop_with_signals, stopped_by};
#[cfg(feature = "direct-read")]
pub use secret::Secret;
#[cfg(feature = "direct-read")]
pub use transport::{HttpRequest, HttpResponse, Transport, TransportError};
