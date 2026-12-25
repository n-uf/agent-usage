//! The streaming read of `.claude.json` against `serde_json` reading the same bytes whole.

use agent_usage_model::claude::oauth_account::{
    parse_claude_oauth_account, parse_claude_oauth_account_bytes,
    parse_claude_oauth_account_reader, ClaudeOauthAccount,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, Read};
use std::time::{Duration, Instant};

/// The parser the scan took the place of: the oracle.
fn reference(file: &[u8]) -> Option<ClaudeOauthAccount> {
    #[derive(Deserialize)]
    struct Record {
        #[serde(rename = "oauthAccount")]
        oauth_account: Option<Value>,
    }
    let record: Record = serde_json::from_slice(file).ok()?;
    parse_claude_oauth_account(&json!({ "oauthAccount": record.oauth_account? }))
}

/// Gives a few bytes at a time, each time after an interrupted read, and notes the most it was
/// ever asked for.
struct Dribble<'a> {
    rest: &'a [u8],
    step: usize,
    interrupted: bool,
    most_asked: usize,
}

impl<'a> Dribble<'a> {
    fn new(rest: &'a [u8], step: usize) -> Dribble<'a> {
        Dribble {
            rest,
            step,
            interrupted: false,
            most_asked: 0,
        }
    }
}

impl Read for Dribble<'_> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        self.most_asked = self.most_asked.max(into.len());
        self.interrupted = !self.interrupted;
        if self.interrupted {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = self.step.min(into.len()).min(self.rest.len());
        into[..n].copy_from_slice(&self.rest[..n]);
        self.rest = &self.rest[n..];
        Ok(n)
    }
}

fn shown(file: &[u8]) -> String {
    String::from_utf8_lossy(&file[..file.len().min(300)]).into_owned()
}

fn same_as_reference(file: &[u8]) {
    let expected = reference(file);
    let whole = parse_claude_oauth_account_bytes(file);
    assert_eq!(whole, expected, "{}", shown(file));
    for step in [1, 7] {
        let pieces = parse_claude_oauth_account_reader(Dribble::new(file, step));
        assert_eq!(pieces, expected, "in pieces of {step}: {}", shown(file));
    }
}

const ACCOUNT: &str = r#"{"accountUuid":"acct-1","organizationUuid":"org-1","emailAddress":"ann@example.com","organizationName":"Side \"Lab\" {é} \ud83c\udf31"}"#;

/// `before`, the account, `after`, as one object.
fn around(before: &str, after: &str) -> Vec<u8> {
    format!("{{{before}\"oauthAccount\":{ACCOUNT}{after}}}").into_bytes()
}

#[test]
fn what_is_skipped_may_hold_anything_json_does() {
    let skipped = [
        r#""""#,
        r#""a \" quote, a \\ and }]{[ \/ \b\f\n\r\t""#,
        r#""ends in a backslash \\""#,
        r#""é 🌱 \u00e9 \ud83c\udf31""#,
        // checked for their form only, as serde_json does with what it skips
        r#""a lone \ud800 surrogate""#,
        r#""oauthAccount""#,
        "0",
        "-0",
        "12.50",
        "1e9",
        "1E+9",
        "-1.5e-3",
        "1e999999",
        "123456789012345678901234567890",
        "true",
        "false",
        "null",
        "[]",
        "{}",
        "[ [ ] , { } ]",
        r#"{"oauthAccount":{"accountUuid":"nested"},"a":[{"oauthAccount":1}]}"#,
        r#"[1,[2,[3,{"a":{"b":[]}}]]]"#,
    ];
    for value in skipped {
        for file in [
            around(&format!("\"x\":{value},"), ""),
            around("", &format!(",\"x\":{value}")),
            around(&format!(" \r\n\t\"x\" : {value} , "), " \n "),
        ] {
            assert!(reference(&file).is_some(), "{value}");
            same_as_reference(&file);
        }
    }
}

#[test]
fn what_is_not_json_refuses_the_file_wherever_it_is() {
    let broken = [
        "",
        "01",
        "1.",
        ".5",
        "+1",
        "-",
        "1e",
        "1e+",
        "2x",
        "tru",
        "truex",
        "nul",
        "NaN",
        "'a'",
        "\"open",
        "\"\\x\"",
        "\"\\u12\"",
        "\"\\u12g4\"",
        "\"tab\there\"",
        "\"line\nbreak\"",
        "[1,]",
        "[,1]",
        "[1 2]",
        "[1}",
        "{\"a\":1,}",
        "{\"a\" 1}",
        "{a:1}",
        "{1:1}",
        "{\"a\":1]",
        "/* */1",
    ];
    for value in broken {
        for file in [
            around(&format!("\"x\":{value},"), ""),
            around("", &format!(",\"x\":{value}")),
        ] {
            assert_eq!(reference(&file), None, "{value}");
            same_as_reference(&file);
        }
    }
    let whole = around("", "");
    for tail in ["{}", "x", ",", "}", "\0"] {
        same_as_reference(&[&whole[..], tail.as_bytes()].concat());
    }
    same_as_reference(&[&b"\xef\xbb\xbf"[..], &whole].concat());
    same_as_reference(&around("", ","));
}

#[test]
fn the_key_is_matched_however_it_is_written_and_only_once() {
    let escaped = format!("{{\"oauth\\u0041ccount\":{ACCOUNT}}}");
    assert!(reference(escaped.as_bytes()).is_some());
    same_as_reference(escaped.as_bytes());

    // a second one refuses the file, as `serde_json` does for a field: neither wins
    for second in [ACCOUNT, "null", "3", "{}"] {
        for file in [
            around("", &format!(",\"oauthAccount\":{second}")),
            around(&format!("\"oauthAccount\":{second},"), ""),
            around("", &format!(",\"oauth\\u0041ccount\":{second}")),
        ] {
            assert_eq!(reference(&file), None, "{second}");
            same_as_reference(&file);
        }
    }
    // inside it the last of two equal keys wins
    let inner = br#"{"oauthAccount":{"accountUuid":"first","accountUuid":"last"}}"#;
    let got = parse_claude_oauth_account_bytes(inner).unwrap();
    assert_eq!(got.account_uuid.as_deref(), Some("last"));
    same_as_reference(inner);

    let long = "k".repeat(5000);
    for file in [
        br#"{}"#.to_vec(),
        br#"{"oauthaccount":{},"oauthAccountX":{},"":{}}"#.to_vec(),
        around(&format!("\"{long}\":1,"), ""),
        around("\"é\\n\":1,", ""),
        // a top-level key is read, so it has to be text
        around("\"\\ud800\":1,", ""),
        [&b"{\"\xff\":1,"[..], &around("", "")[1..]].concat(),
        br#"{"oauthAccount":null}"#.to_vec(),
        br#"{"oauthAccount":3}"#.to_vec(),
        br#"{"oauthAccount":"x"}"#.to_vec(),
        br#"{"oauthAccount":[{}]}"#.to_vec(),
        br#"{"oauthAccount":{}}"#.to_vec(),
        br#"{"oauthAccount":{"accountUuid":"\ud800"}}"#.to_vec(),
        br#"{"oauthAccount":{"n":1e999999}}"#.to_vec(),
        b"{\"oauthAccount\":{\"accountUuid\":\"\xff\"}}".to_vec(),
    ] {
        same_as_reference(&file);
    }
}

#[test]
fn a_top_level_key_over_1_kb_has_to_be_text_to_its_end() {
    // past what is kept of a key, and in the last case past one buffer too
    for length in [1025, 5000, 40_000] {
        let pad = "k".repeat(length);
        let keyed = |tail: &[u8]| {
            let rest = around("", "");
            [b"{\"", pad.as_bytes(), tail, b"\":1,", &rest[1..]].concat()
        };
        let good: [&[u8]; 4] = [
            b"",
            "é € 🌱".as_bytes(),
            br#"\" \\ \/ \b\f\n\r\t \u0000 \u00e9"#,
            br"\ud83c\udf31",
        ];
        for tail in good {
            let file = keyed(tail);
            assert!(reference(&file).is_some(), "{}", shown(tail));
            same_as_reference(&file);
        }
        let bad: [&[u8]; 15] = [
            b"\xff",
            b"\x80",
            b"\xc3",
            b"\xc0\xaf",
            b"\xe0\x80\x80",
            b"\xed\xa0\x80",
            b"\xf4\x90\x80\x80",
            br"\ud800",
            br"\udc00",
            br"\ud800x",
            br"\ud800\n",
            br"\ud800\u0041",
            br"\u12g4",
            br"\x",
            b"\n",
        ];
        for tail in bad {
            let file = keyed(tail);
            assert_eq!(reference(&file), None, "{}", shown(tail));
            same_as_reference(&file);
        }
    }
}

#[test]
fn every_truncation_and_changed_byte_reads_as_serde_json_reads_it() {
    let file = around(
        r#""numStartups":7,"projects":{"/home/ann/x":{"h":[1.5e-3,-0,true,null,"a\"\u00e9"]}},"#,
        r#","z":[{},[]]"#,
    );
    assert!(reference(&file).is_some());
    for end in 0..=file.len() {
        same_as_reference(&file[..end]);
    }
    let bytes = *b"{}[]\",:\\ \n\x000129.eE+-tfnux/a\x80\xff";
    for at in 0..file.len() {
        let mut removed = file.clone();
        removed.remove(at);
        same_as_reference(&removed);
        for byte in bytes {
            let mut changed = file.clone();
            changed[at] = byte;
            same_as_reference(&changed);
            let mut added = file.clone();
            added.insert(at, byte);
            same_as_reference(&added);
        }
    }
}

#[test]
fn what_is_held_is_bounded() {
    // the file is an object: `serde_json` would take an array as the record's fields in order
    let array = format!("[{ACCOUNT}]");
    assert!(reference(array.as_bytes()).is_some());
    assert_eq!(parse_claude_oauth_account_bytes(array.as_bytes()), None);

    // `oauthAccount` is at most 64 KB as written
    let sized = |bytes: usize| {
        let frame = r#"{"accountUuid":"a","pad":""}"#.len();
        let pad = "p".repeat(bytes - frame);
        format!(r#"{{"oauthAccount":{{"accountUuid":"a","pad":"{pad}"}},"z":1}}"#).into_bytes()
    };
    same_as_reference(&sized(64 << 10));
    assert!(parse_claude_oauth_account_bytes(&sized(64 << 10)).is_some());
    let over = sized((64 << 10) + 1);
    assert!(reference(&over).is_some());
    assert_eq!(parse_claude_oauth_account_bytes(&over), None);

    // 1024 open objects and arrays in one value
    let nested = |depth: usize| {
        let value = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        around(&format!("\"x\":{value},"), "")
    };
    // (the innermost, empty one is not held open)
    same_as_reference(&nested(1025));
    assert!(parse_claude_oauth_account_bytes(&nested(1025)).is_some());
    assert_eq!(parse_claude_oauth_account_bytes(&nested(1026)), None);
    assert_eq!(parse_claude_oauth_account_bytes(&nested(1 << 20)), None);
}

#[test]
fn a_read_that_fails_is_no_record() {
    struct Fails<'a>(&'a [u8]);
    impl Read for Fails<'_> {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            match self.0.read(into)? {
                0 => Err(io::ErrorKind::Other.into()),
                n => Ok(n),
            }
        }
    }
    let file = around("", "");
    assert_eq!(parse_claude_oauth_account_reader(Fails(&file)), None);
}

/// A `.claude.json` as a long-used folder has it: about 16 MB of projects and histories.
fn large(account_first: bool) -> Vec<u8> {
    let prompt = r#"say \"hi\" to {this} [and] that \\ é 🌱 \u00e9\n "#.repeat(20);
    let mut projects = String::with_capacity(17 << 20);
    let mut i = 0;
    while projects.len() < 16 << 20 {
        if i > 0 {
            projects.push(',');
        }
        projects.push_str(&format!(
            "\n    \"/home/ann/project-{i}\": {{\"history\": [{{\"display\": \"{prompt}\", \
             \"pastedContents\": {{}}}}], \"lastCost\": 1.25e-2, \"flags\": [true, false, null, -7]}}"
        ));
        i += 1;
    }
    let projects = format!("\"projects\": {{{projects}\n  }}");
    let account = format!("\"oauthAccount\": {ACCOUNT}");
    let (first, second) = if account_first {
        (account, projects)
    } else {
        (projects, account)
    };
    format!("{{\n  \"numStartups\": 3,\n  {first},\n  {second}\n}}\n").into_bytes()
}

#[test]
fn a_large_file_is_read_in_32_kb_pieces_wherever_the_account_is() {
    for account_first in [true, false] {
        let file = large(account_first);
        assert!(file.len() > 16 << 20);
        let expected = reference(&file);
        assert!(expected.is_some());

        let mut reader = Dribble::new(&file, usize::MAX);
        let started = Instant::now();
        let got = parse_claude_oauth_account_reader(&mut reader);
        let took = started.elapsed();
        println!(
            "{} bytes, account near the {}: {took:?}",
            file.len(),
            if account_first { "start" } else { "end" }
        );
        assert_eq!(got, expected);
        assert_eq!(reader.most_asked, 32 << 10);
        // far above what it takes: only a scan that is not linear gets near
        assert!(took < Duration::from_secs(20), "{took:?}");
        // and what follows the account is still read: a file cut short is no record
        assert_eq!(
            parse_claude_oauth_account_bytes(&file[..file.len() - 2]),
            None
        );
    }
}
