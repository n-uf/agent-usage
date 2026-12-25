//! Everything that is Claude's own: how its replies are written and read, what its profile
//! reply says about a plan, its status page, and the reader that goes through its sign-in,
//! its usage endpoint and the `claude` program.
//!
//! The rest of the crate (the model, identity, limits, pace, the headline and the status
//! record) is not about one provider. Another provider's rules go in a module of their own
//! beside this one, over the same model.

pub mod oauth_account;
mod oauth_scan;
pub mod plan;
pub mod reader;
pub mod status;
pub mod usage;
