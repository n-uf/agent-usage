//! Whose limits: one opaque key per account and organization of a vendor.
//!
//! ```text
//! seat   <vendor>/s-<16 hex>       SHA-256("seat:v1\0" vendor "\0" account "\0" organization)
//! local  <vendor>/local-<16 hex>   SHA-256("local:v1\0" machine "\0" vendor "\0" product "\0" profile)
//! named  <vendor>/named-<slug>     a name the operator gave, never derived
//! ```
//!
//! The hex is the digest's first eight bytes. A key correlates readings. It does not authenticate
//! whoever sent it, and it never contains an address, a name or a path.

use crate::sha256::sha256;
use std::fmt;

/// Why a key could not be made. The words never repeat the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeatKeyError {
    /// The vendor, product or profile is not `^[a-z0-9][a-z0-9-]{0,31}$`.
    InvalidSlug,
    /// No account id, or nothing but white space.
    MissingAccountId,
    /// No organization id, where this vendor always has one.
    MissingOrganizationId,
    /// An id with a NUL or another control character, or an unreasonably long one.
    InvalidId,
    /// Text that is not a key.
    InvalidKey,
}

impl SeatKeyError {
    /// The error's word on the wire.
    pub fn code(self) -> &'static str {
        match self {
            SeatKeyError::InvalidSlug => "invalid_slug",
            SeatKeyError::MissingAccountId => "missing_account_id",
            SeatKeyError::MissingOrganizationId => "missing_organization_id",
            SeatKeyError::InvalidId => "invalid_id",
            SeatKeyError::InvalidKey => "invalid_key",
        }
    }
}

impl fmt::Display for SeatKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for SeatKeyError {}

/// How a key came to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatKind {
    /// From the vendor's stable ids: the same on every machine.
    Seat,
    /// From this machine and a local profile: no stable id was known. It takes no part in
    /// comparisons, automated decisions or exports.
    Local,
    /// A name the operator chose for a seat that has no stable id.
    Named,
}

/// A key that passed the grammar. Ordered as its text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeatKey(String);

/// The longest id taken (bytes). Vendors' ids are under 100.
const MAX_ID: usize = 512;

impl SeatKey {
    /// Reads a key's text, checking its whole grammar: what passes here is safe as a path
    /// segment once split by [`SeatKey::file_stem`].
    pub fn parse(s: &str) -> Result<SeatKey, SeatKeyError> {
        let (vendor, rest) = s.split_once('/').ok_or(SeatKeyError::InvalidKey)?;
        let hex16 = |h: &str| {
            h.len() == 16
                && h.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        let good = is_slug(vendor)
            && if let Some(h) = rest.strip_prefix("s-") {
                hex16(h)
            } else if let Some(h) = rest.strip_prefix("local-") {
                hex16(h)
            } else {
                rest.strip_prefix("named-").is_some_and(is_slug)
            };
        good.then(|| SeatKey(s.to_string()))
            .ok_or(SeatKeyError::InvalidKey)
    }

    /// The key's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The company the key belongs to.
    pub fn vendor(&self) -> &str {
        self.0.split_once('/').map_or("", |(v, _)| v)
    }

    /// The part after the vendor: `s-9de432187002a1d3`.
    pub fn file_stem(&self) -> &str {
        self.0.split_once('/').map_or("", |(_, r)| r)
    }

    /// How the key came to be.
    pub fn kind(&self) -> SeatKind {
        let stem = self.file_stem();
        if stem.starts_with("local-") {
            SeatKind::Local
        } else if stem.starts_with("named-") {
            SeatKind::Named
        } else {
            SeatKind::Seat
        }
    }
}

impl fmt::Display for SeatKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `^[a-z0-9][a-z0-9-]{0,31}$`: a vendor, a product, a profile, an operator's name.
pub fn is_slug(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=32).contains(&b.len())
        && b[0] != b'-'
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Hexadecimal groups of 8-4-4-4-12.
fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// An id as it is hashed: ASCII white space at the ends removed, and lower case only when the
/// whole of it is a UUID. Any other id keeps its case, since vendors write ids in alphabets where
/// `A` and `a` are two characters.
pub fn canonical_id(id: &str) -> Result<String, SeatKeyError> {
    let t = id.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\u{b}');
    if t.len() > MAX_ID || t.chars().any(char::is_control) {
        return Err(SeatKeyError::InvalidId);
    }
    Ok(if is_uuid(t) {
        t.to_ascii_lowercase()
    } else {
        t.to_string()
    })
}

/// Whether a missing organization is an answer for this vendor. Anthropic's limits belong to an
/// organization, a personal one included, so its absence means the identity is not known yet.
fn organization_required(vendor: &str) -> bool {
    vendor == "anthropic"
}

fn digest16(parts: &[&str]) -> String {
    let hash = sha256(parts.join("\0").as_bytes());
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The key of an account in an organization of `vendor`, with an absent organization taken as
/// the empty string. That is allowed only where the vendor has accounts outside organizations:
/// see [`seat_key_verified`] for the check an adapter must make.
pub fn seat_key(
    vendor: &str,
    account_id: &str,
    organization_id: Option<&str>,
) -> Result<SeatKey, SeatKeyError> {
    if !is_slug(vendor) {
        return Err(SeatKeyError::InvalidSlug);
    }
    let account = canonical_id(account_id)?;
    let organization = canonical_id(organization_id.unwrap_or(""))?;
    if account.is_empty() {
        return Err(SeatKeyError::MissingAccountId);
    }
    let hex = digest16(&["seat:v1", vendor, &account, &organization]);
    Ok(SeatKey(format!("{vendor}/s-{hex}")))
}

/// [`seat_key`] for an identity that will be published: an organization that is missing where
/// the vendor always has one is refused instead of hashed as empty.
pub fn seat_key_verified(
    vendor: &str,
    account_id: &str,
    organization_id: Option<&str>,
) -> Result<SeatKey, SeatKeyError> {
    let key = seat_key(vendor, account_id, organization_id)?;
    let empty = canonical_id(organization_id.unwrap_or(""))?.is_empty();
    if empty && organization_required(vendor) {
        return Err(SeatKeyError::MissingOrganizationId);
    }
    Ok(key)
}

/// The key of a local profile whose account has no stable id: this machine's only. `machine_id`
/// is hashed and never appears.
pub fn local_seat_key(
    machine_id: &str,
    vendor: &str,
    product: &str,
    profile_slug: &str,
) -> Result<SeatKey, SeatKeyError> {
    if !is_slug(vendor) || !is_slug(product) || !is_slug(profile_slug) {
        return Err(SeatKeyError::InvalidSlug);
    }
    let machine = canonical_id(machine_id)?;
    if machine.is_empty() {
        return Err(SeatKeyError::InvalidId);
    }
    let hex = digest16(&["local:v1", &machine, vendor, product, profile_slug]);
    Ok(SeatKey(format!("{vendor}/local-{hex}")))
}

/// The key an operator named. Opt-in: nothing derives one.
pub fn named_seat_key(vendor: &str, slug: &str) -> Result<SeatKey, SeatKeyError> {
    if !is_slug(vendor) || !is_slug(slug) {
        return Err(SeatKeyError::InvalidSlug);
    }
    Ok(SeatKey(format!("{vendor}/named-{slug}")))
}
