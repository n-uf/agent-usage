# agent-usage

The rules for reading an AI agent's subscription usage limits, as a small portable Rust library.

An agent such as Claude has limits: a five-hour window, a weekly window, sometimes
per-model weeks and a monthly spend. Showing them correctly takes more than parsing a reply.
You must know whose numbers they are, when they are old, when a limit counts as full, how long
to wait after a busy answer, and when a status page explains a failure. `agent-usage` holds
those rules in one place so that every app that needs them gets the same answers.

The rules come from [cl_audit](https://github.com/n-uf/cl_audit), a macOS app that shows Claude
usage. cl_audit publishes them as a language-neutral contract (181 cases). This library passes
all of them.

## Crates

| Crate | State | What it is |
| --- | --- | --- |
| `agent-usage-model` | built (stage 1) | The pure model: types, parsing of replies, identity and seat counting, stale / full / pace verdicts, the reader's timing state machine, the Claude status page. |
| `agent-usage-collect` | planned | The machine side: an HTTP client, the `claude` CLI fallback, the shared cache and the credentials, all reached through a host callback so the host decides what may be touched. |
| `agent-usage-ffi` | planned | A C ABI static library, so the Swift app can call the Rust core. |

## The one rule: the model never does I/O

`agent-usage-model` opens no file, makes no network call, starts no process, reads no clock and
no environment variable. Time comes in as an input value, data comes in as JSON, results go
out as values. This is what lets the same code run natively, in WebAssembly (for SpendBoard),
from Python and inside T3 Code, and what makes every rule testable with plain data.
Anything that touches the machine belongs in a later crate.

Money is never a float inside the model: credits and extra spend are exact decimals, and an
unknown amount is "unknown", not zero. (The contract's JSON shows money as numbers; `eval`
adds the exact text beside them, as `usedDecimal` and `capDecimal`.)

## Using it

Typed use from Rust:

```rust
use agent_usage_model::{limits, usage};
```

Or through the single boundary, which takes an operation name and a JSON value and returns JSON:

```rust
let out = agent_usage_model::eval("limit.full", &serde_json::json!({ "percent": 100 }))?;
```

The 22 operations and their shapes are defined in [`contract/README.md`](contract/README.md).
`agent_usage_model::OPS` lists them.

## Running the tests

```sh
cargo test --workspace                      # unit tests and all 181 contract cases
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
cargo build -p agent-usage-model --target wasm32-unknown-unknown --release
```

`crates/agent-usage-model/tests/contract.rs` runs every file in `contract/cases/` through
`eval` and compares with cl_audit's rules (only the keys the case names are checked, an absent
key equals null, numbers match within 1e-6). It prints a count per file and fails on any
mismatch, on a duplicate id, on an operation no case uses and on one `eval` does not implement.

## The contract copy

`contract/` is a verbatim copy of cl_audit's `Contract/` (the cases and the README that
defines each operation) plus `docs/contract/usage-file.md`. `contract/SOURCE` records the
cl_audit commit. Never edit the copies: when cl_audit changes a rule, copy the new files and
update `SOURCE`. If a case looks wrong, report it to cl_audit.

## More

[`docs/design.md`](docs/design.md): module map, the `eval` boundary, where each Swift file went,
and the decisions made.

## Licence

PolyForm Perimeter License 1.0.1, the same as cl_audit. See [`LICENSE`](LICENSE).
