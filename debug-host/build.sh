#!/usr/bin/env bash
# Build the WHAT debugger host modules (host_dm.wasm, host_sym.wasm)
# from the Rust sources in this directory and install them into
# web-client/public/debug/, where the client fetches them when a
# debug session starts.
#
# Toolchain: stable Rust with the wasm32-unknown-unknown target
# (rustup target add wasm32-unknown-unknown). Verified with
# cargo/rustc 1.100.1. Dependencies resolve from crates.io per the
# committed Cargo.lock files; rv-isa is vendored under
# sym/vendor/rv-isa (see its VENDORED.md).
set -euo pipefail

cd "$(dirname "$0")"
CARGO="${CARGO:-cargo}"
command -v "$CARGO" >/dev/null 2>&1 || CARGO="$HOME/.cargo/bin/cargo"

for crate in dm sym; do
  (cd "$crate" && "$CARGO" build --release --target wasm32-unknown-unknown)
done

mkdir -p ../web-client/public/debug
cp dm/target/wasm32-unknown-unknown/release/host_dm.wasm \
   ../web-client/public/debug/host_dm.wasm
cp sym/target/wasm32-unknown-unknown/release/host_sym.wasm \
   ../web-client/public/debug/host_sym.wasm

ls -l ../web-client/public/debug/host_dm.wasm \
      ../web-client/public/debug/host_sym.wasm
