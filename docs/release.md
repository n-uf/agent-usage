# What a release publishes

macOS, arm64, deployment target 13.0. `scripts/stage-release.sh` puts all of it in `dist/release/`
from the four builds and checks each file once more. It publishes nothing.

| Asset | What it is |
| --- | --- |
| `libagent_usage-mac-minimal.a` | the minimal library: the v2 exchange with Claude; no code that takes a token |
| `libagent_usage-mac-providers.a` | the providers library: the same exchange with Claude, Codex and Antigravity, as tokenless |
| `libagent_usage-mac-consumer.a` | the consumer library: that with every provider, and the direct read |
| `agent_usage.h` | the header of all three |
| `agent_usage_direct.h` | the consumer library's second header; it includes the first |
| `module.modulemap` | the consumer library's module map: both headers |
| `module-mac-minimal.modulemap` | the minimal library's: `agent_usage.h` alone. Save it as `module.modulemap` |
| `module-mac-providers.modulemap` | the providers library's: `agent_usage.h` alone. Save it as `module.modulemap` |
| `AgentUsageMinimal.xcframework.zip` | the minimal library, its header and its module map, for SwiftPM |
| `AgentUsageProviders.xcframework.zip` | the providers library's, the same way |
| `AgentUsageConsumer.xcframework.zip` | the consumer library's, with both headers |
| `nuf-ai-usage-darwin-arm64` | the command |
| `SHA256SUMS` | the sha256 of every other asset |
| `libagent_usage.a` | the consumer library under its name until 0.2.0, the same bytes. For one more release; then it goes |

A program saves its library as `libagent_usage.a` in a folder with that variant's headers and
module map, and nothing of another variant's. All three are `import AgentUsage` in Swift. A program
takes one variant, never two: they are the same module and the same functions.

## From SwiftPM

Each `.xcframework.zip` holds one XCFramework with one library, for macOS on arm64. It is a binary
target. The target's name must be the archive's, the module is `AgentUsage` in each, and the
checksum is the archive's line in `SHA256SUMS`:

```swift
targets: [
    .binaryTarget(
        name: "AgentUsageProviders",
        url: "https://github.com/n-uf/agent-usage/releases/download/v<version>/AgentUsageProviders.xcframework.zip",
        checksum: "<its sha256 in SHA256SUMS>"
    ),
    .executableTarget(
        name: "Host",
        dependencies: ["AgentUsageProviders"],
        linkerSettings: [.linkedLibrary("resolv")]
    ),
]
```

The library is static and is linked into the program: there is nothing to embed or sign. The package
needs `platforms: [.macOS(.v13)]` or later.

## Making one

```sh
AGENT_USAGE_VARIANT=minimal scripts/build-mac.sh && DIST_DIR=dist/mac-minimal scripts/smoke.sh
AGENT_USAGE_VARIANT=providers scripts/build-mac.sh && DIST_DIR=dist/mac-providers scripts/smoke.sh
AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh && DIST_DIR=dist/mac-consumer scripts/smoke.sh
scripts/build-cli-mac.sh
scripts/stage-release.sh
```

`.github/workflows/macos.yml` does the same for every pull request. The bytes depend on the source,
the Rust toolchain and, for the command and the archives, Xcode. They do not depend on the folder
they were built in, nor on the time.

## Where the files came from

A release's files are attested with
[`actions/attest-build-provenance`](https://github.com/actions/attest-build-provenance): a signed
statement of which commit and which workflow run made each of them. The step goes in the job that
built them, after `scripts/stage-release.sh` and before anything is uploaded:

```yaml
permissions:
  contents: write      # the release
  id-token: write      # the signature
  attestations: write  # where the statement is kept

steps:
  # ... the builds, then scripts/stage-release.sh
  - uses: actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8 # v4.2.2
    with:
      subject-checksums: dist/release/SHA256SUMS
```

`SHA256SUMS` names every other asset, so one step covers them all. `macos.yml` does not do this: it
runs for pull requests, publishes nothing and has `contents: read` alone. No workflow here makes a
release yet, and the releases up to 0.3.0 have no attestation. Files built on somebody's own machine
cannot have one.

Anyone can check a file from a release that has it:

```sh
gh attestation verify AgentUsageProviders.xcframework.zip --repo n-uf/agent-usage
```

## Coming from 0.3.0

- New: the providers library, and the three XCFrameworks. Nothing that was there changed its name.
- `au_v2_peek` and `au_v2_refresh` also answer `verifiedIdentity` where the writers of what is shown
  said how they knew the account. A Claude reading that `au_v2_refresh` files says `bracketed`.

## Coming from 0.2.0

- `agent_usage.h` lost `au_eval`, `au_reader_*`, `au_credential_provide`, `au_http_*`, `au_claude_read`,
  `au_claude_ask`, `au_cache_read` and `au_find_claude` to `agent_usage_direct.h`. A C program that
  uses them includes that one. A Swift program changes nothing: the consumer library's module map has
  both headers, which must lie beside it.
- The minimal library has none of those functions any more.
- `au_v2_peek` and `au_v2_refresh` also answer `windows[].level`, `windows[].pace` and `blocker`. Nothing
  that was there changed.
- New: `au_v2_list_peer_seats` and `au_v2_lock_path`.
