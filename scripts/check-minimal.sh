#!/bin/sh
# Compiles the builds that must not be able to read with a token, the minimal library, the providers
# library and the command, and shows that no source file of a direct read took part. On any platform:
# this is about what is compiled; what a macOS library holds is scripts/gate-mac.sh's.
#
#   cargo check -p agent-usage-ffi --no-default-features --features minimal --locked
#   cargo check -p agent-usage-ffi --no-default-features --features providers --locked
#   cargo check -p nuf-ai-usage --locked
#
# Each is one package on its own: in a build of the whole workspace cargo gives every package one
# collector with the features of all of them. The compiler's own list of the files it read (its
# dep-info) is the proof, from a target folder that is new for it.
set -eu

cd "$(dirname "$0")/.."
work=$(mktemp -d "${TMPDIR:-/tmp}/agent-usage-minimal.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

die() { echo "check-minimal: $*" >&2; exit 1; }

collect=crates/agent-usage-collect/src
direct="$collect/cache.rs $collect/client.rs $collect/credentials.rs $collect/driver.rs $collect/file.rs
$collect/http.rs $collect/secret.rs $collect/transport.rs $collect/wire/direct.rs crates/agent-usage-ffi/src/direct.rs"
exchange="$collect/cli.rs $collect/process.rs $collect/lock.rs $collect/paths.rs $collect/store_v2.rs $collect/wire_v2.rs"

# check <name> <its own source files> <cargo's selection...>
check() {
    name=$1 own=$2
    shift 2
    CARGO_TARGET_DIR="$work/$name" cargo check --locked "$@"
    find "$work/$name" -name '*.d' -exec cat {} + >"$work/$name.files"
    for file in $own $exchange; do
        grep -qF "$file" "$work/$name.files" || die "$name: the compiler's list does not name $file"
    done
    for file in $direct; do
        [ -f "$file" ] || die "$file is not there any more: name what took its place"
        if grep -F "$file" "$work/$name.files" >&2; then die "$name compiles $file"; fi
    done
    echo "check-minimal: $name compiles no file of a direct read"
}

check minimal crates/agent-usage-ffi/src/lib.rs -p agent-usage-ffi --no-default-features --features minimal
check providers "crates/agent-usage-ffi/src/lib.rs $collect/providers/claude.rs $collect/providers/codex.rs $collect/providers/antigravity.rs" \
    -p agent-usage-ffi --no-default-features --features providers
check command crates/nuf-ai-usage/src/main.rs -p nuf-ai-usage
