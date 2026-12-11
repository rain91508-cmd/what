#!/usr/bin/env bash
# WHAT WASM build: ivlpp / ivl (tgt-vvp + tgt-kdb static, system.vpi
# static for return-type harvest) /
# vvp MAIN MODULE (system.vpi static + FST) + dbg_vpi SIDE MODULE.
# Adapted from VeriSim's build.sh (Emscripten 6.0.0, Icarus c7530db + tgt-kdb).
#
# Shape (grill 1, item 2.3): one simulator binary. vvp links
# -sMAIN_MODULE=2 with an explicit export list (dbg_vpi's imported
# symbols); dbg_vpi.c compiles -fPIC and links -sSIDE_MODULE=1 as
# dbg_vpi.wasm, fetched and dlopen'ed (-m) only for debug sessions.
# Batch Simulate never loads it. The loader in vvp refuses to
# simulate on a missing/mismatched dbg_vpi (ABI check in
# iverilog-wasm.patch; bump discipline in dbg_vpi.c).
#
# PIC decision (item 2.3, measured): the main module is NON-PIC
# except the two files the dynload spike recompiled -fPIC
# (vvp/vpi_modules.cc, vpi/sys_table.c); the side module is -fPIC.
# Uniform PIC was tried first in the clean build and rejected on
# evidence: vvp.wasm 1,016,872 -> 1,230,089 B and batch demo wall
# time 8.3 s -> 21.7 s median (2.6x) in Node. Emscripten supports a
# non-PIC main module (at memory base 0) hosting a PIC side module;
# the spike proved callbacks both ways, and the export list is
# explicit + ABI-versioned, so future export growth is a deliberate
# ABI bump re-verified by the p3f suite, not a silent reachability
# change. ivl/ivlpp/zlib/zstd/tgt-kdb are non-PIC (nothing dlopens
# them).
set -uo pipefail
W=${W:-/Local/chenpeng/wasmbuild}
OUT=$W/out
PATCHDIR=${PATCHDIR:-/tmp/wasmpatch}
JOBS=${JOBS:-8}
mkdir -p "$OUT"
export PATH=/Local/chenpeng/gperf/bin:$PATH
set +u; source $W/emsdk/emsdk_env.sh; set -u
cd $W

# ---------- zlib (static, for the FST dumper) ----------
if [ ! -f $W/zlib-prefix/lib/libz.a ]; then
  if [ ! -d zlib-1.3.1 ]; then
    curl -sL https://github.com/madler/zlib/releases/download/v1.3.1/zlib-1.3.1.tar.gz -o zlib.tar.gz
    tar xzf zlib.tar.gz
  fi
  cd zlib-1.3.1
  emconfigure ./configure --prefix=$W/zlib-prefix --static > /tmp/wz_conf.log 2>&1 || { echo ZLIB_CONF_FAILED; exit 1; }
  emmake make -j$JOBS > /tmp/wz_make.log 2>&1 || { echo ZLIB_MAKE_FAILED; exit 1; }
  emmake make install > /tmp/wz_inst.log 2>&1 || { echo ZLIB_INSTALL_FAILED; exit 1; }
  cd $W
fi
ls -la $W/zlib-prefix/lib/libz.a || { echo ZLIB_FAILED; exit 1; }

# ---------- patches (fail loudly: any failure aborts the build) ----------
# Order matters: VeriSim first (it creates the static-target lines
# dispatch.patch expects), then dispatch. There is no dbg_vpi.patch
# any more (item 2.3): dbg_vpi is a side module with its own startup
# table, not registered in vpi/sys_table.c.
cd $W/iverilog
git apply $PATCHDIR/iverilog-wasm.patch || { echo VERISIM_PATCH_FAILED; exit 1; }
echo VERISIM_PATCH_OK
git apply $PATCHDIR/dispatch.patch || { echo DISPATCH_PATCH_FAILED; exit 1; }
echo DISPATCH_PATCH_OK
# fst-snapshot.patch (auto-flush waveform on halt): exports
# what_fst_snapshot from vpi/sys_fst.c (flush current FST section +
# geometry/hierarchy sidecar) for the dbg_vpi side module. Applied
# last; it touches only vpi/fstapi.{c,h} + vpi/sys_fst.c.
git apply $PATCHDIR/fst-snapshot.patch || { echo FST_SNAPSHOT_PATCH_FAILED; exit 1; }
echo FST_SNAPSHOT_PATCH_OK
# Verify the patched tree contains what the build needs.
grep -q 'WASM: static target' t-dll.cc || { echo VERISIM_PATCH_VERIFY_FAILED; exit 1; }
grep -q 'kdb_target_design' t-dll.cc || { echo DISPATCH_PATCH_VERIFY_FAILED; exit 1; }
grep -q 'dbg_vpi ABI version mismatch' vvp/vpi_modules.cc || { echo DBG_ABI_CHECK_VERIFY_FAILED; exit 1; }
grep -q 'WHAT WASM: ivl is linked without dynamic linking' vpi_modules.cc || { echo IVL_STATIC_SYSTEM_VERIFY_FAILED; exit 1; }
grep -q 'int what_fst_snapshot(' vpi/sys_fst.c || { echo FST_SNAPSHOT_VERIFY_FAILED; exit 1; }
if grep -q 'dbg_startup' vpi/sys_table.c; then echo DBG_STATIC_REGISTRATION_PRESENT; exit 1; fi
echo DBG_SIDE_MODULE_SHAPE_OK

# ---------- configure ----------
sh autoconf.sh > /tmp/ww_autoconf.log 2>&1 || { echo AUTOCONF_FAILED; exit 1; }
CPPFLAGS=-I$W/zlib-prefix/include LDFLAGS=-L$W/zlib-prefix/lib \
  emconfigure ./configure --host=wasm32-unknown-emscripten > /tmp/ww_conf.log 2>&1
CONF_EXIT=$?; echo CONF_EXIT=$CONF_EXIT
[ $CONF_EXIT -eq 0 ] || { echo CONF_FAILED; exit 1; }
grep -m1 'HAVE_LIBZ' vpi/Makefile config.h 2>/dev/null | head -2
grep -m1 'HAVE_LIBZ' config.h
# The kit's vvp must dump FST (the debug workflow reads dump.fst); a build
# without zlib would silently lose it. Fail here, not at the first -fst run.
grep -q 'HAVE_LIBZ 1' config.h || { echo HAVE_LIBZ_FAILED; exit 1; }

# ---------- compile objects ----------
# F4 (2026-12-10): fail loudly on every step that must succeed. Three make
# targets are the exception, and their `|| true` is deliberate, not a mask:
# `make ivl` / `make -C vvp vvp` / `make -C vpi system.vpi` build the
# objects the explicit link steps below consume, but their final
# executable links are EXPECTED to fail in the WASM build (ivl: undefined
# target_design/kdb_target_design — provided by the target DLL; vvp:
# undefined vlog_startup_routines — provided by system.vpi; system.vpi:
# non-PIC libz.a). Their make rc is therefore ignored; the gate is the
# explicit link step (LINK_IVL / LINK_VVP, now fatal) plus the FST-object
# check below. This holds only on a clean tree: a stale .o from an earlier
# build could mask a fresh compile failure, so always build from a clean
# checkout (see README).
emmake make version_tag.h > /tmp/ww_vtag.log 2>&1 || { echo VTAG_FAILED; exit 1; }
emmake make -j$JOBS -C ivlpp > /tmp/ww_ivlpp.log 2>&1; IVLPP_RC=$?; echo IVLPP=$IVLPP_RC
[ $IVLPP_RC -eq 0 ] || { echo IVLPP_FAILED; exit 1; }
emmake make -j$JOBS ivl > /tmp/ww_ivl.log 2>&1 || true
emmake make -j$JOBS -C tgt-vvp vvp.tgt > /tmp/ww_tgtvvp.log 2>&1; TGT_RC=$?; echo TGT_VVP=$TGT_RC
[ $TGT_RC -eq 0 ] || { echo TGT_VVP_FAILED; exit 1; }
emmake make -j$JOBS -C vvp vvp > /tmp/ww_vvp.log 2>&1 || true
emmake make -j$JOBS -C vpi system.vpi > /tmp/ww_vpi.log 2>&1 || true
ls vpi/sys_fst.o vpi/fstapi.o 2>/dev/null || { echo FST_OBJECTS_MISSING; exit 1; }

# ---------- tgt-kdb object (renamed entry points) + zstd ----------
em++ -std=c++11 -O2 -I. -Itgt-kdb -I$W \
  -Dtarget_design=kdb_target_design -Dtarget_query=kdb_target_query \
  -c tgt-kdb/kdb.cc -o tgt-kdb/kdb.o > /tmp/ww_kdb.log 2>&1
KDB_RC=$?; echo KDB_OBJ=$KDB_RC
[ $KDB_RC -eq 0 ] || { echo KDB_OBJ_FAILED; exit 1; }
emcc -O2 -c $W/zstd.c -o $W/zstd.o > /tmp/ww_zstd.log 2>&1
ZSTD_RC=$?; echo ZSTD_OBJ=$ZSTD_RC
[ $ZSTD_RC -eq 0 ] || { echo ZSTD_OBJ_FAILED; exit 1; }

# ---------- PIC recompiles for the main module ----------
# The two files the dynload spike recompiled -fPIC (see PIC decision
# in the header): the module loader (dlopen/ABI check) and the
# system startup table. Everything else in the main module is the
# ordinary non-PIC object from emmake above.
em++ -std=c++11 -O2 -fPIC -I. -Ivvp -c vvp/vpi_modules.cc -o vvp/vpi_modules.o > /tmp/ww_pic1.log 2>&1
PIC1_RC=$?; echo PIC_VPI_MODULES=$PIC1_RC; [ $PIC1_RC -eq 0 ] || { echo PIC_VPI_MODULES_FAILED; exit 1; }
emcc -O2 -fPIC -I. -Ivpi -c vpi/sys_table.c -o vpi/sys_table.o > /tmp/ww_pic2.log 2>&1
PIC2_RC=$?; echo PIC_SYS_TABLE=$PIC2_RC; [ $PIC2_RC -eq 0 ] || { echo PIC_SYS_TABLE_FAILED; exit 1; }
# Non-PIC sys_table for ivl (below): ivl links the system objects
# statically so load_vpi_module("system.vpi") can run their startup
# routines and harvest system-function return types (the ivl-side
# half of the static-system shape; without it $time truncates to
# 32 bits and $realtime into a real aborts). Separate object so the
# PIC copy above stays vvp-only.
emcc -O2 -I. -Ivpi -c vpi/sys_table.c -o vpi/sys_table_ivl.o > /tmp/ww_ivlsystable.log 2>&1
IVL_SYS_RC=$?; echo IVL_SYS_TABLE=$IVL_SYS_RC; [ $IVL_SYS_RC -eq 0 ] || { echo IVL_SYS_TABLE_FAILED; exit 1; }

# ---------- debug VPI side module (dbg_vpi.c -> dbg_vpi.wasm) ----------
# Compiled -fPIC, linked -sSIDE_MODULE=1 as its own artifact. The
# client fetches it only for debug sessions and stages it in MEMFS
# for `-m /dbg_vpi.wasm`; vvp dlopens it and ABI-checks it before
# calling dbg_startup (see iverilog-wasm.patch). Its imported
# symbols (llvm-nm -u on dbg_vpi.o, minus EM_JS and PIC globals)
# are exactly the vvp export list below; keep the two in sync and
# bump the ABI version on incompatible change (dbg_vpi.c).
( cd $W/iverilog && emcc -O2 -fPIC -I. -c $W/dbg_vpi.c -o $W/dbg_vpi.o ) > /tmp/ww_dbg.log 2>&1
DBG_RC=$?; echo DBG_OBJ=$DBG_RC; [ $DBG_RC -eq 0 ] || { echo DBG_OBJ_FAILED; exit 1; }
emcc -O2 $W/dbg_vpi.o -o "$OUT/dbg_vpi.wasm" -sSIDE_MODULE=1 > /tmp/ww_dbg_link.log 2>&1
DBG_LINK_RC=$?; echo DBG_SIDE_LINK=$DBG_LINK_RC
[ $DBG_LINK_RC -eq 0 ] || { echo DBG_SIDE_LINK_FAILED; exit 1; }

# ---------- link ----------
LINK_FLAGS=(
  -sMODULARIZE=1 -sEXPORT_ES6=1
  -sEXPORTED_RUNTIME_METHODS=callMain,FS,noExitRuntime
  -sINVOKE_RUN=0 -sEXIT_RUNTIME=0
  -sALLOW_MEMORY_GROWTH=1 -sFORCE_FILESYSTEM=1
)
( cd ivlpp && emcc main.o lexor.o -o "$OUT/ivlpp.js" "${LINK_FLAGS[@]}" ) > /tmp/ww_link1.log 2>&1
LINK_IVLPP_RC=$?; echo LINK_IVLPP=$LINK_IVLPP_RC
[ $LINK_IVLPP_RC -eq 0 ] || { echo LINK_IVLPP_FAILED; exit 1; }
IVL_OBJS="main.o async.o design_dump.o discipline.o dup_expr.o elaborate.o
  elab_expr.o elaborate_analog.o elab_lval.o elab_net.o elab_scope.o elab_sig.o
  elab_sig_analog.o elab_type.o emit.o eval_attrib.o eval_tree.o expr_synth.o
  functor.o lexor.o lexor_keyword.o link_const.o load_module.o netlist.o
  netmisc.o nettypes.o net_analog.o net_assign.o net_design.o netclass.o
  netdarray.o netenum.o netparray.o netqueue.o netscalar.o netstruct.o
  netvector.o net_event.o net_expr.o net_func.o net_func_eval.o net_link.o
  net_modulo.o net_nex_input.o net_nex_output.o net_proc.o net_scope.o
  net_tran.o net_udp.o map_named_args.o pad_to_width.o parse.o parse_misc.o
  pform.o pform_analog.o pform_disciplines.o pform_dump.o pform_package.o
  pform_pclass.o pform_types.o symbol_search.o sync.o sys_funcs.o verinum.o
  verireal.o vpi_modules.o target.o Attrib.o HName.o Module.o PClass.o
  PDelays.o PEvent.o PExpr.o PFunction.o PGate.o PGenerate.o PModport.o
  PNamedItem.o PPackage.o PScope.o PSpec.o PTimingCheck.o PTask.o PUdp.o
  PWire.o Statement.o AStatement.o LineInfo.o StringHeap.o cprop.o
  exposenodes.o nodangle.o synth.o synth2.o syn-rules.o t-dll.o t-dll-api.o
  t-dll-expr.o t-dll-proc.o t-dll-analog.o"
TGT_VVP_OBJS="vvp.o draw_class.o draw_delay.o draw_enum.o draw_mux.o
  draw_net_input.o draw_substitute.o draw_switch.o draw_ufunc.o draw_vpi.o
  eval_condit.o eval_expr.o eval_object.o eval_real.o eval_string.o
  eval_vec4.o modpath.o stmt_assign.o vvp_process.o vvp_proc_loops.o
  vvp_scope.o"
VPI_OBJS="sys_table.o sys_convert.o sys_countdrivers.o sys_darray.o
  sys_deposit.o sys_display.o sys_fileio.o sys_finish.o sys_icarus.o
  sys_plusargs.o sys_queue.o sys_random.o sys_random_mti.o sys_readmem.o
  sys_readmem_lex.o sys_scanf.o sys_sdf.o sys_time.o sys_vcd.o sys_vcdoff.o
  vcd_priv.o mt19937int.o sys_priv.o sdf_parse.o sdf_lexor.o stringheap.o
  vams_simparam.o table_mod.o table_mod_parse.o table_mod_lexor.o vcd_priv2.o
  sys_fst.o fstapi.o fastlz.o lz4.o sys_lxt2.o lxt2_write.o"
# ivl also links the system objects (non-PIC sys_table copy) + zlib:
# load_vpi_module("system.vpi") runs their startup routines against
# ivl's stub VPI to harvest return types. Registration only; the
# calltf bodies are never executed at compile time.
IVL_VPI_OBJS=$(echo $VPI_OBJS | sed 's/sys_table\.o/sys_table_ivl.o/')
em++ -std=c++11 -O2 $IVL_OBJS $(printf 'tgt-vvp/%s ' $TGT_VVP_OBJS) \
  tgt-kdb/kdb.o $W/zstd.o $(printf 'vpi/%s ' $IVL_VPI_OBJS) \
  $W/zlib-prefix/lib/libz.a \
  -o "$OUT/ivl.js" "${LINK_FLAGS[@]}" > /tmp/ww_link2.log 2>&1
LINK_IVL_RC=$?; echo LINK_IVL=$LINK_IVL_RC
[ $LINK_IVL_RC -eq 0 ] || { echo LINK_IVL_FAILED; exit 1; }
VVP_OBJS="main.o lib_main.o parse.o parse_misc.o lexor.o arith.o
  array_common.o array.o bufif.o compile.o concat.o dff.o class_type.o
  enum_type.o extend.o file_line.o latch.o npmos.o part.o permaheap.o reduce.o
  resolv.o sfunc.o stop.o substitute.o symbols.o ufunc.o codes.o vthread.o
  schedule.o statistics.o tables.o udp.o vvp_island.o vvp_net.o vvp_net_sig.o
  vvp_object.o vvp_cobject.o vvp_darray.o event.o logic.o delay.o words.o
  island_tran.o vpi_modules.o vpi_bit.o vpi_callback.o vpi_cobject.o
  vpi_const.o vpi_darray.o vpi_event.o vpi_iter.o vpi_mcd.o vpi_priv.o
  vpi_scope.o vpi_real.o vpi_signal.o vpi_string.o vpi_tasks.o vpi_time.o
  vpi_vthr_vector.o vpip_bin.o vpip_hex.o vpip_oct.o vpip_to_dec.o
  vpip_format.o vvp_vpi.o"
# vvp main module: MAIN_MODULE=2 (not =1, which pulls in all system
# libraries) + explicit exports = _main + dbg_vpi.o's undefined
# non-EM_JS symbols (re-derived item 2.3: 8 VPI functions +
# snprintf/strcmp/strncmp; malloc/free no longer imported;
# +what_fst_snapshot for waveform-on-halt, ABI 3).
VVP_EXPORTS='["_main","_vpi_control","_vpi_get_time","_vpi_get_value","_vpi_get_vlog_info","_vpi_handle_by_name","_vpi_printf","_vpi_put_value","_vpi_register_cb","_snprintf","_strcmp","_strncmp","_what_fst_snapshot"]'
( cd vvp && em++ -std=c++11 -O2 $VVP_OBJS $(printf '../vpi/%s ' $VPI_OBJS) \
  $W/zlib-prefix/lib/libz.a \
  -o "$OUT/vvp.js" "${LINK_FLAGS[@]}" \
  -sMAIN_MODULE=2 -sEXPORTED_FUNCTIONS="$VVP_EXPORTS" ) > /tmp/ww_link3.log 2>&1
LINK_VVP_RC=$?; echo LINK_VVP=$LINK_VVP_RC
[ $LINK_VVP_RC -eq 0 ] || { echo LINK_VVP_FAILED; exit 1; }
# No partial out/ presented as success: all six outputs must exist and be
# non-empty before BUILD_WHAT_DONE.
for f in "$OUT/ivlpp.js" "$OUT/ivlpp.wasm" "$OUT/ivl.js" "$OUT/ivl.wasm" "$OUT/vvp.js" "$OUT/vvp.wasm" "$OUT/dbg_vpi.wasm"; do
  [ -s "$f" ] || { echo "OUTPUT_MISSING: $f"; exit 1; }
done
ls -la "$OUT"
echo BUILD_WHAT_DONE
