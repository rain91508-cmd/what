#!/bin/sh
# Native-host checker: source-hashes uses WHAT's materialized src/... paths,
# while this archive's native checkout has those files at repository root.
set -eu
cd "$(dirname "$0")/.."
tmp="$(mktemp "${TMPDIR:-/tmp}/veer-source-hashes.XXXXXX")"
trap 'rm -f "$tmp"' EXIT
sed -e 's#  src/#  #' -e 's#  include/veer_gen/#  veer_gen/#' tools/source-hashes > "$tmp"
sha256sum -c "$tmp"
