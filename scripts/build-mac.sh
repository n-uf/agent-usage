#!/usr/bin/env bash
# Builds libagent_usage.a for macOS (arm64, deployment target 13.0) and puts it, the header and
# the module map in dist/mac/, with the library's sha256. This is what cl_audit vendors.
#
#   scripts/build-mac.sh
#
# The library is built without the `http` feature: the host (a Swift app, say) supplies the
# transport through the `AuHost.http` callback, so no TLS stack, no certificate roots and no
# network code of ours ships in it. Set AGENT_USAGE_FEATURES=http to build the default `ureq`
# transport in as well (for a host that has no network stack of its own).
#
# Checks on the way: the library links no Security.framework symbol, carries no path of the
# `security` tool (the Rust crates never read credentials; that stays in the host), and holds no
# path of the machine that built it (build paths are remapped, and the result is searched for
# the home folder). `CARGO_TARGET_DIR` is respected.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

export MACOSX_DEPLOYMENT_TARGET=13.0
target=aarch64-apple-darwin
out="$root/dist/mac"

target_dir="${CARGO_TARGET_DIR:-$root/target}"
case "$target_dir" in /*) ;; *) target_dir="$root/$target_dir" ;; esac

# Build paths do not belong in a shipped library (panic messages carry file names): the repo,
# the target folder, cargo's registry and rustup's toolchain are rewritten to fixed names.
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"
remap=("--remap-path-prefix=$root=/agent-usage" "--remap-path-prefix=$cargo_home=/cargo" "--remap-path-prefix=$rustup_home=/rustup")
case "$target_dir" in "$root"/*) ;; *) remap+=("--remap-path-prefix=$target_dir=/target") ;; esac
export RUSTFLAGS="${RUSTFLAGS:-} ${remap[*]}"
# the same for C that a dependency compiles (ring's, in the `http` build): __FILE__ in its
# objects would carry the registry path of the building machine
cmap="-ffile-prefix-map=$root=/agent-usage -ffile-prefix-map=$cargo_home=/cargo -ffile-prefix-map=$rustup_home=/rustup"
case "$target_dir" in "$root"/*) ;; *) cmap="$cmap -ffile-prefix-map=$target_dir=/target" ;; esac
export CFLAGS_aarch64_apple_darwin="${CFLAGS_aarch64_apple_darwin:-} $cmap"

features=()
if [ -n "${AGENT_USAGE_FEATURES:-}" ]; then features=(--features "agent-usage-ffi/${AGENT_USAGE_FEATURES}"); fi

cargo build --release --locked -p agent-usage-ffi --target "$target" ${features[@]+"${features[@]}"}

lib="$target_dir/$target/release/libagent_usage.a"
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

# no path of the building machine: not the home folder, not the repo's own location
for needle in "$HOME" "$root"; do
    if [ "${#needle}" -gt 1 ] && strings -a "$out/libagent_usage.a" | grep -F -- "$needle" >/dev/null; then
        echo "build-mac: the library holds a path of this machine ($needle):" >&2
        strings -a "$out/libagent_usage.a" | grep -F -- "$needle" | sort -u | head -5 >&2
        exit 1
    fi
done

# the deployment target is what was asked for
minos="$(otool -l "$out/libagent_usage.a" 2>/dev/null | awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}' || true)"
echo "minos: ${minos:-unknown}"
[ "${minos:-}" = "13.0" ] || { echo "build-mac: expected minos 13.0" >&2; exit 1; }

size="$(stat -f %z "$out/libagent_usage.a")"
echo "libagent_usage.a: $size bytes"
shasum -a 256 "$out/libagent_usage.a" "$out/agent_usage.h" "$out/module.modulemap"
