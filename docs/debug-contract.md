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

To adapt your own core, follow
[adapt-a-riscv-core.md](adapt-a-riscv-core.md); this document is
the exact contract that guide implements.

## How a session runs

- One simulator: the main-module `vvp`. Batch Simulate never
  loads debug code.
- A debug session fetches `dbg_vpi.wasm` (the VPI side module)
  and loads it with `vvp -m /dbg_vpi.wasm`. The module observes
  the core through the handles below and stalls the simulation
  worker at each pause; the host debug module (DM) and symbol
  layer run in a second worker and talk to it over a
  SharedArrayBuffer ring. The 32-entry breakpoint table travels
  over its own dedicated SharedArrayBuffer.
- The ELF is the firmware source: the client derives the RAM
  image from the ELF's loadable segments and writes it into the
  simulation filesystem as `build/firmware.hex`, so the firmware
  in RAM and the symbols can never come from different builds.
  Word 0 of the image is a `jal` trampoline to the ELF entry
  point, so a core resetting to 0 reaches `e_entry` wherever the
  linker placed it.
- Entry is a breakpoint at the ELF `e_entry`, released after the
  first resume/step; without a usable ELF (or when all 32
  breakpoint slots are taken by enabled user breakpoints, none
  of them at `e_entry`) entry falls back to reset-halt. If the
  entry breakpoint is never hit within a bounded wait, the
  session halts the design and reports a probable design/ELF
  mismatch.

## Core requirements (the shim)

The top module must be named `soc_tb`, and the core must
implement basic RISC-V debug mode (Sdext). The signals the
debug module observes are explicit alias wires at the testbench
top level, `soc_tb.dbg_*`, which you assign from your core
instance. The core instance name and its internal signal names
are your choice — only the alias names are exact:

- `soc_tb.dbg_debug_mode` (1 bit) — high while in Debug Mode.
  The pause trigger: every pause (halt, breakpoint, step,
  ebreak, reset-halt) is a debug-mode entry.
- `soc_tb.dbg_dcsr_cause[2:0]` — `dcsr.cause` at entry
  (1 ebreak, 3 halt request, 4 step complete, 5 reset halt).
- `soc_tb.dbg_dpc[31:0]` — resume PC at entry.
- `soc_tb.dbg_dcsr[31:0]` — full `dcsr` (CSR probe).
- `soc_tb.dbg_dscratch0[31:0]` — `dscratch0` (CSR probe).
- `soc_tb.dbg_pc[31:0]` — current PC (breakpoint PC-match).
- `soc_tb.dbg_count_instr[63:0]` — retired-instruction counter;
  the low 32 bits are reported.
- `soc_tb.dbg_mem_addr[31:0]`, `soc_tb.dbg_mem_valid`,
  `soc_tb.dbg_mem_wstrb[3:0]`, `soc_tb.dbg_mem_wdata[31:0]` —
  memory bus (watchpoint; see Limits for its exact semantics).
- `soc_tb.dbg_mem_instr` — high during an instruction-fetch
  transaction (optional but recommended: breakpoint hits are
  deposited at fetch so the pause lands exactly on the BP
  instruction before it executes; without it the PC-match
  backstop can pause one instruction late on sequential code).

For example, with a core instance named `dut`:

```verilog
wire        dbg_debug_mode;
wire [2:0]  dbg_dcsr_cause;
wire [31:0] dbg_dpc, dbg_dcsr, dbg_dscratch0, dbg_pc;
wire [63:0] dbg_count_instr;
wire [31:0] dbg_mem_addr, dbg_mem_wdata;
wire        dbg_mem_valid;
wire [3:0]  dbg_mem_wstrb;
wire        dbg_mem_instr;

assign dbg_debug_mode  = dut.<debug-mode signal>;
assign dbg_dcsr_cause  = dut.<dcsr.cause>;
assign dbg_dpc         = dut.<dpc>;
assign dbg_dcsr        = dut.<dcsr>;
assign dbg_dscratch0   = dut.<dscratch0>;
assign dbg_pc          = dut.<current PC>;
assign dbg_count_instr = dut.<retired-instruction counter>;
assign dbg_mem_addr    = dut.<memory address>;
assign dbg_mem_valid   = dut.<memory valid>;
assign dbg_mem_wstrb   = dut.<memory write strobes>;
assign dbg_mem_wdata   = dut.<memory write data>;
assign dbg_mem_instr   = dut.<instruction-fetch indication>;
```

### The one exception: the register file

The register file is **not** alias-driven. It must be reachable
as `soc_tb.cpu.cpuregs[0..31]`: the core instance must be named
`cpu` and must contain a `cpuregs` array of 32 entries. This is
the single place where the instance name and an internal name
are still fixed, and it is deliberate: pause snapshots read the
register file and register pokes deposit into it, and a VPI
deposit on an `assign`-driven alias wire cannot write the core
register file — the deposit would land on the wire, not in the
core. Writing registers through debug-ROM code instead was
rejected: the 64-word ROM has no room for a 32-entry jump
table, `s0` is saved/restored via `dscratch0` so an `x8` poke
would be clobbered at exit, and a poke is applied while the
simulation is frozen in the pause callback whereas ROM
execution would require unfreezing it. So: name the instance
`cpu`, keep the register file in `cpuregs[0..31]`, and alias
everything else.

Snapshot reads have no validity bits: a register (or other
snapshot value) that reads X is reported as 0.

### Backward compatibility

Designs from before the alias surface keep working: when a
`soc_tb.dbg_*` alias is absent, the module falls back to the
old `soc_tb.cpu.*` path for that signal (`dbg_debug_mode`,
`dbg_dcsr_cause`, `dbg_dpc`, `dbg_dcsr`, `dbg_dscratch0`,
`reg_pc` for `dbg_pc`, `count_instr` for `dbg_count_instr`,
and `mem_addr`/`mem_valid`/`mem_wstrb`/`mem_wdata`). New
designs should provide the aliases. If neither the alias nor
the fallback exists, the session-start message names the
missing `soc_tb.dbg_*` handles.

### Debug-mode behavior

- `dbg_halt_req` input on the core — halt request, driven by
  the testbench (below). Entry is deferred to an instruction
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

## Breakpoints and watchpoint

- 32 hardware breakpoint slots (PC-match against
  `soc_tb.dbg_pc`, hit ids 0..31). Breakpoints can be defined
  freely, but at most 32 can be enabled; enabling a 33rd is
  refused with a message naming the limit.
- The entry breakpoint uses one slot, unless an enabled user
  breakpoint at `e_entry` already covers it. With 32 enabled
  non-entry breakpoints there is no slot for entry, and entry
  falls back to reset-halt (above).
- Step-over places a temporary breakpoint at the return
  address and needs a free slot for it. When all 32 slots hold
  distinct enabled breakpoints, step-over is refused honestly —
  no user breakpoint is displaced to make room.
- One watchpoint: write-only, word-aligned byte-lane-0 writes
  only (a write whose address is word-aligned with
  `dbg_mem_wstrb[0]` set). Reads, unaligned writes, and writes
  to other byte lanes do not trigger it.

## Debug tab defaults

- Waveform snapshot on halt is **checked by default**: each
  pause snapshots the waveform up to the halt (single-steps
  briefly coalesced). The toggle is live —
  enabling it while paused snapshots the current pause
  immediately, no restart needed.
- Disassembly tracks the PC by default at every session start
  and Restart; go-to detaches it (a "not following PC"
  indicator shows) until reattached.
- UART output appears in the Simulate message tab, not in the
  debug tab; the message tabs never auto-switch.
- Layout: source and disassembly side by side, with bottom
  tabs Registers / Call Stack / Breakpoints / Memory /
  Watchpoint; the dividers are adjustable (drag, double-click
  resets) and proportions persist per project.

## Limits (current)

- 32 hardware breakpoint slots (PC-match), max 32 enabled; one
  watchpoint (write-only, word-aligned byte-lane-0).
- PC writes are refused, never silently ignored; CSR writes
  return `cmderr=2`.
- Fixed addresses: RAM 128 KiB at 0, debug ROM
  `0x40000000` (`rom[0:63]`), DM-reserved RAM
  `0x3000..0x301f`, UART `0x10000000`, done `0x20000000`,
  `resume_flag` MMIO `0x2000000c`.
- The alias names above are exact, as are `soc_tb` itself and
  `soc_tb.cpu.cpuregs[0..31]`; the core instance name and
  internal names are otherwise your choice. A missing alias
  (with no legacy `soc_tb.cpu.*` fallback) is named in the
  session-start message.
- Licensing split is unchanged: the shipped simulator binaries
  (`vvp` and the `dbg_vpi.wasm` side module) are GPL-2.0; the
  web client and the debug-host modules are MIT. See
  `wasm-build/GPL-2.0-NOTICE.txt`.
