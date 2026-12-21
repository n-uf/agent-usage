//! # agent-usage-model
//!
//! The pure model of an AI agent's subscription usage limits.
//!
//! **This crate never does I/O.** No file, network, process, clock or environment access: time
//! comes in as input, data comes in as JSON values, and results go out as values.

pub mod decimal;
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
