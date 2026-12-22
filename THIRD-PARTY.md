# Third-party notices

`agent-usage` itself is under the PolyForm Perimeter License 1.0.1 (see `LICENSE`). It builds on
open-source Rust crates. Each keeps its own licence and copyright, available in its crate's
source on crates.io and in `cargo vendor` output.

## Always linked

| Crate | Licence |
| --- | --- |
| `serde` (with `serde_core`) and `serde_derive` | MIT OR Apache-2.0 |
| `serde_json` (with `itoa`, `memchr`, `zmij`) | MIT OR Apache-2.0; `memchr`: Unlicense OR MIT |
| `proc-macro2`, `quote`, `syn`, `unicode-ident` (build-time only, for `serde_derive`: not in the library) | MIT OR Apache-2.0; `unicode-ident`: (MIT OR Apache-2.0) AND Unicode-3.0 |
| `libc` | MIT OR Apache-2.0 |
| `unicode-segmentation` (1.12.0, in the model crate: text is cut at grapheme clusters) | MIT OR Apache-2.0 |

## Only with the `http` feature

The `http` feature of `agent-usage-collect` (and of `agent-usage-ffi`) is the collector's own
HTTP transport: `ureq` over `rustls` with the `ring` crypto provider and the bundled Mozilla
roots. **It is off in the macOS static library** (`scripts/build-mac.sh`), where the host
supplies the network through `AuHost.http`; none of the crates below is in that library. A
build with the feature (`AGENT_USAGE_FEATURES=http scripts/build-mac.sh`, or a Rust program
that uses the default transport) links them, and its redistribution must carry these notices.

| Crate | Version | Licence |
| --- | --- | --- |
| `ureq` | 2.12.1 | MIT OR Apache-2.0 |
| `rustls` | 0.23.49 | Apache-2.0 OR ISC OR MIT |
| `rustls-webpki` | 0.103.17 | ISC |
| `rustls-pki-types` | 1.16.0 | MIT OR Apache-2.0 |
| `ring` | 0.17.14 | Apache-2.0 AND ISC (parts derived from BoringSSL and OpenSSL; see its `LICENSE`) |
| `untrusted` | 0.9.0 | ISC |
| `subtle` | 2.6.1 | BSD-3-Clause |
| `zeroize` | 1.8.1 | Apache-2.0 OR MIT |
| `webpki-roots` | 0.26.11 and 1.0.12 | CDLA-Permissive-2.0 (the Mozilla CA certificate list) |
| `base64` | 0.22.1 | MIT OR Apache-2.0 |
| `url`, `idna` 0.5.0, `form_urlencoded`, `percent-encoding` | 2.5.2, 0.5.0, 1.2.3, 2.3.2 | MIT OR Apache-2.0 |
| `unicode-bidi` | 0.3.18 | MIT OR Apache-2.0 |
| `unicode-normalization` | 0.1.26 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `tinyvec` | 1.13.3 | Zlib OR Apache-2.0 OR MIT |
| `getrandom` 0.2.17, `cfg-if`, `once_cell`, `log` | | MIT OR Apache-2.0 |

What the notices ask for:

- **BSD-3-Clause (`subtle`)**, **ISC (`rustls-webpki`, `untrusted`)**, **MIT**, **Zlib**: keep
  the copyright notice and licence text with a binary distribution.
- **Apache-2.0**: keep the licence text and any `NOTICE` the crate carries.
- **`ring`**: its `LICENSE` file (ISC for its own code, with the OpenSSL and BoringSSL
  licences for the parts derived from them) goes with a binary distribution.
- **`webpki-roots` (CDLA-Permissive-2.0)**: the licence text, or a link to it
  (<https://cdla.dev/permissive-2-0/>), goes with the bundled root list.

The versions are those in `Cargo.lock`; regenerate the list with
`cargo tree -p agent-usage-collect -e normal --target aarch64-apple-darwin` after a lock change.
