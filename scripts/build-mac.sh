#!/usr/bin/env bash
# Builds libagent_usage.a for macOS (arm64, deployment target 13.0) and puts it, the header and
# the module map in dist/mac/, with the library's sha256. This is what cl_audit vendors.
#
#   scripts/build-mac.sh            # run heavy: ~/.claude/bin/heavy.sh --short -- scripts/build-mac.sh
#
# Checks on the way: the library links no Security.framework symbol and carries no path of the
# `security` tool (the Rust crates never read credentials; that stays in Swift).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

export MACOSX_DEPLOYMENT_TARGET=13.0
target=aarch64-apple-darwin
out="$root/dist/mac"

cargo build --release --locked -p agent-usage-ffi --target "$target"

lib="target/$target/release/libagent_usage.a"
[ -f "$lib" ] || { echo "build-mac: $lib was not built" >&2; exit 1; }

rm -rf "$out"
mkdir -p "$out"
cp "$lib" "$out/libagent_usage.a"
cp crates/agent-usage-ffi/include/agent_usage.h "$out/agent_usage.h"
cp crates/agent-usage-ffi/include/module.modulemap "$out/module.modulemap"

# no credential access: no Security.framework symbol, no `security` tool
if nm -u "$out/libagent_usage.a" 2>/dev/null | grep -E '_Sec[A-Z][A-Za-z]*|Security' >/dev/null; then
    echo "build-mac: the library references Security.framework:" >&2
    nm -u "$out/libagent_usage.a" 2>/dev/null | grep -E '_Sec[A-Z][A-Za-z]*|Security' | sort -u | head >&2
    exit 1
fi
if strings -a "$out/libagent_usage.a" | grep -E '/usr/bin/security' >/dev/null; then
    echo "build-mac: the library names the security tool" >&2
    exit 1
fi

# the deployment target is what was asked for
minos="$(otool -l "$out/libagent_usage.a" 2>/dev/null | awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}' || true)"
echo "minos: ${minos:-unknown}"
[ "${minos:-}" = "13.0" ] || { echo "build-mac: expected minos 13.0" >&2; exit 1; }

size="$(stat -f %z "$out/libagent_usage.a")"
echo "libagent_usage.a: $size bytes"
shasum -a 256 "$out/libagent_usage.a" "$out/agent_usage.h" "$out/module.modulemap"
