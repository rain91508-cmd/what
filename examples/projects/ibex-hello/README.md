# Ibex WHAT demo

This project packages the pinned Ibex RTL, required lowRISC primitives, the firmware system wrapper, and WHAT Debug aliases. The testbench's instruction and data buses return requests with a one-cycle response, and the firmware is linked at `0x80`, Ibex's reset PC when `boot_addr_i` is zero.

## Build and run

Use the Verilator targets for this pinned RTL revision:

```sh
make build/firmware.hex
make verilator-lint
make verilator-sim
make native-debug
```

The smoke firmware prints `Hello from Ibex!` and signals completion. The native Debug test checks halt entry (cause 3, DPC `0x80`), one DCSR-step instruction (cause 4, DPC `0x84`, x5 becomes 17), and normal DRET resume (x5 becomes 18). It reads the live FF register-file storage at `soc_tb.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q`; x0 is hard-wired to zero.

## Debug scope

The Verilator test drives Ibex's native debug request and ROM directly. It validates core-native halt, single-step, PC/DPC, GPR, and resume behavior, but does **not** run the WHAT WASM/VPI host control path. An isolated Verilator probe with a synthetic testbench and mocked SharedArrayBuffer transport exercised the shared adapter's pause, register-poke, and resume callbacks; it did not use Ibex or the WebAssembly host. End-to-end Ibex/host debugger parity remains unverified.

Icarus 12.0 still rejects upstream `inside` expressions and assertion syntax in this pinned RTL. Yosys gate synthesis is provided by `synth-gates.ys`; it was not available in the validation environment.

## Shared Make target names

Every demo exposes the same project entrypoints: `make all`, `make compile`, `make sim`, `make synth-gates`, `make compile-gates`, and `make sim-gates`. The first three cover the native RTL build and simulation; `synth-gates` writes `build/synth-gates.v`. Gate compilation and simulation are available when a gate-level testbench is bundled. Otherwise the standardized `compile-gates` and `sim-gates` targets report that the harness is unavailable and exit nonzero.

Ibex provides `make native-debug` as the canonical name for its native Verilator Debug regression; `make verilator-debug-test` remains as a compatibility alias. Its `compile-gates` and `sim-gates` targets report that no Ibex gate-level testbench is bundled. This pinned RTL revision is not supported by Icarus 12; use the project-specific `make verilator-sim` for the Verilator simulation flow.

