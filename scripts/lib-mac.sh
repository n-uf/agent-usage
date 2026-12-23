# Sourced by the macOS build and check scripts (bash; needs $root, the repository, and $me, the
# script's name for its errors). Sets the build's environment and gives the checks they share.
#
# No check here may pass on a file it could not read. Each tool's output is taken into a variable
# first, so a tool that fails stops the script; in `tool | grep` the failure would look like
# "nothing found".

die() { echo "$me: $*" >&2; exit 1; }

export MACOSX_DEPLOYMENT_TARGET=13.0

target_dir="${CARGO_TARGET_DIR:-$root/target}"
case "$target_dir" in /*) ;; *) target_dir="$root/$target_dir" ;; esac

# Build paths do not belong in what ships (panic messages carry file names): the repository (also
# by its real path, when $root goes through a link), the target folder when it is outside, cargo's
# registry, rustup's toolchain and, for anything else, the home folder are rewritten to fixed names.
# Sets build_paths, each as `path=fixed name`: what a build rewrites is what a file is searched for.
# rustc takes the last of the rules that fit a path, so the home folder's comes first.
set_build_paths() {
    local cargo_home="${CARGO_HOME:-$HOME/.cargo}" rustup_home="${RUSTUP_HOME:-$HOME/.rustup}" real
    real="$(cd "$root" && pwd -P)" || die "the repository's folder could not be read"
    build_paths=("$HOME=/home" "$cargo_home=/cargo" "$rustup_home=/rustup" "$root=/agent-usage")
    if [ "$real" != "$root" ]; then build_paths+=("$real=/agent-usage"); fi
    case "$target_dir" in "$root"/*) ;; *) build_paths+=("$target_dir=/target") ;; esac
}

# Exports RUSTFLAGS with the build paths rewritten, and CFLAGS for C that a dependency compiles
# (ring's, in the `http` build): __FILE__ in its objects would carry the registry path of the
# building machine.
remap_build_paths() {
    local rule rust="${RUSTFLAGS:-}" c="${CFLAGS_aarch64_apple_darwin:-}"
    set_build_paths
    for rule in "${build_paths[@]}"; do
        case "$rule" in *" "*) die "a build path has a space in it, which RUSTFLAGS cannot carry" ;; esac
        rust="$rust --remap-path-prefix=$rule"
        c="$c -ffile-prefix-map=$rule"
    done
    export RUSTFLAGS="$rust" CFLAGS_aarch64_apple_darwin="$c"
}

# The cargo features of a build must not hold `direct-read`: nothing that takes a token or makes a
# request of ours is compiled then. The arguments are cargo's (-p, --features, ...).
refuse_direct_read() {
    local tree
    tree="$(cargo tree --locked -e features -f '{p} [{f}]' "$@")" || die "cargo tree failed"
    grep -q '^.*agent-usage-collect v' <<<"$tree" || die "cargo tree does not name the collector"
    if grep -E 'direct-read|ureq' <<<"$tree" >&2; then
        die "this build has the feature direct-read"
    fi
}

# No path of the building machine in $1: none that a build rewrites, and no one's home folder.
refuse_machine_paths() {
    local text needle
    text="$(strings -a "$1")" || die "strings could not read ${1##*/}"
    [ -n "$text" ] || die "strings found nothing in ${1##*/}"
    set_build_paths
    for needle in "${build_paths[@]%=*}" "/Users/"; do
        if [ "${#needle}" -gt 1 ] && grep -F -- "$needle" <<<"$text" >/dev/null; then
            echo "$me: ${1##*/} holds a path of a machine ($needle):" >&2
            grep -F -- "$needle" <<<"$text" | sort -u | head -5 >&2
            exit 1
        fi
    done
    echo "${1##*/}: 0 home-path strings"
}

# $1 is arm64 alone, for the deployment target that was asked for, with no debug sections.
require_mac_target() {
    local archs load_commands minos
    archs="$(lipo -archs "$1")" || die "lipo could not read ${1##*/}"
    [ "$archs" = arm64 ] || die "${1##*/} is for \"$archs\", not arm64"
    load_commands="$(otool -l "$1")" || die "otool could not read ${1##*/}"
    minos="$(awk '/LC_BUILD_VERSION/{f=1} f&&/minos/{print $2; exit}' <<<"$load_commands")"
    [ "$minos" = "$MACOSX_DEPLOYMENT_TARGET" ] ||
        die "${1##*/} is for macOS ${minos:-unknown}, not $MACOSX_DEPLOYMENT_TARGET"
    if grep -E 'sectname __debug_' <<<"$load_commands" >/dev/null; then
        die "${1##*/} still holds debug sections"
    fi
    echo "${1##*/}: arm64, minos $minos"
}

# The command in $1 reads no credential and makes no request of its own: no Security.framework
# symbol, no words of a direct read, and no library but the system's three.
refuse_command_direct_read() {
    local name="${1##*/}" symbols text libraries
    symbols="$(nm -u "$1")" || die "nm could not read $name"
    grep -q _posix_spawn <<<"$symbols" || die "nm did not find what $name calls"
    if grep -E '_Sec[A-Z]|SecItem|SecKeychain' <<<"$symbols" >&2; then
        die "$name references Security.framework"
    fi
    text="$(strings -a "$1")" || die "strings could not read $name"
    grep -qF 'nuf-ai-usage' <<<"$text" || die "strings did not find the command's own name in $name"
    if grep -E '/usr/bin/security|/api/oauth/|SecItem|SecKeychain' <<<"$text" >&2; then
        die "$name holds words of a direct read"
    fi
    libraries="$(otool -L "$1" | sed 1d | awk '{print $1}')" || die "otool could not read $name"
    if grep -vE '^/usr/lib/(libSystem\.B|libresolv\.9|libiconv\.2)\.dylib$' <<<"$libraries" >&2; then
        die "$name needs more than the system's own libraries"
    fi
    echo "$name: no Security.framework, no direct read, the system's libraries alone"
}

# nm on $1 with the other arguments, on standard output. `--no-llvm-bc`, where nm has it, reads
# the native symbol tables and leaves out LLVM bitcode, which a newer rustc may write and Xcode's
# nm cannot read.
read_symbols() {
    local file="$1" flags=() help
    shift
    help="$(nm --help 2>&1 || true)"
    case "$help" in *--no-llvm-bc*) flags=(--no-llvm-bc) ;; esac
    # (its notes on members without a symbol are no errors, and there are three in every library)
    nm ${flags[@]+"${flags[@]}"} "$@" "$file" 2> >(grep -v ': no symbols$' >&2 || true)
}

# The au_ functions a header declares, and the ones a library has.
declared_functions() { grep -hoE '\bau_[a-z0-9_]+\(' "$@" | tr -d '(' | sort -u; }
exported_functions() {
    local symbols
    symbols="$(read_symbols "$1" -g)" || return 1
    awk '$2=="T" && $3 ~ /^_au_/ {print substr($3,2)}' <<<"$symbols" | sort -u
}
