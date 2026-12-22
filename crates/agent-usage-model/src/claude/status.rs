//! Claude's own service status: what `https://status.claude.com/api/v2/summary.json` (a public
//! Statuspage feed) says about the parts a reader cares about, and when a failed read may be
//! explained by it.
//!
//! Port of cl_audit's `ClaudeStatus` (parsing and verdicts; the words it shows people are not
//! ported, only whether a sentence exists) and the poll's backoff. No network: the feed's JSON
//! and the time come in.

use crate::json;
use crate::time::{parse_iso, Epoch, DISTANT_PAST};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

/// How well a part works. Ordered by how bad; `Unknown` means "not known".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Level {
    Unknown,
    Operational,
    Maintenance,
    Degraded,
    PartialOutage,
    MajorOutage,
}

impl Level {
    /// The contract's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Unknown => "unknown",
            Level::Operational => "operational",
            Level::Maintenance => "maintenance",
            Level::Degraded => "degraded",
            Level::PartialOutage => "partialOutage",
            Level::MajorOutage => "majorOutage",
        }
    }

    /// The part is not working as it should (planned maintenance is not a fault).
    pub fn is_problem(self) -> bool {
        matches!(
            self,
            Level::Degraded | Level::PartialOutage | Level::MajorOutage
        )
    }

    fn rank(self) -> u8 {
        match self {
            Level::Unknown => 0,
            Level::Operational => 1,
            Level::Maintenance => 2,
            Level::Degraded => 3,
            Level::PartialOutage => 4,
            Level::MajorOutage => 5,
        }
    }
}

/// The active incident: its name as the status page words it, its status and when it started.
#[derive(Clone, Debug, PartialEq)]
pub struct Incident {
    pub name: String,
    pub status: String,
    pub started_at: Option<Epoch>,
}

/// What the status feed says.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeStatus {
    /// The page's overall indicator.
    pub overall: Level,
    /// The page's own sentence for it, cleaned to one line.
    pub overall_text: Option<String>,
    pub claude_code: Level,
    pub claude_ai: Level,
    /// The API that serves usage (api.anthropic.com).
    pub api: Level,
    pub incident: Option<Incident>,
    /// When the feed was fetched.
    pub fetched_at: Epoch,
}

/// The most a summary may be, in bytes.
pub const MAX_BYTES: usize = 2_000_000;
/// Older than this (seconds), nothing says what the service is doing now.
pub const STALE_AFTER: f64 = 30.0 * 60.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    ClaudeCode,
    ClaudeAi,
    Api,
}

/// Which of the three a component's name is, or none (platform.claude.com, Claude for
/// Government...). By the name's words, so a changed suffix or case still matches.
fn part(name: &str) -> Option<Part> {
    let n = json::trim_blanks(name).to_lowercase();
    if n.starts_with("claude code") {
        return Some(Part::ClaudeCode);
    }
    if n == "claude.ai" || n.starts_with("claude.ai ") || n.starts_with("claude.ai(") {
        return Some(Part::ClaudeAi);
    }
    if n.contains("api.anthropic.com")
        || n == "claude api"
        || n.starts_with("claude api ")
        || n.starts_with("claude api(")
        || n == "api"
    {
        return Some(Part::Api);
    }
    None
}

/// `group: true`, or `group: 1` (what Swift's `as? Bool` makes of a JSON `1`).
fn is_group(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        _ => false,
    }
}

fn component_level(s: Option<&str>) -> Level {
    match s.map(str::to_lowercase).as_deref() {
        Some("operational") => Level::Operational,
        Some("degraded_performance") => Level::Degraded,
        Some("partial_outage") => Level::PartialOutage,
        Some("major_outage") => Level::MajorOutage,
        Some("under_maintenance") => Level::Maintenance,
        _ => Level::Unknown,
    }
}

fn worst(levels: &[Level]) -> Level {
    levels
        .iter()
        .copied()
        .fold(None, |best: Option<Level>, l| match best {
            Some(b) if b.rank() >= l.rank() => Some(b),
            _ => Some(l),
        })
        .unwrap_or(Level::Unknown)
}

/// Every character of the Unicode category Cf (format: soft hyphen, the Arabic number signs,
/// zero-width space and joiners, direction marks and overrides, word joiner and invisible
/// operators, the byte order mark, interlinear annotation, the shorthand and musical format
/// controls, the tag characters). As Swift's `CharacterSet.controlCharacters` (Cc and Cf) has
/// them. A dependency-free table, from the Unicode Character Database **15.1** (Unicode 16.0
/// added no Cf character); a Cf character a later Unicode adds has to be added here, and the
/// test `the_format_table_is_the_unicode_category_cf` lists what is expected.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// A control character (Cc), a line or paragraph separator, or an invisible format character
/// (Cf, see [`is_format_char`]): text from outside must not carry any of them onto a line that
/// is drawn. Swift's `CharacterSet.controlCharacters` and `.newlines`, together.
fn is_unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || is_format_char(c)
}

/// Text from outside, made safe to draw on one line: control and invisible format characters
/// and runs of spaces become one space, cut at `limit` characters (grapheme clusters, as Swift's
/// `Character`: an emoji with its modifiers, or a letter with its combining marks, is one and
/// is never cut in half); `None` when nothing is left.
pub fn clean_line(s: &str, limit: usize) -> Option<String> {
    let one: String = s
        .chars()
        .map(|c| if is_unsafe_char(c) { ' ' } else { c })
        .collect();
    let words = one
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if words.is_empty() {
        None
    } else {
        Some(words.graphemes(true).take(limit).collect())
    }
}

impl ClaudeStatus {
    /// The summary feed's text as a status fetched at `now`: `None` when it is longer than
    /// [`MAX_BYTES`] (a feed that size is not the page's), is not JSON, or is not a summary.
    pub fn parse_text(feed: &str, now: Epoch) -> Option<ClaudeStatus> {
        if feed.len() > MAX_BYTES {
            return None;
        }
        ClaudeStatus::parse(&serde_json::from_str(feed).ok()?, now)
    }

    /// The summary feed as a status fetched at `now`. `None` when it is not a summary at all (no
    /// `status` object). Anything inside that is missing or odd is `Unknown`, so a renamed
    /// component or a new field never makes a false outage.
    pub fn parse(feed: &Value, now: Epoch) -> Option<ClaudeStatus> {
        let root = feed.as_object()?;
        let status = json::obj(root.get("status"))?;
        let overall = match json::string(status.get("indicator"))
            .map(str::to_lowercase)
            .as_deref()
        {
            Some("none") => Level::Operational,
            Some("minor") => Level::Degraded,
            Some("major") => Level::PartialOutage,
            Some("critical") => Level::MajorOutage,
            Some("maintenance") => Level::Maintenance,
            _ => Level::Unknown,
        };
        let (mut code, mut ai, mut api) = (Vec::new(), Vec::new(), Vec::new());
        for c in json::objects(root.get("components")).unwrap_or_default() {
            // a group row is skipped; Swift reads `1` as true here (an `NSNumber` bridged to
            // `Bool`), so `1` is a group and `0` is not
            if is_group(c.get("group")) {
                continue;
            }
            let Some(name) = json::string(c.get("name")) else {
                continue;
            };
            let level = component_level(json::string(c.get("status")));
            match part(name) {
                Some(Part::ClaudeCode) => code.push(level),
                Some(Part::ClaudeAi) => ai.push(level),
                Some(Part::Api) => api.push(level),
                None => {}
            }
        }
        let (claude_code, claude_ai, api) = (worst(&code), worst(&ai), worst(&api));
        let problem: Vec<Part> = [
            (Part::ClaudeCode, claude_code),
            (Part::ClaudeAi, claude_ai),
            (Part::Api, api),
        ]
        .iter()
        .filter(|(_, l)| l.is_problem())
        .map(|(p, _)| *p)
        .collect();
        Some(ClaudeStatus {
            overall,
            overall_text: json::string(status.get("description")).and_then(|d| clean_line(d, 80)),
            claude_code,
            claude_ai,
            api,
            incident: active_incident(
                &json::objects(root.get("incidents")).unwrap_or_default(),
                &problem,
            ),
            fetched_at: now,
        })
    }

    /// Older than 30 minutes at `now`: no screen takes it for what is true now.
    pub fn is_stale(&self, now: Epoch) -> bool {
        now - self.fetched_at > STALE_AFTER
    }

    /// Claude Code, claude.ai or the API is not working as it should (the page's overall
    /// indicator is not used: it also covers the Console, the cloud platforms and Government).
    pub fn has_problem(&self) -> bool {
        [self.claude_code, self.claude_ai, self.api]
            .iter()
            .any(|l| l.is_problem())
    }

    /// One of the three is in a major outage.
    pub fn is_outage(&self) -> bool {
        [self.claude_code, self.claude_ai, self.api].contains(&Level::MajorOutage)
    }

    /// What is wrong, short: the incident's name, else which part and how. `None` while all
    /// three are fine or not known, or when the state is stale.
    pub fn readers_problem(&self, now: Epoch) -> Option<String> {
        (!self.is_stale(now) && self.has_problem()).then(|| self.problem_title())
    }

    fn problem_title(&self) -> String {
        if let Some(i) = &self.incident {
            return i.name.clone();
        }
        let parts = [
            (self.claude_code, "Claude Code"),
            (self.claude_ai, "claude.ai"),
            (self.api, "The Claude API"),
        ];
        let worst = parts.iter().filter(|(l, _)| l.is_problem()).fold(
            None,
            |best: Option<&(Level, &str)>, p| match best {
                Some(b) if b.0.rank() >= p.0.rank() => Some(b),
                _ => Some(p),
            },
        );
        let tail = match worst.map(|w| w.0) {
            Some(Level::Degraded) => " is slower than usual",
            Some(Level::MajorOutage) => " is unavailable",
            _ => " is having problems",
        };
        format!("{}{tail}", worst.map_or("Claude", |w| w.1))
    }

    /// "Claude reports a problem: `title`" (an outage for a major one): the reason a failed
    /// usage read gets; `None` when there is none.
    pub fn failure_reason(&self, now: Epoch) -> Option<String> {
        let words = if self.is_outage() {
            "Claude reports an outage"
        } else {
            "Claude reports a problem"
        };
        self.readers_problem(now).map(|p| format!("{words}: {p}"))
    }
}

/// The incident to name: among the unresolved ones, only one that touches a part that has a
/// problem now, the worse impact first, then the newest. `None` when none does.
fn active_incident(list: &[&json::Obj], problem: &[Part]) -> Option<Incident> {
    struct Candidate {
        incident: Incident,
        impact: u8,
        started: Epoch,
    }
    let mut best: Vec<Candidate> = Vec::new();
    for i in list {
        let status = json::string(i.get("status"))
            .map(str::to_lowercase)
            .unwrap_or_default();
        if ["resolved", "postmortem", "completed"].contains(&status.as_str()) {
            continue;
        }
        let Some(name) = json::string(i.get("name")).and_then(|n| clean_line(n, 120)) else {
            continue;
        };
        let touches = json::objects(i.get("components")).is_some_and(|cs| {
            cs.iter()
                .filter_map(|c| json::string(c.get("name")))
                .any(|n| part(n).is_some_and(|p| problem.contains(&p)))
        });
        // (a components array holding anything but objects reads as none, as in cl_audit)
        if !touches {
            continue;
        }
        let started = json::string(i.get("started_at"))
            .and_then(parse_iso)
            .or_else(|| json::string(i.get("created_at")).and_then(parse_iso));
        let impact = match json::string(i.get("impact"))
            .map(str::to_lowercase)
            .as_deref()
        {
            Some("minor") => 1,
            Some("major") => 2,
            Some("critical") => 3,
            _ => 0,
        };
        best.push(Candidate {
            incident: Incident {
                name,
                status: if status.is_empty() {
                    "investigating".into()
                } else {
                    status
                },
                started_at: started,
            },
            impact,
            started: started.unwrap_or(DISTANT_PAST),
        });
    }
    let mut chosen: Option<Candidate> = None;
    for c in best {
        let replace = match &chosen {
            None => true,
            Some(b) => (b.impact, b.started) < (c.impact, c.started),
        };
        if replace {
            chosen = Some(c);
        }
    }
    chosen.map(|c| c.incident)
}

/// The wait (seconds) before the next poll of the status feed after `failures` in a row: 5
/// minutes while it works, a minute after the first failure (the Mac may only be waking, with
/// no network yet), then 10 and 20 minutes, then 30.
pub fn poll_backoff(failures: i64) -> f64 {
    match failures {
        i64::MIN..=0 => 300.0,
        1 => 60.0,
        2 => 600.0,
        3 => 1200.0,
        _ => 1800.0,
    }
}

/// A read that failed on the service's side, the only kind Claude's status may explain: busy
/// (429), an HTTP 5xx or a reply that was not usage. Never the Mac's own failures (no
/// connection, a timeout, a captive portal, the sign-in to ask with gone) or a 4xx or a
/// sign-in state. `state` is the record's `state` word.
pub fn service_side(state: &str) -> bool {
    if state == "rateLimited" || state == "failed(\"unexpected reply\")" {
        return true;
    }
    let (head, tail) = ("failed(\"HTTP ", "\")");
    let Some(code) = state.strip_prefix(head).and_then(|s| s.strip_suffix(tail)) else {
        return false;
    };
    code.chars().count() == 3 && code.starts_with('5') && code.parse::<i64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_side_words() {
        assert!(service_side("rateLimited"));
        assert!(service_side("failed(\"HTTP 503\")"));
        assert!(!service_side("failed(\"HTTP 404\")"));
        assert!(!service_side("failed(\"offline\")"));
        assert!(!service_side("expired"));
    }

    #[test]
    fn backoff() {
        assert_eq!(poll_backoff(1), 60.0);
        assert_eq!(poll_backoff(9), 1800.0);
    }

    #[test]
    fn one_line() {
        assert_eq!(
            clean_line("Errors  on\nClaude   Code", 120).as_deref(),
            Some("Errors on Claude Code")
        );
        assert_eq!(clean_line("  \n ", 10), None);
    }

    #[test]
    fn invisible_format_characters_are_spaces() {
        let hostile = "A\u{200B}B\u{202E}C\u{2060}D\u{FEFF}E\u{200F}F\u{2064}G\u{202A}H";
        assert_eq!(clean_line(hostile, 80).as_deref(), Some("A B C D E F G H"));
        assert_eq!(clean_line("\u{200B}\u{FEFF}", 80), None);
        // an ordinary non-ASCII letter is left alone
        assert_eq!(clean_line("Dégradé", 80).as_deref(), Some("Dégradé"));
    }

    /// Unicode 15.1's category Cf, as ranges (checked against the Unicode Character Database).
    const CF: &[(u32, u32)] = &[
        (0xAD, 0xAD),
        (0x600, 0x605),
        (0x61C, 0x61C),
        (0x6DD, 0x6DD),
        (0x70F, 0x70F),
        (0x890, 0x891),
        (0x8E2, 0x8E2),
        (0x180E, 0x180E),
        (0x200B, 0x200F),
        (0x202A, 0x202E),
        (0x2060, 0x2064),
        (0x2066, 0x206F),
        (0xFEFF, 0xFEFF),
        (0xFFF9, 0xFFFB),
        (0x110BD, 0x110BD),
        (0x110CD, 0x110CD),
        (0x13430, 0x1343F),
        (0x1BCA0, 0x1BCA3),
        (0x1D173, 0x1D17A),
        (0xE0001, 0xE0001),
        (0xE0020, 0xE007F),
    ];

    #[test]
    fn the_cut_is_in_characters_as_swift_counts_them() {
        // a family emoji is 7 scalars and one Character; an e with an accent as two scalars
        // is one; a flag is two scalars and one
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        // (the joiners are Cf and are spaces: the sequence cannot arrive whole in a line, so
        // the joined emoji is tested through the cut alone, on text with no joiner)
        let flags = "\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}\u{1F1E9}\u{1F1EA}";
        assert_eq!(flags.chars().count(), 6);
        assert_eq!(
            clean_line(flags, 2).as_deref(),
            Some("\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}")
        );
        let accents = "e\u{301}e\u{301}e\u{301}e\u{301}";
        assert_eq!(accents.chars().count(), 8);
        assert_eq!(
            clean_line(accents, 3).as_deref(),
            Some("e\u{301}e\u{301}e\u{301}")
        );
        // a skin tone modifier stays with its emoji
        let thumbs = "\u{1F44D}\u{1F3FD}\u{1F44D}\u{1F3FD}";
        assert_eq!(clean_line(thumbs, 1).as_deref(), Some("\u{1F44D}\u{1F3FD}"));
        // plain text is cut as before, spaces counting as one each
        assert_eq!(clean_line("abc def", 5).as_deref(), Some("abc d"));
        assert_eq!(clean_line("abc", 0), Some(String::new()));
        assert_eq!(clean_line("abc", 10).as_deref(), Some("abc"));
        // the joiner is a format character: the family comes through as three emoji
        assert_eq!(
            clean_line(family, 80).as_deref(),
            Some("\u{1F468} \u{1F469} \u{1F467}")
        );
        // 120 Characters of 2 scalars each are kept whole
        let long = "e\u{301}".repeat(130);
        let cut = clean_line(&long, 120).unwrap();
        assert_eq!(cut.chars().count(), 240);
    }

    #[test]
    fn the_format_table_is_the_unicode_category_cf() {
        // every one of the 170 characters is replaced, and no other character is
        let mut count = 0;
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let cf = CF.iter().any(|&(a, b)| (a..=b).contains(&(c as u32)));
            assert_eq!(is_format_char(c), cf, "U+{:04X}", c as u32);
            count += usize::from(cf);
        }
        assert_eq!(count, 170);
        // the ends of each range and the characters beside it, through the cleaning
        for &(a, b) in CF {
            for edge in [a, b] {
                let c = char::from_u32(edge).unwrap();
                assert_eq!(clean_line(&format!("x{c}y"), 80).as_deref(), Some("x y"));
            }
            for outside in [a - 1, b + 1] {
                if CF.iter().any(|&(x, y)| (x..=y).contains(&outside)) {
                    continue;
                }
                let Some(c) = char::from_u32(outside) else {
                    continue;
                };
                if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    continue;
                }
                assert_eq!(
                    clean_line(&format!("x{c}y"), 80).as_deref(),
                    Some(format!("x{c}y").as_str()),
                    "U+{outside:04X} is no format character"
                );
            }
        }
    }

    #[test]
    fn format_characters_are_spaces_like_swifts_control_characters() {
        // the soft hyphen, the Arabic number sign, the isolates, the tag characters, the
        // musical and Egyptian format controls: one space each, runs of them one space
        assert_eq!(
            clean_line("soft\u{AD}hyphen", 80).as_deref(),
            Some("soft hyphen")
        );
        assert_eq!(
            clean_line(
                "a\u{600}b\u{2066}c\u{2069}d\u{E0041}\u{E007F}e\u{1D173}f\u{13430}g",
                80
            )
            .as_deref(),
            Some("a b c d e f g")
        );
        // and the separators and controls Swift's newlines and control sets have
        assert_eq!(
            clean_line("a\u{2028}b\u{2029}c\u{85}d\te\u{7F}f\0g", 80).as_deref(),
            Some("a b c d e f g")
        );
        // a no-break space, a thin space and a variation selector are not controls
        assert_eq!(
            clean_line("a\u{A0}b\u{2009}c\u{FE0F}", 80).as_deref(),
            Some("a\u{A0}b\u{2009}c\u{FE0F}")
        );
    }

    fn feed(group: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "status": {"indicator": "major", "description": "x"},
            "components": [
                {"name": "Claude Code", "status": "major_outage", "group": group},
                {"name": "claude.ai", "status": "operational"},
            ],
        })
    }

    #[test]
    fn group_one_is_a_group_like_swift() {
        let now = 1_800_000_000.0;
        let level = |g| ClaudeStatus::parse(&feed(g), now).unwrap().claude_code;
        assert_eq!(level(serde_json::json!(true)), Level::Unknown);
        assert_eq!(level(serde_json::json!(1)), Level::Unknown);
        assert_eq!(level(serde_json::json!(false)), Level::MajorOutage);
        assert_eq!(level(serde_json::json!(0)), Level::MajorOutage);
        assert_eq!(level(serde_json::json!(2)), Level::MajorOutage);
        assert_eq!(level(serde_json::json!("true")), Level::MajorOutage);
    }

    #[test]
    fn a_feed_over_the_limit_is_not_read() {
        let ok = r#"{"status":{"indicator":"none"}}"#;
        assert!(ClaudeStatus::parse_text(ok, 0.0).is_some());
        let pad = " ".repeat(MAX_BYTES);
        assert!(ClaudeStatus::parse_text(&format!("{ok}{pad}"), 0.0).is_none());
        assert!(ClaudeStatus::parse_text("not json", 0.0).is_none());
    }

    #[test]
    fn blanks_round_a_component_name_include_no_break_spaces() {
        let now = 0.0;
        let s = ClaudeStatus::parse(
            &serde_json::json!({
                "status": {"indicator": "none"},
                "components": [{"name": "\u{a0}Claude Code\u{a0}", "status": "degraded_performance"}],
            }),
            now,
        )
        .unwrap();
        assert_eq!(s.claude_code, Level::Degraded);
    }
}
