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
| `agent-usage-collect` | built (stage 2) | The machine side: the Claude usage and profile requests over a `Transport` (default `ureq` + rustls/ring), the `claude` CLI fallback, a secret-free shared cache with an OS file lock, and a `Driver` that runs the model's reader state machine. The token comes from the host through `Credentials`; nothing here reads one. |
| `agent-usage-ffi` | built (stage 2) | A C ABI static library (`libagent_usage.a`, its headers, a module map) so that a Swift app can call the Rust core. `agent_usage.h` is the exchange between programs, without a token. `agent_usage_direct.h`, in the consumer library only, adds `au_eval`, the reader as a handle (`au_reader_*`), the direct read, and a host with a credential callback and a network callback. |
| `nuf-ai-usage` | built | A command over the collector for scripts and workers: the limits of the products on this machine as JSON, in the foreground, without a token. |

## The one rule: the model never does I/O

`agent-usage-model` opens no file, makes no network call, starts no process, reads no clock and
no environment variable. Time comes in as an input value, data comes in as JSON, results go
out as values. This is what lets the same code run natively, in WebAssembly (on a server, say),
from Python and inside other local tools, and what makes every rule testable with plain data.
Anything that touches the machine belongs in `agent-usage-collect`.

## The credential rule

**No crate here reads a credential.** They do not link Security.framework, never call the
`security` tool and never open a file that holds a token. (To know whose a reading is, the v2
calls look at the account ids and names Claude Code records in `.claude.json`. The ids go into a
hash, and none of it is in a record or a result.) The host (cl_audit keeps its Keychain reader in
Swift) answers a `Credentials` callback with a token, or with "none", "denied" or "unreadable".
The token is held in memory as a `Secret` (no `Display`, a `Debug` that shows nothing, zeroed
on drop) while the reader's sign-in is kept, is never written to a file, a log or the cache,
and is in no result. `scripts/build-mac.sh` fails the build if the static library references a
Security symbol.

A program that needs no token need not trust that: everything that takes one is behind the Cargo
feature `direct-read`. The minimal library, the providers library (the same with every product) and
`nuf-ai-usage` are built without it and hold none of that code, which `scripts/gate-mac.sh` and `scripts/check-minimal.sh` check.

Money is never a float inside the model: credits and extra spend are exact decimals, and an
unknown amount is "unknown", not zero. (The contract's JSON shows money as numbers; `eval`
adds the exact text beside them, as `usedDecimal` and `capDecimal`.)

## Using it

Typed use from Rust:

```rust
use agent_usage_model::{limits, usage};
```

Or through the single boundary, which takes an operation name and a JSON value and returns JSON.
The host's clock is always an argument:

```rust
let out = agent_usage_model::host::eval(
    "limit.full",
    &serde_json::json!({ "percent": 100, "mode": "display", "now": 1_800_000_000 }),
)?;
```

`host::eval` is the production surface (the C ABI's `au_eval`): `now` is required wherever a
time is judged and `source` wherever numbers are read, and it adds a reader as a handle
(`reader.new`, `reader.handle`, `host::ReaderHandle`). `contract::eval` is the test surface:
the 22 operations of [`contract/README.md`](contract/README.md) with their fixed clock, run by
the 181 cases. Both are described in [`docs/model.md`](docs/model.md).

Reading usage from the machine, from Rust (the host supplies the token and `now`):

```rust
use agent_usage_collect::{ClaudeClient, Secret};

let client = ClaudeClient::with_default_transport();
let usage = client.fetch_usage(&Secret::new(token_from_my_keychain_reader))?; // Result<Usage, Failure>
```

From C or Swift, `au_claude_read(request_json, host)` does the same. The host (an `AuHost`)
gives two callbacks: one for the token and one for the network, so the app's own `URLSession`
makes the request (system proxies, PAC files and the user's certificate authorities apply) and
this library links no TLS stack. `au_claude_ask` is the `claude` fallback; see
[`crates/agent-usage-ffi/include/agent_usage_direct.h`](crates/agent-usage-ffi/include/agent_usage_direct.h)
and the `URLSession` example in `crates/agent-usage-ffi/tests/smoke.swift`.

A read request always carries `now` (the host's clock; the call's own time moves on from it):

```json
{ "now": 1800000000, "timeoutSecs": 20, "profile": false,
  "cache": { "dir": "/path/to/a/cache/folder", "key": "ann@example.com/lab" } }
```

### Sharing readings between programs

Programs of one user can each measure and still show the same value, with no daemon and no common
folder: each writes records under a root of its own and is told which peers' roots it may read.
[`contract/v2/`](contract/v2/README.md) defines the files and the choice among them.

| From C or Swift | What it does |
| --- | --- |
| `au_v2_peek` | what is known now, from files alone, and what it means: `level`, `pace`, `blocker` |
| `au_v2_list_peer_seats` | the verified seats that other programs have readings of |
| `au_v2_observe` | publishes a measurement the app already has |
| `au_v2_refresh` | asks one source, once among all of the user's programs, or uses what another just found |
| `au_v2_seat_key`, `au_claude_folder_identity` | whose limits: an opaque key, never an address or a name |
| `au_v2_local_seat_key` | the key of a product's profile on this machine, where the account has no stable id |
| `au_providers`, `au_discover` | what this build can read, and what of it is on this machine |
| `au_v2_lock_path` | the file a refresh locks, for a program that must keep one out |

From Rust these are `agent_usage_collect::reader_v2` and `providers`, and the selection alone is
`agent_usage_model::v2::select_peek`.

### From a script

```sh
cargo build --release -p nuf-ai-usage      # target/release/nuf-ai-usage

nuf-ai-usage discover --json               # which products there are, from files alone
nuf-ai-usage read --json                   # what is known now: starts nothing
nuf-ai-usage read --json --wait            # asks for what is older than --max-age (300 s)
nuf-ai-usage read --json --wait --config-dir ~/.claude-work --timeout 20
```

The answer is `{"outputVersion": 1, "asOf": ..., "results": [...]}` with one result
(`contract/v2/result.schema.json`) per seat and product, those with nothing to show included. The
exit code is 0 for any well-formed answer, 64 for a wrong command line, 70 when the command itself
failed, and 128 plus the signal when it was stopped; a signal takes the running child with it.

It looks in the user's own home, whatever `$HOME` says, and needs nothing on `PATH`. Without
`--owner-root` it keeps its readings in a private temporary folder, and it looks at another
program's only where `--peer-root` says. Its results hold no name, address or path; `discover`
names folders, which may be private.

## Running the tests

```sh
cargo test --workspace                      # unit tests and all 181 contract cases
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
cargo build -p agent-usage-model --target wasm32-unknown-unknown --release
```

`crates/agent-usage-model/tests/contract.rs` runs every file in `contract/cases/` through
`contract::eval` and compares with cl_audit's rules (only the keys the case names are checked,
an absent key equals null, numbers match within 1e-6). It prints a count per file and fails on
any mismatch, on a duplicate id, on an operation no case uses and on one `eval` does not
implement.

The collector's tests use fakes only: a fake transport for every outcome class (200, 401, 403,
429, 5xx, offline, garbage), a fake `claude` shell script
(`crates/agent-usage-collect/tests/fixtures/fake-claude.sh`) for the fallback including
timeout and kill, and real file locks between threads and between processes. No real network,
no real credentials and no real `claude` are used.

## The macOS static library

```sh
# one variant, in a folder of its own; smoke.sh links it from C and from Swift (import AgentUsage)
AGENT_USAGE_VARIANT=minimal scripts/build-mac.sh && DIST_DIR=dist/mac-minimal scripts/smoke.sh
AGENT_USAGE_VARIANT=providers scripts/build-mac.sh && DIST_DIR=dist/mac-providers scripts/smoke.sh
AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh && DIST_DIR=dist/mac-consumer scripts/smoke.sh

scripts/build-cli-mac.sh   # the command as it is released: dist/cli/nuf-ai-usage
```

| Variant | Folder | Headers | Providers | Direct read, `au_eval` |
| --- | --- | --- | --- | --- |
| `minimal` | `dist/mac-minimal/` | `agent_usage.h` | Claude | no |
| `providers` | `dist/mac-providers/` | `agent_usage.h` | Claude, Codex, Antigravity | no |
| `consumer` | `dist/mac-consumer/` | that and `agent_usage_direct.h` | Claude, Codex, Antigravity | yes, with `subscription.resolve` |
| none given | `dist/mac/` | as `consumer` | as `consumer` | yes |

A library exports exactly the functions its headers declare. Debugging symbols, the standard
library's above all, are stripped, and the same source and toolchain give the same bytes.

`build-mac.sh` builds `aarch64-apple-darwin` with `MACOSX_DEPLOYMENT_TARGET=13.0` **without**
the `http` feature (no TLS stack; the host supplies the network). It checks that the library has
no Security.framework symbol, that a minimal or providers one has nothing of a direct read
(`scripts/gate-mac.sh`), and that no path of the building machine is in it, and prints the sha256 of
each file. [`docs/release.md`](docs/release.md) has the names a release publishes them under. Build paths are remapped (for Rust and for the C a dependency compiles), so the library
holds no build path and does not depend on where it was built. Each file takes its place by a
rename after every check has passed, so an app may link while it is rebuilt. This is
what cl_audit vendors. Link with `-lresolv` (and libSystem, as always); no framework is needed.

`scripts/stage-release.sh` also packs each variant as an XCFramework in a zip, which a Swift package
takes as a binary target: `AgentUsageMinimal`, `AgentUsageProviders` or `AgentUsageConsumer`
([how](docs/release.md#from-swiftpm)).

`AGENT_USAGE_FEATURES=http scripts/build-mac.sh` adds the collector's own transport (`ureq`
over rustls) for a host that has no network of its own; see [`THIRD-PARTY.md`](THIRD-PARTY.md).

## The contract copy

`contract/` is a verbatim copy of cl_audit's `Contract/` (the cases and the README that
defines each operation) plus `docs/contract/usage-file.md`. `contract/SOURCE` records the
cl_audit commit. Never edit the copies: when cl_audit changes a rule, copy the new files and
update `SOURCE`. If a case looks wrong, report it to cl_audit.

[`contract/v2/`](contract/v2/README.md) is not part of that copy. It is this repository's own
contract: how independent programs share readings and pick the same one, with JSON schemas and
fixtures for an implementation in any language.

## More

[`docs/design.md`](docs/design.md): module map, the two `eval` surfaces, the collector, the
shared cache, the C ABI, where each Swift file went, and the decisions made.
[`docs/model.md`](docs/model.md): the model crate's API and judgement calls.
[`docs/release.md`](docs/release.md): what a release publishes and how it is made.

## Licence

PolyForm Perimeter License 1.0.1, the same as cl_audit. See [`LICENSE`](LICENSE).

Not affiliated with Anthropic. "Claude" is a trademark of Anthropic, PBC; this project only
reads the usage limits that a user's own Claude sign-in is shown.
