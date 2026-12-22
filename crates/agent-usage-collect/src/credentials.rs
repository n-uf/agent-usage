//! Where a token comes from: the host.
//!
//! **The credential rule.** These crates never read a credential themselves: they do not link
//! Security.framework, never call the `security` tool, never open `~/.claude`. The host (cl_audit
//! keeps its Keychain reader in Swift) answers [`Credentials::sign_in`] and hands over the
//! token as a [`Secret`]. The collector uses it for one request or keeps it in memory while the
//! reader's sign-in is "kept" (as cl_audit's reader does); it never writes it to disk, a log, a
//! cache file or an error.

use crate::secret::Secret;
use crate::sha256::sha8;
use agent_usage_model::claude::reader::SignInRead;
use agent_usage_model::time::Epoch;

/// A sign-in the host found.
#[derive(Debug)]
pub struct TokenSignIn {
    pub token: Secret,
    /// The sign-in's key, the one the reader state machine knows it by. `None`: the first 8
    /// hex characters of the token's SHA-256, which is what cl_audit uses.
    pub key: Option<String>,
    /// When the token expires, if the host knows.
    pub expires_at: Option<Epoch>,
    /// The plan's name as the sign-in record says it ("Max"), if any.
    pub plan: Option<String>,
}

impl TokenSignIn {
    /// A token with nothing else known.
    pub fn new(token: impl Into<String>) -> TokenSignIn {
        TokenSignIn {
            token: Secret::new(token),
            key: None,
            expires_at: None,
            plan: None,
        }
    }

    /// The key: the host's, or the token's short hash.
    pub fn key(&self) -> String {
        self.key
            .clone()
            .unwrap_or_else(|| sha8(self.token.expose()))
    }
}

/// What the host's credential store said.
#[derive(Debug)]
pub enum SignIn {
    /// A token.
    Token(TokenSignIn),
    /// No sign-in for the folder.
    NotFound,
    /// The store refused the read (a locked Keychain, a declined prompt) or timed out.
    Denied,
    /// An item is there, but not in a form the host can read.
    Unreadable,
}

impl SignIn {
    /// The sign-in as the reader state machine knows it: without its token.
    pub fn describe(&self) -> SignInRead {
        match self {
            SignIn::Token(t) => SignInRead::Token {
                key: t.key(),
                expires_at: t.expires_at,
                plan: t.plan.clone(),
            },
            SignIn::NotFound => SignInRead::NotFound {},
            SignIn::Denied => SignInRead::Denied {},
            SignIn::Unreadable => SignInRead::Unreadable {},
        }
    }
}

/// The host's credential source. Called only when the reader state machine decides a sign-in
/// is to be read (none yet, a refresh asked for, one expired or rejected), never per request.
pub trait Credentials: Send {
    /// Reads the sign-in. May block (a Keychain prompt): the collector calls it off the
    /// host's UI thread, from whichever thread drives it.
    fn sign_in(&self) -> SignIn;

    /// The address the profile's folder names for its account, when the host knows it. A
    /// profile reply naming another address is another account's: its plan facts are not used.
    fn expected_email(&self) -> Option<String> {
        None
    }

    /// The kept sign-in with this key is still the folder's: the folder's record has named
    /// nobody else since it was read. Asked before and after a run of `claude` (which answers
    /// for whatever the folder is signed in to when it runs): when it says no, the numbers are
    /// never taken (cl_audit's `keptSignInHolds`).
    fn kept_sign_in_holds(&self, _key: &str) -> bool {
        true
    }
}

impl<F: Fn() -> SignIn + Send> Credentials for F {
    fn sign_in(&self) -> SignIn {
        self()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_the_short_hash_unless_given() {
        let mut t = TokenSignIn::new("abc");
        assert_eq!(t.key(), "ba7816bf");
        t.key = Some("k1".into());
        assert_eq!(t.key(), "k1");
    }

    #[test]
    fn describe_carries_no_token() {
        let s = SignIn::Token(TokenSignIn::new("secret-token"));
        let shown = format!("{:?}", s.describe());
        assert!(!shown.contains("secret-token"));
        assert!(!format!("{s:?}").contains("secret-token"));
    }
}
