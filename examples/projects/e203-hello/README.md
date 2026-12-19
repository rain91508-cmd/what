# e203-hello — Nuclei E203 Hummingbird v2 in WHAT

A minimal system around the **Nuclei E203 Hummingbird v2** core
(https://github.com/riscv-mcu/e203_hbirdv2, Apache-2.0; the
vendored RTL in `src/` is the `e203_core` file set of upstream
commit `9f3e34f337f5d0a1236a285871ffa2032491617a`, plus
`rtl/e203/debug/sirv_debug_csr.v`), built and run entirely with
WHAT's Icarus flow, in the same shape as the picorv32-hello
demo: `make` in the shell builds the KDB, the simulator and the
firmware; **Simulate** runs it and the console shows

```
Hello from E203 Hummingbird v2! fib(12) = 144
```

and the **Debug** tab works against the same testbench (entry
halt, single-step, register read/write, source breakpoints, the
LSU write watchpoint, FST snapshot on halt).

## Layout

- `src/soc_tb.v` — the testbench / SoC: RAM, UART, done
  register, debug ROM array, ICB bus servers, the debug alias
  surface.
- `src/e203_dbg_wrap.v` — the wrapper instantiated as `cpu` in
  the testbench. It owns the register-file array (see "Debug
  wiring"), instantiates `e203_cpu_top` and the upstream debug
  CSR block, and ties off everything the demo does not use.
- `src/e203_exu_regfile.v` — the one **patched** vendored file
  (see below). The other vendored files are unmodified except
  that their `` `include "e203_defines.v" `` lines are stripped
  (see the Makefile note below).
- `include/firmware/hello.c` — the firmware (C, built by the
  shell's `tcc32`).
- `Makefile` — `all`/`compile`: `build/design.kdb`,
  `build/sim.vvp`, `build/firmware.hex`; `sim`: run under vvp.
  The vendor RTL's assertion blocks are SystemVerilog and
  must be compiled out; upstream's own Icarus flow does that
  with `-D DISABLE_SV_ASSERTION=1` and finds the configuration
  headers with `-I` (`vsim/bin/run.makefile`). Neither flag is
  available in WHAT's shell: the shipped ivlpp stage's getopt
  table has no `-D` or `-I` option at all (either one makes it
  print its usage text and fail the build), its include
  search has no usable directory inside the shell stage, and
  the `-F` flags file that would carry defines/includes is
  rejected by the shell's iverilog argument parser. So
  `src/what_defines.v`, always the first compilation unit,
  carries the whole preprocessor setup: it defines
  `DISABLE_SV_ASSERTION` itself and inlines the full contents
  of `config.v` and `e203_defines.v` (in that order). Icarus
  preprocesses the file list as one stream and the two
  headers are pure `` `define `` sets (no `` `undef ``
  anywhere in the tree), so defining them once at the head of
  the stream is equivalent to the per-file inclusion the
  vendor sources were written for — the preprocessed token
  stream is byte-for-byte the same code. The `` `include ``
  lines are stripped from the 43 vendored files that carried
  them (each replaced by a pointer comment); `config.v` and
  `e203_defines.v` themselves still ship in `src/`,
  unmodified, as the reference copies the inlined stream was
  generated from. `soc_tb.v` comes next on
  the command line on purpose: it carries the design's only
  `` `timescale ``, and Icarus applies it to the modules
  parsed after it — the vendor RTL's `#1` flop delays depend
  on that. `config.v` and `e203_defines.v` ship in `src/`
  (and in the manifest) but are not compilation units: they
  are include-only files (pure `` `define `` sets) that every
  RTL file pulls in with `` `include ``.

## The system

The core is configured by the upstream `config.v` as delivered:
RV32IMAC + Zicsr, 32 registers, ITCM 64 KiB at `0x8000_0000`,
DTCM at `0x9000_0000` (both present in the RTL but unused by
this demo — the program lives in flat RAM). Its five ICB buses
land in the testbench:

| Bus | Served by | Map |
|---|---|---|
| system memory | RAM server | RAM 128 KiB at `0x0000_0000`; done register write at `0x2000_0000`; resume-flag read at `0x2000_000c`; debug ROM windows (below) |
| PPI | UART server | UART TX at `0x1000_0000` (one char per write, low byte). The address is in the core's PPI window `0x1000_0000–0x1fff_ffff`, so the UART necessarily sits on this bus, not the system bus. |
| CLINT / PLIC / FIO | dummy responders | read-as-zero; the firmware uses neither interrupts nor the FIO bus |

Boot: `pc_rtvec` is tied to 0, so the core fetches at address
0, where `elf2hex`'s word-0 trampoline reaches the ELF entry
— the same arrangement as picorv32-hello. The shell's
`tcc32` links the firmware as a dynamic-style ELF with its
sections at `0x10000` and up (entry and `_start` at
`0x1136c`), which is fine for both the batch run and the
debug session (theirs is the same `elfToHex` image) as long
as the image fits the RAM and the entry stays inside the
trampoline's range. One layout is fatal, though: an entry
other than the address of the function that happens to sit
at address 0 in a *flat* image — observed with a native build
that had `fib` at 0 and the entry at 0x42, where the word-0
trampoline overwrote `fib`'s first instruction and calling
`fib` jumped back to `_start`, looping the greeting forever. The stack pointer starts at
`0x20000` (top of RAM): PicoRV32 gets that from its STACKADDR
parameter; E203 has no such parameter, so the wrapper
initialises `x2` in the register array it owns (below). The C
firmware therefore needs no assembly startup.

The done register ends the simulation when the firmware writes
it after printing. A watchdog (`+timeout_cycles`, default
200000, counting only cycles outside Debug Mode) stops a run
that never finishes; the hello program needs ~90k cycles.

Waveform: the sim writes `dump.fst` with depth-1 dumps of the
testbench and the wrapper (bus traffic, `cpuregs`, the debug
taps). A full-depth dump of the whole core would be ~270 MB
for this program, which is impractical in the browser, so
core-internal pipeline signals are not in the FST.

## Debug wiring

The WHAT Icarus debug contract (docs/debug-contract.md) wants
the core's Sdext-style debug state observable at the testbench
and the register file depositable at the fixed path
`soc_tb.cpu.cpuregs[0..31]`. E203 does not keep its debug CSRs
inside the core: `e203_cpu_top` exposes a commit/CSR interface
(`cmt_dpc`, `cmt_dcause`, `wr_dcsr_ena`, …) that the vendor SoC
connects to `sirv_debug_csr` in its debug module. The wrapper
therefore instantiates `sirv_debug_csr` itself and wires it to
the core exactly as the vendor debug module does; the
testbench's `dbg_*` aliases read the CSR block's outputs
(`dbg_dcsr_cause` is `dcsr[8:6]`, `dbg_count_instr` is the CSR
unit's `minstret`, `dbg_pc` is the core's `inspect_pc`,
`dbg_mem_instr` taps the BIU's IFU channel handshake).

Two E203 facts shape the halt wiring:

- The debug entry PC is **hardwired to `0x800`** in the core
  (SiFive convention), and exceptions taken in Debug Mode
  vector to `0x808`. The testbench serves the deposited debug
  ROM array at `0x800..0x8ff` while the core is in Debug Mode,
  and also at the contract address `0x4000_0000` (this core
  never fetches there; the debugger's ROM flows do not fault,
  so the `0x808` vector is never taken in a session).
- The core's `dcause` encoding differs from the contract's
  ring encoding for two causes: E203 numbers a halt request 5
  and a debug interrupt 3, where the contract wants 3 and 5
  respectively (step is 4 and ebreak 1 in both). The wrapper
  reconciles them by driving the two request inputs
  selectively: a host halt request pulses `dbg_irq_a` (cause
  3), and a reset-halt (halt already requested when reset is
  released) is latched onto `dbg_halt_r` (cause 5), matching
  the contract's reset-halt semantics.
- The testbench's `trap` indication cannot be the core's
  `commit_trap` output: that signal is the exception unit's
  `excpirq_taken_ena`, which pulses on debug entries and
  interrupt takes too, so the testbench's trap branch ended
  the simulation at the first debug entry, before the debug
  ROM ran (the session reported a trap with the entry
  breakpoint never hit). The wrapper's `trap_i` therefore
  takes only the exception leg (`excp_taken_ena`), masks
  it in Debug Mode, whose faults vector to `0x808` and are
  the ROM's affair, and registers it — the raw enable terms
  glitch combinationally during ordinary pipeline flow and
  the harness's trap watcher is delta-sensitive, so the
  unregistered signal reported a phantom trap mid-program
  while the core ran on correctly. Verified natively with the harness's own
  ROM image deposited and the halt request held from time 0:
  entry with cause 5 at `dpc = 0`, ROM fetch at `0x800`, park
  loop polling the resume flag, resume to the program, and a
  mid-run halt re-entering with cause 3.

### The register file patch

Upstream, the register file (`e203_exu_regfile`) is 32 discrete
reset-less flops deep inside the core
(`cpu.u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_regfile.rf_r`)
— neither at the contract's fixed path nor an array a VPI
module can deposit into. Since the contract path is fixed, the
demo carries the storage in the wrapper, following the
precedent of cva6-hello's patched `store_buffer.sv`:

- `e203_dbg_wrap` declares `reg [31:0] cpuregs [0:31]` — this
  is `soc_tb.cpu.cpuregs`, zero-initialised (with `x2 = 0x20000`,
  see above).
- The vendored `e203_exu_regfile.v` is patched in exactly one
  module: the flop array is removed, reads become continuous
  assigns from `soc_tb.cpu.cpuregs` (`x0` tied to 0), and the
  module's ports and read behaviour are unchanged.
- The wrapper taps the regfile instance's write port
  (`wbck_dest_wen/idx/dat`) hierarchically and writes `cpuregs`
  on the clock edge with the upstream flop semantics (write
  when `wen`, never to `x0`), so the array is cycle-identical
  to the upstream regfile.

No client or contract change is involved; the patch is confined
to this project's vendored copy.

## Synthesis and gate-level simulation

The project carries the same gate-level flow as picorv32-hello,
with the same target names and file conventions:

- `make synth-gates` runs Yosys (`synth-gates.ys`) on the
  synthesizable wrapper and writes `build/synth-gates.v`
  against the demo CMOS library in `include/synth-gates/`
  (the same `cmos_cells.lib` / `cmos_cells.v` picorv32-hello
  ships, copied verbatim).
- `make compile-gates` builds `build/gates.kdb` and
  `build/gates.vvp` from the netlist, the library models, and
  the gate testbench `include/gates/tb_e203_gates.v`.
- `make sim-gates` runs the same `build/firmware.hex` on the
  netlist. The console shows the identical line --
  `Hello from E203 Hummingbird v2! fib(12) = 144` -- followed
  by the same DONE message (89,812 cycles, as in the RTL run).

The E203 specifics, each forced by the vendor RTL:

- **The synthesis top is `src/e203_gate_top.v`, not
  `e203_dbg_wrap`.** The debug wrapper cannot cross a
  synthesis front end: the register file lives in it as an
  array the patched regfile reads through the absolute path
  `soc_tb.cpu.cpuregs`, and its trap/alias sources are
  downward hierarchical taps. So, exactly as
  `picorv32_gate_top` wraps the bare PicoRV32 core rather than
  its testbench logic, `e203_gate_top` wraps the bare
  `e203_cpu_top`, exposes the five ICB buses, ties the debug
  halt inputs off (the gate testbench is a batch smoke test;
  the core never enters Debug Mode), and still instantiates
  `sirv_debug_csr` wired as the wrapper wires it, because the
  core's dcsr/dpc/dscratch read path runs through it. One
  consequence: `trap` is tied to 0 in the gate top -- PicoRV32
  exports trap as a real core port, E203 does not, so the
  gate testbench's failure signal is the watchdog plus the
  missing DONE.
- **The register file has a synthesis variant**
  (`include/gates/e203_exu_regfile_gates.v`, read by
  `synth-gates.ys` instead of `src/e203_exu_regfile.v`): same
  module name and ports, storage local to the module, and the
  array cleared by `rst_n` with `x2 = 0x0002_0000` -- the
  stack-pointer initialisation the functional build's initial
  block performs, moved to reset because a netlist has no
  initial block to inherit (the role PicoRV32's STACKADDR
  parameter plays, which likewise takes effect at reset).
- **The clock gate is a pass-through.** `e203_clkgate` is a
  latch-based clock gate and the demo library has no latch
  cell. `synth-gates.ys` therefore reads the RTL with the
  vendor's own `-DFPGA_SOURCE` switch, under which the gate
  is a plain assign -- the same choice the vendor's FPGA flow
  makes. (The assertion/xchecker blocks are already compiled
  out by `DISABLE_SV_ASSERTION` from `what_defines.v`, under
  both flows.)
- **The ITCM/DTCM storage is a black box.** The 64 KiB +
  64 KiB SRAMs are `sirv_sim_ram`, a behavioural simulation
  model; `synth-gates.ys` marks it `blackbox` rather than
  expanding it into gates. The netlist instantiates it by
  name, and the gate compile links the vendor's own
  `src/sirv_sim_ram.v` as its model -- the same role
  `cmos_cells.v` plays for the standard cells. (The demo's
  program lives in the testbench RAM and never touches the
  TCMs, but they are instantiated in the core and must be
  present for the netlist to elaborate.)

Size and cost, measured natively (Yosys 0.72; the in-shell
tools are the same flow at browser speeds): 42,850 cells
including submodules, netlist 3.5 MB, synthesis ~9 s. The
gate-level simulation is a smoke test, not a performance
path: vvp evaluates the full netlist, which natively runs at
only a few hundred cycles per second, so the 90k-cycle hello
program takes minutes natively and considerably longer in
the browser. The gate testbench's waveform dump is
depth-limited to the testbench (the bus traffic) for the
same reason the functional dump is depth-limited: a
full-depth dump of the netlist passed 400 MB within the
first minutes of the run.

The Debug flow remains functional-simulation only -- the
same scope as picorv32-hello, whose gate testbench likewise
has no debug taps.

## Known limits

- Waveform FST contains testbench + wrapper signals only (see
  above).
- One hart, no interrupts: CLINT/PLIC are dummy responders and
  all IRQ inputs are tied off. The ITCM/DTCM are not used.
- The debug watchpoint is the contract's single LSU write
  watchpoint, observed on the testbench's merged bus monitor.
- Firmware is integer C only (the rv32 TCC backend has no
  float/long long); the program is small enough that the
  DM-reserved RAM block at `0x3000..0x301f` is never touched,
  and the stack grows down from `0x20000` without reaching it.
