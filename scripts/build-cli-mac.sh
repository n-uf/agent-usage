#!/usr/bin/env bash
# Builds the command, target/release/nuf-ai-usage, for macOS (arm64, deployment target 13.0) as it
# is released, and puts a copy in dist/cli/ with its sha256.
#
#   scripts/build-cli-mac.sh
#
# A plain `cargo build --release` makes a command that works as well, but it holds the paths of the
# machine that built it. Here they are remapped, and the result is searched for them. Checked too:
# the command is built without the feature direct-read (it has no token and makes no request),
# holds no Security.framework symbol, needs no library but the system's, and runs without an
# environment. `CARGO_TARGET_DIR` is respected. Installs nothing.
set -euo pipefail

me=build-cli-mac
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"

[ "$(uname -sm)" = "Darwin arm64" ] || die "this builds for the machine it runs on, which must be macOS on arm64"

selection=(-p nuf-ai-usage --no-default-features --features consumer-providers)
refuse_direct_read "${selection[@]}"
remap_build_paths
# The linker's id of the binary (LC_UUID, and so the signature over it) covers the debug map, which
# names the object files where they were built. -S leaves the map out before the id is made, so
# that the same source gives the same sha256 in any folder.
export RUSTFLAGS="$RUSTFLAGS -Clink-arg=-Wl,-S"
cargo build --release --locked "${selection[@]}"

bin="$target_dir/release/nuf-ai-usage"
[ -x "$bin" ] || die "$bin was not built"

refuse_machine_paths "$bin"
require_mac_target "$bin"

symbols="$(nm -u "$bin")" || die "nm could not read the command"
grep -q _posix_spawn <<<"$symbols" || die "nm did not find what the command calls"
if grep -E '_Sec[A-Z]|SecItem|SecKeychain' <<<"$symbols" >&2; then
    die "the command references Security.framework"
fi
text="$(strings -a "$bin")" || die "strings could not read the command"
grep -qF 'nuf-ai-usage' <<<"$text" || die "strings did not find the command's own name"
if grep -E '/usr/bin/security|/api/oauth/|SecItem|SecKeychain' <<<"$text" >&2; then
    die "the command holds words of a direct read"
fi
libraries="$(otool -L "$bin" | sed 1d | awk '{print $1}')" || die "otool could not read the command"
if grep -vE '^/usr/lib/(libSystem\.B|libresolv\.9|libiconv\.2)\.dylib$' <<<"$libraries" >&2; then
    die "the command needs more than the system's own libraries"
fi

version="$(env -i "$bin" version)" || die "the command does not run"
wanted="nuf-ai-usage $(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[ "$version" = "$wanted" ] || die "the command says \"$version\", not \"$wanted\""

mkdir -p dist/cli
cp "$bin" dist/cli/.nuf-ai-usage.new
mv -f dist/cli/.nuf-ai-usage.new dist/cli/nuf-ai-usage
echo "$version (dist/cli/nuf-ai-usage): $(stat -f %z dist/cli/nuf-ai-usage) bytes"
cd dist/cli && shasum -a 256 nuf-ai-usage
