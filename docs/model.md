# The model crate: API notes and judgement calls

`agent-usage-model` is pure: no file, network, process, clock or environment access. Time is
always an input (seconds since 1970, `f64`). It builds natively and for
`wasm32-unknown-unknown`. The rules are cl_audit's, at parity with its language-neutral contract
(`contract/`, 181 cases, driven by `crates/agent-usage-model/tests/contract.rs`).

## Layout

| Path | What |
| --- | --- |
| `model` | the domain types: `Usage`, `Credits`, `ScopedLimit`, `QuotaWindow`, `Seat`, `Source`, `Provider` |
| `limits`, `pace`, `identity`, `headline`, `record`, `decimal`, `time` | rules about any provider |
| `claude::{usage, plan, status, reader}` | what is Claude's: its replies, plan facts, status page, and the reader state machine |
| `contract::eval` | the contract surface (22 ops, fixed defaults) |
| `host::eval`, `host::ReaderHandle` | the production surface |
| `Error` | `UnknownOp`, `BadInput`; never a silent default |

Paths moved from stage 1: `usage`, `plan`, `status`, `reader` are now under `claude::`, and
`eval`/`OPS` are `contract::eval`/`contract::OPS`. A caller written against stage 1 changes its
`use` lines and four calls (below).

## Two JSON surfaces

`contract::eval(op, &Value)` is exactly the contract: no `now` means 1800000000, numbers read
from a reply carry the source word "contract", and `reader.script` runs a scripted story. It is
for the cases and for tests; a program should not use it.

`host::eval(op, &Value)` is the one entry for the C ABI and the WASM build. Differences:

- `now` is required wherever a time is judged or a reading is made (`usage.parse`,
  `usage.claude_code`, `limit.current`, `limit.full`, `limit.blocker`, `record.decode`,
  `record.shown`, `credits.old`, `pace.compute`, `pace.holds`, `claude_status.parse`). A missing
  or non-number `now` is `Error::BadInput`.
- `source` is required where numbers are read (`usage.parse`, `usage.claude_code`). It is the
  word the reading carries: `"endpoint"`, `"Claude Code"`, `"status line"`, or the host's own.
- A reading carries `fetchedAt` and `source`, and its two windows (`fiveHourWindow`,
  `weeklyWindow`: `percent`, `resetsAt`, `state` = `active`, `idleUnstarted` or `notApplicable`).
- `usage.claude_code` takes `output` (Claude Code's whole output text) as well as `lines`.
- `credits.old` takes `creditsAt`, `pollMinutes`, `now`; no record is needed.
- `claude_status.parse` takes `feedText` (refused past `status::MAX_BYTES`, like Swift) or
  `feed`, and also answers `problem` and `failureReason` (the sentences).
- `record.decode` honours `now` (a record's times far from the clock are dropped).

Host operations: the contract's 21 shared ones (all but `reader.script`) plus

- `reader.new {firstFetch, pollSeconds?=300, linked?={account, organization, email},
  endpointSource?="endpoint"}` answers `{reader, state}`; `reader` is a snapshot.
- `reader.handle {reader, event}` answers `{reader, actions, state, failing, inFlight}`.
  `reader` is the next snapshot; keep it as text between calls.

`host::ReaderHandle` is the typed form (`new`, `machine`, `snapshot`, `restore`, `handle_json`),
with `event_from_json`, `actions_to_json`, `usage_to_json`, `usage_from_json`.

### JSON forms

- An event is `{"event": "tick", "now": ..., "statusLine": null, "folderThere": true}`: the
  variant's name in camelCase under `event`, its fields in camelCase.
- An action is `{"action": "fetchUsage", "key": ..., "generation": ..., "asked": ...}`.
  A sign-in read is `{"kind": "token", "key": ..., "expiresAt": ..., "plan": ...}` (`kind`
  `token`, `notFound`, `denied`, `unreadable`).
- A failure is externally tagged: `"rateLimited"`, `{"http": 500}`, `{"network": "..."}`.
- A time is a number; an unbounded one (a reader that has never looked) is `"distantPast"` /
  `"distantFuture"` in a snapshot only.
- An amount is an exact decimal as text (`"6.40"`) in readings and snapshots. (The contract
  surface keeps its numbers.)
- `Action::PlanResetRead` is now a struct variant `PlanResetRead { at: Option<Epoch> }` (a
  newtype around an `Option` cannot be internally tagged). Breaking for a Rust caller.
- `Timing::new(poll, endpoint_source: Source)` takes a `Source`, not a string.
- Public enums are `#[non_exhaustive]`; match with a `_` arm.

A snapshot is the whole reader (`ReaderMachine::snapshot`/`restore`). `ReaderMachine` fields are
private; read it through the getters (`state()`, `usage()`, `next_fetch()`, ...).

## Judgement calls (stage-1 review)

- **Seat key.** Claude's key stays `<account>/<organization>` lowercased (the contract's). Another
  provider's key starts `<provider>:`. `Seat::same_account` also compares the provider. Account
  grouping is keyed by provider and account.
- **Source** is an enum (`Endpoint`, `ClaudeCode`, `StatusLine`, `Other(String)`); it serialises
  as its word, and any other word survives a round trip.
- **Credit amounts** that cannot be represented are unknown (`None`), never zero and never an
  error for the whole record. When the amount is unusable the currency is kept.
- **`FetchState::word`** escapes like Swift's `"\(State.failed(s))"` (`"`, `\`, `'`, `\n`, `\r`,
  `\t`, `\0`; other controls as `\u{1B}`; everything else raw).
- **Status group `1`** counts as true, as Swift's `JSONSerialization` bridges it.
- **Whitespace trims** use Swift's `.whitespaces` (tab and Unicode Zs, so NBSP), not line breaks.
- **`clean_line`** also replaces Cf (format) characters (U+200B-U+200F, U+202A-U+202E,
  U+2060-U+2064, U+FEFF), which Swift keeps. A deliberate deviation: invisible characters have no
  place in a status line. It works on chars, not grapheme clusters.
- **`email()`** looks at `account.email_address`, then `account.email`, then searches.
- **`Decimal`** equality and order survive a scale overflow (compared by parts). Its `f64`
  conversion passes through `f64` (documented in the type); money is carried as `Decimal`, and
  only the contract's number output goes through `f64`.
- **Counters** (`generation`) wrap; `held_reads`, `sign_in_retries`, `lookup_fails` saturate.
- **Maps** are `BTreeMap`: results do not depend on hash order.

### ISO dates: where `time::parse_iso` differs from Foundation

Checked on a Mac with `ISO8601DateFormatter`. It trims whitespace and accepts an hours-only offset
(`+02`) like Foundation. It is stricter or different in these ways, all unlikely in real replies:

- `T24:00:00Z` is accepted by Foundation (rolls to the next day); here it is refused.
- A day that does not exist (`2027-02-29`) rolls to 1 March in Foundation; refused here.
- A `GMT` suffix and a lowercase `z` are accepted by Foundation; refused here.
- A single-digit month (`2027-1-15`) is accepted by Foundation; refused here.
- A fraction is cut to milliseconds by Foundation (`.9996` is `.999`); here it is kept in full
  (as an `f64`), so a reading can differ by under a millisecond.
- Both refuse second 60, `.` with no digits, lowercase `t` and a space for `T`.

## The reader port

`tests/reader.rs` ports `cl_audit/Checks/reader/main.swift` as far as it concerns
`ReaderMachine` and the parsers: section 9 (the reader as a state machine), "no plan", the
profile reply's plan facts, Claude Code's "no limits" answer, `UsageParser` (usage replies and
credits, the profile's ids, Claude Code's own answer), and `carry_credits`.

Not ported, with the reason:

- the account book and standby tidy (not part of the model);
- the credits bar, the credits row and every colour/word presentation (UI);
- how `claude` is run, its arguments and environment (host);
- the second channel through the reader's seam, the store, Keychain, discovery, prefs and waiting
  sections (host side: files, processes and the OS);
- the log line of the plan facts (`logFields`, `logWord`; logging belongs to the host);
- the status record's codec and `StatusFace` (the codec is covered by the contract's
  `record.decode` and `record.shown` cases; the face is UI);
- checks on junk bytes (`Data()`, `Data("junk")`): the model takes parsed JSON, so bytes that are
  not JSON are the caller's to refuse (`host::eval` text inputs read as null).
