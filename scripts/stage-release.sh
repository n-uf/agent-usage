#!/usr/bin/env bash
# Puts what a release publishes in dist/release/, under the names of docs/release.md, with
# SHA256SUMS. Publishes nothing.
#
#   AGENT_USAGE_VARIANT=minimal scripts/build-mac.sh
#   AGENT_USAGE_VARIANT=consumer scripts/build-mac.sh
#   scripts/build-cli-mac.sh
#   scripts/stage-release.sh
#
# The three builds must be of the source as it is now. Every library and the command are checked
# once more, as they will be published.
set -euo pipefail

me=stage-release
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"

minimal=dist/mac-minimal consumer=dist/mac-consumer cli=dist/cli
include=crates/agent-usage-ffi/include
for f in "$minimal/libagent_usage.a" "$consumer/libagent_usage.a" "$cli/nuf-ai-usage"; do
    [ -s "$f" ] || die "$f is missing: build it first (see the top of this script)"
done
# the headers a library was built with are the ones there are now
same() { cmp -s "$1" "$2" || die "$1 is not $2: build again"; }
same "$minimal/agent_usage.h" "$include/agent_usage.h"
same "$consumer/agent_usage.h" "$include/agent_usage.h"
same "$consumer/agent_usage_direct.h" "$include/agent_usage_direct.h"
same "$minimal/module.modulemap" "$include/minimal/module.modulemap"
same "$consumer/module.modulemap" "$include/consumer/module.modulemap"

mkdir -p dist
stage="$(mktemp -d dist/.release.XXXXXX)"
trap 'rm -rf "$stage"' EXIT
cp "$minimal/libagent_usage.a" "$stage/libagent_usage-mac-minimal.a"
cp "$consumer/libagent_usage.a" "$stage/libagent_usage-mac-consumer.a"
# the consumer library's name until 0.2.0: for one more release, then it goes
cp "$consumer/libagent_usage.a" "$stage/libagent_usage.a"
cp "$include/agent_usage.h" "$include/agent_usage_direct.h" "$stage/"
# each library has its own module map; the plain name was the consumer's and stays so
cp "$consumer/module.modulemap" "$stage/module.modulemap"
cp "$minimal/module.modulemap" "$stage/module-mac-minimal.modulemap"
cp "$cli/nuf-ai-usage" "$stage/nuf-ai-usage-darwin-arm64"

"$root/scripts/gate-mac.sh" minimal "$stage/libagent_usage-mac-minimal.a"
"$root/scripts/gate-mac.sh" consumer "$stage/libagent_usage-mac-consumer.a"
refuse_command_direct_read "$stage/nuf-ai-usage-darwin-arm64"
for f in libagent_usage-mac-minimal.a libagent_usage-mac-consumer.a nuf-ai-usage-darwin-arm64; do
    refuse_machine_paths "$stage/$f"
    require_mac_target "$stage/$f"
done

(cd "$stage" && shasum -a 256 -- * >.sums && mv .sums SHA256SUMS && shasum -a 256 -c SHA256SUMS)
rm -rf dist/release
mv "$stage" dist/release
chmod 755 dist/release
echo "dist/release:"
cat dist/release/SHA256SUMS
