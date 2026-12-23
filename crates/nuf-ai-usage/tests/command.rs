//! The built command against a fake `claude`, made-up homes and folders of the test's own. No
//! real `claude`, no network, no real sign-in.

use agent_usage_collect::paths::user_temp_lock_root;
use agent_usage_model::v2::{seat_key, SeatKey};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const FAKE: &str = r#"#!/bin/sh
dir="$CLAUDE_CONFIG_DIR"
echo $$ > "$dir/pid.txt"
echo run >> "$dir/runs.txt"
env > "$dir/env.txt"
mode=$(cat "$dir/mode" 2>/dev/null)
if [ "$mode" = hang ]; then
  sleep 60 & echo $! > "$dir/helper.txt"
  trap '' TERM
  while :; do sleep 1; done
fi
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*) echo '{"type":"control_response","response":{"subtype":"success","request_id":"ask-1","response":{"account":{"email":"ann@example.com","organization":"Side Lab"}}}}' ;;
    *'"get_usage"'*)
      sleep 0.3
      # the folder signs in elsewhere while it runs
      [ -f "$dir/switch-to.json" ] && mv "$dir/switch-to.json" "$dir/.claude.json"
      if [ "$mode" = empty ]; then limits=null
      else limits='{"five_hour":{"utilization":33,"resets_at":"2099-01-15T10:00:00Z"},"seven_day":{"utilization":8,"resets_at":"2099-01-20T00:00:00Z"}}'; fi
      echo '{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits_available":true,"rate_limits":'"$limits"'}}}' ;;
  esac
done
"#;

/// A made-up person's home with one signed-in folder. Its account id is this test's alone, so
/// the refresh lock it shares with every program of the real user is one nobody else wants.
struct Home {
    dir: PathBuf,
    account: String,
}

impl Home {
    fn new() -> Home {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let since = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let account = format!("acct-test-{}-{n}-{since}", std::process::id());
        let dir = std::env::temp_dir().join(format!("nuf-ai-usage-{account}"));
        fs::create_dir(&dir).unwrap();
        let h = Home { dir, account };
        h.profile(".claude-work", "org-1", "Side Lab");
        let claude = h.claude();
        fs::write(&claude, FAKE).unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        h
    }
    fn claude(&self) -> PathBuf {
        self.dir.join("fake-claude")
    }
    fn work(&self) -> PathBuf {
        self.dir.join(".claude-work")
    }
    fn root(&self) -> PathBuf {
        self.dir.join("readings-root")
    }
    fn profile(&self, name: &str, organization: &str, label: &str) {
        let dir = self.dir.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(".claude.json"), self.sign_in(organization, label)).unwrap();
    }
    fn sign_in(&self, organization: &str, label: &str) -> String {
        json!({"oauthAccount": {
            "accountUuid": self.account, "organizationUuid": organization,
            "emailAddress": "ann@example.com", "organizationName": label,
        }})
        .to_string()
    }
    /// Every file under the owner's root, with what is in it.
    fn records(&self) -> Vec<(PathBuf, String)> {
        let (mut out, mut left) = (Vec::new(), vec![self.root()]);
        while let Some(p) = left.pop() {
            if p.is_dir() {
                left.extend(fs::read_dir(&p).unwrap().flatten().map(|e| e.path()));
            } else if p.exists() {
                out.push((p.clone(), fs::read_to_string(&p).unwrap()));
            }
        }
        out.sort();
        out
    }
    fn seat(&self, organization: &str) -> SeatKey {
        seat_key("anthropic", &self.account, Some(organization)).unwrap()
    }
    fn note(&self, name: &str) -> String {
        fs::read_to_string(self.work().join(name)).unwrap_or_default()
    }
    fn runs(&self) -> usize {
        self.note("runs.txt").lines().count()
    }

    /// `read` on this home, with an environment that has next to nothing in it.
    fn command(&self, more: &[&str]) -> Command {
        let mut c = bare(&["read", "--json"]);
        c.args(more);
        c.arg("--home").arg(&self.dir);
        c.arg("--claude").arg(self.claude());
        c.arg("--owner-root").arg(self.root());
        c
    }
    fn read(&self, more: &[&str]) -> Value {
        answer(self.command(more).output().unwrap())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // the locks of made-up seats do not stay in the real user's folder
        if let Ok(locks) = user_temp_lock_root() {
            for organization in ["org-1", "org-2"] {
                let stem = self.seat(organization).file_stem().to_string();
                let _ = fs::remove_file(locks.join(format!("anthropic.{stem}.claude.lock")));
            }
            for root in [self.root(), self.dir.join("other-root")] {
                use std::os::unix::ffi::OsStrExt;
                let hash = agent_usage_model::sha256::sha256_hex(root.as_os_str().as_bytes());
                let _ = fs::remove_file(locks.join(format!("write-{}.lock", &hash[..16])));
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The command as a worker runs it: a minimal PATH and a home that is nobody's.
fn bare(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nuf-ai-usage"));
    c.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nowhere")
        .stdin(Stdio::null());
    c
}

fn answer(o: Output) -> Value {
    assert!(o.status.success(), "{:?}: {}", o.status, text(&o.stderr));
    assert!(o.stderr.is_empty(), "{}", text(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn it_says_which_versions_it_speaks() {
    let v = answer(bare(&["version", "--json"]).output().unwrap());
    assert_eq!(v["name"], "nuf-ai-usage");
    assert_eq!(v["schemaVersion"], 2);
    assert_eq!(
        (&v["resultVersion"], &v["outputVersion"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(v["providers"].as_array().unwrap().len(), 3);
}

#[test]
fn a_wrong_command_line_is_told_from_an_answer_without_data() {
    let o = bare(&["read", "--json", "--wait", "--cached-only"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64));
    assert!(o.stdout.is_empty());
    // a home where nobody ever signed in: a good answer that knows nothing
    let h = Home::new();
    let empty = h.dir.join("empty");
    fs::create_dir(&empty).unwrap();
    let mut c = bare(&["read", "--json", "--wait"]);
    c.arg("--home")
        .arg(&empty)
        .arg("--owner-root")
        .arg(h.root());
    assert_eq!(answer(c.output().unwrap())["results"], json!([]));
}

#[test]
fn from_files_alone_nothing_is_started_or_made() {
    let h = Home::new();
    for more in [&[][..], &["--cached-only"]] {
        let v = h.read(more);
        let r = &v["results"][0];
        assert_eq!(r["seatKey"], h.seat("org-1").as_str());
        assert_eq!(
            (&r["snapshot"], &r["refresh"]),
            (&Value::Null, &json!("not_requested"))
        );
    }
    assert_eq!(h.runs(), 0);
    assert!(!h.root().exists());
}

#[test]
fn it_waits_for_one_answer_and_the_next_caller_reads_it() {
    let h = Home::new();
    let v = h.read(&["--wait"]);
    let r = &v["results"][0];
    assert_eq!(r["refresh"], "refreshed", "{r}");
    assert_eq!(r["published"], true);
    let used: Vec<_> = r["snapshot"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["id"].as_str().unwrap(), w["used"].as_str().unwrap()))
        .collect();
    assert_eq!(used, [("five_hour", "33"), ("weekly", "8")]);
    // claude ran with the home it was told, found without $HOME or a usual PATH
    assert!(h
        .note("env.txt")
        .contains(&format!("HOME={}\n", h.dir.display())));
    assert_eq!(h.read(&["--wait"])["results"][0]["refresh"], "reused");
    let r = &h.read(&["--cached-only"])["results"][0];
    assert_eq!(r["snapshot"]["windows"][0]["freshness"], "fresh");
    // another program is told where to look, and does not write there
    let peer = h.root().display().to_string();
    let other = h.dir.join("other-root").display().to_string();
    let mut c = bare(&["read", "--json", "--wait", "--peer-root", &peer]);
    c.arg("--owner-root").arg(&other);
    c.arg("--home").arg(&h.dir).arg("--claude").arg(h.claude());
    let r = &answer(c.output().unwrap())["results"][0];
    assert_eq!(r["refresh"], "reused");
    assert!(!Path::new(&other).exists());
    assert_eq!(h.runs(), 1);
}

#[test]
fn an_answer_without_numbers_is_an_answer() {
    let h = Home::new();
    fs::write(h.work().join("mode"), "empty").unwrap();
    let r = &h.read(&["--wait"])["results"][0];
    assert_eq!(r["refresh"], "failed");
    assert_eq!(r["checks"][0]["outcome"], "empty");
    // a claude that is not there
    let h = Home::new();
    fs::remove_file(h.claude()).unwrap();
    let r = &h.read(&["--wait"])["results"][0];
    assert_eq!(r["checks"][0]["outcome"], "unavailable");
    assert_eq!(r["checks"][0]["failureStage"], "start");
}

#[test]
fn two_seats_are_two_results_and_two_folders_of_one_are_one() {
    let h = Home::new();
    h.profile(".claude-again", "org-1", "Side Lab");
    h.profile(".claude-team", "org-2", "Team Org");
    let v = h.read(&["--wait"]);
    let results = v["results"].as_array().unwrap();
    let mut seats: Vec<_> = results
        .iter()
        .map(|r| r["seatKey"].as_str().unwrap())
        .collect();
    seats.sort_unstable();
    let (one, two) = (h.seat("org-1"), h.seat("org-2"));
    let mut expected = [one.as_str(), two.as_str()];
    expected.sort_unstable();
    assert_eq!(seats, expected);
    // the fake claude always says it is Side Lab, so the team folder's answer is nobody's
    let team = results
        .iter()
        .find(|r| r["seatKey"] == two.as_str())
        .unwrap();
    assert_eq!(team["snapshot"], Value::Null);
    assert_eq!(team["checks"][0]["failureStage"], "identity");
    assert_eq!(team["degraded"], "identity_changed");
    assert_eq!(team["published"], false);
    assert!(results.iter().any(|r| r["refresh"] == "refreshed"));
    // and it is filed under neither seat
    let files = h.records();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].1.contains(one.as_str()) && !files[0].1.contains("identity"));
}

#[test]
fn labels_that_fit_two_folders_are_shown_and_not_kept() {
    let h = Home::new();
    h.profile(".claude-twin", "org-2", "Side Lab");
    let v = h.read(&["--wait"]);
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for r in results {
        assert_eq!(r["seatKey"], Value::Null, "{r}");
        assert_eq!(r["published"], false);
        assert_eq!(r["automatedActionAllowed"], false);
        assert_eq!(r["refresh"], "refreshed");
        assert_eq!(r["snapshot"]["windows"][0]["used"], "33");
        assert_eq!(r["degraded"], Value::Null);
    }
    assert!(!h.root().exists(), "{:?}", h.records());
}

#[test]
fn a_sign_in_that_changes_while_claude_runs_is_filed_under_neither_seat() {
    let switch = |h: &Home| {
        let to = h.sign_in("org-2", "Side Lab");
        fs::write(h.work().join("switch-to.json"), to).unwrap();
    };
    let h = Home::new();
    switch(&h);
    let r = &h.read(&["--wait"])["results"][0];
    assert_eq!(r["degraded"], "identity_changed", "{r}");
    assert_eq!(
        (&r["published"], &r["refresh"]),
        (&json!(false), &json!("failed"))
    );
    assert_eq!(r["snapshot"], Value::Null);
    assert!(!h.root().exists(), "{:?}", h.records());

    // a record that was there stays as it was, to the byte
    let h = Home::new();
    h.read(&["--wait"]);
    // (without its check, so that claude is asked again at once)
    let (path, text) = h.records().remove(0);
    let mut record: Value = serde_json::from_str(&text).unwrap();
    record["checks"] = json!([]);
    fs::write(&path, record.to_string()).unwrap();
    let before = h.records();
    switch(&h);
    let r = &h.read(&["--wait", "--max-age", "0"])["results"][0];
    assert_eq!(h.runs(), 2);
    assert_eq!(r["degraded"], "identity_changed", "{r}");
    assert_eq!(r["published"], false);
    assert_eq!(h.records(), before);
}

#[test]
fn reading_the_files_makes_no_folder_for_them() {
    let h = Home::new();
    // (the command's own folder may be there already: another run of it by this user)
    let own = user_temp_lock_root().unwrap().with_file_name("cli");
    let there = own.exists();
    let mut c = bare(&["read", "--json", "--cached-only"]);
    c.arg("--home").arg(&h.dir);
    let v = answer(c.output().unwrap());
    assert_eq!(v["results"][0]["snapshot"], Value::Null);
    assert_eq!(own.exists(), there);
    assert!(!h.root().exists());
}

#[test]
fn one_folder_and_one_product_can_be_picked() {
    let h = Home::new();
    h.profile(".claude-team", "org-2", "Team Org");
    fs::create_dir_all(h.dir.join(".codex/sessions")).unwrap();
    assert_eq!(h.read(&[])["results"].as_array().unwrap().len(), 3);
    let team = h.dir.join(".claude-team").display().to_string();
    let v = h.read(&["--config-dir", &team]);
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    assert_eq!(v["results"][0]["seatKey"], h.seat("org-2").as_str());
    let v = h.read(&["--product", "codex"]);
    assert_eq!(v["results"][0]["product"], "codex");
    assert_eq!(v["results"][0]["automatedActionAllowed"], false);
    assert_eq!(h.read(&["--vendor", "google"])["results"], json!([]));
}

#[test]
fn a_reading_nobody_can_attribute_is_shown_and_not_kept() {
    let h = Home::new();
    fs::write(h.work().join(".claude.json"), "{}").unwrap();
    let work = h.work().display().to_string();
    let r = &h.read(&["--wait", "--config-dir", &work])["results"][0];
    assert_eq!(
        (&r["seatKey"], &r["published"]),
        (&Value::Null, &json!(false))
    );
    assert_eq!(r["snapshot"]["windows"][0]["used"], "33");
    assert_eq!(r["automatedActionAllowed"], false);
    assert!(!h.root().exists());
}

#[test]
fn twenty_at_once_ask_once() {
    let h = Home::new();
    let started = Instant::now();
    let children: Vec<_> = (0..20)
        .map(|_| {
            h.command(&["--wait", "--timeout", "20"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut refreshed = 0;
    for c in children {
        let v = answer(c.wait_with_output().unwrap());
        let r = &v["results"][0];
        assert_eq!(r["snapshot"]["windows"][0]["used"], "33", "{r}");
        refreshed += usize::from(r["refresh"] == "refreshed");
    }
    assert_eq!((h.runs(), refreshed), (1, 1));
    assert!(started.elapsed() < Duration::from_secs(20));
    // and from the files alone each has its answer at once
    let children: Vec<_> = (0..20)
        .map(|_| {
            let mut c = h.command(&["--cached-only"]);
            c.stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for c in children {
        let v = answer(c.wait_with_output().unwrap());
        assert_eq!(v["results"][0]["snapshot"]["windows"][0]["used"], "33");
    }
    assert_eq!(h.runs(), 1);
}

#[test]
fn a_hanging_claude_is_given_its_time_and_no_more() {
    let h = Home::new();
    fs::write(h.work().join("mode"), "hang").unwrap();
    let started = Instant::now();
    let r = &h.read(&["--wait", "--timeout", "1"])["results"][0];
    assert_eq!(r["checks"][0]["failureStage"], "timeout");
    // its time, and the steps of stopping one that ignores SIGTERM
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    for pid in ["pid.txt", "helper.txt"] {
        assert!(!alive(&h.note(pid)), "{pid}");
    }
}

#[test]
fn a_signal_takes_the_child_along() {
    for (signal, code) in [("TERM", 143), ("INT", 130)] {
        let h = Home::new();
        fs::write(h.work().join("mode"), "hang").unwrap();
        let mut c = h.command(&["--wait"]);
        let child = c
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while h.note("helper.txt").trim().is_empty() {
            assert!(Instant::now() < until, "the fake claude never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let told = Instant::now();
        let pid = child.id().to_string();
        assert!(Command::new("kill")
            .args(["-s", signal, &pid])
            .status()
            .unwrap()
            .success());
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(code), "{signal}");
        assert!(
            told.elapsed() < Duration::from_secs(4),
            "{:?}",
            told.elapsed()
        );
        assert!(o.stdout.is_empty(), "an answer nobody waits for");
        assert!(!h.root().exists(), "{signal}: {:?}", h.records());
        std::thread::sleep(Duration::from_millis(100));
        for pid in ["pid.txt", "helper.txt"] {
            assert!(!alive(&h.note(pid)), "{signal}: {pid}");
        }
    }
}

#[test]
fn a_throwaway_home_is_not_where_it_looks() {
    let h = Home::new();
    let trap = "claude-only-in-the-throwaway-home";
    h.profile(&format!(".{trap}"), "org-2", "Team Org");
    // no --home: the real user's own is looked at (its files, no more), whoever that is here
    let o = bare(&["discover", "--json"])
        .env("HOME", &h.dir)
        .output()
        .unwrap();
    assert!(o.status.success());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["sources"].is_array());
    assert!(!text(&o.stdout).contains(trap));
    let v = answer(
        bare(&["discover", "--json", "--home"])
            .arg(&h.dir)
            .output()
            .unwrap(),
    );
    assert_eq!(v["sources"].as_array().unwrap().len(), 2);
}

#[test]
fn nothing_private_is_in_any_output_or_record() {
    let h = Home::new();
    let mut out = String::new();
    for more in [&["--wait"][..], &["--cached-only"]] {
        out += &text(&h.command(more).output().unwrap().stdout);
    }
    let mut files = vec![h.root()];
    while let Some(p) = files.pop() {
        if p.is_dir() {
            files.extend(fs::read_dir(&p).unwrap().flatten().map(|e| e.path()));
        } else {
            out += &fs::read_to_string(&p).unwrap();
        }
    }
    assert!(out.matches(h.seat("org-1").as_str()).count() >= 3);
    let place = h.dir.display().to_string();
    for private in [
        "example.com",
        "ann",
        "Side Lab",
        ".claude-work",
        "org-1",
        &h.account,
        &place,
    ] {
        assert!(!out.contains(private), "{private}");
    }
}
