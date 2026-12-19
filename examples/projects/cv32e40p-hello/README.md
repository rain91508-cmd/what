# CV32E40P WHAT demo

This is a self-contained WHAT project directory for the OpenHW CV32E40P core. The upstream RTL is copied under `src/core/` with its original copyright and Solderpad license (`src/core/LICENSE`). The project glue, firmware, and native debug test are SPDX MIT.

## Build

`make build/hello.elf build/firmware.hex` succeeds with the available `riscv64-unknown-elf-gcc` toolchain and produces a 32-bit little-endian ELF containing DWARF line/debug sections plus a 128 KiB word image. `make compile` / `make sim` use Icarus 12.

## Native Verilator debug test

`make native-debug` builds and runs `tests/cv32e40p_native_debug_tb.sv` with Verilator 5.020. The target uses the core's direct native Sdext debug interface through `soc_tb.dbg_vpi_halt_r`/`debug_req_i`; it does not add a debug-module shim or mirrored register array. The test programs the separate `soc_tb.rom` debug memory with native `csrrsi/csrrci dcsr` and `dret` instructions, then verifies:

- external halt entry and latched `DCSR.cause=3`;
- halt `DPC=0x00000000`;
- DRET leaving debug mode;
- single-step re-entry with `DCSR.cause=4`, `DPC=0x00000004`, and `DCSR.step=1`;
- the stepped architectural GPR result `x2=0x00020000` for the first `auipc sp,0x20` instruction;
- a second native DRET resume with `DCSR.step` cleared and the PC progressing in the firmware image.

The target includes `src/core/cv32e40p_sim_clock_gate.sv`, the simulation clock-gate implementation required by `cv32e40p_sleep_unit`; `what-project.json` declares both this RTL and the test asset. Known upstream Verilator diagnostics are made non-fatal with narrowly scoped `-Wno-fatal -Wno-BLKANDNBLK -Wno-UNOPTFLAT` flags. This is a native Verilator test only; it does **not** claim shared WHAT WASM/VPI parity.

Verified command and output in this project directory:

```text
$ make native-debug
verilator --binary --timing --top-module cv32e40p_native_debug_tb --Mdir build/verilator-native-debug -Isrc/core/include -Wno-fatal -Wno-BLKANDNBLK -Wno-UNOPTFLAT ...
CV32E40P_NATIVE_DEBUG_TRACE halt_pc=40000004 debug_rom_idx=1
CV32E40P_NATIVE_DEBUG_PASS halt=1 dret=2 step=1 halt_dpc=00000000 step_dpc=00000004 x2=00020000 step_cleared=1 pc_after_resume=0000007e
```

## WHAT integration

The top is `soc_tb`. Native CV32E40P Sdext status outputs are wired to `dbg_havereset`, `dbg_running`, and `dbg_halted`; live `dbg_dcsr_step`, `dbg_dcsr_ebreakm`, and `dbg_dcsr_ebreaku` aliases expose native DCSR controls. The testbench has the required `memory[0:32767]`, separate `rom[0:63]`, DM-reserved zeroing, UART, done, resume flag, watchdog, and contract `dbg_*` aliases. An isolated Verilator probe with a synthetic testbench and mocked SharedArrayBuffer transport exercised adapter pause, register-poke, and resume callbacks; it did not use this core or the WebAssembly host, so end-to-end CV32E40P/host parity remains unverified.

The actual integer GPR storage is `soc_tb.cpu.core_i.id_stage_i.register_file_i.cpuregs`; this is the writable flip-flop array used by the core, not an assign-only mirror.

## Other verification status

Firmware build, ELF/DWARF inspection, and the native Verilator debug target pass. A local Icarus 12 compile was attempted, but this upstream CV32E40P revision uses SystemVerilog typed-enum casts and `inside` expressions that Icarus 12 rejects in `cv32e40p_cs_registers.sv`, `cv32e40p_decoder.sv`, and `cv32e40p_hwloop_regs.sv`. `synth-gates.ys` is a reusable core-only CMOS-mapped flow using the bundled `include/synth-gates/cmos_cells.{v,lib}`, but Yosys is not installed in this environment; gate compile/sim remain explicitly blocked because no CV32E40P gate-level harness is bundled.

## Shared Make target names

Every demo exposes the same project entrypoints: `make all`, `make compile`, `make sim`, `make synth-gates`, `make compile-gates`, and `make sim-gates`. The first three cover the native RTL build and simulation; `synth-gates` writes `build/synth-gates.v`. Gate compilation and simulation are available when a gate-level testbench is bundled. Otherwise the standardized `compile-gates` and `sim-gates` targets report that the harness is unavailable and exit nonzero.

CV32E40P also provides `make native-debug` for its native Verilator Debug regression. Its `compile-gates` and `sim-gates` targets are intentionally present for a consistent command interface, but report that no CV32E40P gate-level testbench is bundled.

