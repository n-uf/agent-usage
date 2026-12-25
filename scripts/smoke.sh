#!/usr/bin/env bash
# Links a built libagent_usage.a with clang (C) and swiftc (`import AgentUsage`) for
# arm64-apple-macos13.0 against nothing but the files in its folder, and runs one call of each
# kind. Needs scripts/build-mac.sh first.
#
#   scripts/smoke.sh                                # dist/mac
#   DIST_DIR=dist/mac-minimal scripts/smoke.sh      # another variant's folder
#
# Every variant: the v2 exchange, from a small C host and from Swift.
# consumer (its folder has agent_usage_direct.h): also the direct read.
# minimal, providers: also that a program cannot get at a direct read. Calling au_claude_read()
#          does not compile in C or in Swift, there is no header to include for it, and a program that
#          declares it by itself does not link.
# providers (its folder is called mac-providers): also that every provider is there.
set -euo pipefail

me=smoke
root="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"
tests="$root/crates/agent-usage-ffi/tests"
dist="${DIST_DIR:-dist/mac}"
# the folder's name says which variant it is, and a slash after it must not hide that
while [[ "$dist" == */ && "$dist" != "/" ]]; do dist="${dist%/}"; done
case "$dist" in /*) ;; *) dist="$root/$dist" ;; esac
work="$(mktemp -d "${TMPDIR:-/tmp}/agent-usage-smoke.XXXXXX")"
trap 'rm -rf "$work"' EXIT

for f in libagent_usage.a agent_usage.h module.modulemap; do
    [ -f "$dist/$f" ] || die "$dist/$f is missing: run scripts/build-mac.sh first"
done
variant=minimal headers=("$dist/agent_usage.h")
if [ -f "$dist/agent_usage_direct.h" ]; then
    variant=consumer headers+=("$dist/agent_usage_direct.h")
elif [ "${dist##*/}" = mac-providers ]; then
    variant=providers
fi
case "${dist##*/}/$variant" in
    mac-minimal/consumer | mac-providers/consumer) die "the ${dist##*/mac-} folder has agent_usage_direct.h" ;;
    mac-consumer/minimal | mac/minimal) die "$dist has no agent_usage_direct.h" ;;
esac
echo "== the $variant library in ${dist#"$root"/} =="

# the headers and the library declare and export the same functions
declared="$(declared_functions "${headers[@]}")"
exported="$(exported_functions "$dist/libagent_usage.a")" || die "nm could not read the library"
if [ "$declared" != "$exported" ]; then
    echo "smoke: the headers and the library disagree" >&2
    diff <(echo "$declared") <(echo "$exported") >&2 || true
    exit 1
fi
echo "headers and library agree on: $(tr '\n' ' ' <<<"$declared")"

# what a Rust staticlib of this shape needs on macOS besides libSystem: libresolv, no frameworks
link=("$dist/libagent_usage.a" -lresolv)
cc=(clang -arch arm64 -mmacosx-version-min=13.0 -Wall -Werror -I "$dist")
swift=(swiftc -target arm64-apple-macos13.0 -module-cache-path "$work/modules" -I "$dist")

echo "== C, a host of its own =="
"${cc[@]}" "$tests/smoke_minimal.c" "${link[@]}" -Wl,-dead_strip -o "$work/smoke-minimal"
echo "linked size: $(stat -f %z "$work/smoke-minimal") bytes"
# it needs no more than the system's own library, and no environment
libraries="$(otool -L "$work/smoke-minimal" | sed 1d | awk '{print $1}')"
if grep -vE '^/usr/lib/(libSystem\.B|libresolv\.9)\.dylib$' <<<"$libraries" >&2; then
    die "the host links more than libSystem and libresolv"
fi
mkdir "$work/root"
env -i "$work/smoke-minimal" "$work/root"

has_swift=1
if ! command -v swiftc >/dev/null 2>&1; then
    # (a machine that builds releases has it: skipping there would hide a broken module map)
    [ -z "${CI:-}" ] || die "there is no swiftc"
    has_swift=
    echo "(no swiftc: the Swift smoke tests are skipped)"
fi
if [ "$variant" = providers ]; then
    echo "== C, every provider =="
    printf '#include <stdio.h>\n#include "agent_usage.h"\nint main(void) { char *r = au_providers(); puts(r); au_free(r); return 0; }\n' >"$work/providers.c"
    "${cc[@]}" "$work/providers.c" "${link[@]}" -o "$work/providers"
    compiled="$("$work/providers")"
    for product in claude codex antigravity; do
        grep -F "\"product\":\"$product\"" <<<"$compiled" >/dev/null || die "the providers library has no $product: $compiled"
    done
    echo "$compiled"
fi
if [ -n "$has_swift" ]; then
    echo "== Swift, the exchange =="
    "${swift[@]}" "$tests/smoke_exchange.swift" "${link[@]}" -o "$work/smoke-exchange"
    "$work/smoke-exchange"
fi

# must_fail <what must not work> <words its errors must have> <command...>
must_fail() {
    local what="$1" words="$2" said
    shift 2
    if said="$("$@" 2>&1)"; then die "$what works with the $variant library"; fi
    # for the reason meant, and not because the compiler is broken
    grep -E -- "$words" <<<"$said" >/dev/null || die "$what fails, but not as it should:
$said"
    echo "refused: $what"
}

if [ "$variant" = consumer ]; then
    echo "== C, the direct read =="
    "${cc[@]}" "$tests/smoke.c" "${link[@]}" -o "$work/smoke-c"
    "$work/smoke-c"
    if [ -n "$has_swift" ]; then
        echo "== Swift, the direct read =="
        "${swift[@]}" "$tests/smoke.swift" "${link[@]}" -o "$work/smoke-swift"
        "$work/smoke-swift"
    fi
else
    echo "== what is not in it =="
    printf '#include "agent_usage.h"\nint main(void) { au_free(au_providers()); return 0; }\n' >"$work/good.c"
    printf '#include "agent_usage.h"\nint main(void) { au_free(au_claude_read("{}", 0)); return 0; }\n' >"$work/call.c"
    printf '#include "agent_usage_direct.h"\nint main(void) { return 0; }\n' >"$work/include.c"
    printf 'char *au_claude_read(const char *, const void *);\nint main(void) { return au_claude_read("{}", 0) != 0; }\n' >"$work/declare.c"
    # each differs from one that works by the direct read alone
    "${cc[@]}" "$work/good.c" "${link[@]}" -o "$work/good-c"
    must_fail "calling au_claude_read() in C" 'undeclared function .au_claude_read' "${cc[@]}" -fsyntax-only "$work/call.c"
    must_fail "including agent_usage_direct.h" "agent_usage_direct.h. file not found" "${cc[@]}" -fsyntax-only "$work/include.c"
    must_fail "linking au_claude_read()" '_au_claude_read' "${cc[@]}" "$work/declare.c" "${link[@]}" -o "$work/declare-c"
    if [ -n "$has_swift" ]; then
        printf 'import AgentUsage\nau_free(au_providers())\n' >"$work/good.swift"
        printf 'import AgentUsage\nau_free(au_claude_read("{}", nil))\n' >"$work/call.swift"
        "${swift[@]}" -typecheck "$work/good.swift"
        must_fail "calling au_claude_read() in Swift" "cannot find 'au_claude_read' in scope" "${swift[@]}" -typecheck "$work/call.swift"
    fi
fi
echo "smoke ($variant): ok"
