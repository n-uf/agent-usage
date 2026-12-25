#!/usr/bin/env bash
# What a built libagent_usage.a may hold, by its variant. Fails closed: a library that cannot be
# read whole, or in which the patterns below would find nothing even if it were there, does not pass.
#
#   scripts/gate-mac.sh minimal   <libagent_usage.a>
#   scripts/gate-mac.sh providers <libagent_usage.a>
#   scripts/gate-mac.sh consumer  <libagent_usage.a>
#
# Each       no Security.framework symbol and no path of the `security` tool: no library of ours
#            reads a credential.
# minimal    nothing of a direct read either: exactly the functions of agent_usage.h, and no
#            symbol or text of the credential and network callbacks, the reader, au_eval, or the
#            collector's modules behind them.
# providers  all that is asked of minimal, and no HTTP or TLS crate. It must hold the code of all
#            three providers: a library without them would pass the rest for the wrong reason.
# consumer   exactly the functions of agent_usage.h and agent_usage_direct.h. It also shows that
#            the patterns that must find nothing in the others do find something here.
set -euo pipefail

me=gate-mac
root="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=scripts/lib-mac.sh
. "$root/scripts/lib-mac.sh"

[ $# = 2 ] || { echo "usage: scripts/gate-mac.sh minimal|providers|consumer <library>" >&2; exit 64; }
variant="$1" lib="$2"
[ -s "$lib" ] || die "$lib is not there"
include="$root/crates/agent-usage-ffi/include"
case "$variant" in
    minimal | providers) headers=("$include/agent_usage.h") ;;
    consumer) headers=("$include/agent_usage.h" "$include/agent_usage_direct.h") ;;
    *) echo "gate-mac: the variant is minimal, providers or consumer, not \"$variant\"" >&2; exit 64 ;;
esac

# every symbol, local ones too. nm leaves a member it cannot read out without a word, so every
# member of the archive must also show up in what it printed.
symbols="$(read_symbols "$lib" -a)" || die "nm could not read the library"
members="$(ar t "$lib" | grep -v '^__\.SYMDEF' | sort)" || die "ar could not list the library"
unread="$(comm -23 <(echo "$members") <(sed -n 's/:$//p' <<<"$symbols" | sort))"
[ -z "$unread" ] || die "nm did not read these members of the library:
$(head -5 <<<"$unread")"
text="$(strings -a "$lib")" || die "strings could not read the library"
[ -n "$text" ] || die "strings found nothing in the library"

# refuse <what it is> <extended pattern> <where: the text to look in>
refuse() {
    local found status=0
    found="$(grep -E -- "$2" <<<"$3")" || status=$?
    # 1 is "nothing found"; anything else is a search that did not take place
    [ "$status" != 1 ] || return 0
    [ "$status" = 0 ] || die "the search for $1 failed"
    echo "gate-mac: the $variant library holds $1:" >&2
    cut -c1-200 <<<"$found" | sort -u | head -10 >&2
    exit 1
}

# the functions of the headers, no more and no fewer
declared="$(declared_functions "${headers[@]}")"
exported="$(exported_functions "$lib")" || die "nm could not read the library"
grep -qx au_v2_peek <<<"$exported" || die "nm found no au_v2_peek in the library"
if [ "$declared" != "$exported" ]; then
    echo "gate-mac: the $variant library and its headers disagree" >&2
    diff <(echo "$declared") <(echo "$exported") >&2 || true
    exit 1
fi

# no credential access, in any
refuse "a Security.framework symbol" '_Sec[A-Z][A-Za-z]*|SecItem|SecKeychain|Security' "$symbols"
refuse "the security tool or a keychain call" '/usr/bin/security|SecItem|SecKeychain|Security\.framework' "$text"

# a direct read: by the names of the C ABI, by the Rust modules (a mangled name has each part with
# its length before it), and by what the requests say
abi='au_claude_read|au_claude_ask|au_credential_provide|au_http_|au_eval|au_reader_|au_cache_read|au_find_claude|AuHost|AuReader|AuCredentialSink|AuHttp'
modules='19agent_usage_collect(5cache|6client|11credentials|6driver|4file|6secret|9transport|4http|4wire6direct)|11agent_usage6direct'
words='/api/oauth/|anthropic-beta|noTransport|signInRejected|seatUnconfirmed'
if [ "$variant" != consumer ]; then
    refuse "a function or type of a direct read" "$abi" "$symbols"
    refuse "a module of a direct read" "$modules" "$symbols"
    refuse "words of a direct read" "$abi|$words" "$text"
    if [ "$variant" = providers ]; then
        # (the package rustls-webpki is the library `webpki` in a symbol; its own name and webpki-roots'
        # are here in case that changes. ring's C and assembly have a prefix of their own.)
        refuse "an HTTP or TLS crate" '(^|[^0-9])(4ureq|6rustls|6webpki|13rustls_webpki|12webpki_roots|4ring)|ring_core_' "$symbols"
        for found in 6claude 5codex 11antigravity; do
            grep -F -- "19agent_usage_collect9providers$found" <<<"$symbols" >/dev/null ||
                die "no provider module $found in the providers library's symbols"
        done
    fi
else
    # (each on its own: a pattern that finds nothing here proves nothing there. AuHost and the
    # other plain structs leave no symbol of their own; the calls that take them do.)
    for found in au_claude_read au_claude_ask au_credential_provide au_http_ au_eval au_reader_ au_cache_read \
        au_find_claude AuReader 19agent_usage_collect5cache 19agent_usage_collect6client \
        19agent_usage_collect9transport 11agent_usage6direct; do
        grep -F -- "$found" <<<"$symbols" >/dev/null || die "no $found in the consumer library's symbols"
    done
    for found in /api/oauth/ noTransport signInRejected seatUnconfirmed; do
        grep -F -- "$found" <<<"$text" >/dev/null || die "no \"$found\" in the consumer library's text"
    done
fi

echo "gate-mac: $variant, $(wc -l <<<"$members" | tr -d ' ') members read, $(wc -l <<<"$exported" | tr -d ' ') functions: $(tr '\n' ' ' <<<"$exported")"
