# Ibex WHAT demo

This project packages the pinned Ibex RTL, required lowRISC primitives, a cycle-based WHAT browser wrapper, the firmware system wrapper, and the existing native Debug regression.

## Browser Verilator flow

The default flow is the same shell-toolchain pattern as `cva6-hello`:

```sh
make compile
make sim
```

`compile` runs Verilator `--cc` and `--json-only`, creates `build/design.kdb` with `what-kdb`, and compiles the generated model plus the WHAT runtime/harness to `build/sim.wasm` with `clang++`. `sim` seeds `firmware.hex`, runs it with `wasirun`, and moves the generated FST to `dump.fst`. The wrapper uses the real `ibex_top`, a one-cycle request/response RAM, UART at `0x10000000`, and done at `0x20000000`; it has no delay controls or host-only subprocesses.

A prebuilt `include/firmware/hello.elf` is included because the browser's shell assembler cannot reliably build this bare-metal startup. It is an ELF32 RV32I executable with DWARF debug sections and entry point `0x80`. Rebuild it with a RISC-V GCC toolchain if desired.

## Native regression and Debug scope

The old native commands remain available:

```sh
make verilator-lint
make verilator-sim
make native-debug
```

`native-debug` checks Ibex's native halt, single-step, DPC, GPR, and DRET resume behavior. Browser Debug is also supported: the wrapper reports `pc_if` and `if_stage_i.if_instr_valid` so breakpoints match the PC saved on debug entry. `web-client/tests/checkers/check_ibex_debug.py` covers breakpoint set/hit, single-step, resume and restart.

## Gate-level flow
`make synth-gates` maps the parameterized `ibex_gate_top` through Yosys and the bundled CMOS cell library to `build/synth-gates.v`. `make compile-gates` creates `build/gates.kdb` and `build/gates.vvp`; `make sim-gates` runs the bus-driven firmware testbench with `+firmware=...`, prints UART writes, stops at `0x20000000`, and fails after 200000 cycles. Requires Yosys, Icarus Verilog, and the existing firmware image.
