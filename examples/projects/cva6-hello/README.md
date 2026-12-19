# cva6-hello — CVA6 (low-memory config), Makefile build

OpenHW Group CVA6, RV64IMAC (low-memory configuration derived from
cv64a6_imafdc_sv39: FPU/CVXIF off, I/D caches 4K, BTB off, BHT 32),
compiled from SystemVerilog source in your browser. No prebuilt
simulator ships in this project.

## Run it
1. Press **Compile**. It runs the project `Makefile` with the
   standard shell commands: `verilator --cc` + `clang++` build the
   simulator, `verilator --json-only` + `what-kdb` generate the
   design KDB, `riscv-clang` compiles the firmware ELF from `hello.c`, `elf2hex` converts it. First compile
   downloads the toolchain (~29 MB, cached by the browser
   afterwards) and takes several minutes on a desktop; the C++
   compile is a single serial `clang++` invocation. Recompiles with
   unchanged sources are `make` no-ops.
2. Press **Simulate** (`make sim`: `wasirun build/sim.wasm`).
   Expected console output: `Hello from CVA6! fib(12) = 144`
3. The design KDB (hierarchy/source viewer) is generated during
   Compile; the waveform (depth 1, `build/dump.fst`) opens after
   Simulate.
4. Press **Debug** to debug the firmware source-level: entry
   halt at `_start`, breakpoints in `fib`, single-step, register
   and memory poke, one write watchpoint, waveform snapshot on
   halt. The first Debug start runs `make debug`, a second serial
   `clang++` build of `build/sim-debug.wasm` (same verilated
   model, debug harness), so it takes minutes like Compile;
   later starts reuse the artifact.

The same commands work interactively in the shell tab. Paths under
`what-verilator/` (vendored Verilator runtime, harness, Tier A SoC
template with RAM/UART/done) are seeded by the shell when a
`verilator`/`clang++` command references them; they are not project
files. See `docs/verilator-backend.md` in the WHAT repo.

## Limits
Cycle-based simulation only: no `#delay` timing, 2-state (no X/Z
propagation), synthesizable subset. Editing RTL re-runs the full
verilate + C++ compile (and the debug variant on next Debug
start); firmware-only edits rebuild only the firmware image.
Memory pokes in Debug are RAM-array truth: a poke behind a
cached dcache line may not be seen by later CPU loads until
eviction. A firmware trap is not reported as a debug pause (it
vectors to `mtvec`); the session ends by timeout or halt.

## Firmware
`include/firmware/hello.c` (+ `start.S`, `link.ld`) compiles
in-browser with the shell `riscv-clang` command (firmware-only
RISC-V clang, lazy-loaded on first use, cached thereafter) to
`build/hello.elf` with `-g` DWARF, converted with
`elf2hex --base 0x80000000 --size 1048576 --64`. Edit `hello.c`
and `make` rebuilds only the ELF + hex. RAM at 0x80000000, UART
at 0x10000000, done register at 0x20000000. No RISC-V
libc/compiler-rt: startup and linker script are the project's.

## Provenance / license
RTL from openhwgroup/cva6 v5.3.0 (2ef1c1b), low-memory config
package `cv64a6_low_config_pkg.sv` adapted for this demo.
CVA6 is licensed under the Solderpad Hardware License 0.51 and
Apache-2.0; see LICENSE, LICENSE.Berkeley, LICENSE.SiFive in this
project and the per-file headers.
