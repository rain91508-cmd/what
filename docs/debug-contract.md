# WHAT debug contract

The WHAT debugger is generic: it does not know or care which
project a design came from. A compiled design (`.vvp`) is
debuggable if it implements the contract below, and an ELF is
debuggable to the extent of what it contains (DWARF line info →
source-level, function symbols only → function-level, neither →
address-only). Both are detected from the artifacts at session
start; nothing is declared in project metadata. A design that
does not implement the contract fails at session start with a
message naming the missing handles — never a session that
silently does not debug.

The reference implementation is the `picorv32-hello` example
project: `src/picorv32.v` carries the Sdext debug-mode shim and
`src/soc_tb.v` is a debug-ready testbench. The same testbench is
simulated by Simulate and by Debug; without the debug side
module the wiring below is inert.

## How a session runs

- One simulator: the main-module `vvp`. Batch Simulate never
  loads debug code.
- A debug session fetches `dbg_vpi.wasm` (the VPI side module)
  and loads it with `vvp -m /dbg_vpi.wasm`. The module observes
  the core through the handles below and stalls the simulation
  worker at each pause; the host debug module (DM) and symbol
  layer run in a second worker and talk to it over a
  SharedArrayBuffer ring.
- The ELF is the firmware source: the client derives the RAM
  image from the ELF's loadable segments and writes it into the
  simulation filesystem as `build/firmware.hex`, so the firmware
  in RAM and the symbols can never come from different builds.
  Word 0 of the image is a `jal` trampoline to the ELF entry
  point, so a core resetting to 0 reaches `e_entry` wherever the
  linker placed it.
- Entry is a breakpoint at the ELF `e_entry`, released after the
  first resume/step; without a usable ELF (or when all four
  breakpoint slots are taken by enabled user breakpoints) entry
  falls back to reset-halt. If the entry breakpoint is never hit
  within a bounded wait, the session halts the design and
  reports a probable design/ELF mismatch.

## Core requirements (the shim)

The CPU instance must be named `cpu` inside a top module named
`soc_tb` (the module looks handles up by these exact names), and
must implement basic RISC-V debug mode (Sdext):

- `soc_tb.cpu.dbg_debug_mode` — high while in Debug Mode. The
  pause trigger: every pause (halt, breakpoint, step, ebreak,
  reset-halt) is a debug-mode entry.
- `soc_tb.cpu.dbg_dcsr_cause` — `dcsr.cause` at entry
  (1 ebreak, 3 halt request, 4 step complete, 5 reset halt).
- `soc_tb.cpu.dbg_dpc` — resume PC at entry.
- `soc_tb.cpu.dbg_dcsr` — full `dcsr` (CSR probe).
- `soc_tb.cpu.reg_pc` — current PC (breakpoint PC-match).
- `soc_tb.cpu.count_instr` — retired-instruction counter.
- `soc_tb.cpu.cpuregs[0..31]` — register file (pause snapshot
  and register pokes).
- `soc_tb.cpu.mem_addr`, `mem_valid`, `mem_wstrb`, `mem_wdata`
  — memory bus (watchpoint).
- `soc_tb.cpu.dbg_halt_req` input — halt request, driven by the
  testbench (below). Entry is deferred to an instruction
  boundary; the in-flight instruction completes exactly once and
  `dpc` is the next PC. A level held through reset enters Debug
  Mode with cause 5 (reset-halt).
- Debug ROM execution: on entry the core fetches from
  `0x40000000` (see testbench), parks in the ROM poll loop, and
  `dret` resumes at `dpc`. `dcsr.step` re-enters with cause 4
  after exactly one instruction; `ebreak` with `ebreakm=1`
  enters with cause 1 and `dpc` at the ebreak. Faults in Debug
  Mode record `cmderr=3` and return to the ROM poll, never trap.

## Testbench requirements

- `soc_tb.clk`, `soc_tb.resetn`, `soc_tb.trap` — clock, reset,
  trap indication.
- `soc_tb.dbg_vpi_halt_r` — a `reg`, initialised 0, driven only
  by the debug module (force), OR'd into the core's
  `dbg_halt_req` input. Testbench logic must not drive it.
- `soc_tb.resume_flag` — a `reg`, initialised 0, driven only by
  the debug module; readable by the core at MMIO `0x2000000c`
  (the ROM park loop polls it). The module sets it to resume and
  clears it on debug-mode exit.
- `soc_tb.rom[0:63]` — a separate 64-word array served at
  `0x40000000..0x400000ff`. The module deposits the debug ROM
  image into it at simulation start (`+dbg_romdep`); the client
  passes that plusarg. Keep it separate from program RAM so a
  ROM patch can never corrupt the program.
- `soc_tb.memory[...]` — program RAM, 128 KiB at address 0 in
  the current contract, loaded with `$readmemh` from
  `+firmware=<path>` (the client passes
  `+firmware=build/firmware.hex`). Memory pokes and the SBA
  address range assume this size.
- DM-reserved RAM words, zeroed after the firmware load:
  `0x3008` CMD (step command), `0x3010` BP flag, `0x3014` PEND.
  An uninitialized CMD would be misread by the debug ROM as a
  step command. (The `0x3000..0x301f` block is DM-reserved;
  firmware must not use it.)
- MMIO the firmware may use: UART write at `0x10000000`, done
  register write at `0x20000000` (ends the simulation).
- Simulation finish timeout: `+timeout_cycles=<n>` plusarg
  (default 200000), counting only cycles outside Debug Mode, so
  a paused session does not burn the watchdog while a hung
  program still times out. The client passes a generous finite
  value for debug sessions.
- Reset: `PROGADDR_RESET` 0 with the entry trampoline at word 0
  (above), or reset directly to the ELF entry. Stack top is the
  design's choice (the demo uses `STACKADDR=0x20000`).

## Plusargs

- `+dbg_romdep` — exact token; deposit the debug ROM image into
  `soc_tb.rom` at simulation start.
- `+timeout_cycles=<n>` — testbench watchdog limit in non-debug
  cycles.
- `+firmware=<path>` — firmware hex image for `$readmemh`.

## ELF requirements

- 32-bit little-endian RISC-V ELF; `e_entry` 4-aligned inside
  the design RAM. Loadable segments must fit the RAM image.
- DWARF (`.debug_line` etc.) for source-level debugging;
  `.symtab` function symbols for function-level; neither is
  address-only. The session states which mode it detected.
- Source paths in DWARF are matched to project files by path
  suffix/basename; a leading `/work/` is stripped.

## Limits (current)

- Four hardware breakpoint slots (PC-match), max four enabled.
- One watchpoint address.
- PC writes are refused, never silently ignored; CSR writes
  return `cmderr=2`.
- The handle names above are exact: renaming the top module,
  the CPU instance, or any listed signal breaks detection, and
  the session start message names what is missing.
