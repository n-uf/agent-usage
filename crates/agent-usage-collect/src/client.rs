//! The Claude client: the two requests cl_audit's reader makes, and what their answers mean.
//!
//! Port of `UsageReader.request` / `finish` / `profileSeam` (Reader.swift). `GET /api/oauth/usage`
//! and `GET /api/oauth/profile` with `Authorization: Bearer <token>`, `anthropic-beta:
//! oauth-2025-04-20`, a User-Agent, 20 seconds. The answer is classified exactly as the Swift
//! reader does, into the model's [`Failure`] words, and the body is read by the model's
//! parsers; this module holds no rule of its own.
//!
//! | answer | class |
//! | --- | --- |
//! | 200 with a usage body | `Ok(Usage)` |
//! | 200 with anything else | `Failure::UnexpectedReply` |
//! | 401, 403 | `Failure::SignInRejected` |
//! | 429 | `Failure::RateLimited` |
//! | any other status | `Failure::Http(code)` |
//! | no connection | `Failure::Network("offline")` |
//! | any other network failure | `Failure::Network(<short words>)` |

use crate::clock::{Clock, SystemClock};
use crate::secret::Secret;
use crate::transport::{HttpRequest, Transport, TransportError};
use agent_usage_model::claude::plan::PlanFacts;
use agent_usage_model::claude::reader::{Failure, OFFLINE};
use agent_usage_model::claude::usage;
use agent_usage_model::{Source, Usage};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// The usage endpoint.
pub const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// The profile endpoint.
pub const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// The beta header the OAuth endpoints need.
pub const BETA: &str = "oauth-2025-04-20";

/// How the client talks.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// Sent as `User-Agent` (cl_audit sends `usage-dock/0.1`).
    pub user_agent: String,
    /// Each request's time limit (cl_audit: 20 s).
    pub timeout: Duration,
    /// How the numbers name their source (the model's `Source::Endpoint`, the word "endpoint";
    /// a host's own word is `Source::Other`).
    pub endpoint_source: Source,
}

impl Default for ClientConfig {
    fn default() -> ClientConfig {
        ClientConfig {
            user_agent: concat!("agent-usage/", env!("CARGO_PKG_VERSION")).to_string(),
            timeout: Duration::from_secs(20),
            endpoint_source: Source::Endpoint,
        }
    }
}

/// What the profile reply says, as the reader uses it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// The account's address.
    pub email: Option<String>,
    /// `account.uuid`.
    pub account_id: Option<String>,
    /// `organization.uuid`.
    pub organization_id: Option<String>,
    /// `organization.name`, trimmed, when not empty.
    pub organization_name: Option<String>,
    /// The plan facts.
    pub plan: Option<PlanFacts>,
}

/// The client: a transport and a clock.
pub struct ClaudeClient {
    transport: Box<dyn Transport>,
    clock: Arc<dyn Clock>,
    config: ClientConfig,
}

impl ClaudeClient {
    /// A client over `transport`, with the system clock.
    pub fn new(transport: Box<dyn Transport>, config: ClientConfig) -> ClaudeClient {
        ClaudeClient {
            transport,
            clock: Arc::new(SystemClock),
            config,
        }
    }

    /// The default transport (`ureq`), the default configuration.
    #[cfg(feature = "http")]
    pub fn with_default_transport() -> ClaudeClient {
        ClaudeClient::new(
            Box::new(crate::http::UreqTransport::new()),
            ClientConfig::default(),
        )
    }

    /// Replaces the clock (tests, hosts with their own).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> ClaudeClient {
        self.clock = clock;
        self
    }

    /// The configuration.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// The request for one endpoint, token included. Public so a host that sends it itself
    /// (its own URLSession) builds the same one.
    pub fn request(&self, url: &str, token: &Secret) -> HttpRequest {
        HttpRequest {
            url: url.to_string(),
            bearer: Some(token.duplicate()),
            headers: vec![
                ("anthropic-beta".into(), BETA.into()),
                ("Accept".into(), "application/json".into()),
                ("User-Agent".into(), self.config.user_agent.clone()),
            ],
            timeout: self.config.timeout,
        }
    }

    /// Asks the usage endpoint with `token`. `Ok` is a usage body read at the time the answer
    /// came; `Err` is the model's failure class.
    pub fn fetch_usage(&self, token: &Secret) -> Result<Usage, Failure> {
        let req = self.request(USAGE_URL, token);
        let resp = self.transport.get(&req).map_err(network)?;
        match resp.status {
            200 => {
                let now = self.clock.now();
                let body: Value =
                    serde_json::from_slice(&resp.body).map_err(|_| Failure::UnexpectedReply)?;
                usage::from_api(&body, now, self.config.endpoint_source.clone())
                    .ok_or(Failure::UnexpectedReply)
            }
            401 | 403 => Err(Failure::SignInRejected),
            429 => Err(Failure::RateLimited),
            code => Err(Failure::Http(i64::from(code))),
        }
    }

    /// Asks the profile endpoint with `token`. `None`: no answer, or not a 200 (cl_audit's
    /// `profileSeam` says only whether it was a 200). A 200 whose body names nothing is a
    /// `Profile` with every field `None`.
    pub fn look_up_profile(&self, token: &Secret) -> Option<Profile> {
        let req = self.request(PROFILE_URL, token);
        let resp = self.transport.get(&req).ok()?;
        if resp.status != 200 {
            return None;
        }
        let body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        Some(Profile {
            email: usage::email(&body),
            account_id: usage::account_id(&body),
            organization_id: usage::organization_id(&body),
            organization_name: organization_name(&body),
            plan: PlanFacts::parse(&body),
        })
    }
}

fn network(e: TransportError) -> Failure {
    match e {
        TransportError::Offline => Failure::Network(OFFLINE.to_string()),
        TransportError::Other(why) => Failure::Network(why),
    }
}

/// `organization.name` in the profile reply, trimmed; `None` when absent or empty
/// (cl_audit's `UsageReader.organizationName`).
pub fn organization_name(reply: &Value) -> Option<String> {
    let name = reply
        .get("organization")?
        .as_object()?
        .get("name")?
        .as_str()?;
    let t = name.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn organization_name_is_trimmed_and_never_empty() {
        assert_eq!(
            organization_name(&json!({"organization": {"name": "  Side Lab "}})),
            Some("Side Lab".into())
        );
        assert_eq!(
            organization_name(&json!({"organization": {"name": "  "}})),
            None
        );
        assert_eq!(organization_name(&json!({"organization": 3})), None);
        assert_eq!(organization_name(&json!([])), None);
    }
}
