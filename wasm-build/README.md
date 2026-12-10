# Icarus Verilog WebAssembly build

This directory holds everything needed to reproduce the simulator
binaries the web client ships in `web-client/public/icarus/`
(`ivlpp`, `ivl`, `vvp` — `.js` + `.wasm`): the Icarus Verilog
compiler and simulator, cross-built to WebAssembly with the custom
`tgt-kdb` target statically linked into `ivl`.

## Inputs

- **Source:** the Icarus fork
  [rain91508-cmd/iverilog](https://github.com/rain91508-cmd/iverilog),
  branch **`what-sim`** (upstream Icarus + the `tgt-kdb` target).
  The fork sources carry no Emscripten-specific code; the
  cross-build is driven entirely from the build script.
- **`build_what.sh`** — the build script (adapted from VeriSim's
  `build.sh`). This is the exact script that produced the shipped
  binaries.
- **`iverilog-wasm.patch`** — VeriSim's build patch
  (`senolgulgonul/verisim`, `build/iverilog-wasm.patch`), vendored
  here. Two hunks: `t-dll.cc` (static-target selection) and
  `vvp/vpi_modules.cc` (static `system.vpi` load via
  `vlog_startup_routines`). The script applies it **before**
  `dispatch.patch`: dispatch's `-` line is created by this patch
  and exists in no fork commit.
- **`dispatch.patch`** — a build-time-only patch to `t-dll.cc`:
  with both tgt-vvp and tgt-kdb statically linked into one `ivl`,
  it dispatches on the target configuration's DLL flag (a path
  containing `kdb` selects `kdb_target_design`). It is applied by
  the script and is deliberately not part of the fork.
- **`dbg_vpi.c` / `dbg_vpi.patch`** — the debug VPI module (S4/S5:
  EM_JS SharedArrayBuffer ring, pause/resume/ABORT, sim times in
  picoseconds) and the build-time patch that registers its
  `dbg_startup()` in `vpi/sys_table.c`'s single combined
  `vlog_startup_routines` table. A second table cannot coexist in
  the static link (wasm-ld duplicate symbol), so the module joins
  that table. The module is inert without a host-posted
  SharedArrayBuffer, so the kit builds one debug `vvp` that serves
  both the batch and the live-debug paths. The module evolves with
  the ring protocol, so it lives in this kit (versioned with the
  WHAT client that speaks the protocol), not in the Icarus fork.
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
(VeriSim, GPL-2.0; touches GPL Icarus sources), `dispatch.patch`
(a modification to GPL Icarus sources), `dbg_vpi.c` +
`dbg_vpi.patch` (new code using the VPI API, statically linked
into `vvp.wasm`). NOT GPL: `zstd.c`/`zstd.h` (BSD amalgamation);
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
- All three patches copied to `/tmp/wasmpatch/`:
  `iverilog-wasm.patch`, `dispatch.patch`, `dbg_vpi.patch`
  (the paths the script applies them from, in that order).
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
mkdir -p /tmp/wasmpatch && cp iverilog-wasm.patch dispatch.patch dbg_vpi.patch /tmp/wasmpatch/
cp zstd.c zstd.h dbg_vpi.c /Local/chenpeng/wasmbuild/   # $W, if you edited it
bash build_what.sh
```

What it does, in order: builds zlib with emconfigure/emmake for
vvp's FST dumper; applies the three patches in order
(`iverilog-wasm.patch`, then `dispatch.patch`, then
`dbg_vpi.patch`) — **any patch failure aborts the build**
(`VERISIM_PATCH_FAILED` / `DISPATCH_PATCH_FAILED` /
`DBG_VPI_PATCH_FAILED`), then verifies the patched tree
(`WASM: static target`, `kdb_target_design`, `dbg_startup`);
configures Icarus with `emconfigure ./configure
--host=wasm32-unknown-emscripten`; builds ivlpp, ivl, tgt-vvp,
vvp and system.vpi with emmake; compiles `tgt-kdb/kdb.cc` by hand
with `em++`, its entry points renamed
(`-Dtarget_design=kdb_target_design -Dtarget_query=kdb_target_query`),
plus a WASM `zstd.o` and the debug VPI module `dbg_vpi.o`; then
links the three stages with explicit object lists as MODULARIZE
ES6 factories (`-sMODULARIZE=1 -sEXPORT_ES6=1 -sINVOKE_RUN=0 ...`).

Outputs land in `$W/out/{ivlpp,ivl,vvp}.js` and `.wasm`; copy them
into `web-client/public/icarus/` to ship.

**Scope note:** this kit builds the **debug** `vvp` (with the
`dbg_vpi` module linked in), not the batch-only `vvp` the client
originally shipped. `vvp.wasm` therefore differs from the shipped
binary by design (S5: 1,014,021 B vs 1,011,419 B); the check on it
is the presence of the `DBG_VPI` strings plus a passing demo run.
`vvp.js` differs too (+550 B: the EM_JS glue from `dbg_vpi.c` is
emitted into the `.js`). The byte-identical set for the debug build
is `ivl.js`, `ivlpp.js`, `pre.v`, `design.kdb`, and `dump.fst`
(422,719 B with `-fst`, differing only in `$date`) — not `vvp.js`
or `vvp.wasm`.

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
`DBG_VPI: WARNING: no handle for soc_tb.cpu.reg_pc` line: it means
the pause mechanism itself is broken.
