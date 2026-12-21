#!/usr/bin/env bash
# Links dist/mac/libagent_usage.a with clang (C) and swiftc (`import AgentUsage`) for
# arm64-apple-macos13.0 and runs one call of each kind. Needs scripts/build-mac.sh first.
#
#   ~/.claude/bin/heavy.sh --short -- scripts/smoke.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dist="$root/dist/mac"
work="${TMPDIR:-/tmp}/agent-usage-smoke.$$"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"

for f in libagent_usage.a agent_usage.h module.modulemap; do
    [ -f "$dist/$f" ] || { echo "smoke: $dist/$f is missing: run scripts/build-mac.sh first" >&2; exit 1; }
done

# the header and the library declare and export the same functions
declared="$(grep -oE '\bau_[a-z_]+\(' "$dist/agent_usage.h" | tr -d '(' | sort -u)"
exported="$(nm -g "$dist/libagent_usage.a" 2>/dev/null | awk '$2=="T" && $3 ~ /^_au_/ {print substr($3,2)}' | sort -u)"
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
