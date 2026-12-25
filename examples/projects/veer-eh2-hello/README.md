# VeeR EH2 WHAT demo

This project packages the Apache-2.0 VeeR EH2 RTL and generated configuration used by the bundled WHAT KDB. Upstream notices are retained in `VEER-LICENSE` and the RTL; the selected core revision is `32bdfe24c0194a5b625a70624144e4c6dec5f682`.

## Build and run

`make firmware` builds `build/firmware.elf` and the 32-bit little-endian `build/firmware.hex` from `include/firmware/hello.S`; the ELF includes debug information. `make debug-firmware` reproducibly builds `include/firmware/debug-test.hex` from `include/firmware/debug-test.S` for the Debug regression. `make compile` builds the `soc_tb` testbench with the ordered source list from upstream `design/flist`. `make sim` runs the image when the RTL compiles successfully. Firmware uses the WHAT UART at `0x10000000` and completion register at `0x20000000`.

The default `make compile` and `make sim` entrypoints are the browser Verilator flow described below. Native host Icarus regression is available explicitly as `make native-compile` and `make native-sim`; these use the ordered post-import source list and are separate from the browser targets. `synth-gates.ys` describes the core-level CMOS mapping flow used by `make synth-gates`.

The AXI instruction-memory responder returns both 32-bit words of VeeR's 64-bit fetch line, so multi-instruction firmware is served correctly.

The demo AXI read responder assumes the bundled IFU and LSU keep `RREADY` asserted; it is not a general-purpose backpressure-capable memory model.
## Debug integration and validation

`make native-debug` drives DMI transactions through VeeR's actual JTAG TAP. It activates the Debug Module, asserts native `dmcontrol.haltreq`, verifies native `dbg_halted` with `dec_tlu_mpc_halted_only=0`, writes `DCSR.step` through the abstract-command registers, then resumes with `dmcontrol.resumereq`. The regression checks halt cause 3/DPC `0x8` with x5=2, then single-step cause 4/DPC `0xc` with x5 unchanged and x6 incremented once. Normal resume leaves x5 unchanged and advances x6 again. It also smoke-tests the external `dbg_vpi_halt_r`/`resume_flag` MPC halt/resume path.

The testbench exposes `dbg_gpr_path` for the live per-register flop array; `x0` remains constant zero. A separate Verilator VPI probe used the real VeeR core with a mocked shared-memory transport: all 31 GPR handles resolved, halt cause 2 stopped at DPC `0x0`, the adapter wrote/read back `x1=0x55667788`, and resume reached a second halt at DPC `0x8` with `x5` advancing from `0` to `2`. This verifies the shared adapter against VeeR; the browser/WebAssembly host path remains unverified. EH2 has no `dscratch0`; the documented compatibility alias is zero, not fabricated storage.

The WHAT memory map is address-zero 128 KiB RAM, separate 64-word debug ROM, DM-reserved words, UART `0x10000000`, done `0x20000000`, and resume flag `0x2000000c`. The GPR path template is `soc_tb.cpu.veer.dec.arf[0].arf.gpr[%d].gprff.genblock.dff.dffs.dout`.

## CMOS synthesis and gate-level simulation

`make synth-gates` runs the reusable Yosys script and writes `build/synth-gates.v`, a CMOS-mapped `eh2_veer_wrapper` netlist. `make compile-gates` builds the gate testbench's KDB and Icarus executable. `make sim-gates` runs the included hello firmware against the mapped core with a simple 64-bit AXI memory model; UART writes go to the console and a write to `0x20000000` ends the test. The flow uses the bundled example CMOS cells and the project's prebuilt `include/firmware/hello.elf` converted to a word image.

The default `make compile` and `make sim` entrypoints intentionally select the browser Verilator build and simulation. For host-native Icarus RTL regression, use `make native-compile` and `make native-sim`; those targets retain the explicit source ordering and are separate from the browser targets. `make native-debug` remains the VeeR native Verilator Debug regression. `make verilator-lint`, `make firmware`, and `make debug-firmware` remain VeeR-specific targets.


## Browser Verilator flow
The browser path is a real cycle-based Verilator build of the VeeR EH2 core, not a host simulator or a substitute CPU. It uses the `soc` contract in `what_verilator_veer.sv`, the existing AXI memory/UART/done model, Verilator `--cc --trace-fst`, `clang++`, `what-kdb`, and `wasirun`:

```sh
make browser-compile
make browser-sim
```

VeeR browser tracing is restricted to the top-level interface to keep WebAssembly trace initialization manageable. The FST includes clock, reset, UART, and completion signals, but not the internal core hierarchy.
WHAT's shell seeds `what-verilator/` (runtime, harness, FST support, and compression shim) on first reference. `browser-compile` produces `build/design.kdb`, `build/sim.wasm`, and the browser RAM image; `browser-sim` emits UART text and registers `build/dump.fst`. The checked-in `include/firmware/hello.elf` is a valid RV32IMC ELF with DWARF information, because the browser shell cannot use the host RISC-V compiler to rebuild firmware. Rebuild it with `riscv64-unknown-elf-gcc` and replace that file when changing the image.

The browser top keeps VeeR's native Debug RTL in the design. Browser Debug uses VeeR's four hardware PC-match triggers through DMI CSR writes (`tselect`/`tdata1`/`tdata2`), maps the trigger cause to the breakpoint cause, and steps over a hit once before re-arming; `web-client/tests/checkers/check_veer_debug.py` covers breakpoint set/hit, single-step, resume and restart. `make native-debug` remains the native Verilator Debug regression.

## Temporary VeeR EH2 CMOS-mapping candidate

This archive is a temporary candidate snapshot; the original archive remains unchanged. The candidate synthesis input is `synth/veer-eh2-converted-core.v`, an sv2v v0.0.13 conversion of the exact 32-bit EH2 wrapper configuration. It uses the actual `eh2_veer_wrapper` top and excludes only the unrelated trailing `axi_slv` support module that references `soc_tb` outside that hierarchy. The source edits required for conversion and Yosys 0.66 are recorded in `tools/veer-eh2-conversion.patch`. The added bank transformation is experimental, recorded in `tools/veer-eh2-ram-partition.patch`, and intentionally leaves the original undriven `eh2_ram` ROP undriven; the RAM behavior used by gate simulation remains behavioral and is not CMOS-mapped.

Before synthesis, run `tools/check-veer-synth-inputs.sh`. It verifies SHA-256 hashes for every conversion source, the source list, patch, converted snapshot, and CMOS library. To regenerate the snapshot with the same principles as the Ibex/CV fixtures, install or provide `sv2v v0.0.13`, then run `SV2V=/path/to/sv2v tools/regenerate-veer-eh2-converted.sh` and refresh `tools/source-hashes` with `sha256sum` over the listed inputs. The reproducible conversion uses `-D RV_TARGET=default -D RV_BUILD_AXI4 -D RV_OPEN_SOURCE -D RV_XLEN=32 -D RV_XLENW=32 -D VERILATOR`; it applies only the documented `pt.pt.DCCM_ADDR_OFF` correction and fixed-configuration CLZ/CTZ/CPOP loop bounds.

`make synth-gates` runs the standard WHAT sequence: `hierarchy -check`, `synth -top eh2_veer_wrapper -noabc`, `dfflibmap`, final `abc -liberty`, `check -assert`, and `stat`. The bundled gate testbench preserves the existing active-low reset edge (`repeat (10) @(posedge clk); rst_l <= 1'b1`). Full Yosys CMOS mapping has not been claimed successful for this candidate; the converted core's hierarchy and Icarus compile passed, while the long synthesis/mapping run remains incomplete and must be validated in WHAT.


### 512x284 RAM width partition

The candidate now layers `tools/veer-eh2-ram-width-partition.patch` after the existing depth-bank patch. It replaces only `ram_be_512x284` with 71 reusable `eh2_ram_be_width_bank` instances, each 512 deep by 4 bits wide. Every lane retains the generated sequential equations `(D & WEM) | (~WEM & ram_core[ADR])`, write-to-`1'sbx`, read enable, and `ROP = ME`; the unused test/timing pins remain on the wrapper interface. This is a width-only partition: all lanes share the exact 9-bit address and no bank-select arithmetic is introduced, preserving unknown-address behavior more closely than a decoded bank mux.

`tools/test-veer-eh2-ram-width.sh` compares the original monolithic model with the partitioned model in Icarus using randomized full-width writes/reads, cross-lane WEM patterns, boundary addresses, X WEM, X address, and hold cycles. The test is a behavioral 4-state equivalence smoke test; it does not prove technology-cell mapping or synthesis QoR.

## RAM-blackboxed CMOS candidate

`synth-gates.ys` blackboxes the `ram_*` and `eh2_ram*` module definitions before selecting the VeeR hierarchy and performing CMOS synthesis. This covers generated parameterized RAM variants and partition helpers without reducing any depth or width. The gate netlist consequently contains RAM-family blackbox instances rather than expanding their arrays into gates.

`tools/generate-veer-ram-models.js` deterministically extracts complete original behavioral module bodies into `synth/veer-eh2-ram-models.v`. Gate-level Icarus targets compile that file beside the Yosys netlist and CMOS cells, preserving functional read/write/byte-enable behavior while non-RAM logic remains mapped. `make check-veer-ram-models` compares a fresh extraction byte-for-byte, and the model plus generator are Makefile prerequisites. This is a functional Icarus RAM model, not a technology SRAM timing/power model; host-local checks are archive-mechanics validation, not WHAT tests.


The reproducible helper runs with WHAT-compatible JavaScript (`js`). Yosys receives module-name selections (`blackbox ram_*` and `blackbox eh2_ram*`), which blackbox the RAM definitions themselves, including selected parameterized variants; cell-type selectors are intentionally not used.
