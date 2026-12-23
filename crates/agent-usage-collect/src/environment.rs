//! The environment a `claude` run gets: an allow-list.
//!
//! Port of cl_kit's `ClaudeEnvironment.make` (Run/Environment.swift). Never a key, a token,
//! another provider, a base URL or extra headers from the caller's environment, which would
//! make Claude Code sign in some other way or send its sign-in to another host. Only who and
//! where the user is, the language, and the network's proxies and certificates come from the
//! caller's environment; then the profile's folder, the PATH and Claude Code's non-essential
//! traffic switched off.

use std::collections::BTreeMap;
use std::path::Path;

/// What is taken from the caller's environment, by name (and every `LC_*`).
pub const PASSED: [&str; 21] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "TERM",
    "__CF_USER_TEXT_ENCODING",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    // a company's certificates and client certificate (mTLS, a TLS-inspecting proxy)
    "CLAUDE_CODE_CERT_STORE",
    "CLAUDE_CODE_CLIENT_CERT",
];

/// Passed as well (kept apart only so the array above stays a plain list).
pub const PASSED_MORE: [&str; 2] = [
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
];

/// Claude Code's non-essential traffic off: telemetry, error reports, update checks.
pub const QUIET: [(&str, &str); 3] = [
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
];

/// A run that leaves nothing in the profile's folder (no session marker, no memory folder).
pub const TRACELESS: [(&str, &str); 2] = [
    ("CLAUDE_CODE_AGENTS_MD_ROWS_EVERY_PROCESS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
];

/// The usual install places, after `claude`'s own folder and before the caller's PATH.
pub const INSTALL_PLACES: [&str; 4] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// The variables that would make Claude Code use a key, a token or another provider instead
/// of the folder's claude.ai sign-in, or send it elsewhere. None is in [`PASSED`]; listed for
/// the tests and for hosts that clean their own environment the same way.
pub const PROVIDER_VARIABLES: [&str; 8] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
];

/// The environment for `claude` at `claude` (its folder goes first on the PATH: an npm install
/// needs its `node`) on the folder `config_dir` (`None`: Claude Code's default folder, so
/// `CLAUDE_CONFIG_DIR` stays unset). `traceless`: the run leaves nothing in the folder.
pub fn make(
    base: &BTreeMap<String, String>,
    claude: Option<&Path>,
    config_dir: Option<&Path>,
    traceless: bool,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = base
        .iter()
        .filter(|(k, _)| {
            PASSED.contains(&k.as_str())
                || PASSED_MORE.contains(&k.as_str())
                || k.starts_with("LC_")
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(dir) = config_dir {
        env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            dir.to_string_lossy().into_owned(),
        );
    }
    // claude's own folder (never "/" for a claude at the root, never a relative one)
    let own = claude
        .and_then(Path::parent)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| p.starts_with('/') && p != "/");
    let mut first: Vec<String> = own.into_iter().collect();
    first.extend(INSTALL_PLACES.iter().map(|s| s.to_string()));
    env.insert(
        "PATH".into(),
        path(&first, base.get("PATH").map(String::as_str)),
    );
    for (k, v) in QUIET {
        env.insert(k.into(), v.into());
    }
    if traceless {
        for (k, v) in TRACELESS {
            env.insert(k.into(), v.into());
        }
    }
    env
}

/// The environment for another vendor's command: who and where the user is (with `home` as the
/// home folder), the language, proxies and certificates, and a PATH with the command's own folder
/// first. Nothing of Claude Code's, no key or token, and no variable that names a browser.
pub fn plain(
    base: &BTreeMap<String, String>,
    program: &Path,
    home: &Path,
) -> BTreeMap<String, String> {
    let quiet = |k: &str| QUIET.iter().any(|(name, _)| *name == k);
    let mut env = make(base, Some(program), None, false);
    env.retain(|k, _| !k.starts_with("CLAUDE_") && !quiet(k));
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env
}

/// `first`, then the caller's PATH, as one PATH: absolute entries only (never an empty one,
/// the current folder, nor a relative one), in order.
pub fn path(first: &[String], rest: Option<&str>) -> String {
    first
        .iter()
        .map(String::as_str)
        .chain(rest.unwrap_or("").split(':').filter(|s| !s.is_empty()))
        .filter(|p| p.starts_with('/'))
        .collect::<Vec<_>>()
        .join(":")
}

/// The calling process's environment as a map. An entry whose name or value is not UTF-8 is
/// left out (`std::env::vars` would panic on it; a host's environment is not ours to police).
pub fn current() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> BTreeMap<String, String> {
        [
            ("HOME", "/Users/ann"),
            ("LC_ALL", "en_US.UTF-8"),
            ("PATH", "/usr/bin:relative/bin::/opt/x/bin"),
            ("ANTHROPIC_API_KEY", "sk-sample"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "tok-sample"),
            ("ANTHROPIC_BASE_URL", "https://elsewhere.example"),
            ("HTTPS_PROXY", "http://proxy.example:3128"),
            ("CLAUDE_CONFIG_DIR", "/Users/ann/other"),
            ("RANDOM_THING", "x"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    #[test]
    fn nothing_that_could_redirect_the_sign_in_gets_through() {
        let env = make(
            &base(),
            Some(Path::new("/Users/ann/.local/bin/claude")),
            Some(Path::new("/Users/ann/.claude-work")),
            true,
        );
        for v in PROVIDER_VARIABLES {
            assert!(!env.contains_key(v), "{v} leaked");
        }
        assert!(!env.contains_key("RANDOM_THING"));
        assert_eq!(env["HOME"], "/Users/ann");
        assert_eq!(env["LC_ALL"], "en_US.UTF-8");
        assert_eq!(env["HTTPS_PROXY"], "http://proxy.example:3128");
        // the profile's folder is the caller's choice, not the environment's
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/Users/ann/.claude-work");
        assert_eq!(env["DISABLE_TELEMETRY"], "1");
        assert_eq!(env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
    }

    #[test]
    fn another_vendors_command_gets_nothing_of_claudes_and_no_browser() {
        let mut b = base();
        b.insert("BROWSER".into(), "open".into());
        b.insert("DISPLAY".into(), ":0".into());
        let env = plain(&b, Path::new("/opt/x/bin/agy"), Path::new("/home/other"));
        assert_eq!(env["HOME"], "/home/other");
        assert!(env["PATH"].starts_with("/opt/x/bin:"));
        for gone in ["BROWSER", "DISPLAY", "RANDOM_THING", "DISABLE_TELEMETRY"] {
            assert!(!env.contains_key(gone), "{gone}");
        }
        assert!(!env
            .keys()
            .any(|k| k.contains("CLAUDE") || k.contains("ANTHROPIC")));
    }

    #[test]
    fn a_variable_that_is_not_utf8_is_left_out_not_a_panic() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let name = "AGENT_USAGE_TEST_NON_UTF8";
        std::env::set_var(name, OsString::from_vec(vec![0x66, 0xff, 0x6f]));
        let env = current();
        std::env::remove_var(name);
        assert!(!env.contains_key(name));
    }

    #[test]
    fn the_default_folder_leaves_the_variable_unset() {
        let env = make(&base(), None, None, false);
        assert!(!env.contains_key("CLAUDE_CONFIG_DIR"));
        assert!(!env.contains_key("CLAUDE_CODE_DISABLE_AUTO_MEMORY"));
    }

    #[test]
    fn path_has_claudes_folder_first_and_only_absolute_entries() {
        let env = make(
            &base(),
            Some(Path::new("/Users/ann/.local/bin/claude")),
            None,
            false,
        );
        assert_eq!(
            env["PATH"],
            "/Users/ann/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/bin:/opt/x/bin"
        );
        // a claude at the root or a relative one adds nothing
        let env = make(&base(), Some(Path::new("/claude")), None, false);
        assert!(env["PATH"].starts_with("/opt/homebrew/bin"));
        let env = make(&base(), Some(Path::new("bin/claude")), None, false);
        assert!(env["PATH"].starts_with("/opt/homebrew/bin"));
    }
}
