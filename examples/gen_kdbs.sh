#!/usr/bin/env bash
#
# gen_kdbs.sh — regenerate all example KDBs (with driver tracing) and package
# them with waveform (.fst) files and the demo projects (packed
# from their unzipped trees in examples/projects/) into
# examples_kdb_waves.tar.xz
#
# KDBs produced:
#   c910.kdb       top openC910        flist C910_asic_rtl.fl            (CODE_BASE_PATH env)
#   cv32e40p.kdb   top cv32e40p_top    flist cv32e40p_dut.flist          (run from repo root)
#   cva6.kdb       top cva6            flist cva6.flist (derived)        (3 env vars)
#   ibex.kdb       top ibex_simple_system  flist ibex_simple_system.flist
#   veer_eh2.kdb   top eh2_veer_wrapper flist veer_eh2_v3.flist          (full +define+ set)
#   xiangshan.kdb  top XSTop           flist xiangshan.flist (derived)   (all .sv/.v, no .fir)
#
set -euo pipefail

# ----------------------------- configuration -----------------------------
HWDA=/home/cp/hwda
INTERP="$HWDA/build/interpreter/what_interpreter"
OUT="$HWDA/server/examples/kdb"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

step() { printf '\n==> %s\n' "$*"; }

mkdir -p "$OUT"

if [ ! -x "$INTERP" ]; then
  echo "ERROR: interpreter not found or not executable: $INTERP" >&2
  exit 1
fi

# ------------------------- derive flists if missing ------------------------
# cva6.flist: convert -F (nested flist include) to -f so hpdcache sources are
# inlined into a single flat file list.
if [ ! -f "$HWDA/examples/cva6.flist" ]; then
  if [ -f /home/cp/cva6/core/Flist.cva6 ]; then
    step "deriving cva6.flist from /home/cp/cva6/core/Flist.cva6 (-F -> -f)"
    sed 's|^-F |-f |' /home/cp/cva6/core/Flist.cva6 > "$HWDA/examples/cva6.flist"
  else
    echo "WARN: /home/cp/cva6/core/Flist.cva6 missing; cannot derive cva6.flist" >&2
  fi
fi

# xiangshan.flist: every .sv and .v file (NO .fir) in the XiangShan rtl dir,
# using absolute paths so CWD does not matter.
if [ ! -f "$HWDA/examples/xiangshan.flist" ]; then
  if [ -d /home/cp/XiangShan/build/rtl ]; then
    step "deriving xiangshan.flist from /home/cp/XiangShan/build/rtl"
    ( cd /home/cp/XiangShan/build/rtl && \
      find "$(pwd)" -maxdepth 1 -type f \( -name '*.sv' -o -name '*.v' \) | sort \
      > "$HWDA/examples/xiangshan.flist" )
  else
    echo "WARN: /home/cp/XiangShan/build/rtl missing; cannot derive xiangshan.flist" >&2
  fi
fi

# ------------------------------ generation --------------------------------
# gen <flist> <top> <outname> <cwd> [env-prefix]
gen() {
  local flist="$1" top="$2" outname="$3" cwd="${4:-$HWDA}" envprefix="${5:-}"
  if [ ! -f "$flist" ]; then
    echo "WARN: flist $flist not found; skipping $outname" >&2
    return 1
  fi
  step "generating $outname (top=$top) from $flist"
  ( cd "$cwd" && eval "$envprefix" "$INTERP" -f "$flist" -top "$top" -dr -o "$HWDA/$outname" -V )
}

gen /home/cp/openc910/C910_RTL_FACTORY/gen_rtl/filelists/C910_asic_rtl.fl \
    openC910 c910.kdb "$HWDA" \
    "CODE_BASE_PATH=/home/cp/openc910/C910_RTL_FACTORY"

gen /home/cp/cv32e40p/cv32e40p_dut.flist \
    cv32e40p_top cv32e40p.kdb /home/cp/cv32e40p

gen "$HWDA/examples/cva6.flist" cva6 cva6.kdb "$HWDA" \
    "CVA6_REPO_DIR=/home/cp/cva6 TARGET_CFG=cv64a6_imafdc_sv39 HPDCACHE_DIR=/home/cp/cva6/core/cache_subsystem/hpdcache"

gen "$HWDA/examples/ibex_simple_system.flist" \
    ibex_simple_system ibex.kdb "$HWDA"

gen "$HWDA/examples/veer_eh2_v3.flist" \
    eh2_veer_wrapper veer_eh2.kdb "$HWDA"

gen "$HWDA/examples/xiangshan.flist" \
    XSTop xiangshan.kdb "$HWDA"

# --------------------------- move into place ------------------------------
step "moving KDBs into $OUT"
for k in c910.kdb cv32e40p.kdb cva6.kdb ibex.kdb veer_eh2.kdb xiangshan.kdb; do
  if [ -f "$HWDA/$k" ]; then
    mv -f "$HWDA/$k" "$OUT/$k"
  else
    echo "WARN: $HWDA/$k was not generated; skipping move" >&2
  fi
done

# ------------------------------ packaging ---------------------------------
step "checking script-driven synthesis in demo project trees"
python3 - "$SCRIPT_DIR/projects" <<'PY'
import sys
from pathlib import Path

projects_dir = Path(sys.argv[1])
for name in ("digital-clock", "picorv32-hello"):
    tree = projects_dir / name
    if not tree.is_dir():
        raise SystemExit(f"ERROR: required demo project tree is missing: {tree}")
    if not (tree / "synth-gates.ys").is_file():
        raise SystemExit(f"ERROR: {tree} is missing synth-gates.ys")
    makefile = (tree / "Makefile").read_text(encoding="utf-8")
    if "yosys -s synth-gates.ys" not in makefile:
        raise SystemExit(f"ERROR: {tree} does not invoke the standard Yosys script")
    if "__what_yosys_synth_gates" in makefile:
        raise SystemExit(f"ERROR: {tree} still invokes the legacy synthesis helper")
    print(f"OK: {name} tree includes synth-gates.ys and uses yosys -s")
PY

step "packaging kdb/ + waves/ + projects/ into examples_kdb_waves.tar.xz"
# The KDB/FST payload is produced under server/examples; the demo
# projects are packed from the unzipped trees in this repo's
# examples/projects/ (the single source of truth) by pack_projects.py.
python3 "$SCRIPT_DIR/pack_projects.py" tarball \
  "$SCRIPT_DIR/projects" \
  "$HWDA/server/examples/kdb" \
  "$HWDA/server/examples/waves" \
  "$HWDA/examples/examples_kdb_waves.tar.xz"

step "done"
ls -la "$OUT"
echo
echo "archive: $(ls -la "$HWDA/examples/examples_kdb_waves.tar.xz")"
echo "NOTE: this tarball is not committed. Upload it to a new"
echo "tools-lazy-vN prerelease and update size/sha256 in"
echo "web-client/tools/lazy-tools.json (docs/lazy-tools.md)."
