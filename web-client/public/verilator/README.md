# Vendored Verilator runtime (WHAT Verilator backend, phase 1)

`runtime/` is the Verilator C++ runtime that generated model code
compiles against. It is vendored because it is not in the
`verilator-wasm` npm package and version skew against the engine is
sharp in both directions. Pins live in `PIN.json`; the worker fetches
the file list in `runtime-files.json`.

Composition:

- Base: verilator master at `877e4e5^` (the revision matching the
  `verilator-wasm@1.1.1` engine, 5.051-devel; master HEAD is too new,
  v5.050 is too old for model codegen).
- Trace stack transplanted verbatim from v5.050 (`verilated_trace*`,
  `verilated_fst_c*`, `verilated_vcd_c*`, `fstcpp/*`): the engine's
  `--trace-fst` codegen emits the v5.050 trace API, absent from the
  base runtime. Full diff: `patches/trace-backport.patch`. Hand-written
  adaptations are ~35 lines (seams in `verilated.{h,cpp}`, 1-arg
  `parallelWorkerTask`, wasm32 fstcpp fixes — notably the
  `writeUInt(uint64_t(...))` trailer casts; `writeUInt(size_t)` writes
  4 bytes on wasm32 and silently corrupts the FST).
  Consequence: SAIF/SystemC trace headers no longer compile; FST and
  VCD are the supported formats.
- WHAT adaptation in `runtime/verilated_fst_c.cpp` (`pushPrefix`):
  no FST attrbegin entries and no SV_ARRAY scope are emitted.
  WHAT's wave-core FST reader panics on every attrbegin except
  enum-table and hides SV_ARRAY subtrees, so any traced array,
  struct or union made the whole FST unloadable in the wave
  viewer. Array elements land in the parent scope as `name[i]`
  (classic fstapi naming); struct/union scopes remain, minus the
  PACK attr. Bounds/member-count metadata is lost.
- WASI guard in `verilated.cpp`: `dup/dup2` log redirection compiled
  out under `__wasi__` (no such calls in the YoWASP sysroot).
- `deps/`: real FST compression. Vendored LZ4 1.10.0 (`lz4.c/h`,
  BSD-2-Clause, github.com/lz4/lz4 tag v1.10.0) and miniz 3.0.2
  deflate subset (`miniz.c`, `miniz_tdef.c` + headers,
  MIT/public-domain, github.com/richgel999/miniz tag 3.0.2;
  `MINIZ_NO_ARCHIVE_APIS/NO_INFLATE_APIS/NO_STDIO` via `zlib.h`).
  `compress_shim.cpp` is the single TU including both, providing
  the 4 symbols fstcpp needs. One vendored patch: `miniz_tdef.c`
  `s_tdefl_num_probes` definition moved to its forward declaration
  so it compiles as C++. Rebuild: re-fetch the pinned tags, copy
  the listed files, reapply that patch, regenerate the manifest.
- `harness/harness.cpp`: WHAT-owned simulate harness (ties the
  `dbg_*` debug inputs off under `-DWHAT_DBG_PORTS`); wrapper
  contract is documented in `docs/verilator-backend.md`.
- `harness/harness_debug.cpp`: WHAT-owned debug harness (phase 4),
  compiled only into `sim-debug.wasm` with FST trace and
  `-Wl,--allow-undefined` for its `env.ring_*`/`bp_load`/
  `options_load`/`fst_snapshot` imports; contract in
  `docs/debug-contract.md` ("Verilator backend"). Seeded beside
  `harness.cpp` in the shell `what-verilator/` tree. Bumping
  either harness bumps `harnessVersion` here and
  `HARNESS_VERSION` in `verilatorToolchain.ts` together.

Rebuild recipe (regenerating this tree):

1. Check out verilator at the `PIN.json` runtime base; copy `include/`
   to `runtime/` (drop `AGENTS.md`).
2. Apply `patches/trace-backport.patch` (it also carries the wasm32
   fstcpp fixes; the WASI dup guard is separate — reapply the
   `#if defined(__wasi__)` guards around the `dup/dup2` calls in
   `VerilatedContext::logOutputToFile/logRestoreOutput`).
3. Regenerate `runtime-files.json` from `find runtime deps -type f`.
4. Verify: compile+run a traced design end-to-end in the browser
   (integration page `tests/verilatorToolchain.integration.html`)
   and read the FST back; a non-trace build must also pass.

Licensing: see `THIRD-PARTY-NOTICES.txt`. WHAT elects the
Artistic-2.0 option for the Verilator runtime.
