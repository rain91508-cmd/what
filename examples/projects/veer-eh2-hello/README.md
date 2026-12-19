# VeeR EH2 WHAT demo

This project packages the Apache-2.0 VeeR EH2 RTL and generated configuration used by the bundled WHAT KDB. Upstream notices are retained in `VEER-LICENSE` and the RTL; the selected core revision is `32bdfe24c0194a5b625a70624144e4c6dec5f682`.

## Build and run

`make firmware` builds `build/firmware.elf` and the 32-bit little-endian `build/firmware.hex` from `include/firmware/hello.S`; the ELF includes debug information. `make debug-firmware` reproducibly builds `include/firmware/debug-test.hex` from `include/firmware/debug-test.S` for the Debug regression. `make compile` builds the `soc_tb` testbench with the ordered source list from upstream `design/flist`. `make sim` runs the image when the RTL compiles successfully. Firmware uses the WHAT UART at `0x10000000` and completion register at `0x20000000`.

The firmware target is self-contained with `riscv64-unknown-elf-gcc` and `objcopy`. Firmware build and Verilator core/full-testbench lint checks pass. `make native-debug` also passes with Verilator 5.020; see the Debug section. Icarus 12.0 stops with parser/type errors in `design/lib/mem_lib.sv` and `design/lib/ahb_to_axi4.sv`, followed by an Icarus segmentation fault, so Icarus `make compile`/`make sim` remain unavailable. `synth-gates.ys` is a reusable core-level CMOS mapping flow, but Yosys is not installed here.

The AXI instruction-memory responder returns both 32-bit words of VeeR's 64-bit fetch line, so multi-instruction firmware is served correctly.

## Debug integration and validation

`make native-debug` drives DMI transactions through VeeR's actual JTAG TAP. It activates the Debug Module, asserts native `dmcontrol.haltreq`, verifies native `dbg_halted` with `dec_tlu_mpc_halted_only=0`, writes `DCSR.step` through the abstract-command registers, then resumes with `dmcontrol.resumereq`. The regression checks halt cause 3/DPC `0x8` with x5=2, then single-step cause 4/DPC `0xc` with x5 unchanged and x6 incremented once. Normal resume leaves x5 unchanged and advances x6 again. It also smoke-tests the external `dbg_vpi_halt_r`/`resume_flag` MPC halt/resume path.

The testbench exposes `dbg_gpr_path` for the live per-register flop array; `x0` remains constant zero. A separate Verilator VPI probe used the real VeeR core with a mocked shared-memory transport: all 31 GPR handles resolved, halt cause 2 stopped at DPC `0x0`, the adapter wrote/read back `x1=0x55667788`, and resume reached a second halt at DPC `0x8` with `x5` advancing from `0` to `2`. This verifies the shared adapter against VeeR; the browser/WebAssembly host path remains unverified. EH2 has no `dscratch0`; the documented compatibility alias is zero, not fabricated storage.

The WHAT memory map is address-zero 128 KiB RAM, separate 64-word debug ROM, DM-reserved words, UART `0x10000000`, done `0x20000000`, and resume flag `0x2000000c`. The GPR path template is `soc_tb.cpu.veer.dec.arf[0].arf.gpr[%d].gprff.genblock.dff.dffs.dout`.

## Shared Make target names

Every demo exposes the same project entrypoints: `make all`, `make compile`, `make sim`, `make synth-gates`, `make compile-gates`, and `make sim-gates`. The first three cover the native RTL build and simulation; `synth-gates` writes `build/synth-gates.v`. Gate compilation and simulation are available when a gate-level testbench is bundled. Otherwise the standardized `compile-gates` and `sim-gates` targets report that the harness is unavailable and exit nonzero.

VeeR EH2 also provides `make native-debug` for its native Verilator Debug regression. Its `compile-gates` and `sim-gates` targets are intentionally present for a consistent command interface, but report that no VeeR gate-level testbench is bundled. `make verilator-lint`, `make firmware`, and `make debug-firmware` remain VeeR-specific targets.

