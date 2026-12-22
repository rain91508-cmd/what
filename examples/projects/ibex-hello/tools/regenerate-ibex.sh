#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
SV2V=${SV2V:-sv2v}
command -v "$SV2V" >/dev/null 2>&1 || { echo "sv2v v0.0.13 is required; set SV2V=/path/to/sv2v" >&2; exit 1; }
ver=$($SV2V --version 2>/dev/null || true)
echo "$ver" | grep -q '0\.0\.13' || { echo "expected sv2v v0.0.13, got: $ver" >&2; exit 1; }
list=$(mktemp)
trap 'rm -f "$list" "$list.v"' EXIT
cp tools/ibex-conversion-files.lst "$list"
set -- $(cat "$list")
SVFLAGS='-D SYNTHESIS -I src/ibex-core -I src/ibex-core/prim-rtl -I src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl -I src/include -I src/include/rtl -I ibex-core -I ibex-core/rtl -I ibex-core/prim-rtl -I ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl'
"$SV2V" $SVFLAGS -w "$list.v" "$@"
python3 - "$list.v" src/ibex-converted.v <<'PY2'
import re,sys
base,out=sys.argv[1:]
s=open(base).read()
s=s.replace('cs_registers_i.mhpmcounter[n][31:0]', 'cs_registers_i.mhpmcounter[n]')
s=s.replace('cs_registers_i.mhpmcounter[n][63:32]', '(cs_registers_i.mhpmcounter[n] >> 32)')
s=re.sub(r'cs_registers_i\.mhpmcounter\[([0-9]+)\]\[31:0\]', r'cs_registers_i.mhpmcounter[\1]', s)
s=re.sub(r'cs_registers_i\.mhpmcounter\[([0-9]+)\]\[63:32\]', r'(cs_registers_i.mhpmcounter[\1] >> 32)', s)
open(out,'w').write(s)
PY2
sha256sum $(sed '/^$/d' tools/ibex-conversion-files.lst) ibex-core/prim-rtl/prim_assert_dummy_macros.svh ibex-core/prim-rtl/prim_assert_yosys_macros.svh ibex-core/prim-rtl/prim_assert_standard_macros.svh ibex-core/prim-rtl/prim_assert_sec_cm.svh ibex-core/prim-rtl/prim_flop_macros.sv ibex-core/prim-rtl/prim_util_get_scramble_params.svh ibex-core/prim-rtl/prim_util_memload.svh ibex-core/rtl/dv_fcov_macros.svh tools/ibex-conversion-files.lst tools/regenerate-ibex.sh src/ibex-converted.v > tools/source-hashes
