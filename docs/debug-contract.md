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

## Verilator backend (phase 4)

The Verilator backend debugs through the same DM, protocol causes
and Debug tab, but the design-side contract is wrapper ports
instead of testbench aliases, and the pause machinery is a debug
harness (`web-client/public/verilator/harness/harness_debug.cpp`)
compiled into a separate `build/sim-debug.wasm`. Batch Simulate
(`build/sim.wasm`, simulate harness) never contains debug code and
is cycle-identical with or without this section. The debug
artifact is detected from its imports: `env.ring_load/store/wait/
notify`, `env.bp_load`, `env.options_load` and `env.fst_snapshot`
are provided by the debug sim worker; `wasirun`/Simulate refuse a
module with those imports by name instead of trapping.

Scope in v1: CVA6 Tier A template (`what_tier_a_cva6.sv`, XLEN=64)
and Makefile projects following the convention below (the
cva6-hello example). The contract is written generically so a
Tier B wrapper can implement it; a wrapper without the ports
fails the debug build, and session start names the missing
contract rather than launching a session that silently does not
debug. RV32 Verilator debug (picorv32 Tier A) is not in v1;
picorv32 debugs via Icarus as above.

### Wrapper ports

In addition to `clk`/`rst`/`uart_valid`/`uart_data`/`done`:

```systemverilog
input  logic        dbg_debug_req,   // halt request to core
input  logic        dbg_mbox_we,     // ROM mailbox host write
input  logic [31:0] dbg_mbox_wdata,  //   (word in uncached ROM space,
output logic [31:0] dbg_mbox_rdata,  //    read/cleared by ROM code)
output logic        dbg_debug_mode,  // pause trigger
output logic [63:0] dbg_dpc,
output logic [31:0] dbg_dcsr,
output logic [63:0] dbg_pc,          // decode-stage PC (BP match)
output logic        dbg_pc_valid,    // decode valid this cycle
output logic [63:0] dbg_pc_commit,   // commit PC (attribution)
output logic [1:0]  dbg_commit_ack,  // commit ports acking (count)
output logic [63:0] dbg_mem_addr,    // watchpoint bus (LSU issue)
output logic        dbg_mem_valid,
output logic [7:0]  dbg_mem_wstrb,
output logic [63:0] dbg_mem_wdata,
input  logic [4:0]  dbg_reg_addr,    // regfile host access
output logic [63:0] dbg_reg_rdata,
input  logic        dbg_reg_we,
input  logic [63:0] dbg_reg_wdata,
input  logic [63:0] dbg_ram_addr,    // RAM/ROM host access, aligned
input  logic        dbg_ram_we,      //   64-bit word port, byte
input  logic [7:0]  dbg_ram_wstrb,   //   strobes; absolute
input  logic [63:0] dbg_ram_wdata,   //   (ramBase-based) addresses
output logic [63:0] dbg_ram_rdata
```

Widths are XLEN-concrete in the CVA6 template. The simulate
harness ties every `dbg_*` input to 0 when built with
`-DWHAT_DBG_PORTS` (the cva6-hello Makefile does; backend builds
against the cva6 template rely on `--x-initial fast` zero-init
until they define it too), so the ports are inert under Simulate.
Unlike the Icarus contract there is no register-file exception:
the wrapper assigns `dbg_reg_rdata` from the regfile array
hierarchically and writes it in an `always_ff` gated by
`dbg_reg_we` while frozen (one MULTIDRIVEN warning against the
core's own regfile write block; pokes only land while halted in
debug mode, when the core writes nothing). Hierarchical paths
into the core (debug_mode, dpc/dcsr, decode/commit PC,
`rvfi_lsu_ctrl`, regfile mem) are the template's problem and are
pinned to the CVA6 v5.3.0 low-memory sources in the example.

### Debug ROM and mailbox

HaltAddress `0x800`, mailbox word at `0x900` in uncached ROM
space (the ROM window `0x0..0x1000` is RAM-backed; AXI writes to
it land, which the mailbox clear and scratch saves need). On
debug entry the ROM saves `s0` to `dscratch0` and `0x918`,
`t0` to `0x908`, `t1` to `0x910`, then polls the mailbox:
CMD 1 sets `dcsr.step`, CMD 2 clears it; both set
`dcsr.ebreakm`, clear the mailbox, `fence` + `fence.i`, restore
`t0`/`t1`/`s0` from the save slots, and `dret`. Exception-in-
debug entry at `0x808` is an `ebreak` that re-enters debug mode.
Listing (hand-assembled RV64, in the template as packed words):

```
0800: jal x0, 0x820        # halt entry
0808: ebreak               # exception-in-debug entry
0820: csrw dscratch0, s0   # save scratch
0824: lui s0, 1
0828: addi s0, s0, -1792  # s0 = 0x900 mailbox
082c: sd t0, 8(s0)         # save t0 @0x908
0830: sd t1, 16(s0)        # save t1 @0x910
0834: csrr t0, dscratch0
0838: sd t0, 24(s0)        # save s0 @0x918 (host poke slot)
083c: lw t0, 0(s0)         # poll
0840: beq t0, zero, poll
0844: addi t1, zero, 1
0848: beq t0, t1, cmd1
084c: addi t1, zero, 2
0850: beq t0, t1, cmd2
0854: sd zero, 0(s0)       # unknown cmd: clear
0858: jal x0, poll
085c: csrr t0, dcsr        # cmd1
0860: ori t0, t0, 4        # step = 1
0864: jal x0, apply
0868: csrr t0, dcsr        # cmd2
086c: andi t0, t0, -5      # step = 0
0870: lui t1, 8            # apply: 0x8000
0874: or t0, t0, t1        # ebreakm = 1
0878: csrw dcsr, t0
087c: sd zero, 0(s0)       # clear mailbox before dret
0880: fence iorw, iorw
0884: fence.i
0888: ld t0, 8(s0)         # restore t0
088c: ld t1, 16(s0)        # restore t1
0890: ld s0, 24(s0)        # restore s0 (poke slot)
0894: dret
```

While halted, live `s0`/`t0` (and `t1` mid-command) hold ROM
scratch; the harness snapshot substitutes the save slots, and
poking `s0`/`t0`/`t1` writes the save slot the ROM restores
from. The harness waits for the ROM poll loop plus a drain bound
before publishing a pause: the save stores are still in the core
write buffer when the poll loop is first reached, and a snapshot
or save-slot poke taken then would read/be overwritten by stale
data.

### Pause semantics

- **Entry**: `dbg_debug_req` held through reset; the pause lands
  at `e_entry` (boot address = ELF entry by Tier A contract)
  with nothing executed, reported as halt cause with
  `dcsr.cause` 3. No breakpoint slot is consumed.
- **Breakpoints**: 32 PC-match slots against the decode-stage PC
  (`dbg_pc` gated by `dbg_pc_valid`), asserting `dbg_debug_req`
  on match. Decode match is exact — the decoder tags the matched
  instruction before it executes, so `dpc` is the breakpoint PC
  and nothing of it has run (commit-PC match skids one
  instruction, pipeline-state-dependent, and is not used).
  Wrong-path speculative decode can false-trigger: the harness
  verifies `dpc` against the target at halt entry and
  auto-resumes/rearms on mismatch without publishing a pause.
  Resuming suppresses a re-match at the resume PC until decode
  moves past it (the resumed instruction is re-fetched), so
  loops and recursion re-trigger on the next arrival.
- **Watchpoint**: one write watchpoint, exact address match with
  `dbg_mem_wstrb[0]` set (word-aligned byte-lane-0, as Icarus),
  sourced from the LSU-issue bus (`rvfi_lsu_ctrl` in the
  template: exact address/byte-enable/data, unlike AXI where the
  write buffer delays and coalesces). The pause lands after the
  store retires, `dpc` at the next instruction, hit address/data
  reported; preventing the store is not possible through these
  signals.
- **Halt request**: ring slot [41] is a sequence counter
  (host increments per request, never a level). While running
  an outstanding increment asserts `dbg_debug_req`; the pause
  is a genuine debug-mode entry, so step from it is an
  ordinary mailbox step. The harness baselines the counter at
  pause publish ([119] halt_consumed): a request raised before
  the publish is satisfied by that pause, and a request raised
  after it — including a Halt tapped right after Resume, while
  the harness is still exiting the pause — stays outstanding
  and lands. A Halt tapped during the initial build (no ring
  yet) is queued by the session and satisfied by the entry
  pause.
- **Step/resume**: mailbox CMD 1/2 with `dbg_debug_req`
  deasserted first (held asserted it would re-halt after
  `dret`). A step pause is reported as step-complete even if the
  landing PC has a breakpoint. `ebreak` in the program pauses as
  a breakpoint cause with no hit id (`dcsr.ebreakm` is set by the
  ROM on every resume; only M-mode ebreak is armed — firmware
  here is M-mode).
- **Terminal**: `done` reports cause done, cycle-budget expiry
  cause timeout, host abort cause aborted, all with control
  finished. A firmware trap is **not** detected (it vectors to
  `mtvec`, not debug mode); the run ends by timeout or halt
  request.
- **Pokes while paused**: register (save-slot for `s0`/`t0`/`t1`),
  memory write/read at access widths 1/2/4/8, CSR read of
  `dcsr`/`dpc`/`dscratch0` only. PC writes are refused
  (not-supported), never silently ignored. Host-port writes land
  on one clock edge while frozen, so sim time advances one cycle
  (a ROM poll iteration) per poke; the published pause time does
  not move. Memory readback is RAM-array truth: poking behind a
  cached dcache line may be invisible to later CPU loads until
  eviction (write-through dcache, no flush/invalidate sequence
  in v1), and a RAM read right after halt may miss stores still
  in the write buffer. Register pokes and the code path are
  unaffected.
- **Waveform snapshot on halt**: the debug build always traces
  FST. At a pause with the snapshot toggle on (step pauses
  excepted, as Icarus), or on an immediate-snapshot request
  while paused, the harness hands a complete whole-run FST to
  the host before publishing the pause. A flushed-but-open
  fstcpp file is not readable (reserved zero header, geometry/
  hierarchy trailer written only at close, VC block possibly
  still in the stream buffer), so the harness closes the trace
  at each snapshot pause, merges the closed segment's
  value-change blocks onto earlier segments', patches the header
  (start 0, end = last dumped time, VC block count), and starts
  the next segment with a fresh trace object on a new `wave.fst`
  (reopening the closed object asserts in the vendored runtime:
  its enum-type map survives close/open). Consequences: the
  snapshot bytes are the whole-run artifact; `wave.fst` in the
  preopen afterwards holds only the last segment. Snapshots
  stop past a 32 MiB merged cap (the done sequence does not
  advance) rather than truncating silently. Trace depth is the
  build's `--trace-depth` (99 in cva6-hello), so snapshot size
  and run slowdown follow the Simulate waveform settings.

### Ring v2

Verilator sessions use a wider ring (192 Int32 slots) beside the
Icarus ring v1, which is untouched. V1 slot meanings are kept in
the low half (control [0], cmd [1], time [2], pc [3], seq [4],
regs [7..38], cause [39], hit id [40], halt_req [41], bp
generation [46], watchpoint arm/hit [50..52], flags [53], count
[55], poke [57..62] with the same req/status codes); 64-bit
values add hi slots (pc [64], time [65], count [66], hit addr
[67]/[68], watchpoint arm/hit hi [69..71], dcsr [72], poke args
hi [73]/[74], readback hi [75], regs hi [80..111]). New slots:
resume_mode [76] (0 resume, 1 step; DM sets before control=1),
snapshot_req [77] / snapshot_done_seq [78], xlen [79] and RAM
base/size [112..115] (DM-published), entry [116]/[117]
(worker-published), poke size bytes [118], halt_consumed
sequence [119] (harness-published baseline of the [41] halt
counter; [41] != [119] means a halt is outstanding — unlike
v1, [41] here is a counter, not a level). The BP table SAB is
96 Int32: pc lo [0..31] (0 = empty), generation [32], pc hi
[33..64]. The options SAB is as Icarus: [0] snapshot enable,
[1] immediate-snapshot counter. Pause time is trace time units
(2 per cycle); the instruction count is commit-ack cycles
(approximate). Snapshot register values are exact 64-bit in the
ring; addresses in the UI stay JS numbers (< 2^53, stated).

### Build and launch

- Backend (Tier A) projects: Compile builds `sim.wasm` as today;
  the first Debug start builds `sim-debug.wasm` (same verilated
  model — the template always carries the dbg ports — with
  `harness_debug.cpp`, FST trace forced, and `--allow-undefined`
  so the `env.*` imports stay imports). Simulate-only users never
  pay for it; it is cached beside the simulate model.
- Makefile projects: Debug start runs `make debug`, which must
  produce `build/sim-debug.wasm` (plus `build/firmware64.hex`).
  A Makefile without a `debug` target is a named refusal, never a
  fall-through to Icarus. The seeded `what-verilator/` tree
  carries `harness/harness_debug.cpp` beside `harness.cpp`; the
  cva6-hello Makefile is the worked example (same verilated
  model, `harness_debug.cpp` swapped in, debug link adds
  `-Wl,--allow-undefined`; the model TU list is only known after
  verilate, so each sim is one serial `clang++` invocation and
  the first Debug start pays a full C++ recompile).
- Restart/stop terminate the sim worker; restart is a fresh
  instantiate with breakpoints/watchpoint persisted per project,
  as Icarus. UART output goes to the Simulate message tab.
