#!/usr/bin/env bash
# Builds libagent_usage.a for macOS (arm64, deployment target 13.0) and puts it, its headers and
# their module map in a folder under dist/, with the sha256 of each.
#
#   AGENT_USAGE_VARIANT=minimal   scripts/build-mac.sh   # dist/mac-minimal/
#   AGENT_USAGE_VARIANT=providers scripts/build-mac.sh   # dist/mac-providers/
#   AGENT_USAGE_VARIANT=consumer  scripts/build-mac.sh   # dist/mac-consumer/
#   scripts/build-mac.sh                                 # dist/mac/, the consumer variant
#
# minimal    The v2 exchange (agent_usage.h) with Claude alone. No code in it takes a token or
#            makes a request, and its folder has no header for that. For an app that wants one
#            product's limits and little weight.
# providers  The same exchange, as tokenless as minimal, with Claude, Codex and Antigravity.
# consumer   The exchange with Claude, Codex and Antigravity, and the direct read
#            (agent_usage_direct.h): the reader, the host's credential and network callbacks,
#            au_eval and the subscription register ("subscription.resolve").
#
# (The command, nuf-ai-usage, is scripts/build-cli-mac.sh's.)
#
# The library is built without the `http` feature: the host (a Swift app, say) supplies the
# transport through the `AuHost.http` callback, so no TLS stack, no certificate roots and no
# network code of ours ships in it. Set AGENT_USAGE_FEATURES=http to build the default `ureq`
# transport in as well (for a host that has no network stack of its own; in consumer alone).
#
# Checks on the way: what the library may hold by its variant (scripts/gate-mac.sh), and no path
# of the machine that built it (build paths are remapped, and the result is searched for the
# home folder). `CARGO_TARGET_DIR` is respected.
set -euo pipefail

me=build-mac
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"

target=aarch64-apple-darwin
case "${AGENT_USAGE_VARIANT:-}" in
    minimal) variant=minimal out="$root/dist/mac-minimal" ;;
    providers) variant=providers out="$root/dist/mac-providers" ;;
    consumer) variant=consumer out="$root/dist/mac-consumer" ;;
    "") variant=consumer out="$root/dist/mac" ;;
    *) echo "build-mac: AGENT_USAGE_VARIANT is minimal, providers or consumer, not \"$AGENT_USAGE_VARIANT\"" >&2; exit 64 ;;
esac
files=(agent_usage.h module.modulemap libagent_usage.a)
if [ "$variant" = consumer ]; then files=(agent_usage_direct.h "${files[@]}"); fi

features="$variant"
if [ -n "${AGENT_USAGE_FEATURES:-}" ]; then
    [ "$variant" = consumer ] || die "the $variant library takes no more features (AGENT_USAGE_FEATURES=$AGENT_USAGE_FEATURES)"
    features="$features,$AGENT_USAGE_FEATURES"
fi
selection=(-p agent-usage-ffi --target "$target" --no-default-features --features "$features")
if [ "$variant" != consumer ]; then refuse_direct_read "${selection[@]}"; fi

remap_build_paths
cargo build --release --locked "${selection[@]}"

lib="$target_dir/$target/release/libagent_usage.a"
[ -f "$lib" ] || die "$lib was not built"

# Another build may be linking what is in "$out" right now, so that folder is never emptied: the
# library is stripped and checked in a folder of this run's own inside it, and at the end each
# file takes its place by a rename on the one volume. A linker sees the whole old file or the
# whole new one, and a build that fails a check leaves the old ones as they were.
mkdir -p "$out"
stage="$(mktemp -d "$out/.stage.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
new="$stage/libagent_usage.a"
cp "$lib" "$new"
# The profile has no debug information of ours, but the standard library's own comes along in
# the archive (over 20 MB of it). -S takes the debugging symbols out and leaves the ones a host
# links against; panics still unwind, which needs none of it.
# (ZERO_AR_DATE: no time of day in the archive, so that the same source gives the same sha256)
ZERO_AR_DATE=1 strip -S "$new"
include=crates/agent-usage-ffi/include
cp "$include/agent_usage.h" "$stage/agent_usage.h"
cp "$include/$variant/module.modulemap" "$stage/module.modulemap"
if [ "$variant" = consumer ]; then cp "$include/agent_usage_direct.h" "$stage/agent_usage_direct.h"; fi

"$root/scripts/gate-mac.sh" "$variant" "$new"
refuse_machine_paths "$new"
require_mac_target "$new"

# every check passed: into place, the library last
for f in "${files[@]}"; do
    mv -f "$stage/$f" "$out/$f"
done
# (a folder that once had it must not offer what this library does not have)
if [ "$variant" != consumer ]; then rm -f "$out/agent_usage_direct.h"; fi

echo "libagent_usage.a (${out#"$root"/}): $(stat -f %z "$out/libagent_usage.a") bytes"
cd "$out" && shasum -a 256 "${files[@]}"
