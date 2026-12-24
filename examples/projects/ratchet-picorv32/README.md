# ratchet-picorv32

PicoRV32 converted to [ratchet](https://github.com/rain91508-cmd/ratchet)
CL components, running the same `hello.c` firmware as the
`picorv32-hello` RTL demo:

```
Hello from PicoRV32! fib(12) = 144
```

## What is in here

- `src/main.rs` — the model. `Picorv32CL` is a cycle-faithful
  transliteration of `picorv32.v` at the picorv32-hello
  configuration (ENABLE_MUL=1, ENABLE_DIV=1 with the slow PCPI
  mul/div units, COMPRESSED_ISA=0, CATCH_MISALIGN/ILLINSN=1,
  counters64, dualport regs, TWO_STAGE_SHIFT=1, STACKADDR=0x20000,
  no IRQ, no debug shim). Every RTL register is a field of
  `CpuState`; the `#[once]` action computes the next state exactly
  as the RTL always blocks do. `SocTbCL` mirrors `soc_tb.v`: 128 KB
  RAM at 0, write-only UART at `0x10000000`, done register at
  `0x20000000`, reset held 10 cycles, 200000-cycle watchdog, trap
  watcher. The debug ROM / `dbg_*` wiring is omitted (the ratchet
  backend has no Debug support).
- `include/firmware/hello.c` — identical to picorv32-hello's,
  built by the Makefile with `riscv-clang` + `elf2hex` (dense layout at 0; tcc32 lays it out sparsely) into
  `build/firmware.hex`, which the model loads at startup.
- `Makefile` — ratchet backend flow: `ratchet-expand` rewrites the
  CL derives, `rustc` builds the seeded ratchet crates and the
  model as `build/sim.wasm`, `make sim` runs it with `wasirun`.
  The model writes `build/design.kdb` + `build/dump.fst`, adopted
  automatically for hierarchy browsing and the waveform tab
  (try `TOP.cpu.reg_pc[31:0]` and `TOP.cpu.cpu_state[7:0]`).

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

## Notes

- First build downloads the rustc toolchain (lazy, cached after)
  and compiles eight crates; expect minutes the first time.
  Repeat builds hit the OPFS rlib cache.
- The ratchet driver check is not run in the browser (syntactic
  checks only); the driver stays native/CI.
- No Debug support for the ratchet backend — Compile, Simulate
  and the waveform tab only.
- Testbench RAM is a 128-word firmware code array plus a sparse
  128-word write overlay (a full 128 KB state array would trace
  as 32768 waveform signals); larger firmware or write footprints
  refuse by name.
