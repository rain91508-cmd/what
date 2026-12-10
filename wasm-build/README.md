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
- **`dispatch.patch`** — a build-time-only patch to `t-dll.cc`:
  with both tgt-vvp and tgt-kdb statically linked into one `ivl`,
  it dispatches on the target configuration's DLL flag (a path
  containing `kdb` selects `kdb_target_design`). It is applied by
  the script and is deliberately not part of the fork.
- **`zstd.c` / `zstd.h`** — the zstd 1.5.6 single-file
  amalgamation and its header. The script only compiles
  `$W/zstd.c` (`emcc -O2 -c`); it does not fetch it, so copy
  `zstd.c` into the build area first (see Layout).
- **`run_stage.mjs`** — a small Node harness that runs one built
  stage (`callMain` with arguments and files) for smoke testing.
- **`test_what_e2e.mjs`** — an end-to-end check over the built
  stages (ivlpp → ivl/tgt-vvp → vvp -fst, and ivl/tgt-kdb); run
  it with Node from `$W/out` after a build.

## Prerequisites

- Emscripten **6.0.0** (emsdk) — installed by hand; the script
  only sources its `emsdk_env.sh`.
- `gperf`, `git`, `curl`, and network access for the zlib tarball
  (the script fetches and builds zlib 1.3.1 itself; zstd comes
  from the `zstd.c` in this directory, per above).

## Layout the script expects

`build_what.sh` works in a build area `W` (edit the `W=` line to
move it; the original build used `/Local/chenpeng/wasmbuild`):

- `$W/emsdk/` — the emsdk checkout (`emsdk_env.sh`).
- `$W/iverilog/` — a checkout of the fork's `what-sim` branch.
  This is a scratch build tree, separate from any managed
  checkout; the script patches and configures it in place.
- `gperf` on the script's `PATH` line (originally
  `/Local/chenpeng/gperf/bin`).
- `dispatch.patch` copied to `/tmp/wasmpatch/dispatch.patch`
  (the path the script applies it from).
- `zstd.c` copied into `$W` itself. The script does not re-sync
  or clean `$W/iverilog` either: re-check that tree out from the
  fork's `what-sim` branch before a reproduction run, since a
  used build tree carries local modifications.

## Build

```sh
mkdir -p /tmp/wasmpatch && cp dispatch.patch /tmp/wasmpatch/
cp zstd.c /Local/chenpeng/wasmbuild/   # $W, if you edited it
bash build_what.sh
```

What it does, in order: builds zlib with emconfigure/emmake for
vvp's FST dumper; applies `dispatch.patch`; configures Icarus with
`emconfigure ./configure --host=wasm32-unknown-emscripten`; builds
ivlpp, ivl, tgt-vvp, vvp and system.vpi with emmake; compiles
`tgt-kdb/kdb.cc` by hand with `em++`, its entry points renamed
(`-Dtarget_design=kdb_target_design -Dtarget_query=kdb_target_query`),
plus a WASM `zstd.o`; then links the three stages with explicit
object lists as MODULARIZE ES6 factories
(`-sMODULARIZE=1 -sEXPORT_ES6=1 -sINVOKE_RUN=0 ...`).

Outputs land in `$W/out/{ivlpp,ivl,vvp}.js` and `.wasm`; copy them
into `web-client/public/icarus/` to ship.
