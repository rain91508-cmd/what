#!/usr/bin/env bash
# Bundle the static-server data into dist/kdb_fst/ after `npm run build`.
#
# This replicates step 6b of .github/workflows/deploy.yml for the
# Cloudflare Pages build, which only runs `npm run build` and so
# used to ship no kdb_fst/ at all. Without it the client's static
# probe (GET /kdb_fst/what-index.json) fails and the client cannot
# connect to the deployed site in static-server mode.
#
# What it does, in order:
#   1. If GH_TOKEN is set (a GitHub PAT with repo read scope, stored
#      as a Pages environment variable), download the latest release's
#      examples_kdb_waves.tar.xz and unpack its *.kdb / *.fst files.
#      Any failure here is non-fatal: the build continues with the
#      demo projects only.
#   2. Copy the demo project zips from examples/projects/ (always).
#   3. Run examples/make_static_index.py to write what-index.json.
#   4. Copy everything into dist/kdb_fst/.
#
# Run from the web-client directory (the Pages build root):
#   npm run build && bash scripts/bundle-static-data.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(dirname "$(dirname "$SCRIPT_DIR")")"
OUT_DIR="$REPO_ROOT/web-client/dist/kdb_fst"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/kdb_fst"

if [ -n "${GH_TOKEN:-}" ]; then
  echo "Fetching latest release asset examples_kdb_waves.tar.xz ..."
  if ASSET_ID="$(curl -fsSL -H "Authorization: Bearer $GH_TOKEN" \
      -H "Accept: application/vnd.github+json" \
      "https://api.github.com/repos/rain91508-cmd/what/releases/latest" \
      | python3 -c "import json,sys; a=[x for x in json.load(sys.stdin).get('assets',[]) if x['name']=='examples_kdb_waves.tar.xz']; print(a[0]['id'] if a else '')")"
  then
    if [ -n "$ASSET_ID" ]; then
      if curl -fsSL -L -H "Authorization: Bearer $GH_TOKEN" \
          -H "Accept: application/octet-stream" \
          "https://api.github.com/repos/rain91508-cmd/what/releases/assets/$ASSET_ID" \
          -o "$TMP/examples_kdb_waves.tar.xz"; then
        mkdir -p "$TMP/release-data"
        tar -xJf "$TMP/examples_kdb_waves.tar.xz" -C "$TMP/release-data"
        # Cloudflare Pages rejects files over 25 MiB, so oversized
        # data files are skipped (with a warning) instead of breaking
        # the whole deployment. As of v1.3.0 this drops
        # waves/c910-smoke-bus.fst (29.7 MB); everything else fits.
        find "$TMP/release-data" \( -name '*.kdb' -o -name '*.fst' \) -size +25M -print \
          | while IFS= read -r f; do
              echo "WARNING: skipping $f ($(stat -c%s "$f") bytes) — over the 25 MiB Pages file limit."
            done
        find "$TMP/release-data" -name '*.kdb' -size -25M -exec cp {} "$TMP/kdb_fst/" \;
        find "$TMP/release-data" -name '*.fst' -size -25M -exec cp {} "$TMP/kdb_fst/" \;
        echo "Unpacked example KDB/FST data."
      else
        echo "WARNING: could not download the release asset; continuing with demo projects only."
      fi
    else
      echo "Latest release has no examples_kdb_waves.tar.xz asset; bundling demo projects only."
    fi
  else
    echo "WARNING: could not query the latest release; continuing with demo projects only."
  fi
else
  echo "GH_TOKEN not set; bundling demo projects only."
fi

# Demo projects live in the repo and are always bundled.
cp "$REPO_ROOT"/examples/projects/*.zip "$TMP/kdb_fst/"
python3 "$REPO_ROOT/examples/make_static_index.py" "$TMP/kdb_fst"
mkdir -p "$OUT_DIR"
cp -r "$TMP/kdb_fst/." "$OUT_DIR/"
echo "Bundled static-server data:"
ls "$OUT_DIR"
