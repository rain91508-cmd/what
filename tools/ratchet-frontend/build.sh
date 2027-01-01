#!/bin/bash
# Rebuild the Variant B frontend assets shipped in the web client:
#   web-client/public/ratchet/ratchet-frontend.wasm  (WASI build of
#     ratchet's frontend/ratchet-frontend crate, `wasm` profile)
#   web-client/public/ratchet/host/{ratchet-host,elab,fst,kdb}.mjs
#     (the JS host that runs frontend-emitted model wasm, with the
#     WHAT browser patches from patch-host.py: in-memory FST bytes
#     instead of node:fs/zlib/Buffer)
# from a ratchet checkout (default ~/workspace/ratchet, or $1).
# The checkout must be at the commit pinned in
# web-client/public/ratchet/PIN.json; this script refuses a
# mismatched or dirty frontend tree rather than shipping assets
# that do not match the pin. The wasm is built from a patched
# copy of the frontend tree (patch-frontend.py: std::env::
# temp_dir() panics on wasm32-wasip1, so the parse-cache dir
# moves into the WASI preopen; see that script). After rebuilding, re-run
# web-client/scripts/vendor-ratchet.py so PIN.json records the new
# wasm/host sha256s (it preserves these files, like
# ratchet-expand.wasm).
set -eu
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")"
CHECKOUT="${1:-$HOME/workspace/ratchet}"
DEST="../../web-client/public/ratchet"

pin=$(python3 -c "import json;print(json.load(open('$DEST/PIN.json'))['ratchet']['commit'])")
head=$(git -C "$CHECKOUT" rev-parse HEAD)
if [ "$head" != "$pin" ]; then
  echo "ERROR: $CHECKOUT is at $head, PIN.json pins $pin;" >&2
  echo "re-vendor the seed first (vendor-ratchet.py) or check out the pin." >&2
  exit 1
fi
if [ -n "$(git -C "$CHECKOUT" status --porcelain -- frontend)" ]; then
  echo "ERROR: $CHECKOUT/frontend has uncommitted changes;" >&2
  echo "the shipped assets must match commit $pin exactly." >&2
  exit 1
fi

# Build from a patched copy of the frontend tree (the checkout is
# never modified): upstream emit_wasm calls std::env::temp_dir(),
# which panics on wasm32-wasip1, so the unpatched wasm traps under
# a WASI host before emitting. patch-frontend.py routes the cache
# dir into the preopen on wasm32; native behaviour is unchanged.
# The copy preserves the frontend/ + crates/ratchet-derive layout
# the path dependency expects.
BUILD_TREE=$(mktemp -d)
trap 'rm -rf "$BUILD_TREE"' EXIT
mkdir -p "$BUILD_TREE/crates" "$BUILD_TREE/frontend"
# Only what the build reads (frontend/target is gigabytes).
cp "$CHECKOUT/frontend/Cargo.toml" "$CHECKOUT/frontend/Cargo.lock" \
   "$BUILD_TREE/frontend/"
cp -R "$CHECKOUT/frontend/ratchet-frontend" "$BUILD_TREE/frontend/"
cp -R "$CHECKOUT/crates/ratchet-derive" "$BUILD_TREE/crates/ratchet-derive"
# ratchet-derive inherits edition/license/lints from the ratchet
# workspace root, which the copy does not carry; spell them out
# (same values as the root manifest at the pin).
python3 - "$BUILD_TREE/crates/ratchet-derive/Cargo.toml" <<'PYEOF'
import pathlib, sys
p = pathlib.Path(sys.argv[1]); s = p.read_text()
for old, new in [
    ("edition.workspace = true", 'edition = "2021"'),
    ("license.workspace = true", 'license = "MIT OR Apache-2.0"'),
    ("[lints]\nworkspace = true\n", ""),
]:
    assert s.count(old) == 1, old
    s = s.replace(old, new)
p.write_text(s)
PYEOF
python3 patch-frontend.py "$BUILD_TREE/frontend/ratchet-frontend/src"
(cd "$BUILD_TREE/frontend" &&
  cargo build --profile wasm --target wasm32-wasip1 -p ratchet-frontend)

mkdir -p "$DEST/host"
cp "$BUILD_TREE/frontend/target/wasm32-wasip1/wasm/ratchet-frontend.wasm" \
   "$DEST/ratchet-frontend.wasm"
for f in ratchet-host.mjs elab.mjs fst.mjs kdb.mjs; do
  cp "$CHECKOUT/frontend/host/$f" "$DEST/host/$f"
done
python3 patch-host.py "$DEST/host" "$pin"

for f in "$DEST/ratchet-frontend.wasm" "$DEST"/host/*.mjs; do
  size=$(stat -c%s "$f" 2>/dev/null || stat -f%z "$f")
  if command -v sha256sum >/dev/null 2>&1; then
    sha=$(sha256sum "$f" | cut -d' ' -f1)
  else
    sha=$(shasum -a 256 "$f" | cut -d' ' -f1)
  fi
  echo "$f: $size bytes sha256=$sha"
done
echo "installed to web-client/public/ratchet/ (+ host/)"
echo "now re-run: python3 web-client/scripts/vendor-ratchet.py $CHECKOUT"
