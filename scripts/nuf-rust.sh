#!/bin/sh
# Installs the pinned Rust toolchain for the `tools` step in nuf.yaml (Linux x86_64 runners only).
# rustup-init is fetched into a fresh temporary directory and checked against a pinned SHA-256
# before it runs; any failure stops the job. Everything it installs stays under /tmp.
set -eu

version=1.28.2
sha256=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
url="https://static.rust-lang.org/rustup/archive/$version/x86_64-unknown-linux-gnu/rustup-init"

export HOME=/tmp/nuf-home
export CARGO_HOME=/tmp/nuf-cargo
export RUSTUP_HOME=/tmp/nuf-rustup
mkdir -p "$HOME" "$CARGO_HOME" "$RUSTUP_HOME"

tmp=$(mktemp -d /tmp/nuf-rust.XXXXXX)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM

curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$tmp/rustup-init" "$url"
(cd "$tmp" && printf '%s  rustup-init\n' "$sha256" | sha256sum -c -)
chmod 700 "$tmp/rustup-init"

"$tmp/rustup-init" -y --no-modify-path --profile minimal --default-toolchain 1.100.1 \
    --component rustfmt --component clippy --target wasm32-unknown-unknown

"$CARGO_HOME/bin/rustc" --version
"$CARGO_HOME/bin/cargo" --version
