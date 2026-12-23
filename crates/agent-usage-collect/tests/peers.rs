//! What programs of one user find of each other: the file they all lock, whatever environment each
//! was started with, and the seats their peers have readings of.

mod common;

use agent_usage_collect::clock::{Clock, SystemClock};
use agent_usage_collect::lock::FileLock;
use agent_usage_collect::reader_v2::{refresh, Collected, RefreshPolicy};
use agent_usage_collect::store_v2::{record_path, write_record};
use agent_usage_collect::wire_v2::{list_peer_seats, lock_path};
use agent_usage_model::v2::{
    CheckOutcome, CheckV2, RecordV2, RefreshDisposition, SeatKey, Timestamp,
};
use common::{TempDir, NOW};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

fn key(s: &str) -> SeatKey {
    SeatKey::parse(s).unwrap()
}

// -- the lock --------------------------------------------------------------------------------------

/// Not a test of its own: what [`child`] runs in another process. It says the lock's path, and
/// whether it could take the lock, then holds it until its input ends.
#[test]
fn child_that_locks() {
    let Ok(request) = std::env::var("AU_TEST_LOCK_REQUEST") else {
        return;
    };
    let request: Value = serde_json::from_str(&request).unwrap();
    let got = lock_path(&request).unwrap();
    let path = got["path"].as_str().unwrap();
    let held = FileLock::acquire(Path::new(path), Duration::ZERO);
    println!("\nchild: {}", json!({"path": path, "held": held.is_ok()}));
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().lines().count();
}

/// [`child_that_locks`] with `env` over this process's environment.
fn child(request: &Value, env: &[(&str, Option<&str>)]) -> (std::process::Child, Value) {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "child_that_locks", "--nocapture"])
        .env("AU_TEST_LOCK_REQUEST", request.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for (k, v) in env {
        match v {
            Some(v) => c.env(k, v),
            None => c.env_remove(k),
        };
    }
    let mut c = c.spawn().unwrap();
    let said = BufReader::new(c.stdout.as_mut().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|l| Some(serde_json::from_str(l.strip_prefix("child: ")?).unwrap()));
    (c, said.expect("the child said nothing"))
}

#[test]
fn no_environment_moves_the_lock() {
    let request = json!({"seatKey": "anthropic/s-00000000000a11ce", "product": "claude"});
    let here = lock_path(&request).unwrap();
    let path = here["path"].as_str().unwrap();
    assert!(path.ends_with("/n-uf-au/v2/locks/anthropic.s-00000000000a11ce.claude.lock"));
    let folder = here["directory"].as_str().unwrap();
    assert_eq!(Path::new(path).parent(), Some(Path::new(folder)));
    let mode = fs::metadata(folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    let dir = TempDir::new("throwaway");
    let real = dir.path().to_str().unwrap();
    let mut r = 0x9E37_79B9_7F4A_7C15_u64;
    for i in 0..24 {
        r = r.wrapping_mul(0x2545_F491_4F6C_DD1D).rotate_left(17) ^ i;
        let made_up = format!("/nowhere/{r:x}");
        let pick = |n: u64| match n % 6 {
            0 => None,
            1 => Some(""),
            2 => Some("relative/path"),
            3 => Some("/"),
            4 => Some(real),
            _ => Some(made_up.as_str()),
        };
        let env = [
            ("TMPDIR", pick(r)),
            ("HOME", pick(r >> 8)),
            ("TMP", pick(r >> 16)),
            ("TEMP", pick(r >> 24)),
            ("CFFIXED_USER_HOME", pick(r >> 32)),
        ];
        let (mut c, said) = child(&request, &env);
        drop(c.stdin.take());
        assert!(c.wait().unwrap().success());
        assert_eq!(said["path"], path, "{env:?}");
        assert_eq!(said["held"], true, "{env:?}");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The folder is the one the system names for this user, asked in another way.
#[cfg(target_vendor = "apple")]
#[test]
fn the_lock_is_in_the_users_own_temporary_folder() {
    let said = Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .env("TMPDIR", "/nowhere")
        .output()
        .unwrap();
    let base = String::from_utf8(said.stdout).unwrap();
    let got = lock_path(&json!({"seatKey": "openai/named-side", "product": "codex"})).unwrap();
    let want = Path::new(base.trim_end()).join("n-uf-au/v2/locks/openai.named-side.codex.lock");
    assert_eq!(got["path"].as_str().unwrap(), want.to_str().unwrap());
}

/// One holder at a time, in whatever environment each program runs; and it is the lock a refresh
/// waits for.
#[test]
fn who_holds_the_path_keeps_a_refresh_and_the_others_out() {
    let seat = key("anthropic/s-00000000000b0b00");
    let request = json!({"seatKey": seat.as_str(), "product": "claude"});
    let (mut first, said) = child(&request, &[("TMPDIR", Some("/nowhere"))]);
    assert_eq!(said["held"], true);
    let (mut second, said) = child(&request, &[("HOME", Some("/nowhere")), ("TMPDIR", None)]);
    assert_eq!(said["held"], false, "two holders");
    let dir = TempDir::new("holder");
    let own = dir.path().join("own");
    let policy = RefreshPolicy {
        wait: Duration::ZERO,
        ..RefreshPolicy::new("claude_code")
    };
    let ask = |clock: &dyn Clock| {
        let now = Timestamp::from_epoch(clock.now()).unwrap();
        Collected::failed(CheckV2::new("claude_code", CheckOutcome::Offline, now))
    };
    let clock = SystemClock;
    let go = |source: &dyn Fn() -> Collected| {
        refresh(
            &own,
            &[],
            &seat,
            "claude",
            &policy,
            &clock,
            &|| true,
            source,
        )
        .unwrap()
    };
    let got = go(&|| panic!("the source was asked"));
    assert_eq!(got.result.refresh, RefreshDisposition::InProgress);
    for c in [&mut first, &mut second] {
        drop(c.stdin.take());
        assert!(c.wait().unwrap().success());
    }
    let got = go(&|| ask(&clock));
    assert_eq!(got.result.refresh, RefreshDisposition::Failed);
}

#[test]
fn a_lock_is_named_by_its_quota_domain_and_only_by_names() {
    let of = |more: Value| {
        let mut r = json!({"seatKey": "anthropic/s-9de432187002a1d3", "product": "claude"});
        r.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        lock_path(&r)
    };
    let path = of(json!({"quotaDomain": "shared"})).unwrap();
    let path = path["path"].as_str().unwrap();
    assert!(path.ends_with("/anthropic.s-9de432187002a1d3.shared.lock"));
    for bad in [
        json!({"quotaDomain": "../x"}),
        json!({"product": "a/b"}),
        json!({"product": null}),
        json!({"seatKey": "ann@example.com"}),
    ] {
        let e = of(bad.clone()).unwrap_err();
        assert_eq!(e.kind, "badInput", "{bad}");
        assert!(!e.message.contains("ann@") && !e.message.contains("../"));
    }
}

// -- the peers' seats ------------------------------------------------------------------------------

const PERSONAL: &str = "anthropic/s-9de432187002a1d3";
const TEAM: &str = "anthropic/s-00000000000000aa";

fn at(offset: f64) -> String {
    Timestamp::from_epoch(NOW + offset).unwrap().to_string()
}

/// A record of a week that began before now, seen `age` seconds ago.
fn record(seat: &str, product: &str, age: f64) -> RecordV2 {
    RecordV2::from_value_strict(&json!({
        "schemaVersion": 2, "producerVersion": "0", "vendor": key(seat).vendor(),
        "product": product, "seatKey": seat, "credits": [], "checks": [],
        "windows": [{
            "id": "weekly", "scope": "all", "cadence": {"kind": "fixed", "seconds": 604_800},
            "state": "active", "unit": "percent", "used": "40", "limit": "100",
            "resetsAt": at(86_400.0), "observedAt": at(-age), "timeBasis": "source",
            "source": "subscription_api",
        }],
    }))
    .unwrap()
}

fn publish(root: &Path, r: &RecordV2) -> PathBuf {
    assert_eq!(write_record(root, r, &|| true), Ok(true));
    record_path(root, &r.seat_key, &r.product).unwrap()
}

fn seats(req: Value) -> Vec<Value> {
    let got = list_peer_seats(&req).unwrap();
    assert_eq!(got["asOf"], at(0.0));
    got["seats"].as_array().unwrap().clone()
}

fn line(seat: &str, product: &str, age: Value, freshness: Value) -> Value {
    json!({"vendor": key(seat).vendor(), "product": product, "seatKey": seat,
           "ageSeconds": age, "freshness": freshness})
}

#[test]
fn the_peers_seats_are_listed_once_each_in_one_order() {
    let dir = TempDir::new("peers");
    let [own, a, b] = ["own", "a", "b"].map(|n| dir.path().join(n));
    publish(&a, &record(TEAM, "claude", 400.0));
    publish(&a, &record(PERSONAL, "claude", 500.0));
    publish(&b, &record(PERSONAL, "claude", 20.0));
    publish(&b, &record("openai/s-8c26cb906c1d4423", "codex", 1.0));
    // the caller's own seat is not a peer's, also when it lists itself
    publish(&own, &record("anthropic/s-00000000000000bb", "claude", 1.0));
    let expected = [
        line(TEAM, "claude", json!(400), json!("stale")),
        line(PERSONAL, "claude", json!(20), json!("fresh")),
        line(
            "openai/s-8c26cb906c1d4423",
            "codex",
            json!(1),
            json!("fresh"),
        ),
    ];
    let slashed = format!("{}/", own.display());
    for peers in [json!([a, b, own]), json!([slashed, b, a]), json!([b, a, a])] {
        let got = seats(json!({"now": NOW, "ownerRoot": own, "peerRoots": peers}));
        assert_eq!(got, expected);
    }
    let got = seats(json!({"now": NOW, "peerRoots": [a], "maxAgeSecs": 450}));
    let freshness: Vec<_> = got.iter().map(|s| s["freshness"].clone()).collect();
    assert_eq!(freshness, ["fresh", "stale"]);
}

#[test]
fn only_a_verified_seat_with_a_record_that_counts_is_listed() {
    let dir = TempDir::new("invalid");
    let peer = dir.path().join("peer");
    let good = publish(&peer, &record(PERSONAL, "claude", 10.0));
    // one machine's own profile, and a name an operator gave
    for unproven in ["anthropic/local-9de432187002a1d3", "anthropic/named-side"] {
        publish(&peer, &record(unproven, "claude", 10.0));
    }
    let file = |seat: &str| record_path(&peer, &key(seat), "claude").unwrap();
    // another seat's bytes, no JSON, a link, a name that is no key
    fs::copy(&good, file("anthropic/s-0000000000000001")).unwrap();
    fs::write(file("anthropic/s-0000000000000002"), "{").unwrap();
    symlink(&good, file("anthropic/s-0000000000000003")).unwrap();
    fs::copy(&good, good.with_file_name("notes.json")).unwrap();
    // one that others can write to, one from an hour ahead, and one with nothing in it
    let open = publish(
        &peer,
        &record("anthropic/s-0000000000000004", "claude", 10.0),
    );
    fs::set_permissions(&open, fs::Permissions::from_mode(0o666)).unwrap();
    publish(
        &peer,
        &record("anthropic/s-0000000000000005", "claude", -3_600.0),
    );
    let nothing = RecordV2::new(key("anthropic/s-0000000000000006"), "claude");
    publish(&peer, &nothing);
    let all = json!({"now": NOW, "peerRoots": [peer]});
    let want = line(PERSONAL, "claude", json!(10), json!("fresh"));
    assert_eq!(seats(all.clone()), [want]);

    // a seat somebody tried and got nothing for is known, with no reading
    let mut tried = nothing;
    let checked = Timestamp::from_epoch(NOW - 5.0).unwrap();
    tried.checks = vec![CheckV2::new("claude_code", CheckOutcome::Offline, checked)];
    publish(&peer, &tried);
    let got = seats(all);
    assert_eq!(got.len(), 2);
    let want = line(
        "anthropic/s-0000000000000006",
        "claude",
        Value::Null,
        Value::Null,
    );
    assert_eq!(got[0], want);
}

#[test]
fn a_listing_follows_no_link_and_makes_nothing() {
    let dir = TempDir::new("untouched");
    let peer = dir.path().join("peer");
    publish(&peer, &record(PERSONAL, "claude", 10.0));
    let link = dir.path().join("link");
    symlink(&peer, &link).unwrap();
    let inner = dir.path().join("inner");
    fs::create_dir(&inner).unwrap();
    symlink(peer.join("readings"), inner.join("readings")).unwrap();
    let missing = dir.path().join("missing");
    let got = seats(json!({"now": NOW, "peerRoots": [link, inner, missing]}));
    assert_eq!(got, [Value::Null; 0]);
    assert!(!missing.exists());
    assert_eq!(fs::read_dir(&inner).unwrap().count(), 1);
    for bad in [
        json!({"now": NOW}),
        json!({"now": NOW, "peerRoots": "x"}),
        json!({"now": NOW, "peerRoots": ["relative"]}),
        json!({"peerRoots": []}),
    ] {
        assert_eq!(list_peer_seats(&bad).unwrap_err().kind, "badInput", "{bad}");
    }
}
