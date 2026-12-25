# What a release publishes

macOS, arm64, deployment target 13.0. `scripts/stage-release.sh` puts all of it in `dist/release/`
from the three builds and checks each file once more. It publishes nothing.

| Asset | What it is |
| --- | --- |
| `libagent_usage-mac-minimal.a` | the minimal library: the v2 exchange with Claude; no code that takes a token |
| `libagent_usage-mac-consumer.a` | the consumer library: that with every provider, and the direct read |
| `agent_usage.h` | the header of both |
| `agent_usage_direct.h` | the consumer library's second header; it includes the first |
| `module.modulemap` | the consumer library's module map: both headers |
| `module-mac-minimal.modulemap` | the minimal library's: `agent_usage.h` alone. Save it as `module.modulemap` |
| `nuf-ai-usage-darwin-arm64` | the command |
| `SHA256SUMS` | the sha256 of every other asset |
| `libagent_usage.a` | the consumer library under its name until 0.2.0, the same bytes. For one more release; then it goes |

A program saves its library as `libagent_usage.a` in a folder with that variant's headers and
module map, and nothing of the other variant's. Both are `import AgentUsage` in Swift.

`AGENT_USAGE_VARIANT=providers scripts/build-mac.sh` builds a third library, the exchange with every
provider and no code that takes a token. No release publishes it yet.

## Making one

```sh
AGENT_USAGE_VARIANT=minimal scripts/build-mac.sh && DIST_DIR=dist/mac-minimal scripts/smoke.sh
AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh && DIST_DIR=dist/mac-consumer scripts/smoke.sh
scripts/build-cli-mac.sh
scripts/stage-release.sh
```

`.github/workflows/macos.yml` does the same for every pull request. The bytes depend on the source,
the Rust toolchain and, for the command, Xcode's linker. They do not depend on the folder they were
built in.

## Coming from 0.2.0

- `agent_usage.h` lost `au_eval`, `au_reader_*`, `au_credential_provide`, `au_http_*`, `au_claude_read`,
  `au_claude_ask`, `au_cache_read` and `au_find_claude` to `agent_usage_direct.h`. A C program that
  uses them includes that one. A Swift program changes nothing: the consumer library's module map has
  both headers, which must lie beside it.
- The minimal library has none of those functions any more.
- `au_v2_peek` and `au_v2_refresh` also answer `windows[].level`, `windows[].pace` and `blocker`. Nothing
  that was there changed.
- New: `au_v2_list_peer_seats` and `au_v2_lock_path`.
