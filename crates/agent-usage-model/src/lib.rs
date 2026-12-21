//! # agent-usage-model
//!
//! The pure model of an AI agent's subscription usage limits: what the limits are, how replies
//! are read, whose numbers they are, when numbers are old or full, when a reader tries again.
//!
//! **This crate never does I/O.** No file, network, process, clock or environment access: time
//! comes in as input (seconds since 1970, `f64`), data comes in as JSON values, and results go
//! out as values. It builds for native targets and for `wasm32-unknown-unknown`.
//!
//! Two ways in:
//!
//! - the typed modules ([`usage`], [`plan`], [`identity`], [`limits`], [`pace`], [`record`],
//!   [`headline`], [`reader`], [`status`]) over the domain types of [`model`];
//! - [`eval`], one dispatcher `eval(op, json) -> json` with the contract's operation names
//!   and output shapes. It is a thin layer over the typed modules and is the boundary the C
//!   ABI and WASM builds expose.
//!
//! The rules are cl_audit's, ported at parity with its language-neutral contract cases
//! (`contract/cases/*.json`, run by `tests/contract.rs`).

pub mod decimal;
mod eval;
pub mod headline;
pub mod identity;
pub mod json;
pub mod limits;
pub mod model;
pub mod pace;
pub mod plan;
pub mod reader;
pub mod record;
pub mod status;
pub mod time;
pub mod usage;

pub use eval::{eval, Error, OPS};
pub use model::{Credits, Provider, QuotaWindow, ScopedLimit, Seat, Usage, WindowState};
