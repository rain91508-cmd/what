# PicoRV32 WHAT demo

This project packages the PicoRV32 RTL, a small firmware image, a system testbench, and a gate-level testbench for the bundled CMOS-mapped flow.

## Shared Make targets

Every demo exposes `make all`, `make compile`, `make sim`, `make synth-gates`, `make compile-gates`, and `make sim-gates`. For PicoRV32, all six targets are supported: `synth-gates` creates `build/synth-gates.v`; `compile-gates` compiles the gate-level testbench; and `sim-gates` runs it. The separate native Debug regression target used by some of the other core demos is not bundled here.

The additional native RTL targets are `make compile` and `make sim`. The project uses `tcc32`, `elf2hex`, and Icarus Verilog for its firmware and simulation flow.
