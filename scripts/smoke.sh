#!/usr/bin/env bash
# Links a built libagent_usage.a with clang (C) and swiftc (`import AgentUsage`) for
# arm64-apple-macos13.0 and runs one call of each kind, then a small C host that has nothing but
# the library. Needs scripts/build-mac.sh first.
#
#   scripts/smoke.sh                                # dist/mac
#   DIST_DIR=dist/mac-minimal scripts/smoke.sh      # another variant's folder
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dist="${DIST_DIR:-dist/mac}"
case "$dist" in /*) ;; *) dist="$root/$dist" ;; esac
work="$(mktemp -d "${TMPDIR:-/tmp}/agent-usage-smoke.XXXXXX")"
trap 'rm -rf "$work"' EXIT

for f in libagent_usage.a agent_usage.h module.modulemap; do
    [ -f "$dist/$f" ] || { echo "smoke: $dist/$f is missing: run scripts/build-mac.sh first" >&2; exit 1; }
done

# the header and the library declare and export the same functions
declared="$(grep -oE '\bau_[a-z0-9_]+\(' "$dist/agent_usage.h" | tr -d '(' | sort -u)"
# nm's output is taken into a variable first and its errors are shown, so a library nm cannot
# read stops the script with a reason. `--no-llvm-bc` as in build-mac.sh: native symbol tables.
nm_flags=()
nm_help="$(nm --help 2>&1 || true)"
case "$nm_help" in *--no-llvm-bc*) nm_flags=(--no-llvm-bc) ;; esac
symbols="$(nm ${nm_flags[@]+"${nm_flags[@]}"} -g "$dist/libagent_usage.a")" ||
    { echo "smoke: nm could not read the library" >&2; exit 1; }
exported="$(awk '$2=="T" && $3 ~ /^_au_/ {print substr($3,2)}' <<<"$symbols" | sort -u)"
if [ "$declared" != "$exported" ]; then
    echo "smoke: the header and the library disagree" >&2
    diff <(echo "$declared") <(echo "$exported") >&2 || true
    exit 1
fi
echo "header and library agree on: $(echo "$declared" | tr '\n' ' ')"

# what a Rust staticlib of this shape needs on macOS besides libSystem: libresolv, no frameworks
link=(-lresolv)

echo "== C =="
clang -arch arm64 -mmacosx-version-min=13.0 -Wall -Werror -I "$dist" \
    "$root/crates/agent-usage-ffi/tests/smoke.c" "$dist/libagent_usage.a" "${link[@]}" -o "$work/smoke-c"
"$work/smoke-c"

echo "== C, a host of its own =="
clang -arch arm64 -mmacosx-version-min=13.0 -Wall -Werror -I "$dist" \
    "$root/crates/agent-usage-ffi/tests/smoke_minimal.c" "$dist/libagent_usage.a" "${link[@]}" \
    -Wl,-dead_strip -o "$work/smoke-minimal"
echo "linked size: $(stat -f %z "$work/smoke-minimal") bytes"
# it needs no more than the system's own library, and no environment
libraries="$(otool -L "$work/smoke-minimal" | sed 1d | awk '{print $1}')"
if grep -vE '^/usr/lib/(libSystem\.B|libresolv\.9)\.dylib$' <<<"$libraries"; then
    echo "smoke: the host links more than libSystem and libresolv" >&2
    exit 1
fi
mkdir "$work/root"
env -i "$work/smoke-minimal" "$work/root"

if command -v swiftc >/dev/null 2>&1; then
    echo "== Swift =="
    swiftc -target arm64-apple-macos13.0 -I "$dist" \
        "$root/crates/agent-usage-ffi/tests/smoke.swift" "$dist/libagent_usage.a" \
        -Xlinker -lresolv -o "$work/smoke-swift"
    "$work/smoke-swift"
else
    echo "(no swiftc: the Swift smoke test is skipped)"
fi
echo "smoke: ok"
