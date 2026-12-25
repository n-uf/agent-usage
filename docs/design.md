# Design

`agent-usage` is the Tier 0 Rust core for the `cl_*` family and owns `contract/` as the canonical
origin (181+ v1 contract cases and `contract/v2/`). Stage 1 is the pure model
(`agent-usage-model`); Stage 2 is the machine side (`agent-usage-collect`) and the C ABI
(`agent-usage-ffi`), packaged as three attested XCFramework slices (`AgentUsageMinimal`,
`AgentUsageProviders`, `AgentUsageConsumer`). The sections on Stage 2 follow the model's.

## Layers

```mermaid
flowchart TB
    subgraph hosts["Hosts"]
        swift["Swift apps (cl_audit, cl_quick)"]
        wasm["a server via WASM"]
        py["Python"]
        tools["CLI (nuf-ai-usage) & local tools"]
    end
    ffi["agent-usage-ffi<br/>C ABI static libs & XCFrameworks<br/>(AgentUsageMinimal, AgentUsageProviders, AgentUsageConsumer)"]
    collect["agent-usage-collect<br/>v2 exchange, providers, streaming .claude.json,<br/>optional direct-read via host callback"]
    model["agent-usage-model<br/>pure: no file, network, process,<br/>clock or env; single local_seat_key authority"]
    swift --> ffi
    wasm --> model
    py --> ffi
    tools --> ffi
    ffi --> collect
    ffi --> model
    collect --> model
```

The model takes values in and gives values out. The machine side (`collect`) does the I/O and
hands the results to the model as events. The host decides what `collect` may touch: it gives
the token, the path of `claude`, the folder of the cache and the time.

## Module map

| Module | What it holds |
| --- | --- |
| `model` | Domain types: `Provider`, `Seat` (provider + account + organisation), `QuotaWindow` and `WindowState` (active, idle_unstarted, not_applicable), `ScopedLimit`, `Credits`, `Usage`. |
| `decimal` | `Decimal`, an exact base-10 number for credits and spend. Never a float; unknown is `None`, not 0. |
| `time` | Epoch seconds as `f64`, the contract clock, ISO 8601 parsing without a dependency. |
| `json` | Small readers over `serde_json::Value` (a wrong type is "absent", strict readers for the record). |
| `claude::usage` | Reading the usage endpoint's answer (windows, scoped weeks, `extra_usage` with `decimal_places`, `spend`, `out_of_credits`) and Claude Code's `get_usage` lines; the profile reply's ids and email. Takes `now` and a `Source`. |
| `claude::plan` | Plan facts from the profile reply (paid, none, unclear) and plan size (weekly multiple of Pro, team). |
| `identity` | The one seat rule: comparing identities, seat keys, grouping profiles so a seat counts once. |
| `limits` | Numbers whose reset passed, full (100% rounded half away from zero), the blocker, refusals, the week-only row rule, fresh and grey ages from the read interval. |
| `pace` | Least-squares pace of a limit over the newest reset window and the mark that says it holds. |
| `headline` | What a reader may show: other account's numbers, expired or no plan, unconfirmed owners, fresh vs last known, stale tier. |
| `record` | The status file: strict decode, "current at now", shown record. |
| `claude::reader` | The timing state machine: events in, actions out; its state is private, read through getters, and goes to JSON and back (`snapshot` / `restore`). 429 backoff, rejected sign-ins, lookup backoff, renewals, sign-in races. |
| `claude::status` | status.claude.com summary parsing and the poll backoff. |
| `contract`, `host` | The two JSON surfaces, below. |

## The two `eval` surfaces

```rust
agent_usage_model::contract::eval(op, &input) -> Result<Value, Error>   // the test surface
agent_usage_model::host::eval(op, &input)     -> Result<Value, Error>   // the production surface
```

`docs/model.md` is the reference for both and for the typed API (it is written beside the
model; this page only places it).

- **`contract::eval`** is exactly the contract's 22 operations and output shapes
  (`contract/README.md`): a missing `now` is 1800000000, numbers read from a reply carry the
  source word "contract", and the reader is reachable only as `reader.script`. It is what the
  181 cases run and is **not on the C ABI**.
- **`host::eval`** is what the C ABI (`au_eval`) and a WASM build expose. The clock is the
  caller's: `now` is required wherever a time is judged or a reading is made, and `source`
  wherever numbers are read; a call without them is `Error::BadInput`. A reading carries
  `fetchedAt`, `source` and its two windows. It adds `reader.new` and `reader.handle`, and
  `host::ReaderHandle` is the typed form behind `au_reader_*`.
- An unknown operation is `Error::UnknownOp`; a word the contract does not know is
  `Error::BadInput`, never a silent default.
- `Source` is an enum (`Endpoint`, `ClaudeCode`, `StatusLine`, `Other(word)`) whose words are
  `endpoint`, `Claude Code`, `status line` and the host's own; money is an exact decimal as text.
- Public enums are `non_exhaustive`: a caller matches with a `_` arm.

```mermaid
sequenceDiagram
    participant H as Host
    participant E as eval
    participant M as typed modules
    H->>E: op name + JSON input
    E->>M: typed call (time is an argument)
    M-->>E: typed result
    E-->>H: JSON output (contract shape)
```

## Where each cl_audit file went

| Swift (cl_audit) | Rust module |
| --- | --- |
| `Sources/UsageParser.swift` | `claude::usage` |
| `Sources/PlanFacts.swift` | `claude::plan` |
| `Sources/Reading.swift`, `Sources/Capacity.swift` | `model`, `identity` (seat counting) |
| `Sources/ReaderMachine.swift` | `claude::reader` |
| `Sources/StatusRecord.swift` | `record` |
| `Sources/ClaudeStatus.swift` (and `ClaudeStatusPoller.backoff`) | `claude::status` |
| `Sources/LimitHistory.swift` | `pace` |
| `Sources/Reader.swift` (`SharedReads.key`) | `identity::seat_key` |
| `Vendor/cl_kit/Core/Limits.swift` | `limits` |
| `Vendor/cl_kit/Core/Identity.swift` | `identity` |
| `Vendor/cl_kit/Core/Headline.swift` | `headline` |
| `Vendor/cl_kit/Core/Pace.swift` | `pace` |
| `Vendor/cl_kit/Core/Display.swift` (the stale tier only) | `headline::tier` |
| `Checks/contract/main.swift` | `contract::eval` (the ops) and `tests/contract.rs` (the comparison) |

## Decisions

- **Pure model, no I/O.** Time is an argument. This is what makes WASM, FFI and plain-data tests
  possible, and it is enforced by what the crate depends on: `serde` (with its derive),
  `serde_json` and `unicode-segmentation` only.
- **Exact money.** `Decimal` holds a 128-bit mantissa and a scale. Amounts are built from
  `amount_minor` and its exponent, or from `used_credits` with `decimal_places`, without a float.
  An exponent outside -18..18 makes the amount unknown. `eval` writes money as a JSON number
  (the contract requires numbers) and adds `usedDecimal` / `capDecimal` as exact text.
- **Rust 1.80, three dependencies.** `serde` (derive), `serde_json` and `unicode-segmentation`
  (text is cut at grapheme clusters); the ISO 8601 parser is written in the crate.
- **Strict where cl_audit is strict.** `record.decode` copies Swift's `JSONDecoder`: a known key
  of the wrong type makes the whole record absent. Elsewhere readers are tolerant, as in Swift.
- **Machine state out, rules in.** The reader state machine returns actions
  (`ReadSignIn`, `LookUp`, `NumbersTaken`, `Written`, ...) and the host performs them.
- **`contract/` is the canonical origin.** This repository owns `contract/` (181+ v1 vectors and
  `contract/v2/`); contract updates land here first and downstream hosts align to it.

## Judgement calls

- Booleans are not accepted as numbers for percents and dates (the Swift `NSNumber` quirk is not
  copied); the credits `enabled` / `out` flags do accept a number (non-zero is true), as Swift does.
- Fractional seconds in an ISO date accept any number of digits.
- `status::clean_line` shortens by grapheme clusters, as Swift's `Character`s are counted.
- Only the stale tier of cl_audit's `ProfileDisplay` is ported, not its drawing helpers; plan
  log-line helpers are not ported (they are presentation, not rules).

## Stage 2: `agent-usage-collect`

Everything that touches the network, a process or a file. Dependencies: `agent-usage-model`,
`serde_json`, `libc` and (feature `http`, on by default) `ureq`. (Through the model, `serde` and
`unicode-segmentation` too.)

**The feature `direct-read`** (on by default through `http`) is everything up to "The v2 exchange"
but the `claude` fallback: `cache`, `client`, `credentials`, `driver`, `file`, `secret`, `transport`
and `wire/direct.rs`. Without it none of those files is compiled, which `scripts/check-minimal.sh`
shows from the compiler's own list. `cli`, `process`, `lock`, `paths`, `store_v2` and the rest of the
v2 exchange have no gate: they take no token.

### The boundary and the credential rule

```mermaid
flowchart LR
    subgraph host["Host (Swift app, test, other Rust)"]
        kc["its own credential reader<br/>(Keychain stays in Swift)"]
        net["its own network stack<br/>(URLSession in cl_audit)"]
    end
    subgraph collect["agent-usage-collect"]
        drv["Driver"]
        cli["claude CLI ask"]
        cl["ClaudeClient"]
        cache["shared cache"]
    end
    kc -- "Credentials::sign_in -> Secret" --> drv
    net -. "Transport (C: AuHost.http; or the ureq default)" .-> cl
    drv --> cl
    drv --> cli
    drv --> cache
    drv -- "host actions: Save, NumbersTaken, Tick..." --> host
```

- **No credential is read here.** No crate links Security.framework or runs `security`;
  `build-mac.sh` checks the static library for it. The host answers `Credentials::sign_in`
  (`Token`, `NotFound`, `Denied`, `Unreadable`).
- A token is a `Secret`: no `Display`, no `Clone`, a `Debug` that shows nothing, zeroed on
  drop. The driver holds the kept sign-in's token in memory only, as cl_audit's reader does,
  from `KeepSignIn` to `ForgetSignIn`; a `ClaudeClient` call uses it for one request. It is
  never written to a file, a log, an error or the cache, and is in no result.
- The machine knows a sign-in by its key (the first 8 hex characters of the token's SHA-256,
  as cl_audit's `Account.sha8`; the host may give its own). Keys agree between Swift and Rust.
- Time is an argument. The `Clock` trait is the collector's only clock; the C ABI gives every
  call `now`.

### The Claude client

`ClaudeClient` builds the two requests of cl_audit's reader (`GET /api/oauth/usage` and
`/api/oauth/profile`; `Authorization: Bearer`, `anthropic-beta: oauth-2025-04-20`, a
User-Agent, 20 s) and classifies the answer exactly as `Reader.finish` does, into the model's
`Failure` words, which the reader state machine then decides on:

| Answer | Class | Reader state it leads to |
| --- | --- | --- |
| 200 with a usage body | `Ok(Usage)` (read at the answer's time, source `endpoint`) | `ok` |
| 200 with any other body | `UnexpectedReply` | `failed("unexpected reply")`, then Claude Code is asked |
| 401, 403 | `SignInRejected` | `expired`, a renewal is considered, Claude Code is not asked |
| 429 | `RateLimited` | `rateLimited`, backoff 120 s doubling to 600 s, Claude Code is asked |
| any other status | `Http(code)` | `failed("HTTP 500")`, Claude Code is asked |
| no connection | `Network("offline")` | `failed("offline")`, Claude Code is not asked |
| any other network failure | `Network(<short words>)` | `failed("timed out")`, Claude Code is asked |

The profile look is "a 200 or nothing" (`profileSeam`): its body gives the address, the
account and organisation ids, the organisation's name and the plan facts, all read by the
model's parsers.

A `Transport` is one GET (`HttpRequest` with the token kept apart from the other headers so no
print of a request shows it). The default, `UreqTransport` (cargo feature `http`, on by default
in `agent-usage-collect`, **off in the macOS static library**), is `ureq` over rustls with the
`ring` provider and the bundled Mozilla roots: no native-tls, no Security.framework, no system
trust store. Redirects are not followed (the token goes only to the host it was built for);
proxies come from the environment (`HTTPS_PROXY`; `NO_PROXY` is **not** honoured, and the DNS
lookup has no timeout of its own: both are known limits of that transport). A host with its own
stack implements `Transport`; from C that is the `AuHost.http` callback (below), which is what
cl_audit uses so that system proxies, PAC files and the user's certificate authorities apply.

How a failure is classified: a lost connection, no route, no network and a broken pipe are
`offline` (and the claude fallback is not asked); a refused connection and a name that does
not resolve are **not** offline (they are network failures, as likely a proxy, a captive
portal or a typo as no network; Claude Code is asked); a timeout is a network failure; a
body cut short is a transport error, never a parsed reply. The token's copy in the
`Authorization` header is overwritten when the call returns (the `ureq` request's own copies
of it are not ours to wipe).

### The `claude` fallback

A port of cl_audit's `ClaudeUsageAsk` and cl_kit's `ClaudeAsk`:

- `claude -p --strict-mcp-config --no-session-persistence --input-format stream-json
  --output-format stream-json --verbose --tools "" --setting-sources ""
  --disable-slash-commands --settings {"disableAllHooks":true}`, in a fresh temporary folder
  (mode 0700, removed after), its own process group, stderr dropped. On macOS it is started
  with `posix_spawn` and `POSIX_SPAWN_CLOEXEC_DEFAULT` (no descriptor of the host leaks into
  it), with signals reset to default and none blocked, so a host that ignores SIGTERM or
  SIGCHLD does not change how `claude` ends.
- The environment is cl_kit's allow-list (`environment::make`): who and where the user is,
  language, proxies and certificates; never a key, token, another provider, base URL or extra
  headers. `CLAUDE_CONFIG_DIR` is the profile's folder (unset for the default one), `claude`'s
  own folder and the install places first on `PATH`, traceless and quiet variables set.
- Two control requests are written, `initialize` (its account) and `get_usage` (read-only).
  The run ends once both are answered, on `claude`'s end, or after the timeout (30 s). When the
  numbers come first, `initialize` is waited for up to 2 s more within that timeout: without it
  nobody can say whose the numbers are.
- The stop is step by step, each a grace (1.5 s) after the last: the input closed (a
  stream-json `claude` ends at its input's end), SIGTERM to the group, SIGKILL to the group;
  what the leader leaves in its group is killed before it is reaped. The leader is Running,
  Ended (a zombie, still ours) or Gone (someone else reaped it, as with SIGCHLD ignored): a
  signal is sent to the group only while the leader is ours, so it never reaches a pid given
  to someone else. `Asked.stop` says which step ended it. An output line longer than 4 MB is dropped whole, up
  to its end, and never parsed (not cut and read in part). A
  run waits for the process-wide gate first and then asks once more whether it is still
  wanted (a reading that landed meanwhile cancels it).
- The numbers are read by the model (`usage::from_claude_code`), and "answered with no limits"
  is told from a failed run (`claude_code_said_no_limits`).
- One run at a time in the process. The path of `claude` is the host's. The profile's folder, or
  what a link given for it resolves to, must be a folder of this user's that others cannot write
  to; it is never made. `claude` gets the path as it was given, since it knows its sign-in by it.

### The driver

`Driver` owns a `ReaderMachine`. `handle(event)` feeds the machine and performs the I/O
actions it returns; their results become the next events, in order, and every other action is
returned to the host in the order given. The rules, timings and backoff are the model's.

```mermaid
sequenceDiagram
    participant H as Host
    participant D as Driver
    participant M as ReaderMachine
    participant N as Anthropic / claude
    H->>D: Tick{now}
    D->>M: handle(Tick)
    M-->>D: ReadSignIn
    D->>H: Credentials::sign_in()
    H-->>D: token (kept in memory)
    D->>M: SignInRead{key} -> KeepSignIn, LookUp, FetchUsage
    D->>N: GET profile, GET usage
    N-->>D: 200 / 429 / ...
    D->>M: LookupAnswer, UsageAnswer or UsageFailed
    M-->>D: AskThroughClaude (a failure that may be asked again)
    D->>N: claude short ask
    D->>M: UsageAnswer / UsageFailed
    D-->>H: NumbersTaken, PlanResetRead, Save...
```

| Action | Done by the driver |
| --- | --- |
| `ReadSignIn` | the host's `sign_in()`; the token is held, the machine gets its key |
| `KeepSignIn`, `ForgetSignIn` | the token just read is kept / dropped |
| `LookUp`, `LookUpPlan` | the profile request; another account's plan facts are not used |
| `FetchUsage` | the usage request, through the shared cache when there is one |
| `AskThroughClaude` | the fallback, unless the host's `kept_sign_in_holds` says the folder's sign-in moved on |
| everything else | returned to the host |

The host's two questions, `expected_email` and `kept_sign_in_holds`, are defaults on the
`Credentials` trait (cl_audit's `expectedEmail` and `keptSignInHolds`).

### The shared cache

Several local processes that embed the core should read once. Each seat (or profile) has one
file under a folder the host gives (mode 0700, files 0600):

```
<dir>/<key>.json   the entry
<dir>/<key>.lock   an empty file `flock` is taken on (never deleted)
```

The key is a **seat's**, never a profile's: `identity::seat_key(account, organization)`, so a
profile that switches account moves to another file and never shows one seat's numbers as
another's. The `Driver` takes it from its profile lookup (one lookup first when the seat is not
yet known; no seat known means no cache for that read, and a reading it could not tie to the
seat is never written). On the wire (`au_claude_read`) the host gives the `key` and may add
`account` / `organization`, which an entry must match to be served. In the file name every byte
other than letters, digits, `.` (not first), `_` and `-` is `%xx`, and a long key is cut and
given a hash, so two keys never share a file.

**The folder is the cache's alone.** It is created 0700 and must be owned by the effective user
with no group or other write, and not be a link; entries are opened with `O_NOFOLLOW`. It is
never cl_audit's `usage-n-uf/status` folder: **cl_audit's status files stay its widget's
source** (one file per profile, written by the app itself, read by the widget); the cache is
separate, per seat, and a file there that is valid JSON without a `cache` object is never
replaced. An entry with a newer `cache.version` than this build knows is never overwritten by
it, and one that fails the key check reads as absent.

**Time across processes.** Each call gets `now` from the host once, and moves on from it by a
monotonic clock, so a wall-clock step during a call changes nothing. Entries are stamped in the
writer's wall time, which another process's clock may differ from by a little: an entry up to
5 s "from the future" counts as written now, and a `nextTry` more than the reader's own cap
(600 s) ahead is not believed.

**The file is a usage-contract status record** (`contract/usage-file.md`), so any reader of that
contract, and the model's `record.decode`, reads it, plus one `cache` object that contract
readers ignore:

```json
{
  "state": "ok",
  "updatedAt": 1800000000.5,
  "fiveHour": 41, "fiveHourResets": 1800003000,
  "weekly": 12.5, "weeklyResets": 1800400000,
  "noFiveHour": false,
  "scoped": [{ "name": "Lab", "percent": 7, "resets": 1800400000 }],
  "credits": { "enabled": true, "used": 4.2, "cap": 50, "currency": "USD", "out": false },
  "source": "endpoint",
  "nextTry": 1800000420,
  "numbersAccount": "acct-1", "numbersOrganization": "org-1",
  "cache": { "version": 1, "key": "acct-1/org-1", "writtenAt": 1800000001.25 }
}
```

- `state` is the reader's word (`ok`, `rateLimited`, `failed("HTTP 500")`). Only states that
  belong to the seat are written; a rejected, missing or unreadable sign-in is one process's
  own and never is.
- `updatedAt` is when the numbers were read, `writtenAt` when the file was written (an
  attempt, good or failed), `nextTry` the earliest time anyone should ask again (the reader's
  backoff after a busy answer, shared). `numbersAccount` / `numbersOrganization` are ids; no
  address is written. An unknown `cache.version` reads as no entry.
- It holds **no token**, and a test checks that.

```mermaid
flowchart TD
    A["refresh(key)"] --> B{"entry good enough?<br/>ok and younger than maxAge,<br/>or nextTry ahead,<br/>or written under attemptGap ago"}
    B -- yes --> S["serve it (no lock)"]
    B -- no --> L["flock the key's lock file<br/>(wait up to lockWait)"]
    L -- timed out --> U["busy elsewhere:<br/>no credential read, no request,<br/>nothing written"]
    L -- got it --> C{"read again:<br/>refreshed meanwhile?"}
    C -- yes --> S
    C -- no --> F["fetch (HTTP, then claude on a failure),<br/>write temp file + fsync + rename,<br/>unlock"]
```

- **Readers take no lock** (`Cache::read`): one read and one parse, well under 5 ms (a test
  measures the median). A write is a temporary file in the same folder, flushed and renamed
  over the entry, so a reader sees the old file or the new one.
- **Refreshing takes the lock.** N processes that find the entry old at the same moment make
  one request; the other N-1 wait for the lock, find the new entry, and serve it. The kernel
  drops a lock with its process, so none goes stale.
- The driver holds the lock from the direct read through the fallback, writes the entry the
  machine ended in and releases the lock **before** the profile and plan lookups. Others that
  find a failure entry serve that failure and do not ask Claude Code again (whoever wrote it
  has). A failure entry carries the previous numbers and their `updatedAt` along, so a
  failed attempt does not blank what is known; an `ok` entry older than the reader's own
  reading is not served to it.
- On a lock timeout the machine is told `Failure::Network("busy elsewhere")` (the state word
  `failed("busy elsewhere")`): no `claude` ask, no
  request. On the wire it is the outcome `busyElsewhere`, and the credential is read only
  once the lock is held, so a host sees no keychain prompt for a read that is not made.
- **Only a lock timeout is "busy elsewhere".** A lock that cannot be made at all (a folder
  that is not writable, say) reads unshared and reports `cacheProblem`; one process's broken
  folder never reads as another process being busy.
- **A token is filed only under the seat it is shown to belong to.** With a cache,
  `au_claude_read` needs `account` (and takes `organization`), and before it fetches it checks
  the token: `cache.signInKey` equal to the token's key (the host vouches for it), or the
  profile looked up with the token names that account and organization. A token of another
  account is the outcome `otherSeat` (with that account's `profile`), one whose account cannot
  be looked up is `seatUnconfirmed`: nothing is fetched and nothing is written for either, so
  one account's numbers cannot land in another's entry.
- `au_claude_read` answers `nextTry` and `backoffSecs` after a busy answer and takes the
  caller's `backoffSecs` back (120 s doubling to 600 s, 0 after an ok), the reader's rule.
- The profile look is skipped after offline or a rejected sign-in, and is off by default on
  the wire (`"profile": true` asks for it).
- "Refresh now" skips a young entry (it keeps a two-second one so two windows asking at once
  make one read) and ignores `nextTry`.

## The v2 exchange

`contract/v2/README.md` has the rules. This is how `agent-usage-collect` keeps them. It stands
beside the shared cache above, which is unchanged: an older program cannot take part, and the
cache's "refresh now" still passes over a `nextTry`, which nothing here does.

```mermaid
flowchart LR
    subgraph own["This program"]
        r["reader_v2<br/>peek, observe, refresh"]
        p["providers<br/>claude, codex, antigravity"]
        o[("own root<br/>readings/v2")]
    end
    peer[("peer roots<br/>readings/v2")]
    lock["lock folder<br/>one per user"]
    r -- "reads and writes" --> o
    r -- "reads only" --> peer
    r -- "flock per seat and domain" --> lock
    r -- "at most one ask, under the lock" --> p
```

- **`peek`** reads the files and calls the model's selection. No lock, no vendor, no folder made.
- **`list_peer_seats`** goes by the files' names in the peers' folders and lets `peek` say what counts.
  A `local-` or `named-` key proves no seat and is left out.
- **`refresh`** looks, takes the lock, looks again and only then asks. It returns early when the
  evidence is fresh (unless a person asked), when someone asked since this call began, when a busy
  deadline is in force, or when the source was tried less than five seconds ago. A lock that stays
  taken ends in `in_progress` with the dated value; a lock that cannot be made at all costs the
  coordination, not the answer (`degraded`).
- **A commit** reads this owner's record, merges, writes a temporary file, checks the identity once
  more and renames. Several processes of one owner take turns on a short lock of their own, apart
  from the refresh lock, so publishing what a chat just measured never waits for a vendor.
- **What is merged:** the newest entry per meter (told apart as the selection does: id, scope,
  cadence, unit, currency) and source. A meter the new attempt did not mention keeps its own time
  until its period is over. A failed attempt replaces nothing but the check.
- **An attempt that cannot be attributed** is filed nowhere, not even as a failed check: a note in
  the seat's file would be a statement about a seat nobody proved. If the account changed, or the
  answer is another's (`Collected::identity_changed`), the numbers are dropped, and the caller gets
  what was known before with `degraded: "identity_changed"`. If nobody can say whose they are, the
  caller alone sees them, with a null `seatKey`. The price is that each program waiting for the
  same seat then asks for itself, one after the other.
- **A program told to stop** files nothing either, also when the signal comes during the commit.
- **`paths`** asks the system for the home (`getpwuid_r`) and the temporary folder (`confstr` on
  macOS; `$XDG_RUNTIME_DIR` if it is private, else a protected folder in `/tmp`, on Linux), never
  `$HOME` or `$TMPDIR`: a worker with a throwaway home meets the same locks as the apps. A host
  that needs the lock of a refresh itself gets its path from `refresh_lock_path`, the function
  `refresh` names it with.
- **Providers** are Cargo features. Claude reads `oauthAccount` ids and labels from `.claude.json`
  through a bounded streaming key-extractor (`parse_claude_oauth_account_reader`, opened with
  `O_NOFOLLOW | O_NONBLOCK`, never reading credentials or loading the whole history file into memory).
  Codex's own files and Antigravity's answer name no account, so those readings are keyed to this
  machine through `agent_usage_model::v2::local_seat_key` (the single seat-key authority, exposed as
  `au_v2_local_seat_key`, producing `<vendor>/local-…`), take no evidence from other programs, and are
  never for automated action. Codex's sign-in file holds tokens and is not opened to find out more.
- **Codex's time is its event's.** A session found again today is as old as it was.

`unsafe` is in three modules here: `lock`, `process` and `paths`.

## Stage 2: `agent-usage-ffi`

A static library `libagent_usage.a` in three variants, each with its headers and module map
(`import AgentUsage` in all). The headers are hand-written, and `scripts/gate-mac.sh` and
`scripts/smoke.sh` check that they and the library name the same functions. The Rust side is wrappers
that move strings across the boundary and catch panics, one file per header; each call's work is
`agent_usage_collect::wire` and `wire_v2` (safe, tested without a C compiler) or the model.

`include/agent_usage.h` (`src/lib.rs`), in every library:

| Function | What it is |
| --- | --- |
| `const char *au_version(void)` | the version; static, never `NULL`, never freed |
| `void au_free(char *)` | releases any returned string; `NULL` is fine |
| `char *au_providers(void)`, `char *au_discover(request_json)` | the providers in this build; what is there of them, from files alone |
| `char *au_v2_seat_key(request_json)`, `char *au_claude_folder_identity(request_json)` | a seat's opaque key from ids, from a local profile, from a name, or from a Claude Code folder's own record |
| `char *au_v2_local_seat_key(request_json)` | the key of a product's profile on this machine: the one hash, for a host whose product has no stable account id |
| `char *au_v2_peek(request_json)`, `char *au_v2_observe(request_json)`, `char *au_v2_refresh(request_json)` | the v2 exchange (above): read, publish, ask once |
| `char *au_v2_list_peer_seats(request_json)` | the verified seats the peers have readings of |
| `char *au_v2_lock_path(request_json)` | the file a refresh locks, the same for every program of the user |

`include/agent_usage_direct.h` (`src/direct.rs`, the feature `direct-read`), in the consumer library
only; it includes the first:

| Function | What it is |
| --- | --- |
| `char *au_eval(op, input_json)` | `host::eval`: the model's rules with the host's clock (`now`, and `source` where numbers are read, are required) |
| `AuReader *au_reader_new(config_json, char **error)`, `au_reader_restore(snapshot_json, char **error)` | a reader over `host::ReaderHandle`; `NULL` and the error object in `*error` when the input is not usable |
| `AuReader *au_reader_resume(snapshot_json, char **error)` | a reader from a snapshot after a restart: the read in flight is forgotten and the next tick reads again |
| `char *au_reader_handle(reader, event_json)` | one event in, `{actions, state, failing, inFlight}` out; a bad event leaves the reader unchanged |
| `char *au_reader_view(reader, now)` | what a host shows of the reader: state, numbers, whose they are, what is due (`docs/model.md`, "The reader's view") |
| `char *au_reader_snapshot(reader)`, `void au_reader_free(reader)` | the whole state as JSON to keep and restore; release |
| `char *au_claude_read(request_json, const AuHost *host)` | one direct read: sign-in and network from the host's callbacks, usage, optionally profile and plan; optional shared cache |
| `void au_http_respond(sink, status, body, len)`, `void au_http_fail(sink, kind, words)` | the host's answer inside its `http` callback; the body is copied and cut at `max_body` |
| `char *au_claude_ask(request_json)` | the `claude` fallback |
| `char *au_cache_read(request_json)` | a shared entry, no lock |
| `char *au_find_claude(request_json)` | cl_audit's file-only places for `claude` |
| `void au_credential_provide(sink, status, token, key, expires_at, plan)` | the host's answer inside its callback; every string is copied |

- **A program on the minimal or the providers library cannot read with a token**, and finds out at
  the first of four places: there is no header that declares the calls (it does not compile), no
  symbol (it does not link), no compiled source behind them (`scripts/check-minimal.sh`), and a
  build that held any would not pass `scripts/gate-mac.sh`.
- The v2 calls take no host and no callback: they need no token and no network of the host's. Their
  work is `agent_usage_collect::wire_v2`.
- With the `subscriptions` feature `au_eval` also has `subscription.resolve`; the model's own
  `host::eval` does not, so its operations are the same in every build.
- **Variants & XCFrameworks.** `scripts/build-mac.sh` builds `minimal` (v2 exchange, Claude),
  `providers` (v2 exchange; Claude, Codex, Antigravity), or `consumer` (v2 exchange and `direct-read`;
  Claude, Codex, Antigravity, `subscriptions`). `scripts/stage-release.sh` verifies each archive with
  `scripts/gate-mac.sh` and packages three attested XCFramework slices for SwiftPM:
  `AgentUsageMinimal`, `AgentUsageProviders`, and `AgentUsageConsumer`. Archives are stripped of
  debugging/backtrace DWARF (`debug = false`, `strip = true`), built free of build-machine paths, and
  packed with normalized timestamps and file order so their SHA-256 digests are reproducible.
- Every `char *` result is a new NUL-terminated UTF-8 JSON object and **never `NULL`**. A call
  that cannot be made, or a panic, is `{"error": "...", "kind": "badInput" | "unknownOp" |
  "noTransport" | "unsupported" | "internal"}`. A failed read is a result whose `outcome` says
  how.
- **`now` is always an argument** to the collector calls and is required; a request without it
  is refused before any credential is read.
- The credential callback fills an opaque sink through `au_credential_provide` before it
  returns, so Swift can hand over a token inside `withCString` and the library copies it.
- **The host supplies the network.** `AuHost { size, ctx, credential, http }` (`size` makes the
  struct extensible: a field past it reads as absent). The `http` callback receives an
  `AuHttpRequest` (url, a `name, value, ..., NULL` header array with no secret, `bearer`
  valid only during the callback, `timeout_secs`, `max_body`) and answers it with
  `au_http_respond` or `au_http_fail` (0 offline, 1 timed out, 2 other) **before it
  returns**; it runs on the calling thread, so the host blocks it (a semaphore around a
  `URLSession` task, never on its main thread) and follows redirects only to `https` on the
  same host. The library overwrites its copy of the bearer when the callback returns. A
  callback that never answers is a network failure ("the host gave no reply"). With no
  callback, a build **with** the `http` cargo feature uses `ureq`; a build without it (the
  macOS library) answers `noTransport`. `tests/smoke.swift` is the reference `URLSession`
  implementation, and cl_audit keeps URLSession for system proxies, PAC and user CAs.
- Panics never cross: every entry point is in `catch_unwind`, which needs unwinding, so the
  release profile is `opt-level = "z"`, `lto`, `codegen-units = 1`, `strip` and
  **`panic = "unwind"`** (never `abort`).
- **The reader decides, the host performs.** `au_reader_*` wraps `host::ReaderHandle`, a pure
  state machine: the host gives it events as JSON (`{"event": "tick", "now": ...}`), performs
  the actions it answers with (`readSignIn`, `fetchUsage`, `askThroughClaude`, ...) using
  `au_claude_read`, `au_claude_ask` and its own code, and feeds the results back as events.
  A handle's calls are serialised; its state can be kept as text and restored.
  (`agent_usage_collect::Driver` is the same loop run for a Rust host, with the I/O done.)

## `nuf-ai-usage`

A thin command over `reader_v2` and `wire_v2`, for callers that are no app. `unsafe` is forbidden in
it, and it is built without `direct-read`: it has no token and makes no request of its own.
`scripts/build-cli-mac.sh` builds it as it is released, without a path of the building machine.

- **Cached only unless told to wait.** `read` without a mode starts nothing and makes no folder.
- **One deadline.** `--timeout` covers every seat, the wait for another program and the asks
  together. Stopping a program that ignores its input takes up to two graces (3 s) more.
- **No answer is an answer.** The exit code is about the command. What a source said is in `checks`.
- **Signals.** A handler in the collector's `process` kills the running child's group, the run ends
  and tidies up, and the command exits with 128 and the signal. Only the command installs it; a
  library in someone's app never touches the app's signals.
- **Unverified readings** (no ids in the folder, or labels that fit two folders) are printed with a
  null `seatKey` and kept nowhere.

## Judgement calls (stage 2)

- **The fallback sends `initialize` as well as `get_usage`** (cl_kit's `ClaudeAsk`; cl_audit's
  `ClaudeUsageAsk` sends only `get_usage`), so a run also says which account it answered for
  (`Asked.account`).
- **One lock for the whole read**, held through the fallback, rather than one per request:
  it is what keeps followers from asking Claude Code a second time.
- **A shared failure is served as that failure** (`rateLimited`, `failed("HTTP 500")`) to the
  other processes' machines, which then apply their own backoff; they do not repeat the
  fallback.
- **Redirects are refused**; cl_audit's URLSession follows them. A 3xx is `Http(3xx)`.
- **Not ported**: the login shell, `npm config get prefix` and the Claude app's own copy in
  `ClaudeLocator` (they run programs or read other apps' folders); the host passes the path it
  found. `locate` has only the file-only places. cl_audit's `SharedReads` (one profile
  reusing another's reading in memory) is replaced by the cache, which also works across
  processes. Alerts, renewal, the status-line file, `SignInWatch` and the Keychain reads are
  the host's: the driver returns their actions.
- **The driver reads the machine through its getters** (`state()`, `usage()`, `next_fetch()`,
  `generation()`, ...) and feeds it only through `handle`.
- **The state words a failure is shared under** are the model's (`FetchState::word`, which
  escapes the reason as Swift does). The model has no reader for them yet, so the collector
  reads them back itself (`failure_of_state`); it should move into the model.
- **`Seat::same_account` has no cross-provider test** because `Provider` has one variant; the
  rule (the provider is compared first) is in the code and the test pins the rest.

## Next

1. More providers behind `Provider` (only `Claude` today).
2. A word reader for `FetchState` in the model, so the collector's `failure_of_state` goes.
