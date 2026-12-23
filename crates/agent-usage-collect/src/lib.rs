//! # agent-usage-collect
//!
//! The machine side of `agent-usage`: everything that touches the network, a process or a
//! file, so that `agent-usage-model` never has to. A host (cl_audit's Swift app through the C
//! ABI, a test, another Rust program) decides what may be touched by what it hands in.
//!
//! - [`Credentials`]: the host supplies the token. **These crates never read a credential
//!   themselves** (no Keychain, no `security` tool, no sign-in file), never log or store one.
//! - [`ClaudeClient`] over a [`Transport`]: the usage and profile requests, outcomes classified
//!   as cl_audit's reader classifies them. The default transport (feature `http`) is `ureq`
//!   over rustls with the `ring` provider.
//! - [`cli`]: the fallback, the short ask of the installed `claude` over stream-json.
//! - [`cache`]: a secret-free, atomically written file per seat or profile with an OS file
//!   lock, so several local processes refresh once.
//! - [`Driver`]: runs the model's reader state machine: events in, the I/O actions performed
//!   here, the rest handed back to the host.
//!
//! The v2 exchange (`contract/v2/`) is beside those and shares nothing with them but the lock
//! and the ask of `claude`:
//!
//! - [`reader_v2`]: `peek` (files only), `observe` (publish what the caller measured) and
//!   `refresh` (ask one source once among all of this user's programs);
//! - [`store_v2`]: the record files, each written only by its owner;
//! - [`paths`]: the home, the lock folder and the machine as the system knows them, whatever the
//!   environment says;
//! - [`providers`]: Claude, and by feature Codex and Antigravity. None needs a token;
//! - [`wire_v2`]: the same as JSON calls.
//!
//! Dependencies: `agent-usage-model`, `serde_json`, `libc`, and (feature `http`) `ureq`.

#![deny(unsafe_code)]

pub mod cache;
pub mod cli;
pub mod client;
pub mod clock;
pub mod credentials;
pub mod driver;
pub mod environment;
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
pub mod secret;
/// SHA-256, now the model's (`agent_usage_model::sha256`); this name stays for v0.1 callers.
pub use agent_usage_model::sha256;
pub mod store_v2;
pub mod transport;
pub mod wire;
pub mod wire_v2;

pub use cache::Cache;
pub use client::{ClaudeClient, ClientConfig, Profile};
pub use clock::{Clock, FixedClock, SystemClock};
pub use credentials::{Credentials, SignIn, TokenSignIn};
pub use driver::{CacheLink, Driver, DriverConfig};
pub use process::groups::{stop_with_signals, stopped_by};
pub use secret::Secret;
pub use transport::{HttpRequest, HttpResponse, Transport, TransportError};
