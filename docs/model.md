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
| `v2` | the exchange contract (`contract/v2/`): seat keys, records, `select_peek`, pools, and `v2::verdict`: level, pace and blocker of what was selected |
| `claude::oauth_account` | the account a Claude Code folder records, and the three-point attribution of a reading |
| `subscriptions` | what was purchased and until when. Only with the feature `subscriptions`, off by default |
| `sha256` | the hash behind the keys |

`contract/v2/README.md` has the rules of `v2` in words. Choices of this crate beside them:

- **The older reading stays.** `claude::usage::windows_v2` and `credits_v2` turn a `Usage` into v2
  entries, and `usage_from_v2` projects back what the two-window form can say, with the oldest
  observation time among the entries so that nothing looks newer than it is.
- **Claude's windows are `fixed`.** Their use only accumulates until the reset, so an old answer of
  Claude Code's that arrives later does not undo the provider's own figure. All writers must agree
  on it: a cadence is part of what makes two observations the same meter.
- **One rule per verdict.** `limits::level`, `pace::elapsed` and `pace::verdict` port cl_kit's
  `Level` and `Pace` with their thresholds. `v2::verdict` has the same thresholds from the same
  place (`limits::level_by`, `pace::verdict_by`), and only says how a v2 meter stands against each.
  Which of two full limits holds a seat back is `limits::blocker`'s rule, the one the reader's
  profiles use.
- **A v2 meter is compared exactly.** Its share and its period are whole-number ratios, multiplied
  out in 384 bits, so no limit, scale or fraction of a second moves a threshold. `percent_used` and
  `pace.elapsed` are floats to show. Nothing is decided from them.
- **A colour is about fullness alone.** A provider's refusal below 100 percent is the `blocker`'s to
  say and does not change a `level`.
- **An old full limit still stops the seat** (`FullMode::Display`: dated, its reset ahead), and the
  blocker says that it is old. A host that acts by itself wants `freshness: "fresh"`.
- **`seat_key` and `seat_key_verified`.** The first hashes what it is given, with an absent
  organization as the empty string. The second also refuses an absence the vendor does not have,
  and is the one to use before publishing.
- **Time zones** in `subscriptions` are POSIX rules for twelve named zones, or a rule given in place
  of a name. They hold from 2009 on. An earlier day, or a zone that is neither, has no instant, and
  the day is returned as it was stated.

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
  endpointSource?="endpoint", timing?}` answers `{reader, state}`; `reader` is a snapshot.
  `timing` is an object with any of the reader's intervals, named as in the view's `timing`
  (below); each is optional (`null` is the same as absent) and has the library's value when not
  given. An unknown member, a value of the wrong kind and a negative interval are refused by
  name (`not a timing: unknown field "..."`). `pollSeconds` and `endpointSource` stay as
  shorthands for `timing.poll` and `timing.endpointSource`; **when both are given the member of
  `timing` wins**.
- `reader.handle {reader, event}` answers `{reader, actions, state, failing, inFlight}`.
  `reader` is the next snapshot; keep it as text between calls.
- `reader.view {reader, now}` answers the view below.
- `reader.resume {reader}` answers `{reader, state}`: the snapshot after a restart (below).
- `reader.inspect {reader}` answers the reader's inner fields: `timing`, `linked`, `seen`,
  `loginEmail`, `loginAccount`, `loginOrganization`, `profileFor`, `heldReads`, `ownerByKey`,
  `accountByKey`, `organizationByKey` (sign-in key to address, account id, organisation id),
  `lookupFails`, `nextLookup`, `planFacts`, `planKey`, `planCheckedAt`, `claudeNoLimitsKey`,
  `nextPlanCheck`, `kept` (as in the view), `lastLoginRead`, `expiredLineAt`, `loginRejected`,
  `forceLoginRead`, `backoff`, `askedKey`, `fallingBackFrom`, `lastAsked`, `rewriteDue`,
  `signInChangedAt`, `signInRetries`. A time not known is `null`, as in the view; a seat, the
  plan facts and a failure are in their snapshot forms. **For tests and diagnostics only: not
  covered by compatibility promises**, its members may change with any release; a host's own
  logic reads `reader.view`. (`ReaderHandle::inspect`.)
- `reader.needs_sign_in_read {reader, now}` answers `{needsSignInRead}`: the kept sign-in is to
  be read again at `now`. True when a read was forced (a refresh was asked for), or the kept
  sign-in is not usable (none kept, rejected by the endpoint, or lapsing within `expiresSoon`)
  and the last read was long enough ago: at once with none kept, `signInRetry` ago for one that
  was not found or was in an unknown form, `keptSignInRetry` ago for any other. It is the rule
  the reader's own tick applies, for a host that schedules around it and for tests.
- `reader.renews_in {reader, folder}` answers `{renewsIn}`: a renewal may run in the folder as
  it is now. `folder` is the seat the folder is signed in to (`{account, organization, email}`)
  or `null`; true for a profile linked to no account, or to the folder's own.
- `reader.may_renew_by_itself {reader, autoRenew, folder, lastAttempt, now}` answers
  `{mayRenewByItself}`: Renew is on, none is under way, the folder is not on another account
  (as last seen nor now), and the last try (`lastAttempt`, or `null`) was a renewal spacing ago
  or more.

`host::ReaderHandle` is the typed form (`new`, `machine`, `snapshot`, `restore`, `resume`,
`view`, `handle_json`), with `event_from_json`, `actions_to_json`, `usage_to_json`,
`usage_from_json`.

### A reading as the event form

In a host's call, `usage.parse` answers its contract members **and** a `reading` member, and
`usage.claude_code` has `reading` inside its `usage`: the reading as `usage_to_json` writes it
(`fiveHour`, `fiveHourResets`, `weekly`, `weeklyResets`, `fetchedAt`, `source`, `scoped`,
`credits` with exact decimal text, `noFiveHour`). That object goes unchanged as `usage` of a
`usageAnswer` event, resets and credits included. (The contract's call answers only the
contract's members.) `profile.parse` also answers `organizationName` (trimmed; `null` when
absent or empty), `accountKeys` and `organizationKeys`: the sorted member names (byte order) of
the reply's `account` and `organization` objects, names only and never values, so that a host
can log what shape the reply had; `[]` when the member is missing or not an object. (The
contract's call answers neither.) `pace.compute` in a host's call refuses a snapshot without `at`.

### Events

- `provider` in a seat of an event (`profile.linked`, `folderLooked.seen`) defaults to
  `claude`.
- `usageFailed.failure` is the event's own form (`"rateLimited"`, `{"http": 500}`,
  `{"network": "..."}`) or the failure object `au_claude_read` returns: `{"kind": "busy"}`
  (rate limited), `{"kind": "http", "httpStatus": 500}`, `{"kind": "offline"}`,
  `{"kind": "network", "message": "..."}`, and `signInRejected`, `unexpectedReply`,
  `signInGone`, `noLimits` by `kind`.
- A member an event (or a reading in it) does not have is refused with the word that names
  it: `not an event: unknown field "status_line", expected ...`.

### The reader's view

`au_reader_view(reader, now)` / `reader.view` / `ReaderHandle::view(now)`: what a host shows of
the reader, so that it needs no private state. A time that is not known is `null`; so is any
member that has nothing.

```json
{ "state": "failed(\"HTTP 500\")", "stateKind": "failed", "failureReason": "HTTP 500",
  "usage": { "fiveHour": 42.0, "fiveHourResets": 1800003600, "weekly": 7.5,
             "weeklyResets": 1800086400, "fetchedAt": 1800000001, "source": "endpoint",
             "scoped": [], "credits": null, "noFiveHour": false },
  "held": { "usage": { "...": "a reading" }, "key": "74036f34" },
  "unconfirmed": false, "creditsAt": 1800000001,
  "numbersOwner": "ann@example.com", "numbersAccount": "acct-1",
  "numbersOrganization": "org-1", "numbersKey": "74036f34",
  "generation": 3, "stopped": false, "renewing": false,
  "nextFetch": 1800000300, "noPlanSince": null, "plan": "Max 5x", "renewNote": null,
  "failing": true, "inFlight": false, "onOtherAccount": false, "watchesSignIn": false,
  "resetReadAt": 1800007202,
  "loginEmail": "ann@example.com",
  "kept": { "kind": "token", "key": "74036f34", "expiresAt": 1800028800, "plan": "max" },
  "loginRejected": false, "lastLoginRead": 1800000000, "rewriteDue": false,
  "timing": { "poll": 300.0, "signInRetry": 60.0, "keptSignInRetry": 600.0, "expiresSoon": 60.0,
              "resetRereadFloor": 60.0, "backoffFloor": 120.0, "backoffCap": 600.0,
              "busyWaitCap": 600.0, "lookupRetry": 60.0, "lookupCap": 1800.0,
              "noPlanRecheck": 3600.0, "noPlanRetry": 300.0, "planCheckFloor": 600.0,
              "newSignInWindow": 300.0, "newSignInRetries": 4, "newSignInStep": 15.0,
              "renewSpacing": 1800.0, "endpointSource": "endpoint" } }
```

- `state`: the state's word as the Swift raw value (a failure's reason is escaped in it);
  `stateKind`: the word without the reason (`idle`, `ok`, `noLogin`, `expired`, `failed`, ...);
  `failureReason`: the reason as plain text, `null` unless `stateKind` is `failed`.
- `usage`: the numbers kept; `held`: a reading not yet confirmed as the account's, with its
  sign-in key; `unconfirmed`: the numbers' account could not be confirmed; `creditsAt`: when
  credits were last read.
- `numbersOwner` (the email), `numbersAccount`, `numbersOrganization`, `numbersKey`: whose the
  numbers are and the sign-in key they were read with.
- `generation`: bumps when the folder or the account read changes (answers asked for before it
  are dropped); `stopped`; `renewing`: a renewal is running; `renewNote`: why the last one
  ended.
- `nextFetch`: when the next read is due (`null`: at once); `noPlanSince`; `plan`.
- `failing`: the last read failed; `inFlight`: a read is under way; `onOtherAccount`: the
  folder is signed in to another account than the profile's; `watchesSignIn`: the folder's
  record should be watched for a sign-in; `resetReadAt`: when to read again for a full limit's
  reset (`null`: none planned).
- The sign-in the reader keeps (never its token):
  - `loginEmail`: the address the account lookup gave for it (`null` until one answers).
  - `kept`: the sign-in as last read, `null` before any read. `kind` is `token`, `notFound`,
    `denied` or `unreadable`; `key`, `expiresAt` (when it lapses, `null` when the sign-in does
    not say) and `plan` are `null` unless it is a `token`.
  - `loginRejected`: the endpoint refused the kept sign-in at the last read.
  - `lastLoginRead`: when the sign-in was last read (`null`: never).
  - `rewriteDue`: the next save writes the record even when nothing changed.
- `timing`: the reader's intervals in effect, in seconds (`newSignInRetries` is a count and
  `endpointSource` a word): the library's defaults unless `reader.new` was given others, so a
  host reads the defaults from a reader instead of repeating them. What each one means is on
  `claude::reader::Timing`.
- A sign-in's `key` is the host's own short identifier for a token. The library derives it as
  the first 8 hex characters of the token's SHA-256 unless the host gives one with
  `au_credential_provide`. No token enters the reader (an event with a `token` member is
  refused), so the view, the snapshot and the actions carry the key and never a token.

### Restarting a reader

A snapshot taken while a read was in flight, restored as it was (`restore`, `au_reader_restore`),
is still waiting for an answer that the program that was performing it will never give. After a
restart use **`resume`** (`ReaderHandle::resume`, `reader.resume`, `au_reader_resume`): the read
under way (and a renewal) is forgotten, answers still to come are the old generation's and are
dropped, and the next `tick` reads again, the sign-in first. The numbers, the state and whose
they are stay.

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
  surface keeps its numbers.) An amount an event or a snapshot carries that is not one (text
  with an exponent, garbage, too large, a fractional number, a boolean) is unknown (`null`) and
  does not refuse what it is in.
- A status file is read strictly: `record.decode` takes `credits.used` and `credits.cap` as
  JSON numbers. A number reads as the amount, a fraction or an exponent form included (those go
  through an `f64`: `Decimal::from_json`). `null`, a missing member and a number an amount
  cannot hold (more than 30 decimal places, or too large for an `i128`) are `null`. Anything
  else (text, even exact decimal text such as `"4.20"`; a boolean; a list; an object) makes the
  whole record absent (`record.decode` answers `null`).
- `Action::PlanResetRead` is now a struct variant `PlanResetRead { at: Option<Epoch> }` (a
  newtype around an `Option` cannot be internally tagged). Breaking for a Rust caller.
- The events and sign-ins without fields are struct variants too (`Event::ReadNow {}`,
  `RefreshRequested {}`, `Written {}`, `Stop {}`; `SignInRead::NotFound {}`, `Denied {}`,
  `Unreadable {}`): as unit variants they took any member unread. Their JSON is the same.
  Breaking for a Rust caller.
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
  error for the whole record or event (an event's or a snapshot's amount that is too large, has
  an exponent, is garbage or is no integer or text reads as unknown; a status file's amounts of
  the wrong type are refused, under "JSON forms" above). A money object whose amount is unusable
  gives neither amount nor currency (cl_audit's rule).
- **`FetchState::word`** escapes like Swift's `"\(State.failed(s))"` (`"`, `\`, `'`, `\n`, `\r`,
  `\t`, `\0`; other controls as `\u{1B}`; everything else raw).
- **Status group `1`** counts as true, as Swift's `JSONSerialization` bridges it.
- **Whitespace trims** use Swift's `.whitespaces` (tab and Unicode Zs, so NBSP), not line breaks.
- **`clean_line`** replaces every Cc (control) and Cf (format) character and the line and
  paragraph separators with a space, as Swift's `CharacterSet.controlCharacters` and `.newlines`
  do (the Cf table is Unicode 15.1's, in one place in `status.rs`), and cuts at a number of
  grapheme clusters, as Swift's `Character`s are counted (`unicode-segmentation`).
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

## Where the rules differ from cl_audit's Swift

The rules are the Swift reader's, checked against it on synthetic input. These are the places a
result can differ, each on purpose:

- **ISO dates keep their full fraction.** Foundation cuts a fractional second to milliseconds
  (`.9996` is `.999`); `time::parse_iso` keeps it whole (as an `f64`), so a time can differ from
  the Swift's by under a millisecond. Times then go through JSON as written
  (`serde_json`'s `float_roundtrip`): `1800000000.123456` comes back as the same `f64`.
- **ISO dates are strict** (`T24:00:00Z`, `2027-02-29`, `GMT`, a lowercase `z`, a one-digit month
  are refused): the list is under "ISO dates" above.
- **A boolean is not a number.** Swift's `as? NSNumber` takes `true` for 1 and `false` for 0; here
  a number is a JSON number only (`json::num`), so `"amount_minor": true`, `"decimal_places":
  true` or a percent of `true` read as absent. (A flag in a status group or a `spend.enabled` is
  still read the way `NSNumber.boolValue` does, as cl_audit did.)
- **The e-mail search order is fixed.** Swift's search goes through a dictionary in no stable
  order; `usage::email` looks at `account.email_address`, then `account.email`, then searches the
  reply in key order.
- **A credit's amounts are exact decimals**, not `Double`s: `6.4` is `6.4`, and an amount past
  what an `i128` or 30 places can hold (Swift's `Double` would hold it) is unknown, as is one
  whose exponent is outside -18 to 18; the currency of such a money object is then not taken
  either (Swift would have both).
- **Credits' currency** follows the Swift otherwise: a money object's currency (`spend.used`,
  `spend.limit` or `spend.cap`) counts only with that object's amount, `used` before
  `limit`/`cap`. Where no money object gives one, `extra_usage.currency` is the last fallback,
  taken as written whether or not `extra_usage` gives an amount, also when there is no `spend`
  at all. The amounts `extra_usage` adds are another matter: they need it to name a currency,
  and one that agrees with `spend`'s where `spend` named one.
- **`clean_line`** is the Swift's (Cc and Cf, 120 grapheme clusters); the Cf table is Unicode
  15.1's where Swift uses the operating system's.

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
