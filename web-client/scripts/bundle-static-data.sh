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
#   1. Pack the demo project zips from the unzipped trees in
#      examples/projects/ (in git, always bundled; packed
#      deterministically by examples/pack_projects.py) into
#      dist/kdb_fst/.
#   2. Download the lazy assets from the dedicated tools-lazy-vN
#      GitHub prerelease (scripts/fetch-lazy-tools.py, manifest
#      web-client/tools/lazy-tools.json): the example KDB/FST data
#      package (examples_kdb_waves.tar.xz, flattened into
#      dist/kdb_fst/, oversized waves/c910-smoke-bus.fst skipped)
#      and the riscv-clang firmware toolchain (dist/riscv-clang/).
#      Neither is in git any more. Size + sha256 are verified
#      against the manifest; any mismatch or download failure is a
#      hard error -- the deploy must not silently ship demo
#      projects only. The repo is public, so GH_TOKEN is optional
#      (the Pages build has it as a secret; it only avoids
#      unauthenticated GitHub API rate limits).
#      WHAT_LAZY_TOOLS_DIR overrides with local asset files.
#   3. Run examples/make_static_index.py to write what-index.json
#      over the assembled dist/kdb_fst/.
#
# Run from the web-client directory (the Pages build root):
#   npm run build && bash scripts/bundle-static-data.sh
# Paths are resolved from this script's location, so running it from
# the repo root (bash web-client/scripts/bundle-static-data.sh) also
# works. See docs/lazy-tools.md.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(dirname "$(dirname "$SCRIPT_DIR")")"
OUT_DIR="$REPO_ROOT/web-client/dist/kdb_fst"

if [ ! -d "$REPO_ROOT/web-client/dist" ]; then
  echo "ERROR: web-client/dist not found; run \`npm run build\` first." >&2
  exit 1
fi

# Start from a clean kdb_fst/ so stale files from a previous local
# bundle cannot leak into the deploy.
rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

# Demo projects live in the repo as unzipped trees and are always
# bundled. (The projects/ copies inside examples_kdb_waves.tar.xz
# are ignored; these in-git trees are authoritative.)
python3 "$REPO_ROOT/examples/pack_projects.py" pack \
  "$REPO_ROOT/examples/projects" "$OUT_DIR"

# Example KDB/FST data + riscv-clang toolchain from the
# tools-lazy-vN prerelease, sha256-verified. Hard failure on any
# mismatch -- never deploy without them.
python3 "$SCRIPT_DIR/fetch-lazy-tools.py"

python3 "$REPO_ROOT/examples/make_static_index.py" "$OUT_DIR"
echo "Bundled static-server data:"
ls "$OUT_DIR"
