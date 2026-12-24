# CV32E40P WHAT demo

This is a self-contained WHAT project for the OpenHW CV32E40P RV32 core. The upstream RTL under `src/core/` retains its original Solderpad license and copyright; project glue and firmware are MIT-style example code.

## Browser Verilator flow

Use the standard WHAT project actions or shell commands:

```text
make compile
make sim
```

`compile` runs the documented browser toolchain: Verilator `--cc` with FST tracing, browser `clang++` for the generated C++, and `what-kdb` from the Verilator JSON AST. `sim` copies the firmware image into the project root, runs `wasirun build/sim.wasm`, and stores the resulting `wave.fst` as `build/dump.fst`. The wrapper in `src/rtl/what_soc.sv` instantiates the actual CV32E40P core and implements the cycle-based WHAT contract (`clk`, active-high `rst`, `uart_valid`, `uart_data`, `done`) with 128 KiB RAM at address zero, UART at `0x10000000`, and completion at `0x20000000`.

The checked-in `include/firmware/hello.elf` is a valid RV32IMC little-endian ELF with DWARF debug sections. `make` uses the browser-provided `elf2hex` command, so the default flow does not invoke host gcc, objcopy, Icarus, or native Verilator. The browser `elf2hex` default is a 32-bit `$readmemh` word image; the browser recipe intentionally relies on that default. The C/startup/linker sources remain available for rebuilding the ELF with a RISC-V bare-metal toolchain.

Expected simulation output includes:

```text
Hello from CV32E40P! fib(10) = 55
WHAT_DONE cycles=<n>
```

The first browser compile downloads the pinned Verilator/Clang packages; subsequent unchanged-source compiles are cached/no-ops. This is cycle-based, 2-state simulation; timing delays and X-propagation are intentionally not part of this flow.

## Native Debug regression

`make native-debug` remains the existing native Verilator regression for CV32E40P's direct Sdext debug interface. It checks external halt, DRET, single-step, DCSR cause/DPC, and the stepped architectural register result. This target is deliberately separate from the browser wrapper and is not part of the default browser flow.

Browser Debug is supported: the wrapper drives `dbg_pc_valid` and `dbg_commit_ack` from the core's `id_valid && is_decoding` signals, so breakpoints resolve and hit in the browser Debug session. `web-client/tests/checkers/check_cv32e40p_debug.py` covers breakpoint set/hit, single-step, resume and restart.

## Other targets

`make synth-gates` maps the parameterized `cv32e40p_gate_top` through Yosys and the bundled CMOS library to `build/synth-gates.v`. `make compile-gates` creates `build/gates.kdb` and `build/gates.vvp`; `make sim-gates` runs the bus-driven firmware testbench with `+firmware=...`, prints UART writes, stops at `0x20000000`, and fails after 200000 cycles. Requires Yosys, Icarus Verilog, and the existing firmware image.
