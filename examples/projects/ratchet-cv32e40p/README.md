# ratchet-cv32e40p

CV32E40P as [ratchet](https://github.com/rain91508-cmd/ratchet)
CL components, running the same `hello.c`/`start.S` firmware as
the `cv32e40p-hello` RTL demo:

```
Hello from CV32E40P! fib(10) = 55
```

## What is in here

- `src/model.rs` — the model, shared unchanged by both
  harnesses. `Cv32e40pCL` is a flattened IF/ID/EX/WB pipeline
  model of the core at the cv32e40p-hello configuration
  (COREV_PULP=0, COREV_CLUSTER=0, FPU=0, NUM_MHPMCOUNTERS=1,
  boot/mtvec=0, fetch_enable=1, no interrupts): prefetch FIFO
  (2 words) + aligner (compressed instructions cost no extra
  cycle; a 32-bit instruction at a 2-mod-4 target address costs
  one extra fetch cycle), ID decode/issue (`pc_valid` =
  `id_valid && is_decoding`, the RTL `dbg_pc_valid`), EX, and
  WB for loads only. ALU/mul-low/CSR results write the register
  file at the end of EX and forward EX->ID; mulh/mulhsu/mulhu
  take 5 EX cycles; div/rem take `clz(|divisor|)+3` EX cycles
  (31 for divisor 10, with the RTL divider's signed-dividend
  and divide-by-zero adjustments); a load-use or load-WAW
  consumer stalls one cycle in ID and then takes the WB
  forward; jalr never takes a forwarded rs1 and stalls until
  its producer has written the register file. Loads/stores
  present one OBI data request in EX; misaligned accesses take
  a second beat and stall ID for one cycle (a dependent
  consumer stalls one more). Taken branches redirect fetch
  from EX (target decodes +3, +1 for a misaligned 32-bit
  target, fallthrough flushed); jal/jalr redirect from ID
  (target decodes +2, +1 misaligned-32). CSR-status accesses,
  ecall, ebreak, fence/fence.i and wfi flush the pipeline
  (next decode +4); illegal instructions and mret flush with
  next decode +5. `SocTbCL` mirrors `what_soc.sv`: 128 KiB RAM
  at 0, debug ROM reads at `0x40000000` (writes ignored; no
  debug-mode entry in the model — the debug harness pauses
  between ticks instead), write-only UART at `0x10000000`,
  done register at `0x20000000`, unmapped reads return 0, both
  OBI buses grant in the request cycle and respond one cycle
  later, reset held 10 cycles (first instruction request in
  cycle 11, first `pc_valid` at pc 0 in cycle 13).
- ISA/CSR scope: RV32IMC (including misaligned load/store in
  hardware) plus a machine CSR subset — mstatus, misa
  (`0x40001104`), mie, mtvec, mscratch, mepc, mcause, mtval,
  mip, mcycle/minstret/mhpmcounter3 (+h), mcountinhibit,
  mhpmevent3, the unprivileged cycle/instret/hpmcounter3
  mirrors, and mvendorid/marchid/mimpid/mhartid (read 0).
  Everything else (including `time`, FPU/PULP/debug CSRs)
  traps illegal, as in the RTL decoder at this configuration.
  Exceptions (illegal, ebreak, ecall-from-M) go to mtvec with
  mepc/mcause/mtval and the mstatus MPIE/MIE/MPP shuffle;
  mret returns to mepc. With mtvec == 0 (the reset state) a
  trap is terminal (`trap` set, pipeline halted) instead of
  fetching the reset vector. Honest limits: M-mode only (no
  U-mode privilege drop, MPP reads back M), no interrupts or
  sleep (wfi is a pipeline flush, not a sleep), mtvec vectored
  mode is not implemented (base only), mhpmcounter3 counts
  nothing (mhpmevent3 is storage only), counter CSR reads are
  cycle-approximate at the EX boundary, and instruction-bus
  prefetch speculation does not match the RTL cycle-for-cycle
  (see Verification).
- `src/main.rs` — rustc batch harness: `build/sim.wasm` under
  wasirun (`make rustc-sim`), writing `build/design.kdb` +
  `build/dump.fst`, adopted automatically for hierarchy
  browsing, driver tracing and the waveform tab (try
  `TOP.cpu.reg_pc[31:0]`, `TOP.cpu.pc_valid`, and
  `TOP.tb.data_req`). Contains no debug code. `--trace`
  (native runs) prints one line per cycle in the RTL
  trace.csv column layout. The Compile/Simulate buttons
  default to the frontend path below, which needs no harness.
- `src/debug_main.rs` — debug harness: `make debug` builds
  `build/sim-debug.wasm` (plus `build/hello.elf` with DWARF
  and `build/firmware.hex`) for the Debug tab. It pauses the
  model between ticks at instruction boundaries (the pending
  cycle issues the ID-slot instruction; it has not executed,
  and `regs()` applies pending EX/WB writes, including a load
  still in EX/WB) and speaks the ring v2 protocol over
  `env.*` imports, exactly as the Verilator debug harness
  does — see the file header for the generic `DebugModel`
  contract and docs/debug-contract.md for the ring layout.
  Entry halt, 32 exact-PC breakpoints, step, step-over via
  the DM's temporary return breakpoint, register/memory pokes
  (a register poke cancels a pending EX/WB write to that
  register and retargets a boundary jalr; a code patch at the
  pause PC invalidates the ID slot and fetch queue and
  re-fetches, a patch into the prefetched range invalidates
  fetch), one word-aligned byte-lane-0 write watchpoint on
  the OBI data request, halt requests, `ebreak`/`c.ebreak`
  pause as a breakpoint and are skipped on resume/step (a
  c.ebreak skips one halfword), trap/done/timeout terminals,
  UART to stdout, and waveform snapshot on halt (FST segments
  closed at each snapshot pause, merged whole-run, 32 MiB
  cap, fresh segment on resume).
- `include/firmware/hello.c`, `start.S`, `link.ld` — identical
  to cv32e40p-hello's, built by the Makefile with
  `riscv-clang -march=rv32imc -Os -g` + `elf2hex` into
  `build/hello.elf` + `build/firmware.hex`. The debug session
  seeds `build/firmware.hex` from the ELF so RAM and DWARF
  symbols come from one build; the harness reads that file
  (`firmware.hex` at the preopen root also accepted). Note
  the Makefile `-Os` build is more optimized than
  cv32e40p-hello's prebuilt ELF: same output, fewer cycles
  (see Verification for the ground-truth numbers, which are
  for the prebuilt-ELF firmware image).
- `src/crg_main.rs` — constrained-random demo (`make crg`):
  declarative OP-IMM stimulus sampled with ratchet-verify's
  CRG adapter over ratchet-formal's `Randomizer` (hard
  legality: nonzero rd/rs1, rd != rs1, shift immediates are
  shamts, other immediates small signed; `dist` over funct3
  and imm, a soft constraint, `solve funct3 before imm`).
  Prints 32 encoded instructions with disassembly, re-checks
  every sample's legality in plain Rust, and reports funct3
  coverage and pin-drop stats. Fixed seed; optional
  seed/count arguments.
- `src/formal_main.rs` — formal discharge demo (`make
  formal`): three CV32E40P-shaped properties proved by
  negation (byte-lane `data_be` one-hot for every address,
  BV32 `(a + b) - b == a`, legal shift immediate ⇒ shamt <
  32) plus one SAT sanity query with a printed model.
  `unknown` is a failure, never a proof.
- `Makefile` — function simulation defaults to the Variant B
  frontend: Compile (`make compile`) runs `ratchet-frontend
  emit-tb-wasm src/model.rs build/model.wasm` (0 fallbacks,
  plus the `model.wasm.json` sidecar) and builds the firmware
  hex; Simulate (`make sim`, alias `make frontend`) runs
  `ratchet-run build/model.wasm build/firmware.hex
  build/dump.fst build/design.kdb` under the vendored JS host
  — no ratchet-expand, no rustc, same UART and summary as
  `make rustc-sim`, FST written for the waveform tab and KDB
  (host `emitKdb` after elaboration) for hierarchy browsing
  and driver tracing. Rebuilding `build/model.wasm` removes
  `build/design.kdb` so a stale KDB never pairs with a changed
  model (the next Simulate rewrites it). The rest of the
  Makefile is the rustc backend flow: `ratchet-expand`
  rewrites the CL derives, `rustc` builds the seeded ratchet
  crates and the model + harness. The debug link adds
  `--allow-undefined` so the `env.ring_*` / `env.bp_load` /
  `env.options_load` / `env.fst_snapshot` imports stay
  imports (their presence marks the artifact debug-capable;
  Simulate refuses it by name). `make crg` / `make formal`
  additionally build the ratchet-verify (`crg` feature) +
  ratchet-formal + ratchet-sv rlibs and the
  syn/quote/proc-macro2/unicode-ident chain they need, then
  run the demos with `wasirun`; those links add
  `--allow-undefined` so the single host import
  `env.smt_eval` stays an import.

## Solver: single-solver z3

CRG sampling and formal discharge run on exactly one solver,
z3, through the synchronous host import `env.smt_eval`
(docs/z3.md), which `wasirun` provides and Simulate does not.
There is no cvc5 in the browser: **no two-solver agreement is
claimed** from these demos, and the formal demo prints its
single-engine configuration. Non-z3/pair solver configurations
refuse by name in the vendored seed.

## Verification

Trace-compared against the RTL ground truth (the
cv32e40p-hello prebuilt-ELF firmware image run under the
WHAT Verilator engine, per-cycle trace): with that
`firmware.hex`, the model prints the exact UART output and
finishes in **6005 cycles including the 10 reset cycles**
(done first asserted in cycle 6004, DONE store request in
6003), `count_instr=4574` (dynamic instructions to and
including the DONE store; the final self-jump has decoded
but not completed), `count_cycle=5995` active cycles
(CPI 1.311), first `pc_valid` in cycle 13 at pc 0. The
`pc_valid` rows (4575, including the extra self-jump decode)
and the data-bus request rows (2041: cycle, we, be, addr,
wdata) are **identical** to the RTL trace, cycle for cycle.
Full rows are not identical: instruction-bus prefetch
speculation (req/addr/rvalid/rdata), `pc_if`, `pc_id` during
flush/stall cycles, and the held data-bus fields in
no-request cycles differ from the RTL — the model is
decode/data-bus cycle-faithful, not a transliteration of the
prefetch buffer or LSU operand paths. The frontend path
(`ratchet-frontend emit-tb-wasm`, 0 fallbacks, then the JS
host) reproduces the same output, 6005 cycles and counts,
and writes KDB/FST of the same sizes as the native rustc
harness. A hand-written assembly test covering
mulh/mulhsu/mulhu, signed div/rem, divide-by-zero and
overflow, misaligned word/half load/store with a dependent
consumer, jalr after an ALU and after a load producer,
ecall/illegal traps to an mtvec handler with mret return,
fence, and CSR readback passes on the model; the Makefile
`-Os` firmware build also runs to the same output in fewer
cycles. Debug harness, verified natively through the stub
host imports: entry halt at pc 0 / count 0, single steps
landing on successive boundaries (including the jal target),
breakpoint loop hits at `fib`, watchpoint on the ra stack
slot pausing at the next boundary, immediate waveform
snapshot while paused and at the terminal, `c.ebreak` at the
entry PC pausing and skipping on resume to a clean done,
and the done terminal at exactly 6005 cycles. Browser E2E
(Compile/Simulate/Debug in WHAT) is not yet verified.

## Notes

- Default Compile/Simulate (frontend) downloads only the
  frontend + riscv-clang assets (lazy, cached after) and
  emits in seconds. The first rustc-path build (`make
  rustc-sim`, Debug, `make crg`/`make formal`) downloads the
  rustc toolchain and compiles the dependency crates; expect
  minutes the first time. Repeat builds hit the OPFS rlib
  cache. The first Debug start builds only the debug model
  crate on top of those rlibs. The first `make crg` / `make
  formal` additionally compiles the formal/sv/verify chain
  (large rlibs; minutes), cached after. The syn chain +
  ratchet-derive are part of every build now (the ratchet
  crate calls ratchet-derive's elaboration core at runtime).
  The first solver use also downloads the z3 assets (lazy,
  cached after; docs/z3.md).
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
  that violate hard constraints have their pins dropped and
  z3 corner-fills the value, so the demo's `dist` shapes
  proposals into the legal space (see `src/crg_main.rs`).
  Legality of every sample is guaranteed and re-checked;
  distribution fidelity is best-effort.
- The ratchet driver check is not run in the browser
  (syntactic checks only); the driver stays native/CI.
- Testbench RAM is a 128-word firmware code array plus a
  sparse 128-word write overlay (a full 128 KB state array
  would trace as 32768 waveform signals); larger firmware or
  write footprints refuse by name. Memory pokes use the same
  code+overlay, so a debug session shares that footprint
  limit.
- A breakpoint at address 0 cannot be represented in the BP
  table (0 = empty slot, as on the Verilator backend); the
  entry halt covers the reset PC, and a later return to 0
  does not re-hit. The watchpoint likewise cannot arm
  address 0.
- Ring pause time is the tick count at the pause; the
  `fst_snapshot` time argument is picoseconds at the boundary
  sample (FST timestamps are cycles, 1 ns timescale). At a
  terminal state the final segment is merged and the
  whole-run FST is left in `wave.fst` / `build/dump.fst` for
  read-back.
- The debug harness drains and resets the testbench's
  64-byte UART buffer each tick, so long UART output is not
  truncated in debug sessions; the waveform's
  `tb.uart`/`uart_len` therefore differ from batch. Nothing
  else does.
