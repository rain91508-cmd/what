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
- WASI guard in `verilated.cpp`: `dup/dup2` log redirection compiled
  out under `__wasi__` (no such calls in the YoWASP sysroot).
- `deps/`: 88-line stored-block zlib/LZ4 shim (`compress_shim.cpp` +
  headers) providing the 4 symbols fstcpp needs
  (`LZ4_compressBound`, `LZ4_compress_default`, `compressBound`,
  `compress2`). Streams are valid but uncompressed; FST is still
  ~7x smaller than VCD for the same run. Replacing with real
  single-file lz4/miniz is a drop-in later change.
- `harness/harness.cpp`: WHAT-owned simulate harness; wrapper
  contract is documented in `docs/verilator-backend.md`.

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
