# Verilator backend (cycle-based WASM toolchain)

Status: phase 2 simulate flow plus phase 4 debug for the CVA6
Tier A template and Makefile projects (`make debug` convention;
see "Debug" below and docs/debug-contract.md), plus the C910
example at C1 (simulate-only; see "C910 example (C1)" below).
Icarus remains
the default
backend; Verilator is selected per project in project settings.
Projects with a Makefile always follow the Makefile settings.

The backend verilates SystemVerilog in the browser
(`verilator-wasm`, pinned), compiles the generated C++ with
`@yowasp/clang` (pinned, fetched silently on first use, ~29 MB
gzip), and runs the resulting sim WASM. Compiled models are cached
in OPFS (`model-cache/`, default-on, capped, keyed by source +
flags + toolchain pins). Pins and the vendored runtime live in
`web-client/public/verilator/` (`PIN.json`, `README.md`).

## Honest limits

- Cycle-based only: no `#delay` timing, no timing checks, 2-state
  X handling (`--x-assign fast --x-initial fast`). Timing
  testbenches do not port; X-propagation debugging stays Icarus.
- Synthesizable subset; one clock domain in the harness contract
  (multi-clock only if the wrapper derives clocks from the tick).
- Compile latency: ~15–25 s small design, minutes at CVA6 scale,
  first use plus the toolchain download. Cached rebuilds of
  unchanged RTL are instant; firmware-only changes do not
  invalidate the model.
- wasm32 caps apply per module; very large designs refuse with a
  named memory error.
- Waveform: FST via `--trace-fst` (selective depth from project
  settings). SAIF/SystemC tracing is not supported (vendored
  runtime trace stack is the v5.050 transplant; see
  `public/verilator/README.md`).

## Wrapper contract

Both tiers expose the same top-level ports; the WHAT harness
(`public/verilator/harness/harness.cpp`) drives them:

```systemverilog
module soc (
  input  logic       clk,
  input  logic       rst,        // active high, held resetCycles
  output logic       uart_valid, // byte strobe, sampled on clk edge
  output logic [7:0] uart_data,
  output logic       done        // assert to end the run
);
```

Trace dumps both clock half-cycles (1 time unit each, 2-unit
period, initial `clk=0` state at time 0), so `clk` toggles in the
waveform and edge search works. UART bytes go to the Simulate console. The run ends on `done`,
`$finish`, or the cycle budget (`timeoutCycles`, default
10,000,000), and reports `WHAT_DONE cycles=<n>` or
`WHAT_TIMEOUT cycles=<n>`.

- **Tier A (generic SoC wrapper)**: templates in
  `web-client/public/verilator/templates/`, selected by
  `verilator.template`: `picorv32` (RAM at 0, `WHAT_RAM_SIZE`,
  UART 0x1000_0000, done 0x2000_0000, `firmware.hex`) and `cva6`
  (AXI RAM 1 MiB at 0x8000_0000, same UART/done, `firmware64.hex`,
  mailbox debug ROM at 0x800 plus the `dbg_*` debug ports, inert
  under Simulate; note the core store buffer coalesces
  back-to-back byte stores to the UART, so firmware should delay
  or fence between characters — the demo firmware does). Core sources are project files; the
  template is injected at compile time and is in the model cache
  key. Firmware is seeded per run (ELF derives hex/bin images at
  `verilator.ramBase`/`ramSize`; explicit `verilator.firmware` path,
  else Tier A defaults `build/hello.elf` then `build/firmware.hex`),
  so firmware-only changes never invalidate the model. Boot address
  is the ELF entry by contract (no trampoline).
- **Tier B (user wrapper)**: write your own cycle-based top with
  the ports above and verilate it as-is. This is the general
  escape hatch for arbitrary designs.

## Project settings (`what-project.json`, additive)

```json
{
  "backend": "icarus | verilator",
  "verilator": {
    "trace": true,
    "traceDepth": 1,
    "timeoutCycles": 10000000,
    "resetCycles": 10,
    "template": "",
    "firmware": "",
    "ramBase": 0,
    "ramSize": 131072
  }
}
```

Absent fields default to Icarus / the values above; old projects
and zips are unchanged.

Compile also generates the design KDB from the Verilator frontend
(K1): a `--json-only` second run in an isolated worker, streaming
conversion to the existing CWDK protobuf (header version
`verilator-json-1`, sources embedded, elaborated-only definitions,
drivers included), cached in OPFS beside `sim.wasm` under the same
hash and registered per project (`local-<project>.kdb`) as
`design.kdb`. Generation failure is non-fatal and named in the log;
only then does compile fall back to the best-effort Icarus KDB/vvp
for Verilog projects. AST JSON over 64 MiB is refused honestly
(C910-scale designs keep simulate, lose KDB); drivers are dropped
above 400k edges, stated in the log. Simulate registers the
trace FST as `dump.fst` in the wave viewer (trace depth from
settings; depth 1 traces only top-level signals — internal
signals need a larger depth, as in cva6-hello's Makefile); timeout still registers the FST and reports
`ok:false`. Toolchain packages come from the pinned CDN; a mirror
can be set via localStorage `what:toolchainBase` (same layout).

## Shell tab commands

`verilator`, `clang`, `clang++`, `riscv-clang`, `wasirun` and `what-kdb` are shell
commands (intercepted like `yosys`, including in Makefile recipes),
running the same pinned packages in the toolchain worker; first use
downloads silently. The project tree is the tools' filesystem:
paths are project-relative, inputs under the shell cwd resolve
there, explicit outputs (`-o`, `-Mdir`) land under the cwd, globs
expand against the project tree, and generated files are written
back to the project. `verilator --lint-only/--cc/--json-only` work;
`--build`/`--hierarchical` are refused by name (they shell out to a
C++ compiler; WASI has no subprocesses). The pinned engine
(Verilator 5.051-devel) enables SVA assertions by default
(>= 5.038). The cva6-hello example's shipped CVA6 sources carry
a WHAT patch in `src/store_buffer.sv`: single-stepping a store
commits it in the same cycle the step-completion debug entry
flushes the pipeline, which upstream asserted never happens
(`commit_and_flush`, aborting the debug session) and whose
flush pointer reset corrupted the speculative store queue
(execution hung after the step). The patch resets the write
pointer to the post-commit read pointer and drops that
assertion. Unpatched CVA6 sources stepped over a store will
abort/hang the same way; verilating with `--no-assert` alone
only converts the abort into the hang.

`riscv-clang` is a second, firmware-only toolchain:
rain91508-cmd/yowasp-clang 22.0.0-git20542-5 (LLVM 22.1.0,
WebAssembly+RISCV targets), served gzipped from `/riscv-clang/`
but not in git: it ships in the dedicated `tools-lazy-vN` GitHub
prerelease and the Pages build downloads, sha256-verifies and
unpacks it into `dist/` (`PIN.json` inside records provenance,
hashes and the update procedure; see `docs/lazy-tools.md`). It compiles
freestanding RISC-V firmware ELFs (`--target=riscv32/64-unknown-elf
-march=… -mabi=… -ffreestanding -nostdlib -fuse-ld=lld -B/usr/bin
-Wl,--no-relax -Wl,-T,link.ld start.S hello.c -g -o build/hello.elf`);
no RISC-V libc/compiler-rt ships, so startup and linker script
are the project's, and libcalls (`__divdi3`, `memcpy`) can fail
to link. It is lazy-loaded: nothing downloads on page load or
project import, only on the first `riscv-clang` invocation
(~29 MB), HTTP-cached immutable thereafter. It must not replace
the pinned `@yowasp/clang` model compiler — its resources tar
lacks the WASI sysroot headers and Verilator model TUs fail with
it (tested 2026-12-17). cva6-hello/c910-hello firmware now
compiles from `hello.c` this way; no prebuilt ELF ships, and
editing `hello.c` rebuilds only the ELF + hex. Already-imported
copies of those examples need delete/re-import (or `make clean`
after updating the Makefile) to pick this up.

Referencing `what-verilator/` in a `verilator`/`clang++` command
seeds the vendored runtime, deps, harnesses (`harness.cpp` and
`harness_debug.cpp`) and Tier A templates
under that prefix (inputs only, never written back), so a Makefile
can build a simulator with standard commands:

```make
verilator --cc --top-module soc -Mdir build/obj -f design.f \
  what-verilator/templates/what_tier_a_cva6.sv
clang++ -O2 -std=c++17 -fno-exceptions -DVL_IGNORE_UNKNOWN_ARCH \
  -Ibuild/obj -Iwhat-verilator/runtime \
  -Iwhat-verilator/runtime/vltstd build/obj/*.cpp \
  what-verilator/runtime/verilated.cpp \
  what-verilator/runtime/verilated_threads.cpp \
  what-verilator/harness/harness.cpp -o build/sim.wasm
wasirun build/sim.wasm
```

(the harness needs a `what_top.h` defining `WHAT_TOP_HEADER` /
`WHAT_TOP_CLASS` / `WHAT_TOP_NAME` — the last is the model
instance name and should equal the top module name; FST paths
then carry one extra top scope over the KDB hierarchy
(`soc.soc.dut.clk_i` vs KDB `soc.dut.clk_i`), which the wave
viewer's prefix discovery resolves on first signal add; trace builds add `--trace-fst` at verilate time
and `-DVM_TRACE=1 -DVM_TRACE_FST=1 -DWHAT_TRACE_FST=1
-Iwhat-verilator/deps` plus `verilated_fst_c.cpp` and
`deps/compress_shim.cpp` at compile time; the cva6-hello example
Makefile is the worked example). `what-kdb --top <module>
<V<top>.tree.json> <V<top>.tree.meta.json> -o build/design.kdb`
converts a `--json-only` AST to a KDB with the same converter and
caps as Compile-time generation. `wasirun <file.wasm> [args...]`
executes a WASI program with the project tree as its working
directory, writing back files it creates. Compound lines
(`verilator ... && ...`) are not intercepted, same as `yosys`.

## Debug (phase 4)

Debug for Verilator projects reuses the Icarus DM/protocol/UI
over a wider ring (v2); the design-side contract is the wrapper
`dbg_*` ports plus a mailbox debug ROM, specified in
docs/debug-contract.md ("Verilator backend"). The debug harness
(`public/verilator/harness/harness_debug.cpp`) is compiled into a
separate `build/sim-debug.wasm` with FST trace always on
(snapshot-on-halt) and `-Wl,--allow-undefined` so its
`env.ring_*`/`bp_load`/`options_load`/`fst_snapshot` imports stay
imports for the debug sim worker; their presence is how a debug
artifact is detected, and Simulate/`wasirun` refuse such a module
by name. Batch Simulate never loads debug code.

Build timing: Compile builds `sim.wasm` only; the first Debug
start builds `sim-debug.wasm` from the same verilated model
(the CVA6 template always carries the dbg ports; the simulate
harness ties them off with `-DWHAT_DBG_PORTS`), cached beside the
simulate model. Makefile projects instead run `make debug`,
which must produce `build/sim-debug.wasm`; a missing target is a
named refusal, never a fall-through to Icarus. The cva6-hello
example Makefile is the worked example: `sim.wasm` and
`sim-debug.wasm` share the verilated model and differ only in
harness TU and link flags; because the generated TU list is only
known after verilate, each is one serial `clang++` invocation,
so the first Debug start pays a full C++ recompile (minutes at
CVA6 scale), with the artifact reused afterwards.

Scope v1: CVA6 Tier A (XLEN=64) and Makefile projects following
the convention. Decode-PC breakpoints (exact, wrong-path
auto-resume), one LSU-issue write watchpoint (post-store pause),
entry halt through reset, register/memory poke with the
dcache-coherence caveat, and waveform snapshot on halt via
close/reopen FST segment merge are specified in the contract
doc. RV32 Verilator debug and Tier B debug from the start are
future work; picorv32 debugs via Icarus.

## C910 example (C1)

`examples/projects/c910-hello/` is a Makefile project tree in the
cva6-hello shape (standard `verilator`/`clang++`/`wasirun` shell
commands against the seeded `what-verilator/` runtime), brought
to CVA6's Compile/Simulate/Wave level. C1 is simulate-only; the
limits below are stated, not silent degradations. Example
registration needs no registry entry: `bundle-static-data.sh`
and the deploy workflow pack each `examples/projects/<name>/`
tree into `dist/kdb_fst/<name>.zip` (deterministically, via
`examples/pack_projects.py`) and `examples/make_static_index.py`
lists every zip there under `projects` in `what-index.json`, so
the example appears in the static index as soon as the tree is
in the repo.

- **Compile scale is desktop-class.** The C910 RTL is far larger
  than CVA6's low-memory config: the first Compile (verilate,
  then clang over the generated model) is a minutes-scale,
  memory-heavy desktop build, not a phone/tablet one, and the
  wasm32 per-module caps above apply. Rebuilds follow the
  Makefile's own dependencies; there is no prebuilt model.
- **Trace depth 1, top ports only.** The example verilates with
  `--trace-depth 1`, so the FST carries only the top wrapper's
  ports (`clk`, `rst`, UART strobe/data, `done`); internal C910
  signals are not traced. That is the deliberate C1 trade:
  deeper tracing at this scale makes the model and the FST
  grow past what the browser flow carries. The waveform tab
  works on those top-level signals; there is no internal-signal
  waveform in C1.
- **RAM at 0.** Firmware RAM is based at `0x0` (unlike
  cva6-hello's `0x8000_0000`), so the firmware ELF is linked and
  entered at base 0 and its hex image is derived with base 0.
  An ELF linked for a nonzero base will not boot here.
- **No KDB (cap refusal).** Compile-time KDB generation refuses
  elaborated AST JSON over the 64 MiB cap
  (`KDB_JSON_CAP_BYTES` in `verilatorKdb.ts`) with the named
  error "KDB generation skipped: elaborated AST JSON is N MiB,
  over the 64 MiB cap (design too large for in-browser KDB)";
  the C910 AST is well over that cap, so no `design.kdb` is
  produced and the diagram/source views have nothing to load
  for this project; Hierarchy/Signals fall back to browsing the
  FST's own scopes/signals (identity prefix mapping), so Add
  Signal works on the depth-1 top ports. The refusal is
  non-fatal — Compile,
  Simulate, and the depth-1 waveform are unaffected — and the
  example Makefile does not gate `compile`/`sim` on `what-kdb`
  (the same converter and cap; run explicitly it refuses the
  same way). Drivers over 400k edges are likewise dropped with
  a stated log line on designs that do fit.
- **No debug in C1.** The C910 debug unit is the proprietary
  HAD, not RISC-V Sdext, so the phase 4 `dbg_*` contract does
  not apply and the Makefile has no `debug` target. Starting
  Debug on a C910 Makefile project refuses by name ("C910 debug
  is not available in C1 (simulate-only) … HAD debug is phase
  C3") instead of falling through to Icarus or the generic
  missing-target message. HAD-based debug is phase C3; a
  Makefile that gains a real `debug` target then takes the
  normal Makefile debug path.
