//! Who an account is, and how two are compared: the one seat rule.
//!
//! Port of ProfileCore's `Identity` plus cl_audit's seat key and the capacity view's grouping
//! (a seat is counted once however many profiles share it).

use crate::model::Seat;
use std::collections::BTreeMap;

/// An account and organisation as one source knows them. Two identities are the same account
/// by their ids when both have one, else by address and organisation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountIdentity {
    pub account: Option<String>,
    pub email: Option<String>,
    pub organization: Option<String>,
    /// The organisation's name, where a source names it (a running claude names its
    /// organisation by name only).
    pub organization_name: Option<String>,
}

/// How two accounts compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeatMatch {
    /// The same account in the same organisation (or none named on either side).
    Seat,
    /// The same account, but an organisation only one side names: maybe another seat on it.
    SeatNotKnown,
    /// Another account, or another seat of it.
    Different,
}

impl SeatMatch {
    /// The contract's word.
    pub fn as_str(self) -> &'static str {
        match self {
            SeatMatch::Seat => "seat",
            SeatMatch::SeatNotKnown => "seatNotKnown",
            SeatMatch::Different => "different",
        }
    }
}

/// An id as it is compared and used as a key: lower case.
pub fn normal(id: &str) -> String {
    id.to_lowercase()
}

/// The same account id (both there), whatever the case.
pub fn same_account_id(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => normal(a) == normal(b),
        _ => false,
    }
}

/// The same organisation: none recorded and an empty one are the same.
pub fn same_organization(a: Option<&str>, b: Option<&str>) -> bool {
    normal(a.unwrap_or("")) == normal(b.unwrap_or(""))
}

/// A Claude seat as a key: `<account>/<organisation>`, lower case, `""` for no organisation.
/// For a seat of any provider use [`Seat::key`], which puts the provider's word in front of any
/// provider but Claude.
pub fn seat_key(account: &str, organization: Option<&str>) -> String {
    format!("{}/{}", normal(account), normal(organization.unwrap_or("")))
}

/// A value as it is compared: trimmed, and an empty one is none.
fn named(s: &Option<String>) -> Option<&str> {
    let t = s.as_deref()?.trim();
    (!t.is_empty()).then_some(t)
}

impl AccountIdentity {
    /// A seat's identity. An empty account id is none.
    pub fn of_seat(s: &Seat) -> AccountIdentity {
        AccountIdentity {
            account: (!s.account.is_empty()).then(|| s.account.clone()),
            email: s.email.clone(),
            organization: s.organization.clone(),
            organization_name: None,
        }
    }

    /// An account known by its address only.
    pub fn address(email: Option<&str>) -> AccountIdentity {
        AccountIdentity {
            email: email.map(str::to_string),
            ..AccountIdentity::default()
        }
    }

    /// The one seat comparison. First the account: by the ids when both have one (case does not
    /// count; never the address then), else by the address (case does not count; both must have
    /// one). Then the organisation: by its id when both have one, else by its name when both
    /// have one; none on either side is the same. An organisation only one side names does not
    /// tell the seats apart: `SeatNotKnown`.
    pub fn compare(&self, o: &AccountIdentity) -> SeatMatch {
        if let (Some(a), Some(b)) = (&self.account, &o.account) {
            let a = named(&self.account).unwrap_or(a);
            let b = named(&o.account).unwrap_or(b);
            if normal(a) != normal(b) {
                return SeatMatch::Different;
            }
        } else {
            let mine = named(&self.email).map(str::to_lowercase);
            let theirs = named(&o.email).map(str::to_lowercase);
            match (mine, theirs) {
                (Some(e), Some(f)) if e == f => {}
                _ => return SeatMatch::Different,
            }
        }
        let (x, y) = (named(&self.organization), named(&o.organization));
        if let (Some(x), Some(y)) = (x, y) {
            return if normal(x) == normal(y) {
                SeatMatch::Seat
            } else {
                SeatMatch::Different
            };
        }
        let (m, n) = (named(&self.organization_name), named(&o.organization_name));
        if let (Some(m), Some(n)) = (m, n) {
            return if m.to_lowercase() == n.to_lowercase() {
                SeatMatch::Seat
            } else {
                SeatMatch::Different
            };
        }
        if x.is_none() && m.is_none() && y.is_none() && n.is_none() {
            SeatMatch::Seat
        } else {
            SeatMatch::SeatNotKnown
        }
    }

    /// The same seat: `compare` says `Seat`.
    pub fn matches(&self, o: &AccountIdentity) -> bool {
        self.compare(o) == SeatMatch::Seat
    }

    /// Known by its address only: no account id, no organisation by id or name.
    pub fn address_only(&self) -> bool {
        self.account.as_deref().unwrap_or("").is_empty()
            && self.organization.as_deref().unwrap_or("").is_empty()
            && self
                .organization_name
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
    }

    /// The one owner rule, for every "is this the same account / whose account is it" check:
    /// `compare` says `Seat`, except that one side known by its address only is matched by the
    /// address.
    pub fn same_account(&self, o: &AccountIdentity) -> bool {
        if !(self.address_only() || o.address_only()) {
            return self.matches(o);
        }
        match &self.email {
            Some(e) if !e.is_empty() => {
                Some(e.to_lowercase()) == o.email.as_ref().map(|x| x.to_lowercase())
            }
            _ => false,
        }
    }
}

impl Seat {
    /// The same account by the one owner rule, of the same provider: an account id of one
    /// provider never names another provider's account.
    pub fn same_account(&self, o: &Seat) -> bool {
        self.provider == o.provider
            && AccountIdentity::of_seat(self).same_account(&AccountIdentity::of_seat(o))
    }
}

// -- grouping profiles by seat -----------------------------------------------------------------

/// One profile as the capacity view takes it: its id and the seat it is signed in to.
#[derive(Clone, Debug)]
pub struct ProfileSeat {
    pub id: String,
    pub name: String,
    pub seat: Option<Seat>,
}

/// An account (seat) and the profiles on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatGroup {
    pub key: String,
    pub profiles: Vec<String>,
}

fn group_key(seat: Option<&Seat>, profile: &str) -> String {
    match seat {
        Some(s) if !s.account.is_empty() => s.key(),
        _ => format!("profile/{profile}"),
    }
}

/// One group per account, in the order its first profile comes. A seat is counted once however
/// many profiles share it. A profile that records no organisation joins the one group that has
/// its account id when there is exactly one such group; two groups with that account id leave
/// it on its own. A profile with no account is its own.
pub fn group_by_seat(profiles: &[ProfileSeat]) -> Vec<SeatGroup> {
    // the groups that name an organisation, by provider and account id
    let account_of = |s: &Seat| format!("{}:{}", s.provider.as_str(), normal(&s.account));
    let mut with_org: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in profiles {
        if let Some(s) = &p.seat {
            if !s.account.is_empty() && !s.organization.as_deref().unwrap_or("").is_empty() {
                let keys = with_org.entry(account_of(s)).or_default();
                let k = group_key(Some(s), &p.id);
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
    }
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in profiles {
        let mut k = group_key(p.seat.as_ref(), &p.id);
        if let Some(s) = &p.seat {
            if !s.account.is_empty() && s.organization.as_deref().unwrap_or("").is_empty() {
                if let Some(only) = with_org.get(&account_of(s)) {
                    if only.len() == 1 {
                        k = only[0].clone();
                    }
                }
            }
        }
        if !groups.contains_key(&k) {
            order.push(k.clone());
        }
        groups.entry(k).or_default().push(p.id.clone());
    }
    order
        .into_iter()
        .map(|k| {
            let profiles = groups.remove(&k).unwrap_or_default();
            SeatGroup { key: k, profiles }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, account: Option<&str>, org: Option<&str>) -> ProfileSeat {
        ProfileSeat {
            id: id.into(),
            name: id.into(),
            seat: account.map(|a| Seat::claude(a, org.map(str::to_string), None)),
        }
    }

    #[test]
    fn no_org_joins_only_seat() {
        let g = group_by_seat(&[p("p3", Some("a"), None), p("p1", Some("a"), Some("o"))]);
        assert_eq!(
            g,
            vec![SeatGroup {
                key: "a/o".into(),
                profiles: vec!["p3".into(), "p1".into()]
            }]
        );
    }

    #[test]
    fn two_seats_leave_it_alone() {
        let g = group_by_seat(&[
            p("p1", Some("a"), Some("o1")),
            p("p2", Some("a"), Some("o2")),
            p("p3", Some("a"), None),
        ]);
        assert_eq!(g.len(), 3);
    }

    #[test]
    fn key_is_lower_case() {
        assert_eq!(seat_key("ACCT", Some("ORG")), "acct/org");
        assert_eq!(seat_key("acct", None), "acct/");
    }

    #[test]
    fn a_seat_is_the_same_account_by_provider_and_owner_rule() {
        let seat = |a: &str, o: Option<&str>, e: Option<&str>| {
            Seat::claude(a, o.map(str::to_string), e.map(str::to_string))
        };
        // the same provider: the owner rule decides, case-insensitively on ids
        assert!(seat("acct-1", Some("org-1"), None).same_account(&seat(
            "ACCT-1",
            Some("ORG-1"),
            None
        )));
        assert!(!seat("acct-1", Some("org-1"), None).same_account(&seat(
            "acct-2",
            Some("org-1"),
            None
        )));
        assert!(!seat("acct-1", Some("org-1"), None).same_account(&seat(
            "acct-1",
            Some("org-2"),
            None
        )));
        // one side known by its address only: matched by the address
        assert!(seat("", None, Some("ann@example.com")).same_account(&seat(
            "acct-1",
            Some("org-1"),
            Some("Ann@Example.com")
        )));
        assert!(!seat("", None, None).same_account(&seat("acct-1", Some("org-1"), None)));
        // the provider is compared first. Only Claude exists today, so a seat of another
        // provider cannot be built yet: what can be pinned is that the rule begins with the
        // provider and that the keys it is meant to agree with do carry it.
        let a = seat("acct-1", Some("org-1"), None);
        assert_eq!(a.provider, crate::model::Provider::Claude);
        assert!(a.same_account(&a.clone()));
        assert_ne!(
            crate::model::provider_key("codex", "acct-1", Some("org-1")),
            a.key()
        );
    }
}
