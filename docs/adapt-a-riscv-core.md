# Adapting a RISC-V core for the WHAT debugger

The WHAT debugger is generic: it does not know PicoRV32 or any
other core. A design is debuggable if it implements the
[debug contract](debug-contract.md); detection is from the
compiled artifacts at session start, and a design that misses
pieces fails with a message naming the missing handles rather
than silently not debugging. This guide is the practical path
to that contract. The reference implementation is the
`picorv32-hello` example project
(`examples/projects/picorv32-hello.zip`): the Sdext debug-mode
shim in `src/picorv32.v`, a debug-ready testbench in
`src/soc_tb.v`. The same testbench serves Simulate and Debug;
without the debug side module the wiring is inert, and batch
Simulate never loads debug code.

## Limits, up front

Know these before you start; they are properties of the
current contract, not configuration:

- The top module must be named `soc_tb`. The signals the
  debugger observes are alias wires at that level
  (`soc_tb.dbg_*`, below) — your core instance name and
  internal signal names are otherwise your choice, with one
  exception: the register file must be `soc_tb.cpu.cpuregs[0..31]`,
  so the core instance must be named `cpu` and its register
  file array `cpuregs`.
- Fixed memory map: program RAM 128 KiB at address 0, debug
  ROM at `0x40000000` (a separate `rom[0:63]` array),
  DM-reserved RAM `0x3000..0x301f` (firmware must not use it),
  UART write at `0x10000000`, done register at `0x20000000`,
  `resume_flag` readable at MMIO `0x2000000c`.
- 32 hardware breakpoint slots (PC-match), at most 32 enabled;
  one watchpoint, write-only, word-aligned byte-lane-0 writes
  only.
- PC writes are refused, never silently ignored; CSR writes
  return `cmderr=2`. Snapshot values that read X are reported
  as 0 (no validity bits).
- Firmware ELF: 32-bit little-endian RISC-V. DWARF gives
  source-level debugging, `.symtab` function symbols only give
  function-level, neither gives address-only; the session
  states which it detected.
- Licensing: the shipped simulator binaries (`vvp` and the
  `dbg_vpi.wasm` side module) are GPL-2.0; the web client and
  debug-host modules are MIT.

## 1. Core: basic Sdext debug-mode shim

Your core needs basic RISC-V debug mode (Sdext). A core that
already has it mostly needs the alias wiring below plus the
testbench; a core without debug mode needs the shim — halt
entry, ROM redirect, step, and ebreak are the four behaviors
everything hangs on:

- `dbg_halt_req` input: entry deferred to an instruction
  boundary, the in-flight instruction completes exactly once,
  `dpc` = next PC. A level held through reset is reset-halt,
  cause 5.
- On entry, fetch redirects to the debug ROM at `0x40000000`
  and parks in its poll loop; `dret` resumes at `dpc`.
- `dcsr.step` re-enters with cause 4 after exactly one
  instruction.
- `ebreak` with `ebreakm=1` enters with cause 1, `dpc` at the
  ebreak.
- Faults in Debug Mode record `cmderr=3`, return to the ROM
  poll, never trap.

### Alias wires: what the debugger observes

Declare these wires in your testbench top module `soc_tb` and
assign each from your core instance. Only the left-hand names
are exact; the instance name (`dut` here) and the internal
signal names on the right are yours to adapt:

```verilog
// WHAT debugger alias surface (soc_tb top level)
wire        dbg_debug_mode;    // high in Debug Mode; every pause is an entry
wire [2:0]  dbg_dcsr_cause;    // 1 ebreak, 3 halt, 4 step, 5 reset-halt
wire [31:0] dbg_dpc;           // resume PC at entry
wire [31:0] dbg_dcsr;          // full dcsr (CSR probe)
wire [31:0] dbg_dscratch0;     // dscratch0 (CSR probe)
wire [31:0] dbg_pc;            // current PC (breakpoint PC-match)
wire [63:0] dbg_count_instr;   // retired-instruction counter (low 32 reported)
wire [31:0] dbg_mem_addr;      // memory bus (watchpoint)
wire        dbg_mem_valid;
wire [3:0]  dbg_mem_wstrb;
wire [31:0] dbg_mem_wdata;
wire        dbg_mem_instr;     // fetch transaction (exact BP pause; optional)

assign dbg_debug_mode  = dut.debug_mode;
assign dbg_dcsr_cause  = dut.dcsr_cause;
assign dbg_dpc         = dut.dpc;
assign dbg_dcsr        = dut.dcsr;
assign dbg_dscratch0   = dut.dscratch0;
assign dbg_pc          = dut.pc;
assign dbg_count_instr = dut.count_instr;
assign dbg_mem_addr    = dut.mem_addr;
assign dbg_mem_valid   = dut.mem_valid;
assign dbg_mem_wstrb   = dut.mem_wstrb;
assign dbg_mem_wdata   = dut.mem_wdata;
assign dbg_mem_instr   = dut.mem_instr;
```

### The register-file exception

One thing is not alias-driven: the register file must be
reachable as `soc_tb.cpu.cpuregs[0..31]`. Name your core
instance `cpu` (so in practice the assigns above usually read
`cpu.<internal>`), and keep the register file in an array
named `cpuregs` with 32 entries. This is deliberate, not an
oversight: pause snapshots read the register file and register
pokes deposit into it, and a VPI deposit on an
`assign`-driven alias wire cannot write the core register
file — the deposit would land on the wire, not in the core.
Writing registers through debug-ROM code instead does not
work either: the 64-word ROM has no room for a 32-entry jump
table, `s0` is saved/restored via `dscratch0` so an `x8` poke
would be clobbered at exit, and a poke is applied while the
simulation is frozen in the pause callback whereas ROM
execution would require unfreezing it. Everything else is
alias-driven; only `cpu.cpuregs` is fixed.

Designs from before the alias surface keep working: when an
alias is absent the debugger falls back to the old
`soc_tb.cpu.*` paths (`dbg_debug_mode`, `dbg_dcsr_cause`,
`dbg_dpc`, `dbg_dcsr`, `dbg_dscratch0`, `reg_pc`,
`count_instr`, `mem_addr`/`mem_valid`/`mem_wstrb`/`mem_wdata`).
New designs should provide the aliases; if neither exists, the
session-start message names the missing `soc_tb.dbg_*`
handles.

## 2. Testbench

The testbench top module is `soc_tb`, with:

- `soc_tb.clk`, `soc_tb.resetn`, `soc_tb.trap` — clock, reset,
  trap indication.
- `soc_tb.dbg_vpi_halt_r` — a `reg`, initialised 0, driven
  only by the debug module (force), OR'd into the core's
  `dbg_halt_req` input; testbench logic must not drive it.
- `soc_tb.resume_flag` — a `reg`, initialised 0, driven only
  by the debug module, readable by the core at MMIO
  `0x2000000c` where the ROM park loop polls it.
- `soc_tb.rom[0:63]` — a separate 64-word array served at
  `0x40000000..0x400000ff`; the debug module deposits the ROM
  image at simulation start (`+dbg_romdep` plusarg, passed by
  the client). Keep it separate from program RAM so a ROM
  patch can never corrupt the program.
- `soc_tb.memory[...]` — 128 KiB RAM at 0, loaded with
  `$readmemh` from `+firmware=<path>` (the client passes
  `build/firmware.hex`).
- DM-reserved RAM words zeroed after the firmware load:
  `0x3008` CMD (step command), `0x3010` BP flag, `0x3014`
  PEND. An uninitialized CMD would be misread by the debug ROM
  as a step command. The whole `0x3000..0x301f` block is
  DM-reserved; firmware must not use it.
- MMIO the firmware may use: UART write `0x10000000`, done
  write `0x20000000` (ends the simulation).
- Watchdog `+timeout_cycles=<n>` plusarg (default 200000)
  counting only cycles outside Debug Mode, so a paused session
  does not burn it while a hung program still times out.
- Reset to 0 (the client places a `jal` trampoline to the ELF
  entry at word 0) or directly to the ELF entry; stack top is
  your choice (the demo uses `STACKADDR=0x20000`).

## 3. Firmware ELF

- 32-bit little-endian RISC-V, `e_entry` 4-aligned inside RAM,
  loadable segments fit the 128 KiB RAM image.
- The ELF is the firmware source: the client derives the RAM
  image from its loadable segments, so firmware and symbols
  cannot come from different builds.
- DWARF = source-level, `.symtab` only = function-level,
  neither = address-only; the session states which it
  detected. Source paths in DWARF are matched to project files
  by path suffix/basename.
- Entry is a breakpoint at `e_entry` (it uses one of the 32
  slots unless an enabled user breakpoint at `e_entry` covers
  it), released after the first resume/step. Without a usable
  ELF — or with all 32 slots holding enabled non-entry
  breakpoints — entry falls back to reset-halt.

## 4. Using the debugger

Compile the project first (Compile button), then start Debug
and pick the design `.vvp` and firmware ELF (defaults come
from the project's compile outputs). The session pauses at
entry (`e_entry`, or reset-halt). From there: Run/Halt/Resume,
Step (one instruction), Step Over (temporary return-address
breakpoint — refused honestly, displacing nothing, when all
32 slots hold distinct enabled breakpoints), up to 32 enabled
breakpoints (define freely; a 33rd enable is refused naming
the limit), one write watchpoint, register and memory
inspection/editing, disassembly (tracks the PC by default),
and a call stack. The debug tab shows source and disassembly
side by side with Registers / Call Stack / Breakpoints /
Memory / Watchpoint tabs below; dividers are adjustable.
UART output goes to the Simulate message tab. The
waveform-snapshot-on-halt checkbox is checked by default:
each pause snapshots the waveform up to the halt
(single-steps briefly coalesced), the toggle is live, and
enabling it while paused
snapshots the current pause immediately.

## 5. Verify the adaptation

1. **Batch inert.** Run Simulate first: the program runs to
   completion unchanged and no debug code is fetched — proves
   the testbench wiring is inert without the side module.
2. **Entry.** Start Debug: the session pauses at `e_entry`
   (or at the reset vector via reset-halt without a usable
   ELF), with registers and PC shown.
3. **Step +1.** Step repeatedly: the PC advances exactly one
   instruction per step and the retired-instruction counter
   increases by exactly 1 each time.
4. **Breakpoint.** Set a source breakpoint, Resume: the pause
   lands on that line. Step from the breakpoint moves exactly
   one instruction, and the breakpoint re-hits on the next
   pass through the line.
5. **32 breakpoints** (optional but cheap): enable breakpoints
   on 32 distinct lines and confirm all 32 are accepted, a
   33rd enable is refused naming the limit, and step-over with
   all 32 slots taken is refused without displacing any.
6. **UART watchpoint.** Set the watchpoint on the UART address
   `0x10000000`: the session pauses on the first write to it.
7. **Halt/resume identical.** Halt mid-run, then Resume to
   completion: program output is identical to the batch run
   in step 1.
8. **Register poke.** While paused, change a register value,
   read it back to confirm the deposit landed, then Resume
   and confirm the program behaves as the new value dictates
   (this is the check that `cpu.cpuregs` is wired correctly —
   it is the one path that cannot go through an alias).

If session start fails, the message names the missing
`soc_tb.dbg_*` handles; compare against the alias block in
section 1 and the exact contract in
[debug-contract.md](debug-contract.md).
