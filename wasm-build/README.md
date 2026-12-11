# Icarus Verilog WebAssembly build

This directory holds everything needed to reproduce the simulator
binaries the web client ships: `ivlpp`, `ivl`, `vvp` (`.js` +
`.wasm`) in `web-client/public/icarus/`, plus the debug side module
`dbg_vpi.wasm` in `web-client/public/debug/`. The Icarus Verilog
compiler and simulator are cross-built to WebAssembly with the
custom `tgt-kdb` target statically linked into `ivl`.

**Shape (grill 1, item 2.3): one simulator binary.** `vvp` links
`-sMAIN_MODULE=2` with an explicit export list; `dbg_vpi.c` compiles
`-fPIC` and links `-sSIDE_MODULE=1` as `dbg_vpi.wasm`. Batch
Simulate never fetches or loads the side module. A debug session
fetches it, stages it in MEMFS, and passes `-m /dbg_vpi.wasm`;
`vvp` dlopens it, checks `dbg_vpi_abi_version()` before calling any
startup routine, and refuses to simulate (exit 1) on a missing
file, wrong module, or ABI mismatch. PIC decision (item 2.3,
measured): side module `-fPIC`; main module non-PIC except
`vvp/vpi_modules.cc` and `vpi/sys_table.c` — uniform PIC cost
+213 KB and 2.6x batch wall time and was rejected (see
`build_what.sh` header).

## Inputs

- **Source:** the Icarus fork
  [rain91508-cmd/iverilog](https://github.com/rain91508-cmd/iverilog),
  branch **`what-sim`** (upstream Icarus + the `tgt-kdb` target).
  The fork sources carry no Emscripten-specific code; the
  cross-build is driven entirely from the build script.
- **`build_what.sh`** — the build script (adapted from VeriSim's
  `build.sh`). This is the exact script that produced the shipped
  binaries.
- **`iverilog-wasm.patch`** — derived from VeriSim's build patch
  (`senolgulgonul/verisim`, `build/iverilog-wasm.patch`). Two hunks:
  `t-dll.cc` (static-target selection) and `vvp/vpi_modules.cc`
  (static `system.vpi` load via `vlog_startup_routines`; every other
  module falls through to upstream dlopen; `dbg_vpi` loads are
  mandatory with the ABI-version check, fatal on skew). The script
  applies it **before** `dispatch.patch`: dispatch's `-` line is
  created by this patch and exists in no fork commit.
- **`dispatch.patch`** — a build-time-only patch to `t-dll.cc`:
  with both tgt-vvp and tgt-kdb statically linked into one `ivl`,
  it dispatches on the target configuration's DLL flag (a path
  containing `kdb` selects `kdb_target_design`). It is applied by
  the script and is deliberately not part of the fork.
- **`dbg_vpi.c`** — the debug VPI side module (EM_JS
  SharedArrayBuffer ring, pause/resume/ABORT, breakpoints,
  watchpoint, sim times in picoseconds). It observes the core
  through the `soc_tb.dbg_*` alias wires at the testbench top
  level (falling back to the legacy `soc_tb.cpu.*` paths when
  an alias is absent; the register file is the single
  exception, read/deposited as `soc_tb.cpu.cpuregs[0..31]`
  because a deposit on an assign-driven alias cannot write the
  core register file — see `../docs/debug-contract.md` and
  `../docs/adapt-a-riscv-core.md`). Breakpoints are 32 PC-match
  slots (hit ids 0..31) whose table travels over a dedicated
  breakpoint-table SharedArrayBuffer, separate from the ring;
  the watchpoint is one write-only, word-aligned byte-lane-0
  address. It defines its own
  `vlog_startup_routines[]` table and exports
  `dbg_vpi_abi_version()`; there is no `dbg_vpi.patch` and no
  registration in `vpi/sys_table.c` (that was the pre-2.3 static
  shape). **ABI bump discipline:** bump `DBG_VPI_ABI_VERSION` in
  `dbg_vpi.c` and the expected value in `iverilog-wasm.patch`
  together whenever the ring protocol, the breakpoint-table
  SharedArrayBuffer layout, the `vvp` export list
  (`build_what.sh` `VVP_EXPORTS` = `dbg_vpi.o`'s undefined
  non-EM_JS symbols), or the startup contract changes
  incompatibly. The module evolves with the ring protocol, so it
  lives in this kit (versioned with the WHAT client that speaks
  the protocol), not in the Icarus fork.
- **`zstd.c` / `zstd.h`** — the zstd 1.5.6 single-file
  amalgamation and its header. The script only compiles
  `$W/zstd.c` (`emcc -O2 -c`); it does not fetch it, so copy
  `zstd.c` into the build area first (see Layout). The committed
  `zstd.c` inlines `zstd_errors.h` (lines 1399–1514), so no
  separate header is needed. Provenance: zstd 1.5.6
  (`meta/zstd`, `build/single_file_libs`) — the shipped binaries
  were built with 1.5.6 (byte-identical `design.kdb` proves it;
  1.6.0 gave a 14 B difference).
- **`run_stage.mjs`** — a small Node harness that runs one built
  stage (`callMain` with arguments and files) for smoke testing.
- **`test_what_e2e.mjs`** — an end-to-end check over the built
  stages (ivlpp → ivl/tgt-vvp → vvp -fst, and ivl/tgt-kdb); run
  it with Node from `$W/out` after a build. It is a driver over
  `run_stage.mjs` — one stage per process (fresh module instance
  per stage, like a fresh Worker). Its fixtures ship in
  `fixtures/smoke/` (a minimal 4-bit counter + testbench); the
  picorv32 section takes the `picorv32.v` path as a CLI argument
  (`node test_what_e2e.mjs [picorv32.v]`) and is skipped if it is
  absent. No host-absolute paths anywhere.
- **`fixtures/smoke/`** — the e2e smoke fixtures (`design.v`,
  `tb.v`). The design module is named `smoke_design`, not
  `design` — ivl rejects a module named `design` with a syntax
  error.

## Prerequisites

- Emscripten **6.0.0** (emsdk) — installed by hand; the script
  only sources its `emsdk_env.sh`.
- `autoconf automake gperf bison flex git curl` and `libzstd-dev`
  (native build), plus Node (harness). Install with e.g.
  `apt-get install -y autoconf automake gperf bison flex libzstd-dev`.
- Network access for the zlib tarball (the script fetches and
  builds zlib 1.3.1 itself; zstd comes from the `zstd.c` in this
  directory, per above).
- **`/usr` reset footgun:** a VM restart can wipe `/usr` while `~`
  persists (observed between the S3 run and rerun — autoconf,
  gperf, bison, flex, libzstd-dev all vanished). Re-check the tools
  before a build and reinstall as above (~1 min) if they are gone.
  (`tgt-kdb/Makefile.in` hardcodes `/Local/chenpeng/deps` paths;
  harmless because `/usr/include` is searched anyway.)

## Licence / provenance (GPL-2.0)

The debug `vvp` build's sources are published under **GPL-2.0**
alongside the shipped binary (user ruling, UI-11 + W-3,
2026-12-10): the public fork branch `what-sim` + this kit's
patch/module files. GPL-2.0 in this kit: `iverilog-wasm.patch`
(VeriSim-derived, GPL-2.0; touches GPL Icarus sources),
`dispatch.patch` (a modification to GPL Icarus sources), and
`dbg_vpi.c` (new code using the VPI API, shipped as the
`dbg_vpi.wasm` side module; `vvp.wasm` itself is the GPL Icarus
simulator). NOT GPL: `zstd.c`/`zstd.h` (BSD amalgamation);
`build_what.sh`, `run_stage.mjs`, `test_what_e2e.mjs`, this
README, and the `fixtures/` (kit orchestration). A GPL-2.0 notice
covering the GPL files lives in this directory; the WHAT repo's
MIT claim does not cover them.

## Layout the script expects

`build_what.sh` works in a build area `W` (edit the `W=` line to
move it; the original build used `/Local/chenpeng/wasmbuild`):

- `$W/emsdk/` — the emsdk checkout (`emsdk_env.sh`).
- `$W/iverilog/` — a checkout of the fork's `what-sim` branch.
  This is a scratch build tree, separate from any managed
  checkout; the script patches and configures it in place.
- `gperf` on the script's `PATH` line (originally
  `/Local/chenpeng/gperf/bin`). With gperf installed system-wide
  (see Prerequisites) this line is harmless and can be dropped.
- Both patches copied to `$PATCHDIR` (default `/tmp/wasmpatch/`):
  `iverilog-wasm.patch`, `dispatch.patch` (the paths the script
  applies them from, in that order). `W`, `PATCHDIR`, and `JOBS`
  are environment-overridable; defaults are the original build
  machine's values.
- `zstd.c`, `zstd.h`, and `dbg_vpi.c` copied into `$W` itself.
  (`zstd.h` is required: `tgt-kdb/kdb.cc` includes `<zstd.h>` and the
  kdb compile uses `-I$W`. A run with only `zstd.c` copied fails at
  `KDB_OBJ=1` / `LINK_IVL=1` — found by the O-1 verification run.) The script
  does not re-sync or clean `$W/iverilog` either: re-check that
  tree out from the fork's `what-sim` branch before a
  reproduction run, since a used build tree carries local
  modifications.

## Build

```sh
mkdir -p /tmp/wasmpatch && cp iverilog-wasm.patch dispatch.patch /tmp/wasmpatch/
cp zstd.c zstd.h dbg_vpi.c /Local/chenpeng/wasmbuild/   # $W, if you edited it
bash build_what.sh
```

What it does, in order: builds zlib with
emconfigure/emmake for vvp's FST dumper; applies the two patches in
order (`iverilog-wasm.patch`, then `dispatch.patch`) — **any patch
failure aborts the build** (`VERISIM_PATCH_FAILED` /
`DISPATCH_PATCH_FAILED`), then verifies the patched tree
(`WASM: static target`, `kdb_target_design`, the dbg ABI check
present, no static `dbg_startup` registration); configures Icarus
with `emconfigure ./configure --host=wasm32-unknown-emscripten`;
builds ivlpp, ivl, tgt-vvp, vvp and
system.vpi with emmake; compiles `tgt-kdb/kdb.cc` by hand with
`em++`, its entry points renamed
(`-Dtarget_design=kdb_target_design -Dtarget_query=kdb_target_query`),
plus a WASM `zstd.o`; compiles `dbg_vpi.c -fPIC` and links it
`-sSIDE_MODULE=1` as `dbg_vpi.wasm`; then links the three stages
with explicit object lists as MODULARIZE ES6 factories
(`-sMODULARIZE=1 -sEXPORT_ES6=1 -sINVOKE_RUN=0 ...`), `vvp`
additionally `-sMAIN_MODULE=2` with the explicit export list.

Outputs land in `$W/out/{ivlpp,ivl,vvp}.js`, `.wasm`, and
`dbg_vpi.wasm`. Copy the stages into `web-client/public/icarus/`
and `dbg_vpi.wasm` into `web-client/public/debug/` to ship —
together, since the ABI check binds them.

**Scope note:** one `vvp` serves batch and debug; the debug code
itself is only in `dbg_vpi.wasm`, fetched only for debug sessions.
Checks on a build: batch demo cycle-identical (`$finish
601540000`), debug session through the loaded side module, ABI
skew cases failing loudly, `dump.fst` 422,719 B with `-fst`
(differing only in `$date`).

**Diagnostics (`DBG_VPI_DIAG` / `globalThis.__dbg_diag`).** The `dbg_vpi`
module's diagnostic prints (`DBG_VPI: ...` lines: start marker,
rws/diag probes, pause and wait events) are OFF by default, so the
client's sim-output panel shows only program output. The host enables
them by setting `globalThis.__dbg_diag = 1` before starting the sim
(Node: in the driver, before importing `vvp.js`; `run_stage.mjs`
forwards the `DBG_VPI_DIAG` env var to this flag in its `vvp` stage,
so `DBG_VPI_DIAG=1 node run_stage.mjs vvp ...` works; browser: the
host sets the flag before `callMain`). The flag is read fresh on every
print, so the host can also toggle it mid-run. It is a `globalThis`
flag — not an env var, a plusarg, or a ring slot. An env var was tried
first and is DEAD in this build: Emscripten 6.0.0 MODULARIZE/ES6 keeps
`ENV` as a closure-scoped `{}` never fed from `process.env` or
`Module.ENV`, so `getenv()` can only see the hardcoded defaults
(proven by a flag-on run that printed 0 `DBG_VPI` lines). A plusarg is
unavailable (this Icarus build exposes neither plusargs nor argv to
VPI), and all 64 ring slots `[0..63]` are already assigned in the
consolidated protocol. (Native builds keep `getenv("DBG_VPI_DIAG")`
as the flag channel, since native libc has a real environment.) The
one print that stays always-on is the
`DBG_VPI: WARNING: no handle for soc_tb.dbg_pc` line (the alias,
or its legacy `soc_tb.cpu.reg_pc` fallback): it means
the pause mechanism itself is broken.
