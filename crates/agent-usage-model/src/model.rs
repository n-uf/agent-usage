//! The domain model: whose limits, what they are, how much is used.
//!
//! Names are provider-agnostic where it costs nothing (`Provider`, `Seat`, `QuotaWindow`);
//! only Claude exists today. Percents and times are `Option`: *missing means unknown, never
//! zero*. Amounts of money are exact decimals ([`Decimal`]), never floats.

use crate::decimal::Decimal;
use crate::time::Epoch;
use serde::{Deserialize, Serialize};

/// Whose usage limits these are. Only Claude for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Claude,
}

/// Where a reading's numbers came from. The words are data (a record keeps them, a reader
/// compares them), so a source this crate has no name for is kept as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Source {
    /// The provider's usage endpoint, asked directly.
    Endpoint,
    /// The provider's own program asked for the numbers (for Claude: `claude`).
    ClaudeCode,
    /// The status line file the program writes.
    StatusLine,
    /// Any other word the host or a file used.
    Other(String),
}

impl Source {
    /// The source's word in files and in JSON.
    pub fn as_str(&self) -> &str {
        match self {
            Source::Endpoint => "endpoint",
            Source::ClaudeCode => "Claude Code",
            Source::StatusLine => "status line",
            Source::Other(w) => w,
        }
    }

    /// The source a word names; a word with no name here is `Other`.
    pub fn from_word(word: &str) -> Source {
        match word {
            "endpoint" => Source::Endpoint,
            "Claude Code" => Source::ClaudeCode,
            "status line" => Source::StatusLine,
            w => Source::Other(w.to_string()),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Source, D::Error> {
        Ok(Source::from_word(&String::deserialize(d)?))
    }
}

impl Provider {
    /// The provider's word in files and keys.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
        }
    }
}

/// An account in an organisation of one provider. Limits belong to a seat: a personal plan and
/// a Team plan on the same login are two seats.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Seat {
    /// In JSON, `claude` when not given.
    #[serde(default)]
    pub provider: Provider,
    /// The provider's account id.
    pub account: String,
    /// Its organisation id, when one is recorded.
    pub organization: Option<String>,
    /// Shown only; checks compare the ids.
    pub email: Option<String>,
}

impl Seat {
    /// A Claude seat.
    pub fn claude(
        account: impl Into<String>,
        organization: Option<String>,
        email: Option<String>,
    ) -> Seat {
        Seat {
            provider: Provider::Claude,
            account: account.into(),
            organization,
            email,
        }
    }

    /// The seat as a key, lower case: Claude's is `<account>/<organisation>` (`""` for no
    /// organisation), which is what the contract's keys are. Any other provider's key starts
    /// with its word and a colon (`codex:<account>/<organisation>`), so two providers whose
    /// account ids happen to be equal never share a key.
    pub fn key(&self) -> String {
        provider_key(
            self.provider.as_str(),
            &self.account,
            self.organization.as_deref(),
        )
    }
}

/// A seat key for a provider word. Claude's carries no prefix (the contract's `seat.key`).
pub(crate) fn provider_key(provider: &str, account: &str, organization: Option<&str>) -> String {
    let base = format!(
        "{}/{}",
        account.to_lowercase(),
        organization.unwrap_or("").to_lowercase()
    );
    if provider == Provider::Claude.as_str() {
        base
    } else {
        format!("{provider}:{base}")
    }
}

/// How one window of a plan stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    /// A window with a reading (the percent may still be unknown).
    Active,
    /// The plan has this window but nothing has been sent since the last reset: 0% used, no
    /// reset time (the 5-hour window before the first message).
    IdleUnstarted,
    /// The plan has no such window at all (Ultra has no 5-hour limit).
    NotApplicable,
}

/// One limit window as a reader may show it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub state: WindowState,
    /// Percent used; `None` is unknown, never 0.
    pub percent: Option<f64>,
    /// When the window resets; `None` is unknown.
    pub resets_at: Option<Epoch>,
}

impl QuotaWindow {
    /// A window from a percent and a reset time.
    pub fn of(percent: Option<f64>, resets_at: Option<Epoch>) -> QuotaWindow {
        let state = if percent == Some(0.0) && resets_at.is_none() {
            WindowState::IdleUnstarted
        } else {
            WindowState::Active
        };
        QuotaWindow {
            state,
            percent,
            resets_at,
        }
    }

    /// The window a plan does not have.
    pub fn not_applicable() -> QuotaWindow {
        QuotaWindow {
            state: WindowState::NotApplicable,
            percent: None,
            resets_at: None,
        }
    }
}

/// A model's own weekly limit (a share of the week for one model), beside the two windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScopedLimit {
    pub name: String,
    pub percent: Option<f64>,
    pub resets_at: Option<Epoch>,
}

/// Usage credits (extra spend past the plan's limits). Amounts are in whole currency units as
/// exact decimals; an amount that is not known is `None`, never zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Credits {
    pub enabled: bool,
    /// In JSON, exact text. An amount that is not one this crate can hold (too large, with an
    /// exponent, garbage) reads as unknown, `None`, and never refuses the event around it.
    #[serde(default, deserialize_with = "crate::decimal::lenient")]
    pub used: Option<Decimal>,
    /// As `used`.
    #[serde(default, deserialize_with = "crate::decimal::lenient")]
    pub cap: Option<Decimal>,
    pub currency: Option<String>,
    /// Out of credits, or the monthly cap reached.
    pub out: bool,
    /// When the amount was last seen going up.
    pub spent_at: Option<Epoch>,
}

/// One reading of a seat's limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Usage {
    pub five_hour: Option<f64>,
    pub five_hour_resets: Option<Epoch>,
    pub weekly: Option<f64>,
    pub weekly_resets: Option<Epoch>,
    /// When it was read.
    pub fetched_at: Epoch,
    /// Where the numbers came from.
    pub source: Source,
    #[serde(default)]
    pub scoped: Vec<ScopedLimit>,
    pub credits: Option<Credits>,
    /// The plan has no 5-hour limit at all (Ultra): only the week counts.
    #[serde(default)]
    pub no_five_hour: bool,
}

impl Usage {
    /// An empty reading.
    pub fn empty(fetched_at: Epoch, source: Source) -> Usage {
        Usage {
            five_hour: None,
            five_hour_resets: None,
            weekly: None,
            weekly_resets: None,
            fetched_at,
            source,
            scoped: Vec::new(),
            credits: None,
            no_five_hour: false,
        }
    }

    /// The 5-hour window: not applicable for a plan without one, idle when 0% with no reset.
    pub fn five_hour_window(&self) -> QuotaWindow {
        if self.no_five_hour {
            QuotaWindow::not_applicable()
        } else {
            QuotaWindow::of(self.five_hour, self.five_hour_resets)
        }
    }

    /// The weekly window (it is never idle: the week always runs).
    pub fn weekly_window(&self) -> QuotaWindow {
        QuotaWindow {
            state: WindowState::Active,
            percent: self.weekly,
            resets_at: self.weekly_resets,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_keys_are_the_contracts_and_others_carry_their_provider() {
        let s = Seat::claude("ACCT-1", Some("Org-1".into()), None);
        assert_eq!(s.key(), "acct-1/org-1");
        assert_eq!(Seat::claude("acct", None, None).key(), "acct/");
        // another provider's key never equals Claude's for the same ids
        assert_eq!(
            provider_key("codex", "ACCT-1", Some("Org-1")),
            "codex:acct-1/org-1"
        );
        assert_ne!(
            provider_key("codex", "acct-1", None),
            provider_key("claude", "acct-1", None)
        );
        assert_eq!(provider_key("claude", "acct-1", None), "acct-1/");
    }

    #[test]
    fn sources_keep_the_words_they_were_given() {
        for w in ["endpoint", "Claude Code", "status line", "my own cache", ""] {
            assert_eq!(Source::from_word(w).as_str(), w);
        }
        assert_eq!(Source::from_word("Claude Code"), Source::ClaudeCode);
        assert_eq!(Source::from_word("line"), Source::Other("line".to_string()));
        let json = serde_json::to_string(&Source::StatusLine).unwrap();
        assert_eq!(json, "\"status line\"");
        assert_eq!(
            serde_json::from_str::<Source>(&json).unwrap(),
            Source::StatusLine
        );
    }

    #[test]
    fn the_windows_say_idle_and_not_applicable() {
        let mut u = Usage::empty(0.0, Source::Endpoint);
        u.five_hour = Some(0.0);
        assert_eq!(u.five_hour_window().state, WindowState::IdleUnstarted);
        u.five_hour_resets = Some(10.0);
        assert_eq!(u.five_hour_window().state, WindowState::Active);
        u.no_five_hour = true;
        assert_eq!(u.five_hour_window().state, WindowState::NotApplicable);
        assert_eq!(u.weekly_window().state, WindowState::Active);
    }
}
