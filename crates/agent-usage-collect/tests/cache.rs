//! The shared cache: atomic writes, lock contention between threads and between processes,
//! the shared backoff, readers under 5 ms.

mod common;

use agent_usage_collect::cache::{Cache, Policy, Served};
use agent_usage_collect::file::Entry;
use agent_usage_collect::Clock;
use agent_usage_model::model::Usage;
use common::{FakeClock, TempDir, NOW};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn good(key: &str, at: f64, five: f64) -> Entry {
    let mut u = Usage::empty(at, "Anthropic");
    u.five_hour = Some(five);
    u.weekly = Some(10.0);
    Entry::new(key, "ok", Some(&u), at)
}

#[test]
fn an_entry_round_trips_owner_only_and_leaves_nothing_behind() {
    let dir = TempDir::new("cache-rt");
    let cache = Cache::open(dir.path().join("c")).unwrap();
    assert_eq!(
        std::fs::metadata(cache.dir()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    cache.write(&good("acct-1/org-1", NOW, 41.0)).unwrap();
    let path = cache.path("acct-1/org-1").unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let e = cache.read("acct-1/org-1", NOW).unwrap();
    assert_eq!(e.usage().unwrap().five_hour, Some(41.0));
    let names: Vec<String> = std::fs::read_dir(cache.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["acct-1%2forg-1.json".to_string()],
        "no temporary file left"
    );
    assert!(cache.read("other", NOW).is_none());
    cache.remove("acct-1/org-1").unwrap();
    assert!(cache.read("acct-1/org-1", NOW).is_none());
    cache.remove("acct-1/org-1").unwrap(); // already gone: fine
}

#[test]
fn the_file_holds_no_token_and_is_a_contract_record() {
    let dir = TempDir::new("cache-file");
    let cache = Cache::open(dir.path()).unwrap();
    cache.write(&good("main", NOW, 5.0)).unwrap();
    let text = std::fs::read_to_string(cache.path("main").unwrap()).unwrap();
    assert!(!text.to_lowercase().contains("token") && !text.contains("sk-"));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["state"], "ok");
    assert_eq!(v["fiveHour"], 5.0);
    assert_eq!(v["cache"]["version"], 1);
    // and the model's own decoder reads it as a status record
    let rec = agent_usage_model::record::StatusRecord::decode(&v, NOW).unwrap();
    assert_eq!(rec.five_hour, Some(5.0));
}

#[test]
fn readers_never_see_half_a_write_and_take_under_5_ms() {
    let dir = TempDir::new("cache-atomic");
    let cache = Arc::new(Cache::open(dir.path()).unwrap());
    cache.write(&good("main", NOW, 1.0)).unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (c, stop) = (cache.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut i = 0.0;
            while !stop.load(Ordering::Relaxed) {
                i += 1.0;
                c.write(&good("main", NOW + i, i % 100.0)).unwrap();
            }
        })
    };
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let c = cache.clone();
            std::thread::spawn(move || {
                for _ in 0..400 {
                    assert!(
                        c.read("main", NOW + 1000.0).is_some(),
                        "a half-written entry was seen"
                    );
                }
            })
        })
        .collect();
    for r in readers {
        r.join().unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();

    // speed, with no writer: the median read
    let mut times: Vec<Duration> = (0..200)
        .map(|_| {
            let t = Instant::now();
            cache.read("main", NOW + 1000.0).unwrap();
            t.elapsed()
        })
        .collect();
    times.sort();
    assert!(
        times[100] < Duration::from_millis(5),
        "median read {:?}",
        times[100]
    );
}

#[test]
fn a_young_good_entry_is_served_and_an_old_one_is_fetched_once() {
    let dir = TempDir::new("cache-refresh");
    let cache = Cache::open(dir.path()).unwrap();
    let clock = FakeClock::new(NOW);
    let fetches = AtomicUsize::new(0);
    let fetch = || {
        fetches.fetch_add(1, Ordering::SeqCst);
        good("x", clock.now(), 50.0)
    };
    let p = Policy::default();
    let r = cache.refresh("main", &p, &*clock, fetch);
    assert_eq!(r.served, Served::Fetched);
    clock.advance(30.0);
    let r = cache.refresh("main", &p, &*clock, fetch);
    assert_eq!(r.served, Served::Cache);
    assert_eq!(r.entry.usage().unwrap().five_hour, Some(50.0));
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    clock.advance(40.0); // 70 s old: past max_age
    let r = cache.refresh("main", &p, &*clock, fetch);
    assert_eq!(r.served, Served::Fetched);
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
    assert_eq!(r.entry.key, "main");
}

#[test]
fn a_shared_backoff_is_honoured_unless_a_refresh_was_asked_for() {
    let dir = TempDir::new("cache-backoff");
    let cache = Cache::open(dir.path()).unwrap();
    let clock = FakeClock::new(NOW);
    let mut busy = Entry::new("main", "rateLimited", None, NOW - 100.0);
    busy.record.next_try = Some(NOW + 120.0);
    cache.write(&busy).unwrap();
    let fetches = AtomicUsize::new(0);
    let fetch = || {
        fetches.fetch_add(1, Ordering::SeqCst);
        good("main", clock.now(), 9.0)
    };
    let r = cache.refresh("main", &Policy::default(), &*clock, fetch);
    assert_eq!(r.served, Served::Cache);
    assert_eq!(r.entry.record.state, "rateLimited");
    assert_eq!(fetches.load(Ordering::SeqCst), 0);
    let r = cache.refresh("main", &Policy::forced(), &*clock, fetch);
    assert_eq!(r.served, Served::Fetched);
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
}

#[test]
fn many_threads_asking_at_once_make_one_fetch() {
    let dir = TempDir::new("cache-threads");
    let cache = Arc::new(Cache::open(dir.path()).unwrap());
    let clock = FakeClock::new(NOW);
    let fetches = Arc::new(AtomicUsize::new(0));
    let served: Vec<Served> = (0..8)
        .map(|_| {
            let (cache, clock, fetches) = (cache.clone(), clock.clone(), fetches.clone());
            std::thread::spawn(move || {
                let r = cache.refresh("main", &Policy::default(), &*clock, || {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(300));
                    good("main", NOW, 77.0)
                });
                assert_eq!(r.entry.usage().unwrap().five_hour, Some(77.0));
                r.served
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    assert_eq!(served.iter().filter(|s| **s == Served::Fetched).count(), 1);
    assert_eq!(served.iter().filter(|s| **s == Served::Cache).count(), 7);
}

#[test]
fn a_lock_held_too_long_means_a_fetch_for_oneself_and_nothing_shared() {
    let dir = TempDir::new("cache-timeout");
    let cache = Cache::open(dir.path()).unwrap();
    let clock = FakeClock::new(NOW);
    let _held = cache.lock("main", Duration::from_secs(1)).unwrap();
    let p = Policy {
        lock_wait: Duration::from_millis(100),
        ..Policy::default()
    };
    let r = cache.refresh("main", &p, &*clock, || good("main", NOW, 3.0));
    assert_eq!(r.served, Served::FetchedUnshared);
    assert!(r.problem.unwrap().contains("lock"));
    assert!(
        cache.read("main", NOW).is_none(),
        "nothing was written without the lock"
    );
}

#[test]
fn an_unwritable_folder_still_gets_its_numbers() {
    let dir = TempDir::new("cache-ro");
    let cache = Cache::open(dir.path().join("c")).unwrap();
    let clock = FakeClock::new(NOW);
    // the lock file is made first; then the folder is closed to writes
    drop(cache.lock("main", Duration::from_secs(1)).unwrap());
    std::fs::set_permissions(cache.dir(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let r = cache.refresh("main", &Policy::default(), &*clock, || {
        good("main", NOW, 4.0)
    });
    std::fs::set_permissions(cache.dir(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r.entry.usage().unwrap().five_hour, Some(4.0));
    assert_eq!(r.served, Served::FetchedUnshared);
    assert!(r.problem.unwrap().contains("write"));
}

// -- two processes -------------------------------------------------------------------------
//
// The tests below start copies of this test binary as helpers: the helper is the
// `child_process` test, which does nothing unless AU_CACHE_CHILD says what to do.

#[test]
fn child_process() {
    let Ok(role) = std::env::var("AU_CACHE_CHILD") else {
        return;
    };
    let dir = std::env::var("AU_CACHE_DIR").unwrap();
    let cache = Cache::open(&dir).unwrap();
    let clock = FakeClock::new(NOW);
    match role.as_str() {
        "refresh" => {
            let counter = std::env::var("AU_CACHE_COUNTER").unwrap();
            let r = cache.refresh("main", &Policy::default(), &*clock, || {
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&counter)
                    .unwrap();
                writeln!(f, "fetch {}", std::process::id()).unwrap();
                std::thread::sleep(Duration::from_millis(700));
                good("main", NOW, 61.0)
            });
            println!(
                "RESULT {:?} {:?}",
                r.served,
                r.entry.usage().unwrap().five_hour
            );
        }
        "hold" => {
            let _g = cache.lock("main", Duration::from_secs(5)).unwrap();
            println!("LOCKED");
            std::io::stdout().flush().unwrap();
            std::thread::sleep(Duration::from_secs(60));
        }
        other => panic!("unknown role {other}"),
    }
}

fn child(dir: &TempDir, role: &str, counter: Option<&std::path::Path>) -> std::process::Child {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([
        "--exact",
        "child_process",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("AU_CACHE_CHILD", role)
    .env("AU_CACHE_DIR", dir.path())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    if let Some(p) = counter {
        c.env("AU_CACHE_COUNTER", p);
    }
    c.spawn().unwrap()
}

#[test]
fn four_processes_asking_at_once_make_one_fetch() {
    let dir = TempDir::new("cache-procs");
    let counter = dir.path().join("fetches.txt");
    let cache_dir = TempDir::new("cache-procs-dir");
    let children: Vec<_> = (0..4)
        .map(|_| child(&cache_dir, "refresh", Some(&counter)))
        .collect();
    let mut results = Vec::new();
    for c in children {
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        // (the harness prints "test child_process ... " before the test's own output)
        let at = text
            .find("RESULT")
            .unwrap_or_else(|| panic!("no result in {text:?}"));
        results.push(text[at..].lines().next().unwrap().to_string());
    }
    let fetches = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(fetches.lines().count(), 1, "fetches: {fetches}");
    assert_eq!(
        results.iter().filter(|r| r.contains("Fetched ")).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results.iter().filter(|r| r.contains("Cache")).count(),
        3,
        "{results:?}"
    );
    assert!(results.iter().all(|r| r.contains("Some(61.0)")));
}

#[test]
fn a_lock_dies_with_its_process() {
    let dir = TempDir::new("cache-die");
    let mut holder = child(&dir, "hold", None);
    let mut lines = BufReader::new(holder.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("LOCKED") {
        line.clear();
        assert!(
            lines.read_line(&mut line).unwrap() > 0,
            "the helper never locked"
        );
    }
    let cache = Cache::open(dir.path()).unwrap();
    let busy = cache.lock("main", Duration::from_millis(150)).unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::TimedOut);
    holder.kill().unwrap();
    holder.wait().unwrap();
    let t = Instant::now();
    cache
        .lock("main", Duration::from_secs(2))
        .expect("the lock went with its process");
    assert!(t.elapsed() < Duration::from_secs(1));
}
