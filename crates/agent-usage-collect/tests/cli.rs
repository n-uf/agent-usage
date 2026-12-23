//! The `claude` fallback against a fake `claude` script (tests/fixtures/fake-claude.sh).
//! No real `claude`, no real profile: the "profile folder" is a temporary folder.

mod common;

use agent_usage_collect::cli::{ask, AskConfig, End, Stop};
use common::{fake_claude, FakeClock, TempDir, NOW};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn config(dir: &TempDir, mode: &str) -> AskConfig {
    std::fs::write(dir.path().join("mode"), mode).unwrap();
    let mut c = AskConfig::new(fake_claude());
    c.config_dir = Some(dir.path().to_path_buf());
    c.timeout = Duration::from_secs(10);
    c.grace = Duration::from_millis(300);
    c.base_environment = Some(
        [
            ("HOME", "/Users/ann"),
            ("LANG", "en_US.UTF-8"),
            ("PATH", "/usr/bin:/bin"),
            ("ANTHROPIC_API_KEY", "sk-sample-not-real"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "tok-sample-not-real"),
            ("ANTHROPIC_BASE_URL", "https://elsewhere.example"),
            ("SOMETHING_ELSE", "x"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect::<BTreeMap<_, _>>(),
    );
    c
}

fn note(dir: &TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).unwrap_or_default()
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn clock() -> std::sync::Arc<FakeClock> {
    FakeClock::new(NOW)
}

#[test]
fn it_asks_initialize_then_get_usage_and_reads_both_answers() {
    let dir = TempDir::new("cli-ok");
    let got = ask(&config(&dir, "ok"), &*clock());
    assert_eq!(got.end, End::Answered);
    assert_eq!(got.stop, Some(Stop::InputClosed));
    assert_eq!(got.exit_status, Some(0));
    assert!(!got.signaled);
    let u = got.usage.expect("numbers");
    assert_eq!(u.five_hour, Some(33.0));
    assert_eq!(u.weekly, Some(8.0));
    assert_eq!(u.source, agent_usage_model::Source::ClaudeCode);
    assert_eq!(u.fetched_at, NOW);
    let a = got.account.expect("account");
    assert_eq!(a.email.as_deref(), Some("ann@example.com"));
    assert_eq!(a.organization.as_deref(), Some("Side Lab"));
    assert!(!got.no_limits);
}

#[test]
fn the_run_gets_a_cleaned_environment_a_temporary_folder_and_nothing_kept() {
    let dir = TempDir::new("cli-env");
    let c = config(&dir, "ok");
    ask(&c, &*clock());
    let env = note(&dir, "env.txt");
    assert!(env.contains(&format!("CLAUDE_CONFIG_DIR={}", dir.path().display())));
    assert!(env.contains("HOME=/Users/ann"));
    assert!(env.contains("DISABLE_TELEMETRY=1"));
    assert!(env.contains("CLAUDE_CODE_DISABLE_AUTO_MEMORY=1"));
    for leaked in [
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "SOMETHING_ELSE",
        "sk-sample",
        "tok-sample",
    ] {
        assert!(!env.contains(leaked), "{leaked} reached claude");
    }
    // the working folder is a temporary one, never the profile's, and it is gone afterwards
    let pwd = note(&dir, "pwd.txt");
    let pwd = Path::new(pwd.trim());
    assert!(pwd.to_string_lossy().contains("agent-usage-ask-"));
    assert!(!pwd.starts_with(dir.path()));
    assert!(!pwd.exists(), "the temporary folder was left behind");
    // the arguments: nothing kept, nothing loaded, no tools, no hooks
    let args = note(&dir, "args.txt");
    for a in [
        "-p",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--disable-slash-commands",
        "--setting-sources",
        "--tools",
        "{\"disableAllHooks\":true}",
    ] {
        assert!(args.lines().any(|l| l == a), "missing {a}");
    }
}

#[test]
fn a_success_with_no_limits_is_said_so() {
    let dir = TempDir::new("cli-nolimits");
    let got = ask(&config(&dir, "nolimits"), &*clock());
    assert_eq!(got.end, End::Answered);
    assert!(got.usage.is_none());
    assert!(got.no_limits);
}

#[test]
fn an_error_answer_is_an_answer_that_says_no_and_not_no_limits() {
    let dir = TempDir::new("cli-error");
    let got = ask(&config(&dir, "error"), &*clock());
    assert_eq!(got.end, End::Answered);
    assert!(got.usage.is_none());
    assert!(!got.no_limits);
}

#[test]
fn garbage_lines_are_ignored_and_the_run_ends_when_it_does() {
    let dir = TempDir::new("cli-garbage");
    let mut c = config(&dir, "garbage");
    c.timeout = Duration::from_millis(600);
    let got = ask(&c, &*clock());
    assert!(got.usage.is_none());
    assert!(!got.no_limits);
    assert_eq!(got.end, End::TimedOut);
    assert_eq!(got.stop, Some(Stop::InputClosed));
}

#[test]
fn no_answer_in_time_is_a_timeout_stopped_by_closing_its_input() {
    let dir = TempDir::new("cli-silent");
    let mut c = config(&dir, "silent");
    c.timeout = Duration::from_millis(400);
    let started = Instant::now();
    let got = ask(&c, &*clock());
    assert_eq!(got.end, End::TimedOut);
    assert_eq!(got.stop, Some(Stop::InputClosed));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(got.usage.is_none());
}

#[test]
fn a_run_that_ignores_its_input_is_terminated() {
    let dir = TempDir::new("cli-term");
    let mut c = config(&dir, "hang");
    c.timeout = Duration::from_millis(300);
    c.grace = Duration::from_millis(200);
    let got = ask(&c, &*clock());
    assert_eq!(got.end, End::TimedOut);
    assert_eq!(got.stop, Some(Stop::Terminated));
    assert!(got.signaled);
    assert!(!alive(&note(&dir, "pid.txt")));
}

#[test]
fn a_run_that_ignores_sigterm_is_killed_with_its_whole_group() {
    let dir = TempDir::new("cli-kill");
    let mut c = config(&dir, "hang_ignoring_term");
    c.timeout = Duration::from_millis(300);
    c.grace = Duration::from_millis(200);
    let started = Instant::now();
    let got = ask(&c, &*clock());
    assert_eq!(got.end, End::TimedOut);
    assert_eq!(got.stop, Some(Stop::Killed));
    assert!(got.signaled);
    // the timeout, then one grace for each step, and a moment: never forever
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert!(!alive(&note(&dir, "pid.txt")));
}

#[test]
fn a_run_that_ends_before_answering_is_exited() {
    let dir = TempDir::new("cli-crash");
    let got = ask(&config(&dir, "crash"), &*clock());
    assert_eq!(got.end, End::Exited);
    assert_eq!(got.stop, Some(Stop::ByItself));
    assert_eq!(got.exit_status, Some(3));
    assert!(got.usage.is_none());
}

#[test]
fn what_the_run_left_in_its_group_is_killed_with_it() {
    for mode in ["background", "orphan"] {
        let dir = TempDir::new("cli-group");
        let started = Instant::now();
        let got = ask(&config(&dir, mode), &*clock());
        assert_eq!(got.end, End::Answered, "{mode}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{mode} held the call"
        );
        let bg = note(&dir, "bg.txt");
        assert!(!bg.is_empty(), "{mode}");
        std::thread::sleep(Duration::from_millis(100));
        assert!(!alive(&bg), "{mode}: the helper outlived the run");
    }
}

#[test]
fn it_never_starts_what_it_should_not() {
    let dir = TempDir::new("cli-refuse");
    // not executable / not there
    let mut c = config(&dir, "ok");
    c.claude = dir.path().join("mode");
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    c.claude = "/definitely/not/claude".into();
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    c.claude = "claude".into(); // no PATH guessing: only an absolute path
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    // the profile's folder missing, a link to nothing, a link to someone else's folder, or a
    // folder that others can write to
    let mut c = config(&dir, "ok");
    c.config_dir = Some(dir.path().join("missing"));
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    let link = |name: &str, to: &Path| {
        let link = dir.path().join(name);
        std::os::unix::fs::symlink(to, &link).unwrap();
        Some(link)
    };
    c.config_dir = link("dangling", Path::new("/definitely/not/here"));
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    c.config_dir = link("strangers", Path::new("/usr"));
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    c.config_dir = link("to-open", &open);
    assert_eq!(ask(&c, &*clock()).end, End::CouldNotStart);
    assert!(note(&dir, "runs.txt").is_empty(), "claude was started");
}

#[test]
fn a_link_to_ones_own_folder_is_a_profile() {
    let dir = TempDir::new("cli-link");
    let elsewhere = TempDir::new("cli-link-from");
    let mut c = config(&dir, "ok");
    let link = elsewhere.path().join("profile");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    c.config_dir = Some(link.clone());
    let got = ask(&c, &*clock());
    assert_eq!(got.end, End::Answered);
    assert!(got.usage.is_some());
    // claude is given the path its sign-in is known by, not what it resolves to
    assert!(note(&dir, "env.txt").contains(&format!("CLAUDE_CONFIG_DIR={}\n", link.display())));
}

#[test]
fn a_lock_and_whether_there_are_limits_at_all_come_through() {
    let dir = TempDir::new("cli-locked");
    let got = ask(&config(&dir, "locked"), &*clock());
    assert_eq!(got.rate_limits_available, Some(true));
    assert_eq!(got.locked_windows.len(), 1);
    assert_eq!(got.locked_windows[0].id, "five_hour");
    let reason = got.locked_windows[0].reason.as_deref();
    assert_eq!(reason, Some("five_hour_limit"));
    let got = ask(&config(&dir, "empty"), &*clock());
    assert!(got.no_limits && got.rate_limits_available == Some(true));
    let got = ask(&config(&dir, "no_plan"), &*clock());
    assert!(got.no_limits && got.rate_limits_available == Some(false));
    let got = ask(&config(&dir, "nolimits"), &*clock());
    assert!(got.no_limits && got.rate_limits_available.is_none());
}

#[test]
fn a_run_no_longer_wanted_once_the_gate_is_held_is_never_started() {
    use agent_usage_collect::cli::ask_if;
    let dir = TempDir::new("cli-unwanted");
    let c = config(&dir, "ok");
    assert!(ask_if(&c, &*clock(), || false).is_none());
    assert!(note(&dir, "runs.txt").is_empty(), "claude was started");
    assert!(ask_if(&c, &*clock(), || true).is_some());
    assert_eq!(note(&dir, "runs.txt").lines().count(), 1);
}
