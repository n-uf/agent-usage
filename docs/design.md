# Design

Stage 1 of `agent-usage` is the pure model, at parity with cl_audit's 181 contract cases.
Stage 2 is the machine side (`agent-usage-collect`) and the C ABI (`agent-usage-ffi`). The
sections on them follow the model's.

## Layers

```mermaid
flowchart TB
    subgraph hosts["Hosts"]
        swift["cl_audit (Swift)"]
        wasm["a server via WASM"]
        py["Python"]
        tools["other local tools"]
    end
    ffi["agent-usage-ffi<br/>C ABI static lib"]
    collect["agent-usage-collect<br/>HTTP, claude CLI, shared cache,<br/>credentials via host callback"]
    model["agent-usage-model<br/>pure: no file, network, process,<br/>clock or env"]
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
| `usage` | Reading the usage endpoint's answer (windows, scoped weeks, `extra_usage` with `decimal_places`, `spend`, `out_of_credits`) and Claude Code's `get_usage` lines; the profile reply's ids and email. |
| `plan` | Plan facts from the profile reply (paid, none, unclear) and plan size (weekly multiple of Pro, team). |
| `identity` | The one seat rule: comparing identities, seat keys, grouping profiles so a seat counts once. |
| `limits` | Numbers whose reset passed, full (100% rounded half away from zero), the blocker, refusals, the week-only row rule, fresh and grey ages from the read interval. |
| `pace` | Least-squares pace of a limit over the newest reset window and the mark that says it holds. |
| `headline` | What a reader may show: other account's numbers, expired or no plan, unconfirmed owners, fresh vs last known, stale tier. |
| `record` | The status file: strict decode, "current at now", shown record. |
| `reader` | The timing state machine: events in, actions out. 429 backoff, rejected sign-ins, lookup backoff, renewals, sign-in races. |
| `status` | status.claude.com summary parsing and the poll backoff. |
| `eval` | The `eval(op, json) -> json` dispatcher, `Error`, `OPS`. |

## The `eval` boundary

```rust
pub fn eval(op: &str, input: &serde_json::Value) -> Result<serde_json::Value, Error>
```

`eval` implements exactly the contract's 22 operation names and output shapes
(`contract/README.md`). It is a thin layer: it reads the input object, calls the typed API,
writes the output. It holds no rule of its own. It is the surface the FFI and WASM builds will
expose, so a host in any language needs one function and JSON.

- An unknown operation is `Error::UnknownOp`.
- A word the contract does not know (a `mode`, `limit`, `refusedOn`, `failure`, script
  `event`) is `Error::BadInput`, never a silent default.
- A `reader.script` whose steps go back in time, or whose `asked` is after its `at`, is an error.
- Where an operation needs a clock and the input names none, it is 1800000000.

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
| `Sources/UsageParser.swift` | `usage` |
| `Sources/PlanFacts.swift` | `plan` |
| `Sources/Reading.swift`, `Sources/Capacity.swift` | `model`, `identity` (seat counting) |
| `Sources/ReaderMachine.swift` | `reader` |
| `Sources/StatusRecord.swift` | `record` |
| `Sources/ClaudeStatus.swift` (and `ClaudeStatusPoller.backoff`) | `status` |
| `Sources/LimitHistory.swift` | `pace` |
| `Sources/Reader.swift` (`SharedReads.key`) | `identity::seat_key` |
| `Vendor/cl_kit/Core/Limits.swift` | `limits` |
| `Vendor/cl_kit/Core/Identity.swift` | `identity` |
| `Vendor/cl_kit/Core/Headline.swift` | `headline` |
| `Vendor/cl_kit/Core/Pace.swift` | `pace` |
| `Vendor/cl_kit/Core/Display.swift` (the stale tier only) | `headline::tier` |
| `Checks/contract/main.swift` | `eval` (the ops) and `tests/contract.rs` (the comparison) |

## Decisions

- **Pure model, no I/O.** Time is an argument. This is what makes WASM, FFI and plain-data tests
  possible, and it is enforced by what the crate depends on: `serde_json` only.
- **Exact money.** `Decimal` holds a 128-bit mantissa and a scale. Amounts are built from
  `amount_minor` and its exponent, or from `used_credits` with `decimal_places`, without a float.
  An exponent outside -18..18 makes the amount unknown. `eval` writes money as a JSON number
  (the contract requires numbers) and adds `usedDecimal` / `capDecimal` as exact text.
- **Rust 1.80, one dependency.** `serde_json` only; the ISO 8601 parser is written in the crate.
- **Strict where cl_audit is strict.** `record.decode` copies Swift's `JSONDecoder`: a known key
  of the wrong type makes the whole record absent. Elsewhere readers are tolerant, as in Swift.
- **Machine state out, rules in.** The reader state machine returns actions
  (`ReadSignIn`, `LookUp`, `NumbersTaken`, `Written`, ...) and the host performs them.
- **Cases are never edited.** A case that looks wrong is reported to cl_audit; this repository
  keeps its copy verbatim (`contract/SOURCE`).

## Judgement calls

- Booleans are not accepted as numbers for percents and dates (the Swift `NSNumber` quirk is not
  copied); the credits `enabled` / `out` flags do accept a number (non-zero is true), as Swift does.
- Fractional seconds in an ISO date accept any number of digits.
- `status::clean_line` shortens by characters, not grapheme clusters.
- Only the stale tier of cl_audit's `ProfileDisplay` is ported, not its drawing helpers; plan
  log-line helpers are not ported (they are presentation, not rules).

## Stage 2: `agent-usage-collect`

Everything that touches the network, a process or a file. Dependencies: `agent-usage-model`,
`serde_json`, `libc` and (feature `http`, on by default) `ureq`.

### The boundary and the credential rule

```mermaid
flowchart LR
    subgraph host["Host (Swift app, test, other Rust)"]
        kc["its own credential reader<br/>(Keychain stays in Swift)"]
        net["its own network stack<br/>(optional)"]
    end
    subgraph collect["agent-usage-collect"]
        drv["Driver"]
        cli["claude CLI ask"]
        cl["ClaudeClient"]
        cache["shared cache"]
    end
    kc -- "Credentials::sign_in -> Secret" --> drv
    net -. "Transport (or the ureq default)" .-> cl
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
| 200 with a usage body | `Ok(Usage)` (read at the answer's time, source `Anthropic`) | `ok` |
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
print of a request shows it). The default, `UreqTransport`, is `ureq` over rustls with the
`ring` provider and the bundled Mozilla roots: no native-tls, no Security.framework, no system
trust store. Redirects are not followed (the token goes only to the host it was built for);
proxies come from the environment. A host with its own stack implements `Transport`.

### The `claude` fallback

A port of cl_audit's `ClaudeUsageAsk` and cl_kit's `ClaudeAsk`:

- `claude -p --strict-mcp-config --no-session-persistence --input-format stream-json
  --output-format stream-json --verbose --tools "" --setting-sources ""
  --disable-slash-commands --settings {"disableAllHooks":true}`, in a fresh temporary folder
  (mode 0700, removed after), its own process group, stderr dropped.
- The environment is cl_kit's allow-list (`environment::make`): who and where the user is,
  language, proxies and certificates; never a key, token, another provider, base URL or extra
  headers. `CLAUDE_CONFIG_DIR` is the profile's folder (unset for the default one), `claude`'s
  own folder and the install places first on `PATH`, traceless and quiet variables set.
- Two control requests are written, `initialize` (its account) and `get_usage` (read-only).
  The run ends on the `get_usage` answer, on `claude`'s end, or after the timeout (30 s).
- The stop is step by step, each a grace (1.5 s) after the last: the input closed (a
  stream-json `claude` ends at its input's end), SIGTERM to the group, SIGKILL to the group;
  what the leader leaves in its group is killed before it is reaped, so a signal never reaches
  a pid given to someone else. `Asked.stop` says which step ended it.
- The numbers are read by the model (`usage::from_claude_code`), and "answered with no limits"
  is told from a failed run (`claude_code_said_no_limits`).
- One run at a time in the process. The path of `claude` is the host's; the profile's folder
  must be a plain folder, never a link, and is never made.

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

The key is the host's: the seat key (`identity::seat_key`) when the seat is known, else the
profile id. In the file name every byte other than letters, digits, `.` (not first), `_` and `-`
is `%xx`, and a long key is cut and given a hash, so two keys never share a file.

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
  "source": "Anthropic",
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
    L -- timed out --> U["fetch for oneself,<br/>write nothing"]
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
- The driver holds the lock from the direct read through the fallback to the end of its
  `handle` call, then writes the entry the machine ended in. Others that find a failure
  entry serve that failure and do not ask Claude Code again (whoever wrote it has).
- "Refresh now" skips a young entry (it keeps a two-second one so two windows asking at once
  make one read) and ignores `nextTry`.

## Stage 2: `agent-usage-ffi`

A static library `libagent_usage.a` with `include/agent_usage.h` and `module.modulemap`
(`import AgentUsage`). The header is hand-written and `scripts/smoke.sh` checks that it and
the library name the same functions. The Rust side is one file of wrappers that move strings
across the boundary and catch panics; each call's work is `agent_usage_collect::wire` (safe,
tested without a C compiler) or the model.

| Function | What it is |
| --- | --- |
| `const char *au_version(void)` | the version; static, never `NULL`, never freed |
| `void au_free(char *)` | releases any returned string; `NULL` is fine |
| `char *au_eval(op, input_json)` | the contract operations; **the contract/test surface**, not the production one (some fix the clock and source) |
| `char *au_claude_read(request_json, au_credential_cb, ctx)` | one direct read: sign-in from the callback, usage, and by default profile and plan; optional shared cache |
| `char *au_claude_ask(request_json)` | the `claude` fallback |
| `char *au_cache_read(request_json)` | a shared entry, no lock |
| `char *au_find_claude(request_json)` | cl_audit's file-only places for `claude` |
| `void au_credential_provide(sink, status, token, key, expires_at, plan)` | the host's answer inside its callback; every string is copied |

- Every `char *` result is a new NUL-terminated UTF-8 JSON object and **never `NULL`**. A call
  that cannot be made, or a panic, is `{"error": "...", "kind": "badInput" | "unknownOp" |
  "noTransport" | "internal"}`. A failed read is a result whose `outcome` says how.
- **`now` is always an argument** to the collector calls and is required; a request without it
  is refused before any credential is read.
- The credential callback fills an opaque sink through `au_credential_provide` before it
  returns, so Swift can hand over a token inside `withCString` and the library copies it.
- Panics never cross: every entry point is in `catch_unwind`, which needs unwinding, so the
  release profile is `opt-level = "z"`, `lto`, `codegen-units = 1`, `strip` and
  **`panic = "unwind"`** (never `abort`).
- TODO(reader-handle): the stateful reader (`au_reader_new`, `au_reader_handle`,
  `au_reader_snapshot`, `au_reader_restore`, `au_reader_free`) is waiting for the model's
  host API (a reader handle with JSON events and actions and snapshot/restore). It is not
  written against `ReaderMachine`'s public fields.

## Judgement calls (stage 2)

- **The fallback sends `initialize` as well as `get_usage`** (cl_kit's `ClaudeAsk`; cl_audit's
  `ClaudeUsageAsk` sends only `get_usage`), so a run also says which account it answered for
  (`Asked.account`). It ends on the `get_usage` answer and does not wait for `initialize`.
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
- **The driver reads the machine's public fields** (`state`, `usage`, `next_fetch`,
  `generation`, ...); it will move to the model's host API when that lands.

## Next

1. The reader handle in the C ABI (above), once the model's host API exists.
2. More providers behind `Provider` (only `Claude` today).
