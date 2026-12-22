#!/bin/sh
# Reproducibly regenerate the checked-in CV32E40P gate RTL with sv2v v0.0.13.
# Native host prerequisites: sha256sum and sv2v v0.0.13 (set SV2V if it is not
# on PATH).  Yosys is not needed to refresh the conversion snapshot.
set -eu
cd "$(dirname "$0")/.."
SV2V="${SV2V:-sv2v}"
if ! "$SV2V" --version 2>/dev/null | grep -q 'sv2v v0.0.13'; then
  echo "error: SV2V must be sv2v v0.0.13; set SV2V=/path/to/sv2v" >&2
  exit 1
fi
mkdir -p build
"$SV2V" \
  -I src/core/include \
  -I src/core/vendor/pulp_platform_common_cells/include \
  -I src/core/vendor/pulp_platform_fpnew/src \
  -w synth/cv32e40p-gate-rtl.v \
  $(cat tools/sv2v-source-list.txt)
sha256sum \
  $(cat tools/sv2v-source-list.txt) \
  tools/sv2v-source-list.txt \
  synth/cv32e40p-gate-rtl.v \
  include/synth-gates/cmos_cells.v \
  include/synth-gates/cmos_cells.lib \
  > tools/generated-hashes
printf '%s\n' 'Regenerated synth/cv32e40p-gate-rtl.v and tools/generated-hashes with sv2v v0.0.13.'
