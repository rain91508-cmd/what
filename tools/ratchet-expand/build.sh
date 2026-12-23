#!/bin/bash
# Build ratchet-expand for wasm32-wasip1 and install it into the web
# client at web-client/public/ratchet/ratchet-expand.wasm.
# After rebuilding, re-run web-client/scripts/vendor-ratchet.py so
# web-client/public/ratchet/PIN.json records the new wasm sha256.
set -eu
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")"

cargo build --release --locked --target wasm32-wasip1

DEST="../../web-client/public/ratchet"
mkdir -p "$DEST"
cp target/wasm32-wasip1/release/ratchet-expand.wasm "$DEST/ratchet-expand.wasm"

size=$(stat -c%s "$DEST/ratchet-expand.wasm" 2>/dev/null || stat -f%z "$DEST/ratchet-expand.wasm")
if command -v sha256sum >/dev/null 2>&1; then
  sha=$(sha256sum "$DEST/ratchet-expand.wasm" | cut -d' ' -f1)
else
  sha=$(shasum -a 256 "$DEST/ratchet-expand.wasm" | cut -d' ' -f1)
fi
echo "ratchet-expand.wasm: $size bytes sha256=$sha"
echo "installed to web-client/public/ratchet/ratchet-expand.wasm"
