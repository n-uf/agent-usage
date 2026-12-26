#!/usr/bin/env bash
# Puts what a release publishes in dist/release/, under the names of docs/release.md, with
# SHA256SUMS. Publishes nothing.
#
#   AGENT_USAGE_VARIANT=minimal scripts/build-mac.sh
#   AGENT_USAGE_VARIANT=providers scripts/build-mac.sh
#   AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh
#   scripts/build-cli-mac.sh
#   scripts/stage-release.sh
#
# The four builds must be of the source as it is now. Every library and the command are checked
# once more, as they will be published. Each library is also packed as an XCFramework for SwiftPM
# (needs Xcode's xcodebuild), and what is in that archive is read back and compared.
set -euo pipefail

me=stage-release
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"

minimal=dist/mac-minimal providers=dist/mac-providers consumer=dist/mac-consumer cli=dist/cli
include=crates/agent-usage-ffi/include
for f in "$minimal/libagent_usage.a" "$providers/libagent_usage.a" "$consumer/libagent_usage.a" "$cli/nuf-ai-usage"; do
    [ -s "$f" ] || die "$f is missing: build it first (see the top of this script)"
done
# the headers a library was built with are the ones there are now
same() { cmp -s "$1" "$2" || die "$1 is not $2: build again"; }
same "$minimal/agent_usage.h" "$include/agent_usage.h"
same "$providers/agent_usage.h" "$include/agent_usage.h"
same "$consumer/agent_usage.h" "$include/agent_usage.h"
same "$consumer/agent_usage_direct.h" "$include/agent_usage_direct.h"
same "$minimal/module.modulemap" "$include/minimal/module.modulemap"
same "$providers/module.modulemap" "$include/providers/module.modulemap"
same "$consumer/module.modulemap" "$include/consumer/module.modulemap"

stage="" work=""
trap 'rm -rf ${stage:+"$stage"} ${work:+"$work"}' EXIT
mkdir -p dist
stage="$(mktemp -d "$root/dist/.release.XXXXXX")"
work="$(mktemp -d "$root/dist/.xcframeworks.XXXXXX")"
cp "$minimal/libagent_usage.a" "$stage/libagent_usage-mac-minimal.a"
cp "$providers/libagent_usage.a" "$stage/libagent_usage-mac-providers.a"
cp "$consumer/libagent_usage.a" "$stage/libagent_usage-mac-consumer.a"
# the consumer library's name until 0.2.0: for one more release, then it goes
cp "$consumer/libagent_usage.a" "$stage/libagent_usage.a"
cp "$include/agent_usage.h" "$include/agent_usage_direct.h" "$stage/"
# each library has its own module map; the plain name was the consumer's and stays so
cp "$consumer/module.modulemap" "$stage/module.modulemap"
cp "$minimal/module.modulemap" "$stage/module-mac-minimal.modulemap"
cp "$providers/module.modulemap" "$stage/module-mac-providers.modulemap"
cp "$cli/nuf-ai-usage" "$stage/nuf-ai-usage-darwin-arm64"

for variant in minimal providers consumer; do
    "$root/scripts/gate-mac.sh" "$variant" "$stage/libagent_usage-mac-$variant.a"
done
refuse_command_direct_read "$stage/nuf-ai-usage-darwin-arm64"
for f in libagent_usage-mac-minimal.a libagent_usage-mac-providers.a libagent_usage-mac-consumer.a \
    nuf-ai-usage-darwin-arm64; do
    refuse_machine_paths "$stage/$f"
    require_mac_target "$stage/$f"
done

# pack_xcframework <variant> <name>: the staged library of that variant, its headers and its module
# map as <name>.xcframework, alone in <name>.xcframework.zip, as a SwiftPM binary target wants it.
pack_xcframework() {
    local variant="$1" name="$2" f listed wanted lib_id lib_path
    local in="$work/$variant" slice="$2.xcframework/macos-arm64" archive="$stage/$2.xcframework.zip"
    local xclog="$work/$variant-xcodebuild.log" plist="$work/read/$2.xcframework/Info.plist"
    local headers=(agent_usage.h)
    if [ "$variant" = consumer ]; then headers+=(agent_usage_direct.h); fi

    mkdir -p "$in/Headers" "$work/out" "$work/read"
    # (the file's name in the XCFramework is this one, whatever the variant)
    cp "$stage/libagent_usage-mac-$variant.a" "$in/libagent_usage.a"
    for f in "${headers[@]}"; do cp "$include/$f" "$in/Headers/$f"; done
    cp "$include/$variant/module.modulemap" "$in/Headers/module.modulemap"
    if ! xcodebuild -create-xcframework -library "$in/libagent_usage.a" -headers "$in/Headers" \
        -output "$work/out/$name.xcframework" >"$xclog" 2>&1; then
        cat "$xclog" >&2
        die "xcodebuild made no $name.xcframework (a new Xcode needs \`sudo xcodebuild -runFirstLaunch\` once)"
    fi
    cat "$xclog" >&2

    # one order, one time and one mode for every file, so that the same source gives the same sha256
    find "$work/out/$name.xcframework" -type f -exec chmod 644 {} +
    find "$work/out/$name.xcframework" -type f -exec env TZ=UTC touch -t 202001010000 {} +
    (cd "$work/out" && find "$name.xcframework" -type f | LC_ALL=C sort | TZ=UTC zip -q -X -@ "$archive") ||
        die "zip made no $name.xcframework.zip"

    # what a program will get out of it: these files and no other, none of them empty or changed
    [ -s "$archive" ] || die "$name.xcframework.zip is empty"
    wanted="$({
        echo "$name.xcframework/Info.plist"
        echo "$slice/libagent_usage.a"
        for f in "${headers[@]}" module.modulemap; do echo "$slice/Headers/$f"; done
    } | LC_ALL=C sort)"
    listed="$(unzip -Z1 "$archive" | LC_ALL=C sort)" || die "$name.xcframework.zip could not be read"
    if [ "$listed" != "$wanted" ]; then
        echo "$me: $name.xcframework.zip does not hold what it should:" >&2
        diff <(echo "$wanted") <(echo "$listed") >&2 || true
        exit 1
    fi
    unzip -q "$archive" -d "$work/read" || die "$name.xcframework.zip could not be unpacked"
    while IFS= read -r f; do
        [ -s "$work/read/$f" ] || die "$f is empty"
        refuse_machine_paths "$work/read/$f"
    done <<<"$wanted"
    plutil -lint -s "$plist" || die "$name.xcframework/Info.plist failed plutil -lint"
    lib_id="$(plutil -extract AvailableLibraries.0.LibraryIdentifier raw -o - "$plist")" ||
        die "$name.xcframework/Info.plist has no LibraryIdentifier"
    lib_path="$(plutil -extract AvailableLibraries.0.LibraryPath raw -o - "$plist")" ||
        die "$name.xcframework/Info.plist has no LibraryPath"
    [ "$lib_id" = "macos-arm64" ] ||
        die "$name.xcframework/Info.plist LibraryIdentifier is \"$lib_id\", not macos-arm64"
    [ "$lib_path" = "libagent_usage.a" ] ||
        die "$name.xcframework/Info.plist LibraryPath is \"$lib_path\", not libagent_usage.a"
    # (the library is the one that passed the gate above)
    same "$work/read/$slice/libagent_usage.a" "$stage/libagent_usage-mac-$variant.a"
    for f in "${headers[@]}"; do same "$work/read/$slice/Headers/$f" "$include/$f"; done
    same "$work/read/$slice/Headers/module.modulemap" "$include/$variant/module.modulemap"
    echo "$name.xcframework.zip: $(wc -l <<<"$wanted" | tr -d ' ') files, $(stat -f %z "$archive") bytes"
}
pack_xcframework minimal AgentUsageMinimal
pack_xcframework providers AgentUsageProviders
pack_xcframework consumer AgentUsageConsumer

(cd "$stage" && shasum -a 256 -- * >.sums && mv .sums SHA256SUMS && shasum -a 256 -c SHA256SUMS)
rm -rf dist/release
mv "$stage" dist/release
chmod 755 dist/release
echo "dist/release:"
cat dist/release/SHA256SUMS
