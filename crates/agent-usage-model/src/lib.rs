//! # agent-usage-model
//!
//! The pure model of an AI agent's subscription usage limits: what the limits are, how replies
//! are read, whose numbers they are, when numbers are old or full, when a reader tries again.
//!
//! **This crate never does I/O.** No file, network, process, clock or environment access: time
//! comes in as input (seconds since 1970, `f64`), data comes in as JSON values, and results go
//! out as values. It builds for native targets and for `wasm32-unknown-unknown`.
//!
//! Three ways in:
//!
//! - the typed modules over the domain types of [`model`]: [`limits`], [`pace`], [`identity`],
//!   [`headline`] and [`record`] are about any provider; [`claude`] holds what is Claude's
//!   (its replies, plan facts, status page, and the reader);
//! - [`host::eval`], one JSON dispatcher for a program that reads limits: the caller's clock
//!   and source are required, and a reader is a handle whose state is a JSON snapshot;
//! - [`contract::eval`], the 22 operations of cl_audit's language-neutral contract, with the
//!   contract's fixed defaults. The 181 cases (`contract/cases/*.json`, run by
//!   `tests/contract.rs`) drive this one.
//!
//! The rules are cl_audit's, ported at parity with its contract.
//!
//! Beside those, [`v2`] is the exchange contract of `contract/v2/`: readings that independent
//! writers keep in files of their own, and the one selection rule that every reader of them
//! applies. `subscriptions` (a feature of that name, off by default) resolves what was purchased
//! and until when, apart from any measurement.

pub mod claude;
pub mod contract;
pub mod decimal;
mod error;
pub mod headline;
pub mod host;
pub mod identity;
pub(crate) mod json;
pub mod limits;
pub mod model;
mod ops;
pub mod pace;
pub mod record;
pub mod sha256;
#[cfg(feature = "subscriptions")]
pub mod subscriptions;
pub mod time;
pub mod v2;

pub use error::Error;
pub use model::{Credits, Provider, QuotaWindow, ScopedLimit, Seat, Source, Usage, WindowState};
