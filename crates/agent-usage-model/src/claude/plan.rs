//! What the profile reply says about the account's plan, and what a plan's size is.
//!
//! Port of cl_audit's `PlanFacts` (the `/api/oauth/profile` reply) and the plan half of
//! `Capacity` (the weekly multiple of Pro, team seats, whether a plan is shown).
//!
//! "No plan" is a profile reply that was read whose account has neither Max nor Pro and whose
//! organisation type is a free one. A missing field is "not known", never "no plan" by itself.

use crate::json::{self, Obj};
use crate::time::{parse_date, Epoch};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Whether the account has a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlanVerdict {
    /// Max or Pro on the account, or a paid organisation type.
    Paid,
    /// Neither Max nor Pro, and the organisation's type is said to be a free one.
    None,
    /// The reply does not settle it.
    Unclear,
}

impl PlanVerdict {
    /// The contract's word.
    pub fn as_str(self) -> &'static str {
        match self {
            PlanVerdict::Paid => "paid",
            PlanVerdict::None => "none",
            PlanVerdict::Unclear => "unclear",
        }
    }
}

/// The plan facts of a profile reply. Read defensively: a field may be missing, of another
/// type, or new.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanFacts {
    /// `organization.organization_type` (`claude_max`, `claude_pro`, `claude_team`, ...).
    pub org_type: Option<String>,
    /// `organization.rate_limit_tier` (`default_claude_max_20x`, ...).
    pub tier: Option<String>,
    /// `organization.billing_type` (`stripe_subscription`, `none`, ...).
    pub billing: Option<String>,
    /// `organization.subscription_status`.
    pub status: Option<String>,
    /// `organization.subscription_created_at`, when it reads as a date.
    pub subscription_created_at: Option<Epoch>,
    /// `account.has_claude_max` / `has_claude_pro`; `None`: the reply does not say.
    pub has_max: Option<bool>,
    pub has_pro: Option<bool>,
}

/// Organisation types that are no plan: empty, `free...`, `none`. Every other type is a paid
/// one (claude_max, claude_pro, claude_team, claude_enterprise and any a later Claude adds).
pub fn is_free_type(t: Option<&str>) -> bool {
    let t = json::trim_blanks(t.unwrap_or("")).to_lowercase();
    t.is_empty() || t.contains("free") || t == "none"
}

impl PlanFacts {
    /// The organisation's type is a paid plan's.
    pub fn paid_type(&self) -> bool {
        !is_free_type(self.org_type.as_deref())
    }

    /// Paid, no plan, or not clear.
    pub fn verdict(&self) -> PlanVerdict {
        if self.has_max == Some(true) || self.has_pro == Some(true) || self.paid_type() {
            return PlanVerdict::Paid;
        }
        // "No plan" needs the reply to SAY the organisation is a free one (a missing type is
        // never free) and at least one flag to say false (a reply with no flags settles nothing).
        let flags_say_no = self.has_max == Some(false) || self.has_pro == Some(false);
        if flags_say_no && self.org_type.is_some() && is_free_type(self.org_type.as_deref()) {
            PlanVerdict::None
        } else {
            PlanVerdict::Unclear
        }
    }

    /// The facts out of a profile reply; `None` when it is not a JSON object.
    pub fn parse(reply: &Value) -> Option<PlanFacts> {
        let r = reply.as_object()?;
        let empty = Obj::new();
        let account = json::obj(r.get("account")).unwrap_or(&empty);
        let org = json::obj(r.get("organization")).unwrap_or(&empty);
        let word = |v: Option<&Value>| {
            json::string(v)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Some(PlanFacts {
            org_type: word(org.get("organization_type")),
            tier: word(org.get("rate_limit_tier")),
            billing: word(org.get("billing_type")),
            status: word(org.get("subscription_status")),
            subscription_created_at: parse_date(org.get("subscription_created_at")),
            has_max: json::flag(account.get("has_claude_max")),
            has_pro: json::flag(account.get("has_claude_pro")),
        })
    }
}

/// The member names of a profile reply's `account` and `organization` objects, each sorted
/// (byte order of the UTF-8 names, which is code point order). Names only, never values: for a
/// log line that says what shape the reply had. A member that is not an object, or is missing,
/// has no names; `None` when the reply is not a JSON object.
pub fn reply_key_names(reply: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let r = reply.as_object()?;
    let names = |v: Option<&Value>| {
        let mut k: Vec<String> = json::obj(v)
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        k.sort();
        k
    };
    Some((names(r.get("account")), names(r.get("organization"))))
}

/// What a plan record says about its size: name, kind and usage tiers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanSize {
    /// "Ultra".
    pub name: Option<String>,
    /// "claude_max", "claude_team".
    pub organization_type: Option<String>,
    /// "default_claude_max_20x".
    pub organization_tier: Option<String>,
    /// A team seat's own tier ("default_claude_max_5x"): wins over the organisation's.
    pub user_tier: Option<String>,
}

fn clean(s: &Option<String>) -> Option<&str> {
    let t = json::trim_blanks(s.as_deref()?);
    (!t.is_empty()).then_some(t)
}

/// The `<n>` of a tier's last `_<n>x` ("default_claude_max_20x" is 20), or `None`. This is the
/// tier's name, not a size.
pub fn tier_number(tier: &str) -> Option<u32> {
    let last = tier.split('_').filter(|p| !p.is_empty()).last()?;
    let digits = last.strip_suffix('x')?;
    let n: u32 = digits.parse().ok()?;
    (n > 0 && n <= 1000).then_some(n)
}

/// What a tier's number means in weekly usage, as a multiple of Pro's week: `_20x` is 10 (the
/// plan once called Max 20x is now Ultra, 10x Pro's usage), `_5x` is 5; any other number is not
/// known, never guessed.
pub fn weekly_multiple_of_tier(n: u32) -> Option<f64> {
    match n {
        20 => Some(10.0),
        5 => Some(5.0),
        _ => None,
    }
}

impl PlanSize {
    fn kind(&self) -> String {
        clean(&self.organization_type)
            .map(str::to_lowercase)
            .unwrap_or_default()
    }

    /// Paid by an organisation, so no renewal of its own (a team or an enterprise one).
    pub fn is_team(&self) -> bool {
        let t = self.kind();
        t.contains("team") || t.contains("enterprise")
    }

    /// The weekly multiple of Pro's week (Ultra 10, Max 5, Pro 1), or `None` when it is not
    /// known. The seat's own tier, when it has one, decides alone; otherwise the organisation's.
    /// A tier with no `_<n>x` says nothing. Last, a Pro plan (by name or organisation type) is 1.
    pub fn weekly_multiple(&self) -> Option<f64> {
        if let Some(t) = clean(&self.user_tier).or_else(|| clean(&self.organization_tier)) {
            if let Some(n) = tier_number(&t.to_lowercase()) {
                return weekly_multiple_of_tier(n);
            }
        }
        let pro = clean(&self.name).map(str::to_lowercase).as_deref() == Some("pro")
            || self.kind() == "claude_pro";
        pro.then_some(1.0)
    }

    /// The record still shows a paid plan: a usage tier ends in `_<n>x` (even one that cannot be
    /// sized), or the plan is Pro, or the organisation's type is a paid one. A free-type record,
    /// or one with a name only, shows none.
    pub fn is_shown(&self) -> bool {
        let tiered = [clean(&self.user_tier), clean(&self.organization_tier)]
            .into_iter()
            .flatten()
            .any(|t| tier_number(&t.to_lowercase()).is_some());
        let t = self.kind();
        tiered
            || self.weekly_multiple().is_some()
            || ["max", "pro", "team", "enterprise"]
                .iter()
                .any(|w| t.contains(w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers() {
        assert_eq!(tier_number("default_claude_max_20x"), Some(20));
        assert_eq!(tier_number("default_raven"), None);
        assert_eq!(tier_number("x"), None);
        assert_eq!(weekly_multiple_of_tier(20), Some(10.0));
        assert_eq!(weekly_multiple_of_tier(7), None);
    }
}
