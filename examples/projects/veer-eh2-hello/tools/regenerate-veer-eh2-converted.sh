#!/bin/sh
# Rebuild the checked-in Verilog snapshot with sv2v v0.0.13.
# The patch contains only the two Yosys-0.66 compatibility edits documented in README.md.
set -eu
cd "$(dirname "$0")/.."
SV2V="${SV2V:-sv2v}"
if ! "$SV2V" --version 2>/dev/null | grep -q 'sv2v v0.0.13'; then
  echo "error: SV2V must be sv2v v0.0.13; set SV2V=/path/to/sv2v" >&2
  exit 1
fi
tmp="$(mktemp -d "${TMPDIR:-/tmp}/veer-eh2-convert.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
cp -a design veer_gen include axi_lsu_dma_bridge.sv ahb_lsu_dma_bridge.sv ahb_sif.sv "$tmp/"
patch -d "$tmp" -p1 < tools/veer-eh2-conversion.patch
(
  cd "$tmp"
  "$SV2V" -I veer_gen -I design/include -I design/lib -I include \
    -D RV_TARGET=default -D RV_BUILD_AXI4 -D RV_OPEN_SOURCE \
    -D RV_XLEN=32 -D RV_XLENW=32 -D VERILATOR \
    $(cat "$OLDPWD/tools/veer-eh2-source-list.txt")
) > "$tmp/veer-eh2-converted-core.v.tmp"
# The aggregate source list contains an unrelated axi_slv support module whose
# soc_tb reference is not in the eh2_veer_wrapper hierarchy. Keep only the core.
awk '/^module axi_slv[[:space:]]*\(/ {drop=1} !drop {print} /^endmodule[[:space:]]*$/ && drop {exit}' \
  "$tmp/veer-eh2-converted-core.v.tmp" > synth/veer-eh2-converted-core.v
# The checked-in snapshot intentionally ends with two LF bytes; keep this
# portable across awk implementations (which differ in terminal-newline output).
printf '\n' >> synth/veer-eh2-converted-core.v
rm -f "$tmp/veer-eh2-converted-core.v.tmp"
# Apply the experimental bank transformation after conversion; this patch is
# intentionally explicit and leaves the generated eh2_ram ROP undriven.
patch -d synth -p0 < tools/veer-eh2-ram-partition.patch
patch -d synth -p0 < tools/veer-eh2-ram-width-partition.patch
printf '%s\n' 'Regenerated synth/veer-eh2-converted-core.v with sv2v v0.0.13 and experimental bank patch.'
