# Design

Stage 1 of `agent-usage`: the pure model, at parity with cl_audit's 181 contract cases.

## Layers

```mermaid
flowchart TB
    subgraph hosts["Hosts (later)"]
        swift["cl_audit (Swift)"]
        wasm["SpendBoard (WASM)"]
        py["Python"]
        t3["T3 Code"]
    end
    ffi["agent-usage-ffi (planned)<br/>C ABI static lib"]
    collect["agent-usage-collect (planned)<br/>HTTP, claude CLI, shared cache,<br/>credentials via host callback"]
    model["agent-usage-model (built)<br/>pure: no file, network, process,<br/>clock or env"]
    swift --> ffi
    wasm --> model
    py --> ffi
    t3 --> ffi
    ffi --> collect
    ffi --> model
    collect --> model
```

The model takes values in and gives values out. The machine side (`collect`) will do the I/O and
hand the results to the model as events. The host decides what `collect` may touch.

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

## Next

1. `agent-usage-collect`: HTTP and CLI readers, the shared cache, credentials through a host
   callback; it feeds `reader::Event`s and performs `reader::Action`s.
2. `agent-usage-ffi`: a C ABI over `eval` and the reader, as a static library for Swift.
3. More providers behind `Provider` (only `Claude` today).
