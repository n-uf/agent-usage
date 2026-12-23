//! The products this build can read, one module and one Cargo feature each.
//!
//! | Feature | Vendor / product | Source | Identity |
//! | --- | --- | --- | --- |
//! | `provider-claude` | `anthropic` / `claude` | the installed `claude`, asked for its limits | the folder's ids, bracketed |
//! | `provider-codex` | `openai` / `codex` | session files Codex already wrote | this machine's profile |
//! | `provider-antigravity` | `google` / `antigravity` | the installed `agy`, asked for its usage | this machine's profile |
//!
//! None of them reads a credential, opens a browser, signs in or installs anything. Discovery
//! only looks at files: it starts no program. Registering a source does not enable it: a refresh
//! asks exactly the one its caller names.

#[cfg(feature = "provider-antigravity")]
pub mod antigravity;
#[cfg(feature = "provider-claude")]
pub mod claude;
#[cfg(feature = "provider-codex")]
pub mod codex;

use agent_usage_model::v2::SeatKey;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// What a compiled provider is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Provider {
    pub vendor: &'static str,
    pub product: &'static str,
    /// Its source's word in the records.
    pub source: &'static str,
    /// Reading it starts no program: the evidence is as old as the last use of the product.
    pub passive: bool,
    /// Its readings carry the vendor's stable ids. Without them a reading stays on this machine.
    pub verified_identity: bool,
}

impl Provider {
    pub fn to_value(self) -> Value {
        json!({
            "vendor": self.vendor,
            "product": self.product,
            "source": self.source,
            "passive": self.passive,
            "verifiedIdentity": self.verified_identity,
        })
    }
}

/// The providers in this build.
pub fn compiled() -> Vec<Provider> {
    vec![
        #[cfg(feature = "provider-claude")]
        claude::PROVIDER,
        #[cfg(feature = "provider-codex")]
        codex::PROVIDER,
        #[cfg(feature = "provider-antigravity")]
        antigravity::PROVIDER,
    ]
}

/// A sign-in or a trace of use found on this machine, from its files alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub provider: Provider,
    /// The product's folder. It may carry a private name: for the host that asked, and in no
    /// record or result.
    pub folder: PathBuf,
    /// The seat the folder names, when it names one. Before a reading is attributed to it the
    /// provider still verifies it.
    pub seat_key: Option<SeatKey>,
}

impl Discovered {
    /// As JSON, with the folder relative to `home` (`~/.claude-work`).
    pub fn to_value(&self, home: &Path) -> Value {
        let folder = match self.folder.strip_prefix(home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => self.folder.display().to_string(),
        };
        let mut v = self.provider.to_value();
        v["folder"] = json!(folder);
        v["seatKey"] = json!(self.seat_key.as_ref().map(SeatKey::as_str));
        v
    }
}

/// What is there of the compiled providers' products. Looks at files under `home` and nothing
/// else.
pub fn discover(home: &Path) -> Vec<Discovered> {
    #[allow(unused_mut)]
    let mut out = Vec::new();
    #[cfg(feature = "provider-claude")]
    out.extend(claude::discover(home));
    #[cfg(feature = "provider-codex")]
    out.extend(codex::discover(home));
    #[cfg(feature = "provider-antigravity")]
    out.extend(antigravity::discover(home));
    let _ = home;
    out
}

/// The key of a product's folder on this machine: `default` for the usual one (`usual` in the
/// person's own home), else a short hash of its path, so that two isolated homes never share one.
/// The path and the machine's id go into the key's own hash and nowhere else.
#[cfg(any(feature = "provider-codex", feature = "provider-antigravity"))]
fn local_key(provider: Provider, folder: &Path, usual: &str) -> Option<SeatKey> {
    use std::os::unix::ffi::OsStrExt;
    // one folder is one profile, by whatever links it is reached
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let folder = real(folder);
    let own = crate::paths::real_home_dir().map(|h| real(&h.join(usual)));
    let profile = if own.is_ok_and(|own| own == folder) {
        "default".to_string()
    } else {
        let hash = agent_usage_model::sha256::sha256_hex(folder.as_os_str().as_bytes());
        format!("folder-{}", &hash[..16])
    };
    let machine = crate::paths::machine_id()?;
    agent_usage_model::v2::local_seat_key(&machine, provider.vendor, provider.product, &profile)
        .ok()
}
