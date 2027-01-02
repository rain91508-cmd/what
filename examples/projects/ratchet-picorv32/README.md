# ratchet-picorv32

PicoRV32 converted to [ratchet](https://github.com/rain91508-cmd/ratchet)
CL components, running the same `hello.c` firmware as the
`picorv32-hello` RTL demo:

```
Hello from PicoRV32! fib(12) = 144
```

## What is in here

- `src/model.rs` — the model, shared unchanged by both harnesses.
  `Picorv32CL` is a cycle-faithful transliteration of
  `picorv32.v` at the picorv32-hello configuration (ENABLE_MUL=1,
  ENABLE_DIV=1 with the slow PCPI mul/div units, COMPRESSED_ISA=0,
  CATCH_MISALIGN/ILLINSN=1, counters64, dualport regs,
  TWO_STAGE_SHIFT=1, STACKADDR=0x20000, no IRQ, no debug shim).
  Every RTL register is a field of `CpuState`; the `#[once]`
  action computes the next state exactly as the RTL always blocks
  do. `SocTbCL` mirrors `soc_tb.v`: 128 KB RAM at 0, write-only
  UART at `0x10000000`, done register at `0x20000000`, reset held
  10 cycles, trap watcher. There is no debug ROM / `dbg_*` wiring
  in the model — the debug harness pauses it between ticks.
- `src/main.rs` — rustc batch harness: `build/sim.wasm` under
  wasirun (`make rustc-sim`), writing `build/design.kdb` +
  `build/dump.fst`, adopted automatically for hierarchy browsing,
  driver tracing and the waveform tab (try `TOP.cpu.reg_pc[31:0]`
  and `TOP.cpu.cpu_state[7:0]`). Contains no debug code. The
  Compile/Simulate buttons default to the frontend path below,
  which needs no harness.
- `src/debug_main.rs` — debug harness: `make debug` builds
  `build/sim-debug.wasm` (plus `build/hello.elf` with DWARF and
  `build/firmware.hex`) for the Debug tab. It pauses the model
  between ticks at fetch boundaries (`decoder_trigger` in fetch
  state: the boundary instruction is fetched/decoded, not yet
  executed, the previous instruction retired) and speaks the
  ring v2 protocol over `env.*` imports, exactly as the Verilator
  debug harness does — see the file header for the generic
  `DebugModel` contract other ratchet RISC-V models copy, and
  docs/debug-contract.md for the ring layout. Entry halt, 32
  exact-PC breakpoints, step, step-over via the DM's temporary
  return breakpoint, register/memory pokes (a code patch at the
  pause PC re-decodes; out-of-range and overlay-full refuse by
  name), one word-aligned byte-lane-0 write watchpoint, halt
  requests, `ebreak` pauses as a breakpoint and is skipped on
  resume/step, trap/done/timeout terminals, UART to stdout, and
  waveform snapshot on halt (FST segments closed at each
  snapshot pause, merged whole-run, 32 MiB cap, fresh segment on
  resume).
- `include/firmware/hello.c` — identical to picorv32-hello's,
  built by the Makefile with `riscv-clang -g` + `elf2hex` (dense
  layout at 0; tcc32 lays it out sparsely) into
  `build/hello.elf` + `build/firmware.hex`. The debug session
  seeds `build/firmware.hex` from the ELF so RAM and DWARF
  symbols come from one build; the harness reads that file
  (`firmware.hex` at the preopen root also accepted).
- `src/crg_main.rs` — constrained-random demo (`make crg`):
  declarative OP-IMM stimulus sampled with ratchet-verify's CRG
  adapter over ratchet-formal's `Randomizer` (hard legality:
  nonzero rd/rs1, rd != rs1, shift immediates are shamts, other
  immediates small signed; `dist` over funct3 and imm, a soft
  constraint, `solve funct3 before imm`). Prints 32 encoded
  instructions with disassembly, re-checks every sample's
  legality in plain Rust, and reports funct3 coverage and
  pin-drop stats. Fixed seed; optional seed/count arguments.
- `src/formal_main.rs` — formal discharge demo (`make formal`):
  three PicoRV32-shaped properties proved by negation (byte-lane
  `mem_wstrb` one-hot for every address, BV32 `(a + b) - b == a`,
  legal shift immediate ⇒ shamt < 32) plus one SAT sanity query
  with a printed model. `unknown` is a failure, never a proof.
- `Makefile` — function simulation defaults to the Variant B
  frontend: Compile (`make compile`) runs `ratchet-frontend
  emit-tb-wasm src/model.rs build/model.wasm` (0 fallbacks, plus
  the `model.wasm.json` sidecar) and builds the firmware hex;
  Simulate (`make sim`, alias `make frontend`) runs `ratchet-run
  build/model.wasm build/firmware.hex build/dump.fst
  build/design.kdb` under the vendored JS host — no
  ratchet-expand, no rustc, same UART and 29906-cycle summary
  as `make rustc-sim`, FST written for the waveform tab and
  KDB (host `emitKdb` after elaboration) for hierarchy
  browsing and driver tracing. Rebuilding `build/model.wasm`
  removes `build/design.kdb` so a stale KDB never pairs with a
  changed model (the next Simulate rewrites it). The
  rest of the Makefile is the rustc backend flow: `ratchet-expand`
  rewrites the
  CL derives, `rustc` builds the seeded ratchet crates and the
  model + harness. The debug link adds `--allow-undefined` so
  the `env.ring_*` / `env.bp_load` / `env.options_load` /
  `env.fst_snapshot` imports stay imports (their presence marks
  the artifact debug-capable; Simulate refuses it by name).
  `make crg` / `make formal` additionally build the
  ratchet-verify (`crg` feature) + ratchet-formal + ratchet-sv
  rlibs and the syn/quote/proc-macro2/unicode-ident chain they
  need, then run the demos with `wasirun`; those links add
  `--allow-undefined` so the single host import `env.smt_eval`
  stays an import.

## Solver: single-solver z3

CRG sampling and formal discharge run on exactly one solver, z3,
through the synchronous host import `env.smt_eval`
(docs/z3.md), which `wasirun` provides and Simulate does not.
There is no cvc5 in the browser: **no two-solver agreement is
claimed** from these demos, and the formal demo prints its
single-engine configuration. Non-z3/pair solver configurations
refuse by name in the vendored seed.

## Verification

Trace-compared against the RTL: the same firmware (clang rv32im
build) run under Verilator with a `soc_tb`-replica harness versus
this model with `--trace` — **29905/29905 cycles identical** in
cpu_state, reg_pc, mem_valid/instr/addr/wstrb/wdata, mem_ready/
rdata, trap and count_instr (final count_instr 5458). The model
runs one extra final cycle in which the DONE write is
acknowledged; the RTL testbench `$finish`es at the edge that
presents it, so it is never acknowledged there.

Note: clang compiles print_uint's /10,%10 to mulhu magic, so that
trace does not exercise div/rem despite ENABLE_DIV=1; the div unit
is transliterated but not trace-verified. ld_rs2 is never entered
in this configuration (dualport regs), matching the RTL.

Debug harness, verified against a scripted ring-v2 DM driving
the wasm artifact in Node (worker + SharedArrayBuffer, the debug
sim worker's shape) and natively through the stub host imports:
entry halt at pc 0 / count 0 / sp=0x20000, single steps landing
on successive boundaries (including load/store pseudo-trigger
boundaries, with the load result visible and pokeable over its
pending writeback), breakpoint loop hits, step-over the
`jal ra, fib` call landing at the return address with a0=144,
watchpoint on the ra stack slot pausing at the next instruction,
halt tapped right after Resume landing at the next boundary,
`ebreak` poked at the pause PC pausing as a breakpoint and
skipping on resume, register poke feeding the paused
instruction's operand, code patch at the pause PC (jal) taking
effect, memory poke/readback through code+overlay with
out-of-range and overlay-full refusals by name, PC/CSR poke
refusals, immediate waveform snapshot while paused, snapshot
merge across segments (merged FST re-read with fst2vcd: same
timestamps and final signal values as the batch dump, except
the drained UART buffer), and done/trap/timeout/abort
terminals. Batch `sim.wasm` carries no `env.*` imports and its
run is unchanged (29906 cycles, same output/KDB/FST sizes).

## Notes

- Default Compile/Simulate (frontend) downloads only the
  frontend + riscv-clang assets (lazy, cached after) and emits
  in seconds. The first rustc-path build (`make rustc-sim`,
  Debug, `make crg`/`make formal`) downloads the rustc toolchain
  and compiles the dependency crates; expect minutes the first
  time. Repeat builds hit the OPFS rlib cache. The first Debug
  start builds only the debug model crate on top of those rlibs.
  The first `make crg` / `make formal` additionally compiles the
  formal/sv/verify chain (large rlibs; minutes), cached after.
  The syn chain + ratchet-derive are part of every build now
  (the ratchet crate calls ratchet-derive's elaboration core at
  runtime). The first solver use also
  downloads the z3 assets (lazy, cached after; docs/z3.md).
- Known issue (2027-01-01): `make formal` / `make crg`
  currently fail in the browser compiling
  `build/libratchet_formal.rlib`: browser rustc 1.98.1
  (wasm32-wasip1-threads) ICEs after ~2 minutes
  (`thread 'rustc' panicked at
  /rust/deps/stacker-0.1.21/src/alloc_stack_restore_guard.rs:24:9`,
  then a thread `unreachable` trap), so neither demo runs in
  the browser yet. Per-crate flag overrides tried on
  ratchet_formal only, all still ICE: `-C codegen-units=1`;
  `-C opt-level=1` and `-C opt-level=0`, each with
  `-C overflow-checks=off -C codegen-units=1 -C debuginfo=0`;
  plus `-C debug-assertions=off`, `-C embed-bitcode=no`,
  `-C codegen-units=64` and `-Z threads=1` variants. No
  override is kept in the Makefile, since none fixes it.
  Compile/Simulate/Debug do not build ratchet-formal and are
  unaffected. The fix needs the upstream/frontend side
  (a smaller or split ratchet-formal crate, or a larger
  browser-rustc worker stack); remove this note once browser
  E2E shows `make formal` printing `formal demo done: 3
  properties proved` and `make crg` printing `all 32 samples
  legal`.
- CRG sampling is not uniform over the legal space: proposals
  that violate hard constraints have their pins dropped and z3
  corner-fills the value, so the demo's `dist` shapes proposals
  into the legal space (see `src/crg_main.rs`). Legality of every
  sample is guaranteed and re-checked; distribution fidelity is
  best-effort.
- The ratchet driver check is not run in the browser (syntactic
  checks only); the driver stays native/CI.
- Testbench RAM is a 128-word firmware code array plus a sparse
  128-word write overlay (a full 128 KB state array would trace
  as 32768 waveform signals); larger firmware or write footprints
  refuse by name. Memory pokes use the same code+overlay, so a
  debug session shares that footprint limit.
- A breakpoint at address 0 cannot be represented in the BP
  table (0 = empty slot, as on the Verilator backend); the entry
  halt covers the reset PC, and a later return to 0 does not
  re-hit. The watchpoint likewise cannot arm address 0.
- Ring pause time is the tick count at the pause; the
  `fst_snapshot` time argument is picoseconds at the boundary
  sample (FST timestamps are cycles, 1 ns timescale). At a
  terminal state the final segment is merged and the whole-run
  FST is left in `wave.fst` / `build/dump.fst` for read-back.
- The debug harness drains and resets the testbench's 64-byte
  UART buffer each tick, so long UART output is not truncated
  in debug sessions; the waveform's `tb.uart`/`uart_len`
  therefore differ from batch. Nothing else does.
