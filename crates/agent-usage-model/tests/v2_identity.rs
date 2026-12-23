//! `contract/v2/fixtures/identity.json`, and what must hold of every key.

mod v2_common;

use agent_usage_model::claude::oauth_account::{
    bracket_verify_claude, bracket_verify_claude_among, parse_claude_oauth_account,
    parse_claude_oauth_account_bytes, ClaudeOauthAccount, ClaudeProcessAccount,
};
use agent_usage_model::sha256::sha256_hex;
use agent_usage_model::v2::seat::{canonical_id, SeatKind};
use agent_usage_model::v2::{
    local_seat_key, named_seat_key, seat_key, seat_key_verified, SeatKey, SeatKeyError,
};
use serde_json::Value;
use std::collections::BTreeMap;
use v2_common::{fixture, list, text, Random};

type Make = fn(&str, &str, Option<&str>) -> Result<SeatKey, SeatKeyError>;

fn key_of(make: Make, input: &Value) -> Result<String, String> {
    make(
        text(input, "vendor"),
        text(input, "accountId"),
        input["organizationId"].as_str(),
    )
    .map(|k| k.to_string())
    .map_err(|e| e.code().to_string())
}

fn expected(case: &Value) -> Result<String, String> {
    match case["seatKey"].as_str() {
        Some(k) => Ok(k.to_string()),
        None => Err(text(case, "error").to_string()),
    }
}

#[test]
fn the_vectors_and_the_pairs_hold() {
    let f = fixture("identity.json");
    for v in list(&f, "vectors") {
        assert_eq!(
            sha256_hex(text(v, "preimage").as_bytes()),
            text(v, "sha256")
        );
        assert_eq!(key_of(seat_key, &v["input"]), expected(v));
    }
    let pairs = list(&f, "pairs");
    for p in pairs {
        let (a, b) = (key_of(seat_key, &p["a"]), key_of(seat_key, &p["b"]));
        assert_eq!(a.as_deref(), Ok(text(p, "keyA")), "{}", p["name"]);
        assert_eq!(b.as_deref(), Ok(text(p, "keyB")), "{}", p["name"]);
        assert_eq!(a == b, p["same"] == true, "{}", p["name"]);
    }
    // the six that every implementation must have, the last of them in two halves
    for name in ["1", "2", "3", "4", "5", "6a", "6b"] {
        assert!(pairs.iter().any(|p| p["name"] == name), "pair {name}");
    }
}

#[test]
fn what_is_no_identity_is_refused() {
    let f = fixture("identity.json");
    for c in list(&f, "refused") {
        assert_eq!(key_of(seat_key, &c["input"]), expected(c), "{}", c["name"]);
    }
    for c in list(&f, "publishing") {
        assert_eq!(
            key_of(seat_key_verified, &c["input"]),
            expected(c),
            "{}",
            c["name"]
        );
    }
}

#[test]
fn local_and_named_keys() {
    let f = fixture("identity.json");
    for c in list(&f, "local") {
        let i = &c["input"];
        let got = local_seat_key(
            text(i, "machineId"),
            text(i, "vendor"),
            text(i, "product"),
            text(i, "profile"),
        );
        if let Ok(k) = &got {
            assert_eq!(k.kind(), SeatKind::Local);
            assert!(!k.as_str().contains(text(i, "machineId")));
        }
        assert_eq!(
            got.map(|k| k.to_string()).map_err(|e| e.code().to_string()),
            expected(c)
        );
    }
    for c in list(&f, "named") {
        let i = &c["input"];
        let got = named_seat_key(text(i, "vendor"), text(i, "slug"));
        assert_eq!(
            got.map(|k| k.to_string()).map_err(|e| e.code().to_string()),
            expected(c)
        );
    }
}

#[test]
fn the_grammar_of_a_key_is_what_a_path_may_hold() {
    let f = fixture("identity.json");
    for k in list(&f["keys"], "valid") {
        let k = k.as_str().unwrap();
        let parsed = SeatKey::parse(k).unwrap();
        assert_eq!(format!("{}/{}", parsed.vendor(), parsed.file_stem()), k);
    }
    for k in list(&f["keys"], "invalid") {
        let k = k.as_str().unwrap();
        assert_eq!(SeatKey::parse(k), Err(SeatKeyError::InvalidKey), "{k:?}");
    }
}

#[test]
fn a_reading_is_attributed_by_all_three_points_or_not_at_all() {
    let f = fixture("identity.json");
    for c in list(&f, "bracket") {
        let pre = parse_claude_oauth_account(&c["pre"]);
        let post = parse_claude_oauth_account(&c["post"]);
        let process = c["process"].as_object().map(|p| ClaudeProcessAccount {
            email: p.get("email").and_then(Value::as_str).map(str::to_string),
            organization_name: p
                .get("organization")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
        let others: Vec<_> = list(c, "others")
            .iter()
            .filter_map(parse_claude_oauth_account)
            .collect();
        let got =
            bracket_verify_claude_among(pre.as_ref(), process.as_ref(), post.as_ref(), &others);
        // neither the result nor any debug print of the parts names anyone
        for shown in [format!("{got:?}"), format!("{pre:?} {process:?}")] {
            assert!(!shown.contains("example.com") && !shown.contains("Sample Org"));
        }
        if others.is_empty() {
            let alone = bracket_verify_claude(pre.as_ref(), process.as_ref(), post.as_ref());
            assert_eq!(alone, got);
        }
        assert_eq!(
            got.map(|k| k.to_string()).map_err(|e| e.code().to_string()),
            expected(c),
            "{}",
            c["name"]
        );
    }
}

#[test]
fn labels_are_the_same_with_white_space_round_them() {
    let account = |organization: &str, name: Option<&str>| ClaudeOauthAccount {
        account_uuid: Some("acct-1".into()),
        organization_uuid: Some(organization.into()),
        email: Some("ann@example.com".into()),
        organization_name: name.map(str::to_string),
    };
    let own = account("org-1", Some("Sample Org"));
    let process = ClaudeProcessAccount {
        email: Some("Ann@example.com ".into()),
        organization_name: Some("Sample Org\n".into()),
    };
    let among = |other| {
        bracket_verify_claude_among(Some(&own), Some(&process), Some(&own), &[other])
            .map(|_| ())
            .map_err(|e| e.code())
    };
    // what the process said fits this one as well as the folder's own
    let twin = account("org-2", Some(" Sample Org\t"));
    assert_eq!(among(twin), Err("ambiguous_labels"));
    assert_eq!(among(account("org-1", Some(" Sample Org\t"))), Ok(()));
    assert_eq!(among(account("org-2", Some("Sample  Org"))), Ok(()));
    assert_eq!(among(account("org-2", None)), Ok(()));
}

#[test]
fn the_record_is_found_in_a_file_full_of_other_things() {
    let file = br#"{"projects": {"/home/ann/x": {"history": [1, {"oauthAccount": "no"}]}},
        "oauthAccount": {"accountUuid": " acct-1 ", "organizationUuid": "org-1", "emailAddress": ""},
        "z": null}"#;
    let a = parse_claude_oauth_account_bytes(file).unwrap();
    assert_eq!(a.account_uuid.as_deref(), Some("acct-1"));
    assert_eq!(a.email, None);
    for bad in [
        &b""[..],
        b"[]",
        b"{}",
        b"{\"oauthAccount\": 3}",
        b"{\"oauthAccount\"",
    ] {
        assert!(parse_claude_oauth_account_bytes(bad).is_none());
    }
}

#[test]
fn two_identities_never_share_a_key_and_one_never_has_two() {
    let alphabet: Vec<char> = "aAbB01/-_.é".chars().collect();
    let vendors = ["anthropic", "openai", "google"];
    let mut r = Random(0x5eed);
    let mut seen: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for _ in 0..20_000 {
        let mut word = |min: u64| -> String {
            let n = min + r.below(6);
            (0..n).map(|_| *r.pick(&alphabet)).collect()
        };
        let (account, organization) = (word(1), word(0));
        let vendor = *r.pick(&vendors);
        let key = seat_key(vendor, &account, Some(&organization)).unwrap();
        assert_eq!(SeatKey::parse(key.as_str()).as_ref(), Ok(&key));
        let identity = (vendor.to_string(), account.clone(), organization.clone());
        let before = seen.insert(key.to_string(), identity.clone());
        assert!(before.is_none() || before == Some(identity), "a collision");
        // white space round an id is the same id
        let padded = format!(" {account}\t");
        assert_eq!(seat_key(vendor, &padded, Some(&organization)), Ok(key));
    }
}

#[test]
fn only_a_uuid_changes_case() {
    let mut r = Random(7);
    for _ in 0..2_000 {
        let hex = |r: &mut Random, n: usize| -> String {
            (0..n)
                .map(|_| *r.pick(b"0123456789abcdefABCDEF") as char)
                .collect()
        };
        let uuid = [8, 4, 4, 4, 12].map(|n| hex(&mut r, n)).join("-");
        assert_eq!(canonical_id(&uuid).unwrap(), uuid.to_lowercase());
        let other = [8, 4, 4, 5, 11].map(|n| hex(&mut r, n)).join("-");
        assert_eq!(canonical_id(&other).unwrap(), other);
    }
}
