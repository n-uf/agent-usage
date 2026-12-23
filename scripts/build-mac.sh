#!/usr/bin/env bash
# Builds libagent_usage.a for macOS (arm64, deployment target 13.0) and puts it, the header and
# the module map in a folder under dist/, with the library's sha256.
#
#   AGENT_USAGE_VARIANT=minimal  scripts/build-mac.sh   # dist/mac-minimal/
#   AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh   # dist/mac-consumer/
#   scripts/build-mac.sh                                # dist/mac/, the consumer variant
#
# minimal    Claude alone. For an app that wants one product's limits and little weight.
# consumer   Claude, Codex, Antigravity, and the subscription register ("subscription.resolve").
#
# Both have every function of the header and nothing else differs. Without a variant the result
# goes where it always went, dist/mac/, which is what cl_audit vendors.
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
case "${AGENT_USAGE_VARIANT:-}" in
    minimal) out="$root/dist/mac-minimal"; feature_list=(provider-claude) ;;
    consumer) out="$root/dist/mac-consumer"; feature_list=(consumer-providers subscriptions) ;;
    "") out="$root/dist/mac"; feature_list=(consumer-providers subscriptions) ;;
    *) echo "build-mac: AGENT_USAGE_VARIANT is minimal or consumer, not \"$AGENT_USAGE_VARIANT\"" >&2; exit 64 ;;
esac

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

if [ -n "${AGENT_USAGE_FEATURES:-}" ]; then feature_list+=("$AGENT_USAGE_FEATURES"); fi
features="$(printf 'agent-usage-ffi/%s,' "${feature_list[@]}")"

cargo build --release --locked -p agent-usage-ffi --target "$target" \
    --no-default-features --features "${features%,}"

lib="$target_dir/$target/release/libagent_usage.a"
[ -f "$lib" ] || { echo "build-mac: $lib was not built" >&2; exit 1; }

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
cp crates/agent-usage-ffi/include/agent_usage.h "$stage/agent_usage.h"
cp crates/agent-usage-ffi/include/module.modulemap "$stage/module.modulemap"

# The checks must not pass on a library they could not read. Each tool's output is taken into a
# variable first, so a tool that fails stops the script; in `tool | grep` the failure would look
# like "nothing found".
die() { echo "build-mac: $*" >&2; exit 1; }

# `--no-llvm-bc`, where nm has it, reads the native symbol tables and leaves out LLVM bitcode,
# which a newer rustc may write and Xcode's nm cannot read. It leaves such a member out without a
# word, so every member of the archive must also show up in what nm printed.
nm_flags=()
nm_help="$(nm --help 2>&1 || true)"
case "$nm_help" in *--no-llvm-bc*) nm_flags=(--no-llvm-bc) ;; esac
undefined="$(nm ${nm_flags[@]+"${nm_flags[@]}"} -u "$new")" || die "nm could not read the library"
members="$(ar t "$new" | grep -v '^__\.SYMDEF' | sort)" || die "ar could not list the library"
unread="$(comm -23 <(echo "$members") <(sed -n 's/:$//p' <<<"$undefined" | sort))"
[ -z "$unread" ] || die "nm did not read these members of the library:
$(head -5 <<<"$unread")"

# no credential access: no Security.framework symbol, no `security` tool
if grep -E '_Sec[A-Z][A-Za-z]*|Security' <<<"$undefined" >/dev/null; then
    echo "build-mac: the library references Security.framework:" >&2
    grep -E '_Sec[A-Z][A-Za-z]*|Security' <<<"$undefined" | sort -u | head >&2
    exit 1
fi
text="$(strings -a "$new")" || die "strings could not read the library"
[ -n "$text" ] || die "strings found nothing in the library"
if grep -E '/usr/bin/security' <<<"$text" >/dev/null; then
    die "the library names the security tool"
fi

# no path of the building machine: not the home folder, not the repo's own location
for needle in "$HOME" "$root"; do
    if [ "${#needle}" -gt 1 ] && grep -F -- "$needle" <<<"$text" >/dev/null; then
        echo "build-mac: the library holds a path of this machine ($needle):" >&2
        grep -F -- "$needle" <<<"$text" | sort -u | head -5 >&2
        exit 1
    fi
done

# the deployment target is what was asked for
load_commands="$(otool -l "$new")" || die "otool could not read the library"
minos="$(awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}' <<<"$load_commands")"
echo "minos: ${minos:-unknown}"
[ "${minos:-}" = "13.0" ] || { echo "build-mac: expected minos 13.0" >&2; exit 1; }

# the debugging symbols are gone
if grep -E 'sectname __debug_' <<<"$load_commands" >/dev/null; then die "the library still holds debug sections"; fi

# every check passed: into place, the library last
for f in agent_usage.h module.modulemap libagent_usage.a; do
    mv -f "$stage/$f" "$out/$f"
done

size="$(stat -f %z "$out/libagent_usage.a")"
echo "libagent_usage.a (${out#"$root"/}): $size bytes"
shasum -a 256 "$out/libagent_usage.a" "$out/agent_usage.h" "$out/module.modulemap"
