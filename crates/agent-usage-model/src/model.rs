//! The domain model: whose limits, what they are, how much is used.
//!
//! Names are provider-agnostic where it costs nothing (`Provider`, `Seat`, `QuotaWindow`);
//! only Claude exists today. Percents and times are `Option`: *missing means unknown, never
//! zero*. Amounts of money are exact decimals ([`Decimal`]), never floats.

use crate::decimal::Decimal;
use crate::time::Epoch;

/// Whose usage limits these are. Only Claude for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Claude,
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
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Seat {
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
}

/// How one window of a plan stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq)]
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
#[derive(Clone, Debug, PartialEq)]
pub struct ScopedLimit {
    pub name: String,
    pub percent: Option<f64>,
    pub resets_at: Option<Epoch>,
}

/// Usage credits (extra spend past the plan's limits). Amounts are in whole currency units as
/// exact decimals; an amount that is not known is `None`, never zero.
#[derive(Clone, Debug, PartialEq)]
pub struct Credits {
    pub enabled: bool,
    pub used: Option<Decimal>,
    pub cap: Option<Decimal>,
    pub currency: Option<String>,
    /// Out of credits, or the monthly cap reached.
    pub out: bool,
    /// When the amount was last seen going up.
    pub spent_at: Option<Epoch>,
}

/// One reading of a seat's limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub five_hour: Option<f64>,
    pub five_hour_resets: Option<Epoch>,
    pub weekly: Option<f64>,
    pub weekly_resets: Option<Epoch>,
    /// When it was read.
    pub fetched_at: Epoch,
    /// Where the numbers came from, in the caller's words.
    pub source: String,
    pub scoped: Vec<ScopedLimit>,
    pub credits: Option<Credits>,
    /// The plan has no 5-hour limit at all (Ultra): only the week counts.
    pub no_five_hour: bool,
}

impl Usage {
    /// An empty reading.
    pub fn empty(fetched_at: Epoch, source: impl Into<String>) -> Usage {
        Usage {
            five_hour: None,
            five_hour_resets: None,
            weekly: None,
            weekly_resets: None,
            fetched_at,
            source: source.into(),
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
