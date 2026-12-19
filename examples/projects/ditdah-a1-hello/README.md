# ditdah-a1-hello — ditdah-a1 (CHI configuration + DMI debug), Makefile build

ditdah-a1 is a 2-hart RV64 RISC-V core cluster with a CHI
(AMBA 5 CHI Issue E) coherent fabric. This project carries the
reduced CHI test configuration with the Debug Module enabled
(the `linux-chi-dmi-test` config: the reduced `linux-chi-test2`
config plus `enableDmi`, `debugBase` 0x10000) and its console
firmware, built in your browser from the shipped sources
(the firmware sources are under `include/firmware/`). No prebuilt simulator ships in this project.

## Run it
1. Press **Compile**. It runs the project `Makefile` with the
   standard shell commands: `verilator --cc` + `clang++` build the
   simulator, `verilator --json-only` + `what-kdb` generate the
   design KDB, `riscv-clang` compiles the firmware from the
   shipped sources, and `elf2hex` converts the ELF to the RAM
   image. First
   compile downloads the toolchain (~29 MB, cached by the browser
   afterwards); the shell compiles the generated C++ per
   translation unit across a worker pool. See the depth-99 note
   under Limits for the current build status. Recompiles with
   unchanged sources are `make` no-ops.
2. Press **Simulate** (`make sim`: `wasirun build/sim.wasm`).
   Expected console output (either order — the harts race):
   ```
   [hart 1] hart 1 online
   [hart 0] hart 0 online
   ```
   The WHAT console shows the raw character stream
   (`hart 1 online` / `hart 0 online`); the `[hart N]` prefix is
   the per-hart slot attribution the native testbench adds.
3. The design KDB (hierarchy/source viewer) is generated during
   Compile; the waveform (depth 99, `build/dump.fst`) opens after
   Simulate.

The same commands work interactively in the shell tab. Paths under
`what-verilator/` (vendored Verilator runtime and harness) are
seeded by the shell when a `verilator`/`clang++` command references
them; they are not project files. The SoC shell around the core —
AXI RAM, console and done logic — is a project file,
`src/what_tier_a_ditdah.sv`, written in the style of the CVA6
Tier A template. See `docs/verilator-backend.md` in the WHAT repo.

## Debug

Press **Debug**. The first start runs `make debug`, a second
`clang++` build of the same model producing
`build/sim-debug.wasm`.

This design carries a real RISC-V Debug 1.0 Debug Module behind
a DMI port on the core top — there is no JTAG DTM and there are
no `dbg_*` shim ports. The debug build therefore swaps the
seeded harness for a project harness,
`harness/harness_debug_dmi.cpp`, which drives the core's `dmi_*`
ports directly (the template passes them through on `soc`) and
speaks the standard WHAT ring protocol to the Debug tab. Every
tab operation is a sequence of real DM transactions:

- **Entry halt / Halt**: `dmactive`, then `haltreq` — both harts
  halt (at entry, an `ndmreset` pulse with `haltreq` already
  latched lands both harts on the reset vector, PC 0x80000000).
- **Registers**: read and written through abstract Access
  Register commands; a write is verified by readback.
- **Memory**: read/written through the template's RAM host port
  (RAM-array truth, the usual poke semantics).
- **CSR reads**: `dcsr`, `dpc`, `dscratch0` (from the pause
  snapshot). Other CSRs report not-supported.
- **Single step**: `dcsr.step` set by abstract command, then
  `resumereq` — for the presented hart only (see below).
- **Resume**: `resumereq` for both harts.
- **Waveform snapshot on halt**: supported (FST, depth 99).

Supported subset, stated plainly:

- The Debug tab presents **hart 0 only**. The WHAT host debug
  module is single-hart by design (it implements `HARTSELLEN=0`;
  the ring protocol has no hart-select field), so hart 1 cannot
  be addressed from the tab — this is a WHAT-side limit, not a
  design limit. Both harts are halted at every pause and resumed
  together on Resume, so the machine state shown is coherent;
  only Step is per-hart (hart 1 stays halted while hart 0 steps).
  Hart 1's halt/resume/register path runs through the identical
  harness code and is verified natively with the harness built
  as `WHAT_PRESENT_HART=1`.
- **Breakpoints are software breakpoints; the write
  watchpoint is not supported.** The design implements no
  Sdtrig triggers (`triggerCount` is 0 in its configuration)
  and exposes no decode-PC stream, so the harness implements
  breakpoints itself: it patches `EBREAK` over the target
  instruction in RAM and sets `dcsr.ebreakm`, so the
  instruction enters debug mode with cause=breakpoint and
  the session pauses with the breakpoint's address reported.
  The patch is written by a small gadget the hart itself
  executes (a store, a `fence.i`, and an `ebreak`, planted in
  the top page of RAM): the template's RAM host port writes
  the RAM array behind the core's write-back cache
  hierarchy, so a port-written patch is invisible to the
  fetch of an already-cached line — measured on the real
  design, as were port-written `fence.i` / `satp` / `pmpcfg`
  invalidation attempts — while a hart-issued store is
  coherent and the gadget's `fence.i` clears the executing
  hart's I-cache. Breakpoints may be set before the session
  (armed at the entry halt) or during it: set while paused,
  they apply at the next resume or step; set while the core
  is running, the harness halts both harts, applies the
  change, and resumes. On a hit, Continue restores the
  original instruction, single-steps the hart or harts that
  hit it, and re-patches. Limits, stated plainly: a
  breakpoint on a spin-lock acquire (or any hot loop) halts
  on **every** arrival, exactly as a hardware breakpoint
  would — the waiting hart retries the lock, so Continue
  pauses again at the same line until the holder releases;
  prefer lines executed once per pass for single-stop
  debugging. Breakpoints work only on instructions in RAM
  (0x80000000–0x80100000), not on the gadget page (the top
  4 KiB of RAM) or in the debug aperture, and
  self-modifying code is not supported (this firmware has
  none; a memory poke over a breakpoint address does update
  the saved original word, so the poke survives the
  breakpoint's removal). The write watchpoint remains
  unsupported: the wrapper exposes no LSU-issue stream, so
  there is no signal a store watchpoint could be built
  from.
- Debug operations are slow by hardware standards: one abstract
  command takes ~1,350 core cycles (the hart makes ~40
  debug-window round trips through the CHI fabric), so a full
  register snapshot is ~37 abstract commands. A step pause
  refreshes only what one instruction can change — PC, `dcsr`,
  `minstret` and the stepped instruction's destination register
  (~6 commands) — because the Debug tab's step watchdog is 3 s
  of wall time and a full snapshot does not fit in it at
  in-browser simulation speed; an instruction the harness
  cannot decode falls back to the full snapshot. The harness polls
  `abstractcs.busy` with a multi-million-cycle budget, and never
  writes `dmcontrol` while an abstract command is busy — this DM
  silently drops `dmcontrol` writes issued during `abstractcs`
  busy, so the poll is load-bearing, not defensive.
- The instruction counter shown is the presented hart's
  `minstret`, read through the DM at each pause. On this design
  the DM services abstract commands by executing on the halted
  hart, so the counter also advances while the tab reads state
  out (a full register snapshot is ~37 abstract commands). It is
  the design's own counter, published as read — not a WHAT-side
  estimate.

### One deliberate weakening in this debug build

The design's native build checks that accesses to the debug
window carry the debug marking. **That check is dropped in this
configuration**: under CHI the marking cannot cross the
interconnect, so the platform bridge instead carries hart
identity in the CHI LPID field into the Debug Module's
`memoryHart`. Debug-window accesses are therefore authorized by
hart identity alone. This is a property of the design
configuration shipped here (see `dmi-debug.patch` in the
ditdah-a1 repo), not of the WHAT integration.

## Limits
Waveform trace depth is 99 (the full hierarchy). Known issue,
2026-12-18: the in-browser C++ build of the depth-99 model
does not currently complete -- the shell's per-TU `clang++`
pool compiles 68 of the 69 translation units (about 25
minutes) and then stalls on the final step (the last runtime
TU / the link) with the browser near idle; reproduced in two
independent sessions, and the same final step a December
depth-99 attempt spun on before the TU pool existed. The
firmware build (`make build/software.elf`) and KDB generation
do complete in WHAT, and the identical depth-99 model builds
and runs natively (system Verilator + g++), with the full
hierarchy in its FST. Until the shell build finishes at this
depth, Compile / Simulate / Debug in WHAT cannot run this
project end to end.

Cycle-based simulation only: no `#delay` timing, 2-state (no X/Z
propagation), synthesizable subset. Editing RTL re-runs the full
verilate + C++ compile; firmware-only edits rebuild only the
firmware image.

## Firmware
The firmware is compiled during Compile from the sources
shipped in `include/firmware/` -- the ditdah-a1 bare-metal
runtime (`runtime/start.S`, `runtime/console.S`,
`runtime/link.ld`) and the console test program
(`tests/console.c`) -- with the shell's `riscv-clang` tool
(the lazy-downloaded RISC-V clang). `-g` keeps DWARF line info
for the shipped sources, so source-tab breakpoints resolve
against them. The configuration constants (hart count, RAM
base/size, console base, ASID bits, PMP entries, per-hart
stack size, local-interrupt base) are passed as
`-D`/`--defsym` values taken from
`configs/linux-chi-dmi-test.json`, exactly as the repo's
`scripts/build_software.py` derives them; they are the only
configuration data the program consumes. (The configuration
hash the repo build records lives in its build manifest and
is checked by the repo's native testbenches -- it is not
embedded in the ELF and nothing in WHAT checks it.)
`elf2hex --base 0x80000000 --size 1048576 --64` turns the ELF
into the RAM image. RAM at 0x80000000 (reset vector = ELF
entry), console at 0x10000000 (write-only, one 4-byte slot per
hart at base + 4*hart, one ASCII character per word store).
The core's local interrupt block at 0x02000000 and the debug
window at 0x10000 are serviced inside the core's platform
bridge and never reach the SoC shell.

One demo addition over the upstream test: `tests/console.c`
guards each hart's whole message print with a spinlock, so
the two lines reach the console as whole lines (in either
order) instead of interleaving character by character. The
lock is taken with C `__atomic` exchanges that lower to AMO
instructions -- `amoswap.w.aq` to acquire, `amoswap.w.rl` to
release -- held from the start of the message to just after
the trailing newline. Its word, `__console_lock`, sits in
`.data` (pinned there by a section attribute; a plain
zero-initialized definition would land in `.bss`):
initialized to 0 by the loaded image itself and never
cleared by `_start`, which zeroes only the `.bss` range (and
only hart 0 does that, before raising `__boot_ready`), so
there is no boot-time initialization race. The firmware
march string therefore includes the A extension
(`rv64ia_...`) where the repo's own software build uses the
`rv64i` baseline.

## Provenance
RTL: ditdah-a1, reduced CHI + DMI test configuration
(`configs/linux-chi-dmi-test.json`; RTL generated by CIRCT
firtool, 45 files including `DitDahA1DebugModule.sv`). The same
configuration and firmware run green in the repo's native
testbenches, including the DMI smoke test: per-hart halt
(`dmstatus` 0x000c03a3), resume (0x000f0ca3) and abstract GPR
write/read at 64-bit and 32-bit sizes on both harts.
