# c910-hello — C910 (single-core), Makefile build, simulate + wave

T-Head OpenC910 (RV64, baseline config: PA40/VA39, I/D caches
64K, L2 1M/16-way), compiled from Verilog source in your browser.
No prebuilt simulator ships in this project. This is phase **C1**:
Simulate plus a depth-1 waveform. There is no Debug support and
no design KDB yet (see Limits).

## Run it

1. Press **Compile**. It runs the project `Makefile` with the
   standard shell commands: `verilator --cc --trace-fst
   --trace-depth 1` generates the model (~98 C++ TUs, ~165 MiB),
   one `clang++` invocation builds `build/sim.wasm` (the shell
   compiles it per-TU across a pool of up to 4 workers, with
   progress), `riscv-clang` compiles the firmware ELF from `hello.c`, `elf2hex` converts it, and a
   KDB generation is attempted and refused (below). First compile
   downloads the toolchain (~29 MB, cached by the browser
   afterwards). This is a large design: verilate alone measured
   ~165 s in the spike, and the C++ compile is desktop-class
   work — expect many minutes on a desktop, longer (tens of
   minutes) on a throttled or mobile CPU, with several GiB of
   worker memory. Recompiles with unchanged sources are `make`
   no-ops.
2. Press **Simulate** (`make sim`: `wasirun build/sim.wasm`).
   Expected console output:

   ```
   Hello from C910! fib(12) = 144
   WHAT_DONE cycles=2900 retires=78
   ```

   The core spends its first ~2,100 cycles on cache/L2
   invalidation before the first fetch; hello completes at
   cycle 2,900, seconds of wall time.
3. The waveform (`build/dump.fst`) opens after Simulate. It is
   **depth 1**: the 556 top-level `pad_*` / `biu_pad_*` /
   `core0_pad_retire*` port signals of `openC910` under the
   `TOP` scope (AXI bus,
   reset, retire PCs), both clock half-cycles. There are no
   internal core signals: on this flattened hierarchy
   `--trace-depth 2` is already full-depth (260,461 trace
   declarations, ~100 extra trace TUs) and does not build in a
   browser, so depth 1 at the top ports is the waveform C1 can
   afford. The top is `openC910` itself with the project harness
   (`harness/harness.cpp`), not a Tier A `soc` wrapper, precisely
   so depth 1 sees those ports.

The same commands work interactively in the shell tab. Paths
under `what-verilator/` (vendored Verilator runtime) are seeded
by the shell when a `verilator`/`clang++` command references
them; they are not project files. See `docs/verilator-backend.md`
in the WHAT repo.

## Memory map

RAM is 1 MiB at **0x0** and `pad_core0_rvba = 0`, both baked
into the harness; the RTL is unchanged. This is required, not a
preference: SYSMAP region 0 (PA < 16 MiB) is the cacheable
region, while 0x80000000 is device-flagged and instruction fetch
there faults into a trap loop. Firmware is linked at 0x0 with
its stack at 0xf0000. UART is a byte-store MMIO at 0x60000000
and the done register is at 0x60000008, decoded by the harness
on the AXI write channel.

## Single-core patch

`src/openC910.v` is the one patched source in this project: the
`x_ct_top_1` (core 1) `ct_top` instance is removed and its 61
outputs are tied to 0 (see the patch note at the top of the
file). Single-core is not define-selectable in this RTL — the
two cores are hardwired, and holding `pad_core1_rst_b` low does
not let Verilator prune core 1 — so the maintained extract
carries the stub. Every other `src/*.v` is the unmodified
extract (483 files). Core 0, L2, PLIC and BIU are untouched;
the harness also holds core 1 in reset. The stub boots
identically to dual-core on hello (same cycle counts in the
spike) and simulates ~1.64× faster native.

## Firmware

`include/firmware/hello.elf` is the **prebuilt** RV64 ELF
(entry 0x0), converted at compile time with
`elf2hex --base 0 --size 1048576 --64`. `hello.c` (+ `start.S`,
`link.ld`) is its source; rebuild with any riscv64 bare-metal
compiler, e.g.
`clang --target=riscv64-unknown-elf -march=rv64imac -mabi=lp64 -mcmodel=medany -O2 -g -nostdlib -fuse-ld=lld -T link.ld start.S hello.c -o hello.elf`,
and replace `include/firmware/hello.elf`. The shell `clang` has
no RISC-V target and `tcc64` cannot build the bare-metal
startup, which is why the ELF ships prebuilt while the simulator
does not.

## Limits

- **No Debug.** The C910 debug unit is the proprietary HAD over
  a JTAG TAP, not RISC-V Sdext, so there is no `dbg_*` contract
  to build against yet. The Makefile deliberately has no
  `debug` target and the Debug tab refuses this project by name
  (HAD debug is phase C3). Use Compile/Simulate and the waveform
  tab.
- **No KDB.** Compile attempts KDB generation
  (`verilator --json-only` + `what-kdb`), but the elaborated AST
  JSON is ~167 MiB (tree ~144 MiB + meta ~23 MiB), over the
  64 MiB KDB cap, so `what-kdb` refuses by name in the compile
  log. The attempt is non-fatal and recorded in
  `build/kdb-attempt.stamp` so recompiles do not re-emit the
  JSON; delete the stamp (or `make clean`) to retry. Simulate
  and the waveform are unaffected; only the hierarchy/source
  viewer is unavailable (phase C2).
- Cycle-based simulation only: no `#delay` timing, 2-state (no
  X/Z propagation), synthesizable subset. Editing RTL re-runs
  the full verilate + C++ compile; firmware-only edits rebuild
  only the firmware image.
- Simulation speed is ~1–3k cycles/s class: hello is seconds,
  but long firmware runs are minutes. The harness timeout is
  200,000 cycles (`wasirun build/sim.wasm <cycles>` in the shell
  to change it); a timeout prints `WHAT_TIMEOUT` and exits
  nonzero, leaving `wave.fst` in the project root.

## Provenance / license

RTL is the KDB-extracted OpenC910 source set used by the
2026-12-16 Verilator spike (483 files, baseline defines in
`c910.f`), with the single-core patch above. OpenC910 is
licensed under Apache-2.0; see LICENSE in this project and the
per-file headers.
