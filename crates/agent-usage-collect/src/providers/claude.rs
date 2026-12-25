//! Claude, through the installed `claude` (feature `provider-claude`): [`crate::cli::ask`] with
//! the three-point attribution round it.
//!
//! The folder's record (`.claude.json`, its `oauthAccount`: ids and labels, no credential) is
//! read before `claude` starts and after it answered, and `claude`'s own word is compared with
//! it. Only a reading all three agree on carries a seat. No Keychain, no token, no `security`.

use super::{Discovered, Provider};
use crate::cli::{self, AskConfig, Asked, End};
use crate::clock::Clock;
use crate::environment;
use crate::reader_v2::Collected;
use agent_usage_model::claude::oauth_account::{
    self, parse_claude_oauth_account_reader, ClaudeOauthAccount, ClaudeProcessAccount,
    IdentityError,
};
use agent_usage_model::claude::usage;
use agent_usage_model::v2::{
    bracket_verify_claude_among, CheckOutcome, CheckV2, SeatKey, TimeBasis, Timestamp,
    VerifiedIdentity,
};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The source's word in the records.
pub const SOURCE: &str = "claude_code";

pub const PROVIDER: Provider = Provider {
    vendor: oauth_account::VENDOR,
    product: oauth_account::PRODUCT,
    source: SOURCE,
    passive: false,
    verified_identity: true,
};

/// `.claude.json` also holds projects and their histories, and can grow to megabytes.
const MAX_FILE: u64 = 64 << 20;

/// A folder Claude Code keeps a sign-in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeFolder {
    home: PathBuf,
    /// `None`: the default one, whose record lies in the home folder itself.
    config_dir: Option<PathBuf>,
}

impl ClaudeFolder {
    /// The folder `config_dir` of the person whose home is `home`. `~/.claude` is the default
    /// folder however it is named.
    pub fn new(home: impl Into<PathBuf>, config_dir: Option<&Path>) -> ClaudeFolder {
        let home = home.into();
        let config_dir = config_dir
            .filter(|d| d.components().ne(home.join(".claude").components()))
            .map(Path::to_path_buf);
        ClaudeFolder { home, config_dir }
    }

    /// What `CLAUDE_CONFIG_DIR` is set to; `None`: nothing.
    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    /// The folder itself.
    pub fn path(&self) -> PathBuf {
        self.config_dir
            .clone()
            .unwrap_or_else(|| self.home.join(".claude"))
    }

    /// The account the folder's record names now; `None`: no record, or one that is a symbolic
    /// link, is not this user's or cannot be read.
    pub fn account(&self) -> Option<ClaudeOauthAccount> {
        let folder = self.config_dir.as_ref().unwrap_or(&self.home);
        // no link is followed at the record's name, and a pipe there cannot hold the open
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(folder.join(".claude.json"))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != crate::process::effective_uid() || meta.len() > MAX_FILE
        {
            return None;
        }
        parse_claude_oauth_account_reader(file.take(MAX_FILE))
    }

    /// The seat the folder's record names now.
    pub fn seat_key(&self) -> Result<SeatKey, IdentityError> {
        self.account().ok_or(IdentityError::NoRecord)?.seat_key()
    }

    /// Whether the folder still names `seat_key`.
    pub fn still_on(&self, seat_key: &SeatKey) -> bool {
        self.seat_key().as_ref() == Ok(seat_key)
    }
}

/// The folders under `home` that hold a sign-in record: `~/.claude`, then `~/.claude-*` by name.
pub fn folders(home: &Path) -> Vec<ClaudeFolder> {
    let mut named: Vec<PathBuf> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".claude-"))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    named.sort();
    std::iter::once(ClaudeFolder::new(home, None))
        .chain(named.iter().map(|p| ClaudeFolder::new(home, Some(p))))
        .filter(|f| f.account().is_some())
        .collect()
}

/// The sign-ins there are, from their records alone.
pub fn discover(home: &Path) -> Vec<Discovered> {
    folders(home)
        .into_iter()
        .map(|f| Discovered {
            provider: PROVIDER,
            folder: f.path(),
            seat_key: f.seat_key().ok(),
        })
        .collect()
}

/// One ask of `claude` on a folder.
#[derive(Clone, Debug)]
pub struct ClaudeSource {
    pub folder: ClaudeFolder,
    /// The `claude` executable (an absolute path the host chose).
    pub claude: PathBuf,
    pub timeout: Duration,
    /// Each step of stopping it waits this long.
    pub grace: Duration,
    /// What the allow-listed environment is taken from; `None`: this process's. `HOME` is always
    /// the folder's own.
    pub base_environment: Option<std::collections::BTreeMap<String, String>>,
}

impl ClaudeSource {
    pub fn new(folder: ClaudeFolder, claude: impl Into<PathBuf>) -> ClaudeSource {
        ClaudeSource {
            folder,
            claude: claude.into(),
            timeout: Duration::from_secs(30),
            grace: Duration::from_millis(1500),
            base_environment: None,
        }
    }

    /// Asks once. The seat is there only when it is proven; what was measured is returned either
    /// way, for its caller's own eyes when there is no seat. An answer that belongs to another
    /// account than the folder's, or to a folder that changed its account meanwhile, is dropped
    /// ([`Collected::identity_changed`]).
    pub fn collect(&self, clock: &dyn Clock) -> Collected {
        let before = self.folder.account();
        let mut base = self
            .base_environment
            .clone()
            .unwrap_or_else(environment::current);
        base.insert(
            "HOME".into(),
            self.folder.home.to_string_lossy().into_owned(),
        );
        let mut config = AskConfig::new(&self.claude);
        config.config_dir = self.folder.config_dir.clone();
        config.timeout = self.timeout;
        config.grace = self.grace;
        config.base_environment = Some(base);
        let asked = cli::ask(&config, clock);
        let after = self.folder.account();
        let others: Vec<ClaudeOauthAccount> = folders(&self.folder.home)
            .iter()
            .filter(|f| **f != self.folder)
            .filter_map(ClaudeFolder::account)
            .collect();
        let process = asked.account.as_ref().map(|a| ClaudeProcessAccount {
            email: a.email.clone(),
            organization_name: a.organization.clone(),
        });
        let seat =
            bracket_verify_claude_among(before.as_ref(), process.as_ref(), after.as_ref(), &others);

        let now = Timestamp::from_epoch(clock.now())
            .or_else(|| Timestamp::from_secs(0))
            .expect("1970 is a time");
        let failed = |outcome, stage: Option<&str>| {
            let check = CheckV2::new(SOURCE, outcome, now);
            Collected::failed(match stage {
                Some(s) => check.at_stage(s),
                None => check,
            })
        };
        if let Err(IdentityError::SwitchedDuringRead | IdentityError::ProcessMismatch) = seat {
            return Collected::of_another_account(SOURCE, now);
        }
        if let Some(u) = &asked.usage {
            let seat_key = seat.ok();
            return Collected {
                // the ids were the same before and after: that is what proved the seat
                verified_identity: seat_key.as_ref().map(|_| VerifiedIdentity::Bracketed),
                seat_key,
                identity_changed: false,
                windows: usage::windows_v2(u, &asked.locked_windows, SOURCE, TimeBasis::Capture),
                credits: usage::credits_v2(u, SOURCE, TimeBasis::Capture),
                check: CheckV2::new(SOURCE, CheckOutcome::Ok, now),
                pool: None,
            };
        }
        let (outcome, stage) = without_numbers(&asked);
        failed(outcome, stage)
    }
}

/// Why there are no numbers, as far as `claude` said.
fn without_numbers(asked: &Asked) -> (CheckOutcome, Option<&'static str>) {
    let signed_in = asked.account.as_ref().is_some_and(|a| a.email.is_some());
    match asked.end {
        End::CouldNotStart => (CheckOutcome::Unavailable, Some("start")),
        End::TimedOut => (CheckOutcome::Unavailable, Some("timeout")),
        End::Exited => (CheckOutcome::Unavailable, Some("exit")),
        End::Answered if !asked.no_limits => (CheckOutcome::InvalidResponse, None),
        // it answered, and had no limits to give
        End::Answered => match asked.rate_limits_available {
            // it says there are some: this reply just came without them
            Some(true) => (CheckOutcome::Empty, None),
            _ if !signed_in && asked.account.is_some() => (CheckOutcome::NoSignIn, None),
            Some(false) => (CheckOutcome::NoPlan, None),
            None => (CheckOutcome::Empty, None),
        },
    }
}
