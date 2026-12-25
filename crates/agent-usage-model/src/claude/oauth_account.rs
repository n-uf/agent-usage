//! Which account a Claude Code folder is signed in to, from the record Claude Code keeps beside
//! its settings (`.claude.json`, its `oauthAccount` object): ids and labels, no credential.
//!
//! Claude Code's own process names its account by address and organization *name* only. Names are
//! not identity: one login can hold two organizations that carry the same name. A reading is
//! therefore attributed by a bracket of three points: the folder's ids before the process
//! started, what the process said of itself, and the folder's ids after it answered. Whatever is
//! missing, different or ambiguous makes the reading unattributed; there is no best guess.

use super::oauth_scan;
use crate::json;
use crate::v2::seat::{seat_key_verified, SeatKey, SeatKeyError};
use serde_json::Value;
use std::fmt;
use std::io::Read;

/// The vendor's word in Claude's seat keys.
pub const VENDOR: &str = "anthropic";
/// The product's word in Claude's records.
pub const PRODUCT: &str = "claude";

/// `oauthAccount`, its named fields only: trimmed, `None` when absent or empty.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClaudeOauthAccount {
    pub account_uuid: Option<String>,
    pub organization_uuid: Option<String>,
    pub email: Option<String>,
    pub organization_name: Option<String>,
}

/// Says which fields are there, never what they hold: this type carries an address.
impl fmt::Debug for ClaudeOauthAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeOauthAccount")
            .field("account_uuid", &self.account_uuid.is_some())
            .field("organization_uuid", &self.organization_uuid.is_some())
            .field("email", &self.email.is_some())
            .field("organization_name", &self.organization_name.is_some())
            .finish()
    }
}

/// What the running process said of its account in its `initialize` answer.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClaudeProcessAccount {
    pub email: Option<String>,
    pub organization_name: Option<String>,
}

/// As [`ClaudeOauthAccount`]'s.
impl fmt::Debug for ClaudeProcessAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeProcessAccount")
            .field("email", &self.email.is_some())
            .field("organization_name", &self.organization_name.is_some())
            .finish()
    }
}

/// Why a reading cannot be attributed to a seat. The words never repeat an address or a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IdentityError {
    /// The folder's record is not there, is not JSON or has no `oauthAccount`.
    NoRecord,
    /// The record names no account id.
    MissingAccountId,
    /// The record names no organization id.
    MissingOrganizationId,
    /// An id that cannot be one.
    InvalidId,
    /// The process did not say whose it is, or one side lacks the label to compare.
    ProcessUnidentified,
    /// The process runs on another account than the folder's record names.
    ProcessMismatch,
    /// The folder's account changed while the process ran.
    SwitchedDuringRead,
    /// Another known folder carries the same labels with other ids, so what the process said
    /// does not tell the two apart.
    AmbiguousLabels,
}

impl IdentityError {
    /// The error's word on the wire.
    pub fn code(self) -> &'static str {
        match self {
            IdentityError::NoRecord => "no_record",
            IdentityError::MissingAccountId => "missing_account_id",
            IdentityError::MissingOrganizationId => "missing_organization_id",
            IdentityError::InvalidId => "invalid_id",
            IdentityError::ProcessUnidentified => "process_unidentified",
            IdentityError::ProcessMismatch => "process_mismatch",
            IdentityError::SwitchedDuringRead => "switched_during_read",
            IdentityError::AmbiguousLabels => "ambiguous_labels",
        }
    }
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for IdentityError {}

impl From<SeatKeyError> for IdentityError {
    fn from(e: SeatKeyError) -> IdentityError {
        match e {
            SeatKeyError::MissingAccountId => IdentityError::MissingAccountId,
            SeatKeyError::MissingOrganizationId => IdentityError::MissingOrganizationId,
            _ => IdentityError::InvalidId,
        }
    }
}

/// `oauthAccount` of a `.claude.json` that was already parsed. `None`: the file has none.
pub fn parse_claude_oauth_account(file: &Value) -> Option<ClaudeOauthAccount> {
    from_account(file.get("oauthAccount"))
}

/// The record in the value of `oauthAccount`.
fn from_account(account: Option<&Value>) -> Option<ClaudeOauthAccount> {
    let account = json::obj(account)?;
    let word = |key: &str| {
        json::string(account.get(key))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(ClaudeOauthAccount {
        account_uuid: word("accountUuid"),
        organization_uuid: word("organizationUuid"),
        email: word("emailAddress").or_else(|| word("email")),
        organization_name: word("organizationName"),
    })
}

/// [`parse_claude_oauth_account`] over the file as it is read, 32 KB at a time. The rest of the
/// file (projects, histories) is checked for being JSON and never held.
///
/// `None`: not a JSON object with nothing after it; no `oauthAccount`, two of them, or one that
/// is not an object or is over 64 KB; nesting deeper than 1024 in a value; or a read that failed.
pub fn parse_claude_oauth_account_reader(file: impl Read) -> Option<ClaudeOauthAccount> {
    from_account(oauth_scan::oauth_account(file).as_ref())
}

/// [`parse_claude_oauth_account_reader`] over the file's bytes.
pub fn parse_claude_oauth_account_bytes(file: &[u8]) -> Option<ClaudeOauthAccount> {
    parse_claude_oauth_account_reader(file)
}

impl ClaudeOauthAccount {
    /// The seat the record names: both ids or nothing.
    pub fn seat_key(&self) -> Result<SeatKey, IdentityError> {
        let account = self
            .account_uuid
            .as_deref()
            .ok_or(IdentityError::MissingAccountId)?;
        Ok(seat_key_verified(
            VENDOR,
            account,
            self.organization_uuid.as_deref(),
        )?)
    }

    /// Compared as the bracket compares the process's own word with a record.
    fn same_labels(&self, other: &ClaudeOauthAccount) -> bool {
        same_address(self.email.as_deref(), other.email.as_deref())
            && self.organization_name.as_deref().map(str::trim)
                == other.organization_name.as_deref().map(str::trim)
    }
}

fn same_address(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.trim().to_lowercase() == b.trim().to_lowercase(),
        _ => false,
    }
}

/// The three-point bracket: the seat a reading belongs to, or why it belongs to none.
///
/// `pre` and `post` are the folder's record before the process started and after it answered;
/// `process` is the process's own word. All three are required, and both ids in both records.
pub fn bracket_verify_claude(
    pre: Option<&ClaudeOauthAccount>,
    process: Option<&ClaudeProcessAccount>,
    post: Option<&ClaudeOauthAccount>,
) -> Result<SeatKey, IdentityError> {
    bracket_verify_claude_among(pre, process, post, &[])
}

/// [`bracket_verify_claude`], where the host also knows of `others`: the records of the other
/// folders on this machine. When one of them has the same address and organization name under
/// different ids, the process's word cannot tell the two apart and the reading stays
/// unattributed.
pub fn bracket_verify_claude_among(
    pre: Option<&ClaudeOauthAccount>,
    process: Option<&ClaudeProcessAccount>,
    post: Option<&ClaudeOauthAccount>,
    others: &[ClaudeOauthAccount],
) -> Result<SeatKey, IdentityError> {
    let pre = pre.ok_or(IdentityError::NoRecord)?;
    let before = pre.seat_key()?;
    let after = post.ok_or(IdentityError::NoRecord)?.seat_key()?;
    if before != after {
        return Err(IdentityError::SwitchedDuringRead);
    }
    let process = process.ok_or(IdentityError::ProcessUnidentified)?;
    let (Some(said_address), Some(said_name), Some(address), Some(name)) = (
        process.email.as_deref(),
        process.organization_name.as_deref(),
        pre.email.as_deref(),
        pre.organization_name.as_deref(),
    ) else {
        return Err(IdentityError::ProcessUnidentified);
    };
    if !same_address(Some(said_address), Some(address)) || said_name.trim() != name.trim() {
        return Err(IdentityError::ProcessMismatch);
    }
    let twin = |o: &ClaudeOauthAccount| {
        // a record without both ids is not known to be the same seat, so it counts as another
        pre.same_labels(o) && o.seat_key().ok().as_ref() != Some(&before)
    };
    if others.iter().any(twin) {
        return Err(IdentityError::AmbiguousLabels);
    }
    Ok(before)
}
