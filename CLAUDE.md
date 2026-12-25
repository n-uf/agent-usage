# agent-usage

Tier 0 Rust core for the `cl_*` family (`cl_audit`, `cl_quick`, `nuf-ai-usage`, and future hosts): usage rules,
cross-process v2 exchange, provider collectors, and static C ABI libraries. See `README.md` and `docs/design.md`.

## Architecture & Crates

- **MSRV `1.80`** (workspace `edition = "2021"`, `unsafe_code = "forbid"` at the workspace level with narrow, audited
  `unsafe` confined to `agent-usage-collect` (`lock`, `process`, `paths`) and the `agent-usage-ffi` C boundary).
- **`contract/` canonical origin:** This repository owns `contract/` (181+ v1 contract vectors and `contract/v2/`).
  Contract changes land here first; consumers align to it.
- **`agent-usage-model`:** Pure domain model and rule engine. Zero file, network, process, clock, or environment I/O;
  dependencies are `serde`, `serde_json`, and `unicode-segmentation` only (WASM-compatible). Exposes `contract::eval`
  (test surface, never on the C ABI) and `host::eval` / `host::ReaderHandle` (production surface, clock always passed
  by the caller). Owns `v2::local_seat_key`, the single seat-key authority for machine-scoped provider profiles.
- **`agent-usage-collect`:** Machine side — `reader_v2` (`peek`, `observe`, `refresh`, `list_peer_seats`), provider
  collectors (`claude`, `codex`, `antigravity`), file/flock coordination (`O_NOFOLLOW`, `0600`/`0700`, atomic rename),
  and the streaming `.claude.json` `oauthAccount` key-extractor (`parse_claude_oauth_account_reader`, `O_NOFOLLOW |
  O_NONBLOCK`, bounded read, never reads credentials). Direct HTTP/token code is gated behind the `direct-read` feature.
- **`agent-usage-ffi`:** C ABI static libraries (`libagent_usage.a`) with hand-written headers (`agent_usage.h`,
  `agent_usage_direct.h`). Every entry point wraps execution in `catch_unwind` (`panic = "unwind"`, never `abort`);
  results are NUL-terminated UTF-8 JSON strings freed via `au_free`.
- **`nuf-ai-usage`:** Thin CLI over `reader_v2`/`wire_v2`, built without `direct-read` and with `unsafe` forbidden.

## Attested XCFramework Slices & Tokenless Firewall

`scripts/stage-release.sh` packages three attested, reproducible XCFramework archives for SwiftPM binary targets:

- **`AgentUsageMinimal`** (`minimal`): Claude provider, tokenless v2 exchange only.
- **`AgentUsageProviders`** (`providers`): All providers (Claude, Codex, Antigravity), tokenless v2 exchange only.
- **`AgentUsageConsumer`** (`consumer`): All providers plus `direct-read` and `subscriptions` (for direct-auth hosts
  such as `cl_audit`).

Tokenless slices (`minimal`, `providers`) enforce a compile-time firewall: `direct-read` source files, headers
(`agent_usage_direct.h`), and symbols are excluded from compilation and linking (`scripts/check-minimal.sh`,
`scripts/gate-mac.sh`). No crate links `Security.framework` or invokes `security`.

Release archives are built with `opt-level = "z"`, `lto = true`, `codegen-units = 1`, `debug = false`, and `strip = true`
(stripping backtrace/debug DWARF where reproducible), normalized timestamps/file order, and verified free of build-machine
paths (`refuse_machine_paths`).

## Verification, Offload & Releases

- **Required local gates** (run heavy local builds/tests serially through `~/.claude/bin/heavy.sh`):
  - `python3 scripts/leak-scan.py --all` (fail-closed secret/path/email scan)
  - `scripts/check-minimal.sh` (compile-time tokenless firewall proof)
  - `scripts/gate-mac.sh <variant> <archive>` and `scripts/smoke.sh` (symbol/header/ABI gates)
  - `scripts/stage-release.sh` (stages all three XCFrameworks, CLI binary, and `SHA256SUMS`)
- **Remote `$0` offload (`nuf.yaml`):**
  - Linux (`full`): `~/.claude/bin/nuf-run --by <stream> full`
  - macOS (`mac-test`, `mac-libs`): `~/.claude/bin/nuf-run --macos --by <stream> <set>`
- **Release-at-boundary rule:** Regular PRs never bump workspace `version` or push tags mid-wave. Releases are cut
  cleanly at wave boundaries via a release PR, verified CI, staged/attested archives, and immutable tags.
