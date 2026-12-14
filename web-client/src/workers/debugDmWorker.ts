/// <reference lib="webworker" />
// DM + symbol worker (Phase 5 item 5.1): one worker holding both
// WASM instances, the co-loaded shape proven in item 4.2.
// host_dm.wasm is always loaded for a debug session; host_sym.wasm
// only when an ELF is available. The worker blocks in
// dm_wait_pause while the sim runs — Halt/Stop reach it through
// the ring from the main thread, never through messages.
import type {
  BreakpointResolution,
  CallStackEndReason,
  DebugBreakpoint,
  DebugCallStack,
  DebugDisasmRow,
  DebugDisassembly,
  DebugFrame,
  DebugLocation,
  DebugMemoryWindow,
  DebugMemoryWrite,
  DebugSnapshot,
  DebugWatchpoint,
  DmWorkerEvent,
  DmWorkerRequest,
  ElfMode,
  EntryMode,
} from '../modules/debug/protocol';
import { breakpointLookupPaths } from '../modules/debug/sourcePaths';

const post = (e: DmWorkerEvent) => (self as any).postMessage(e);

let ring: Int32Array | null = null;
let dm: any = null;
let sym: any = null;
let symLoaded = false;
let entryPc = 0;
let entryMode: EntryMode = 'reset-halt';
let entryReleased = false;
let firstPauseDone = false;
// Breakpoints (5.2): user BPs arm with DM kind 1, the entry BP
// with kind 2, so releasing the entry BP never removes a user BP
// at the same PC (the DM set ORs kinds per PC).
const BP_KIND_USER = 1;
const BP_KIND_ENTRY = 2;
// Temporary step-over return breakpoint (kind bit 4): ORs into an
// existing slot at the same PC and is removed by kind afterwards,
// so it can never displace or disable a user breakpoint.
const BP_KIND_TEMP = 4;
let elfMode: ElfMode = 'address';
/** Known function entry addresses from the session ELF (empty in
 *  address-only mode). The call-stack walk uses them to tell a
 *  pause at a function entry (prologue not yet run, ra/s0 still
 *  the caller's) from a pause inside the body. */
const functionEntries = new Set<number>();
/** Function entry address -> name, for disassembly labels. */
const functionLabels = new Map<number, string>();
let bpDefinitions: DebugBreakpoint[] = [];
let bpResolutions: BreakpointResolution[] = [];
const armedUserAddrs = new Set<number>();
let entryArmed = false;
// A user BP at e_entry satisfies the entry pause; if it is
// disabled/removed before the first resume the entry BP must not
// arm behind it (the pause already happened).
let entryCoveredByUser = false;

const ENTRY_WAIT_MS = 10000;
const RAM_SIZE = 131072;
const STEP_WAIT_MS = 3000;
const ABORT_WAIT_MS = 3000;
// Resume waits for the next pause/terminal however long the program
// runs; the user can Halt through the ring and the TB watchdog
// (timeout plusarg) bounds a hung program.
const RESUME_WAIT_MS = 24 * 60 * 60 * 1000;

function readSym(len: number): any {
  const bytes = new Uint8Array(sym.memory.buffer, sym.sym_output_ptr(), len).slice();
  return JSON.parse(new TextDecoder().decode(bytes));
}

function lookup(pc: number): DebugLocation | null {
  if (!symLoaded || !sym) return null;
  try {
    const doc = readSym(sym.sym_lookup_address(pc | 0));
    // found=false with a function name is the function-level mode:
    // keep the name, file/line stay honestly null.
    if (!doc || (doc.found !== true && !doc.function)) return null;
    return {
      function: doc.function ?? null,
      file: doc.file ?? null,
      line: doc.line ?? null,
      alternateLines: Array.isArray(doc.alternateLines) ? doc.alternateLines : [],
    };
  } catch {
    return null;
  }
}

// ---- Call stack (Phase 5): s0/ra-chain heuristic ----
//
// Verified frame layout (disassembly of the demo hello.elf,
// tcc-compiled RV32; fib 0x112f8 and _start 0x1136c both):
//   addi sp,sp,-N ; sw ra,N-4(sp) ; sw s0,N-8(sp) ; addi s0,sp,N
// so in every established frame saved ra is at [s0-4] and saved
// s0 at [s0-8]. Calls are auipc ra + jalr ra,imm(ra), so the
// return address is the jalr address + 4 and the call site is
// ra-4 (ra-2 only when the halfword at ra-2 is a compressed
// call, c.jal/c.jalr). The calling line resolves from the call
// site, not the return address.
//
// Pause at a known function entry: the prologue has not run, so
// ra/s0 still belong to the caller and the caller frame comes
// from the registers directly; the saved slots at [s0-4]/[s0-8]
// are the caller's own. Without symbols (address-only mode) an
// entry pause cannot be told from a body pause, so the walk
// reads the saved slots and may stop one frame short there —
// stated heuristic, never fabricated frames. A pause inside a
// prologue (entry+4..entry+12) can likewise misread by one
// frame; the chain-end reason is always reported.
//
// Termination is explicit and bounded: ra=0, s0=0, s0 not a
// valid RAM frame pointer (outside RAM, <8, or unaligned),
// caller s0 not above the callee's (non-monotonic), ra outside
// RAM, SBA read failure, or the frame cap. The walk never
// presents a short stack as complete without its end reason.

const CALL_STACK_MAX_FRAMES = 256;

function callSitePc(returnAddr: number): number {
  // Compressed call at ra-2? Check the halfword there: c.jal
  // (op=01, funct3=001) or c.jalr (op=10, funct3=100, bit12=1,
  // rs2=0, rs1!=0). Anything else is a 4-byte jal/jalr at ra-4
  // (the demo's auipc+jalr pair: the jalr is the call site).
  if (returnAddr >= 2) {
    const word = sbaReadWord((returnAddr - 2) & ~3);
    if (word !== null) {
      const half = (returnAddr & 2)
        ? (word >>> 16) & 0xffff
        : word & 0xffff;
      const op = half & 3;
      const funct3 = (half >> 13) & 7;
      const rs1 = (half >> 7) & 31;
      const rs2 = (half >> 2) & 31;
      if ((op === 1 && funct3 === 1) ||
          (op === 2 && funct3 === 4 && ((half >> 12) & 1) === 1 && rs2 === 0 && rs1 !== 0)) {
        return returnAddr - 2;
      }
    }
  }
  return Math.max(0, returnAddr - 4);
}

function walkCallStack(pc: number, regs: number[]): DebugCallStack {
  const frames: DebugFrame[] = [{
    index: 0,
    pc,
    callSitePc: null,
    s0: regs[8] >>> 0,
    current: true,
    location: lookup(pc),
  }];
  let endReason: CallStackEndReason = 'depth-cap';
  let endValue: number | null = CALL_STACK_MAX_FRAMES;
  let curS0 = regs[8] >>> 0;
  let first = true;
  while (frames.length < CALL_STACK_MAX_FRAMES) {
    let returnAddr: number;
    let callerS0: number;
    if (first && functionEntries.has(pc)) {
      // Prologue not run: ra/s0 are still the caller's.
      returnAddr = regs[1] >>> 0;
      callerS0 = curS0;
    } else {
      if (curS0 === 0) { endReason = 's0-zero'; endValue = null; break; }
      if (curS0 < 8 || curS0 > RAM_SIZE || (curS0 & 3) !== 0) {
        endReason = 's0-invalid'; endValue = curS0; break;
      }
      const savedRa = sbaReadWord(curS0 - 4);
      const savedS0 = sbaReadWord(curS0 - 8);
      if (savedRa === null || savedS0 === null) {
        endReason = 'sba-failed'; endValue = curS0; break;
      }
      returnAddr = savedRa >>> 0;
      callerS0 = savedS0 >>> 0;
    }
    if (returnAddr === 0) { endReason = 'ra-zero'; endValue = null; break; }
    if (returnAddr >= RAM_SIZE) {
      endReason = 'ra-outside-ram'; endValue = returnAddr; break;
    }
    // Stack grows down: a caller's frame pointer sits above the
    // callee's. Equal is the entry-prologue case (same slots);
    // callerS0=0 is a caller with no frame pointer (the walk
    // ends s0-zero on the next iteration).
    if (callerS0 !== 0 && callerS0 < curS0) {
      endReason = 's0-nonmonotonic'; endValue = callerS0; break;
    }
    if (!first && callerS0 !== 0 && callerS0 === curS0) {
      endReason = 's0-nonmonotonic'; endValue = callerS0; break;
    }
    const site = callSitePc(returnAddr);
    frames.push({
      index: frames.length,
      pc: returnAddr,
      callSitePc: site,
      s0: callerS0,
      current: false,
      location: lookup(site),
    });
    curS0 = callerS0;
    first = false;
  }
  return { frames, endReason, endValue };
}

function snapshot(terminal: boolean): DebugSnapshot {
  const pc = dm.dm_pc() >>> 0;
  const regs: number[] = [];
  for (let i = 0; i < 32; i++) {
    // Pause: the DM cache (x0 masked). Terminal: the ring snapshot
    // the module wrote at the terminal pause.
    regs.push((terminal ? dm.dm_snapshot_reg(i) : dm.dm_cache_reg(i)) >>> 0);
  }
  regs[0] = 0;
  return {
    pc,
    cause: dm.dm_cause(),
    shimCause: terminal ? -1 : dm.dm_pause_shim_cause(),
    hitId: dm.dm_hit_id(),
    hitAddress: (() => {
      const hit = dm.dm_hit_id();
      if (hit < 0 || hit > 3) return null;
      const addr = dm.dm_bp_slot(hit) >>> 0;
      return addr === 0 ? null : addr;
    })(),
    // Watchpoint hit data/address live in ring[51]/[52]; the DM
    // has no export for them, so read the ring directly.
    watchpointHit: !terminal && dm.dm_cause() === 8 && ring
      ? {
          address: Atomics.load(ring, 52) >>> 0,
          data: Atomics.load(ring, 51) >>> 0,
        }
      : null,
    countInstr: dm.dm_count_instr(),
    timePs: dm.dm_time_ps(),
    seq: dm.dm_seq(),
    regs,
    location: lookup(pc),
    // Walked fresh at every pause (SBA reads are paused-only);
    // a terminal snapshot carries no stack rather than a stale one.
    callStack: terminal ? null : walkCallStack(pc, regs),
  };
}

function resolveBreakpoints(defs: DebugBreakpoint[]): BreakpointResolution[] {
  return defs.map((bp) => {
    const unresolved: BreakpointResolution = {
      id: bp.id, status: 'unresolved', actualLine: null, address: null, function: null,
    };
    if (!symLoaded || !sym) return unresolved;
    try {
      let doc: any = null;
      for (const candidate of breakpointLookupPaths(bp.file)) {
        const path = new TextEncoder().encode(candidate);
        const ptr = sym.sym_input_reserve(path.length);
        if (!ptr) return unresolved;
        new Uint8Array(sym.memory.buffer, ptr, path.length).set(path);
        doc = readSym(sym.sym_lookup_line(path.length, bp.line));
        if (doc?.found === true) break;
      }
      if (!doc || doc.found !== true || typeof doc.address !== 'number' || doc.address === 0) {
        return unresolved;
      }
      const address = doc.address >>> 0;
      const loc = lookup(address);
      return {
        id: bp.id,
        status: 'resolved',
        actualLine: typeof doc.actualLine === 'number' ? doc.actualLine : bp.line,
        address,
        function: loc?.function ?? null,
      };
    } catch {
      return unresolved;
    }
  });
}

function desiredUserAddrs(): Set<number> {
  const resById = new Map(bpResolutions.map((r) => [r.id, r]));
  const out = new Set<number>();
  for (const bp of bpDefinitions) {
    if (!bp.enabled) continue;
    const r = resById.get(bp.id);
    if (r?.status === 'resolved' && r.address !== null) out.add(r.address);
  }
  return out;
}

/** Reconcile the DM-owned BP set with the desired user set plus
 *  the entry BP. A desired address that does not fit yet (entry
 *  BP still holding the 32nd slot) stays pending and arms when
 *  the entry BP is released. Returns a detail string on failure. */
function reconcileBreakpoints(): string {
  const desired = desiredUserAddrs();
  let detail = '';
  for (const addr of [...armedUserAddrs]) {
    if (!desired.has(addr)) {
      dm.dm_remove_bp(addr | 0, BP_KIND_USER);
      armedUserAddrs.delete(addr);
    }
  }
  if (entryMode === 'breakpoint' && !entryReleased && desired.has(entryPc)) {
    entryCoveredByUser = true;
    if (entryArmed) {
      dm.dm_remove_bp(entryPc | 0, BP_KIND_ENTRY);
      entryArmed = false;
    }
  }
  for (const addr of desired) {
    if (armedUserAddrs.has(addr)) continue;
    if (dm.dm_add_bp(addr | 0, BP_KIND_USER) === 1) {
      armedUserAddrs.add(addr);
    } else if (!(entryArmed && armedUserAddrs.size >= 31)) {
      detail = `could not arm breakpoint at 0x${addr.toString(16)} (no free slot)`;
    }
  }
  if (
    entryMode === 'breakpoint' && !entryReleased && !entryCoveredByUser &&
    !desired.has(entryPc) && !entryArmed
  ) {
    if (dm.dm_add_bp(entryPc | 0, BP_KIND_ENTRY) === 1) {
      entryArmed = true;
    } else {
      detail = `could not arm entry breakpoint at 0x${entryPc.toString(16)}`;
    }
  }
  return detail;
}

function applyBreakpoints(defs: DebugBreakpoint[]): string {
  bpDefinitions = defs;
  bpResolutions = resolveBreakpoints(defs);
  return reconcileBreakpoints();
}

type WaitOutcome =
  | { kind: 'pause'; snapshot: DebugSnapshot; detail: string }
  | { kind: 'terminal'; snapshot: DebugSnapshot }
  | { kind: 'timeout' };

/** Wait for the next pause/terminal without posting. Step-over
 *  composes several waits and posts only its final outcome. */
function waitOutcome(timeoutMs: number): WaitOutcome {
  const c = dm.dm_wait_pause(timeoutMs);
  if (c === 2) {
    dm.dm_sync_pause();
    let detail = '';
    if (!firstPauseDone) {
      firstPauseDone = true;
      // Zero CMD/ORIG/BP/PEND before the first resume (the TB
      // already zeroed CMD/BP/PEND; ORIG is the DM's to clear).
      const z = dm.dm_session_zero();
      if (z !== 4) detail = `dm_session_zero returned ${z} (want 4)`;
    }
    return { kind: 'pause', snapshot: snapshot(false), detail };
  }
  if (c === 4) return { kind: 'terminal', snapshot: snapshot(true) };
  return { kind: 'timeout' };
}

function waitForPause(phase: string, timeoutMs: number): void {
  const out = waitOutcome(timeoutMs);
  if (out.kind === 'pause') {
    post({ type: 'pause', snapshot: out.snapshot, entry: phase === 'entry', detail: out.detail });
    return;
  }
  if (out.kind === 'terminal') {
    post({ type: 'terminal', snapshot: out.snapshot });
    return;
  }
  if (phase === 'entry' && ring) {
    // Bounded entry wait expired (item 5.3 mismatch guard): halt
    // the design and report a usable pause instead of hanging.
    // The common cause is an ELF that does not match the design,
    // so its e_entry is never executed.
    Atomics.store(ring, 41, 1);
    Atomics.notify(ring, 0, Infinity);
    const c2 = dm.dm_wait_pause(3000);
    const detail = entryMode === 'breakpoint'
      ? `entry breakpoint at 0x${entryPc.toString(16)} never hit within ${timeoutMs} ms — ELF may not match this design`
      : `reset halt not reached within ${timeoutMs} ms — design may not implement the debug contract`;
    if (c2 === 2) {
      dm.dm_sync_pause();
      firstPauseDone = true;
      dm.dm_session_zero();
      post({ type: 'pause', snapshot: snapshot(false), entry: true, detail });
      return;
    }
    if (c2 === 4) {
      post({ type: 'terminal', snapshot: snapshot(true) });
      return;
    }
    post({ type: 'timeout', phase, detail: `${detail}; halt also did not answer` });
    return;
  }
  post({
    type: 'timeout',
    phase,
    detail: `no pause within ${timeoutMs} ms (${phase})`,
  });
}

function releaseEntryBreakpoint(): void {
  if (entryMode === 'breakpoint' && !entryReleased) {
    entryReleased = true;
    if (entryArmed) {
      dm.dm_remove_bp(entryPc | 0, BP_KIND_ENTRY);
      entryArmed = false;
    }
    // A user breakpoint that was pending behind the entry slot
    // arms now, before the resume re-reads the BP set.
    reconcileBreakpoints();
  }
}

function sbaWriteCmdStep(): boolean {
  // Consecutive step at a step-completion pause: dm_step refuses
  // (-2) there by design; Fix 1 arms the next step by poking
  // CMD=1 through SBA and resuming (the ROM is_step handler
  // consumes it). Proven in item 3.5 / the three-fix batch.
  // The W1C error clear matters: a leftover sberror (e.g. from
  // a memory-view out-of-RAM read) refuses every later SBA
  // access until cleared, which would silently break stepping.
  dm.dm_write_dmreg(0x38, (1 << 22) | (1 << 20) | (2 << 17) | (7 << 12)); // sbcs: readonaddr, 32-bit, W1C errors
  dm.dm_write_dmreg(0x39, 0x3008); // sbaddress0 = CMD
  dm.dm_write_dmreg(0x3c, 1); // sbdata0 = 1
  const sbcs = dm.dm_read_dmreg(0x38) >>> 0;
  return ((sbcs >> 12) & 7) === 0;
}

// ---- Step over (Phase 5) ----
//
// Semantics:
// - Source mode (DWARF): advance to the next source line. Plain
//   instructions single-step; a call on the line runs to its
//   return address, then stepping continues on the same line
//   (a line can hold several calls, e.g. print_uint(fib(12))).
// - Function/address mode: instruction granularity. Over a call
//   = run to the return address; over a return/tail jump = run
//   to ra (land in the caller); anything else = single step.
// - Recursion: a return-address breakpoint alone fires on the
//   innermost frame's return (same PC every frame). Hits are
//   discriminated by sp: a hit with sp deeper (smaller) than the
//   sp at the call is an inner frame — re-arm and continue; the
//   step-over lands only when sp is back at the caller's frame.
// - Slots: the temporary breakpoint is kind bit 4 in the DM set.
//   If all 32 slots hold distinct enabled user breakpoints and the
//   target is not one of them, step-over refuses naming the
//   limit; it never displaces or disables a user breakpoint.
// - A user breakpoint hit, ebreak, halt, trap, or terminal state
//   during step-over stops it and is reported as itself, never
//   as step-over completion.
// - Watchdog: step-over is a run, not a single step. Constituent
//   single steps keep the 3 s DM watchdog; run-to-return waits
//   like Resume (bounded by the TB timeout plusarg and Halt via
//   the ring), so stepping over fib(12) is not killed at 3 s.

const STEP_OVER_MAX_STEPS = 5000;
const STEP_OVER_MAX_REARMS = 100000;

interface SbaResult {
  value: number | null;
  /** sbcs.sberror (0 = success): 1 timeout, 2 address outside
   *  RAM, 3 alignment, 4 access size, 7 other (e.g. running). */
  sberror: number;
}

function sbaErrorName(code: number): string {
  switch (code) {
    case 1: return 'timeout';
    case 2: return 'address outside design RAM';
    case 3: return 'unaligned address';
    case 4: return 'unsupported access size';
    case 7: return 'other (not paused, or poke refused)';
    default: return 'unknown';
  }
}

/** One SBA word read, issued unconditionally (aligned address):
 *  an out-of-RAM address comes back as the DM's genuine
 *  sberror=2 rather than a client-side guess. Paused-only; the
 *  DM refuses while running with sberror=7. */
function sbaReadWordChecked(addr: number): SbaResult {
  // sbcs: readonaddr, 32-bit access, W1C sberror + sbbusyerror.
  dm.dm_write_dmreg(0x38, (1 << 22) | (1 << 20) | (2 << 17) | (7 << 12));
  dm.dm_write_dmreg(0x39, addr & ~3); // sbaddress0; triggers read
  const sbcs = dm.dm_read_dmreg(0x38) >>> 0;
  const sberror = (sbcs >> 12) & 7;
  if (sberror !== 0) return { value: null, sberror };
  return { value: dm.dm_read_dmreg(0x3c) >>> 0, sberror: 0 };
}

function sbaReadWord(addr: number): number | null {
  if (addr < 0 || addr >= RAM_SIZE) return null;
  return sbaReadWordChecked(addr).value;
}

/** One SBA word write. No readonaddr, so writing sbaddress0
 *  does not trigger a read first; the sbdata0 write triggers
 *  the bus write. An unaligned or out-of-RAM address returns
 *  the DM's sberror (3 / 2), never a silent drop. */
function sbaWriteWordChecked(addr: number, value: number): SbaResult {
  dm.dm_write_dmreg(0x38, (1 << 22) | (2 << 17) | (7 << 12));
  dm.dm_write_dmreg(0x39, addr | 0); // sbaddress0 (kept unaligned on purpose)
  dm.dm_write_dmreg(0x3c, value | 0); // sbdata0; triggers write
  const sbcs = dm.dm_read_dmreg(0x38) >>> 0;
  const sberror = (sbcs >> 12) & 7;
  return { value: sberror === 0 ? value >>> 0 : null, sberror };
}

interface DecodedInstr {
  len: number;
  kind: 'call' | 'return' | 'tail' | 'other';
}

function decodeInstr(pc: number): DecodedInstr | null {
  const word = sbaReadWord(pc);
  if (word === null) return null;
  let w = word;
  if (pc & 2) w = (word >>> 16) & 0xffff;
  const len = symLoaded && sym
    ? sym.sym_instruction_length(w | 0)
    : ((w & 3) !== 3 ? 2 : 4);
  if (len === 2) {
    // Compressed: c.jal (funct3=001, op=01) is a call (rd=x1);
    // c.jalr/c.jr (funct3=100, op=10, rs2=0) call/return by bit12.
    const op = w & 3;
    const funct3 = (w >> 13) & 7;
    const rs1 = (w >> 7) & 31;
    const rs2 = (w >> 2) & 31;
    if (op === 1 && funct3 === 1) return { len, kind: 'call' };
    if (op === 2 && funct3 === 4 && rs2 === 0 && rs1 !== 0) {
      return { len, kind: (w >> 12) & 1 ? 'call' : (rs1 === 1 ? 'return' : 'other') };
    }
    return { len, kind: 'other' };
  }
  const opcode = w & 0x7f;
  const rd = (w >> 7) & 31;
  const funct3 = (w >> 12) & 7;
  const rs1 = (w >> 15) & 31;
  const imm = (w | 0) >> 20; // sign-extended jalr immediate
  const link = rd === 1 || rd === 5;
  if (opcode === 0x6f) { // jal
    if (link) return { len, kind: 'call' };
    // jal x0 is usually an intra-function jump (e.g. to the
    // epilogue, where ra does not yet hold the caller return).
    // Only a jump to a different known function is a tail call;
    // anything else single-steps.
    const jimm = (((w >> 31) & 1) << 20) | (((w >> 12) & 0xff) << 12) |
      (((w >> 20) & 1) << 11) | (((w >> 21) & 0x3ff) << 1);
    const target = (pc + ((jimm << 11) >> 11)) >>> 0;
    const here = lookup(pc)?.function;
    const there = lookup(target)?.function;
    return { len, kind: here && there && here !== there ? 'tail' : 'other' };
  }
  if (opcode === 0x67 && funct3 === 0) { // jalr
    if (link) return { len, kind: 'call' };
    if (rd === 0 && rs1 === 1 && imm === 0) return { len, kind: 'return' };
    return { len, kind: 'other' }; // indirect jump: not a proven tail call
  }
  return { len, kind: 'other' };
}

type StepOnceResult =
  | WaitOutcome
  | { kind: 'refused'; rc: number; detail: string };

/**
 * One single-instruction step from the current pause (the proven
 * Step verb, including the Fix 1 SBA CMD path at a step pause).
 *
 * Watchpoint pause (cause 8): since WP-as-halt-entry (module
 * change, Phase 5 watchpoints) this is a genuine debug-mode
 * entry — the store retired, pc is the next instruction, shim
 * cause 3 — so a step arms exactly like a step-completion
 * pause: SBA CMD=1 + resume, landing +1. dm_step itself
 * refuses cause 8, hence the SBA path. The one exception is a
 * hit while already in Debug Mode (a ROM store to the watched
 * address), which the module pauses directly with no entry;
 * stepping from there is refused honestly (Resume continues
 * the ROM). The first client attempt stepped from the old
 * mid-transaction freeze via a temporary breakpoint at pc+len
 * and overshot by one instruction (already prefetched) —
 * that is why the module changed, mirroring BP Fix 2.
 */
function stepOnce(): StepOnceResult {
  if (dm.dm_pause_cause() === 8 && dm.dm_pause_shim_cause() !== 3) {
    return {
      kind: 'refused', rc: -8,
      detail: 'step refused at a watchpoint hit inside Debug Mode ' +
        '(ROM store to the watched address); resume instead',
    };
  }
  if (dm.dm_pause_cause() === 3 || dm.dm_pause_cause() === 8) {
    if (!sbaWriteCmdStep()) {
      return { kind: 'refused', rc: -6, detail: 'SBA CMD=1 poke failed' };
    }
    const rc = dm.dm_resume();
    if (rc !== 0) return { kind: 'refused', rc, detail: `dm_resume returned ${rc}` };
  } else {
    const rc = dm.dm_step();
    if (rc < 0) {
      const detail = rc === -4
        ? 'step refused at reset halt (first instruction would lose its writeback); resume first'
        : `dm_step refused (${rc})`;
      return { kind: 'refused', rc, detail };
    }
  }
  return waitOutcome(STEP_WAIT_MS);
}

type RunToResult =
  | { kind: 'target'; snapshot: DebugSnapshot; rearms: number }
  | { kind: 'user-bp'; snapshot: DebugSnapshot; rearms: number }
  | { kind: 'interrupted'; snapshot: DebugSnapshot; rearms: number }
  | { kind: 'terminal'; snapshot: DebugSnapshot }
  | { kind: 'timeout' }
  | { kind: 'slots-full' }
  | { kind: 'refused'; rc: number; detail: string };

/** Run to `target` under a temporary breakpoint, discriminating
 *  frames by sp: hits with sp < spAtCall are inner (recursive)
 *  frames and are re-armed past; landing requires sp satisfying
 *  `spLanded`. The temporary kind is always removed afterwards. */
function runToTarget(
  target: number,
  spAtCall: number,
  spLanded: (sp: number) => boolean,
): RunToResult {
  if (dm.dm_add_bp(target | 0, BP_KIND_TEMP) !== 1) {
    return { kind: 'slots-full' };
  }
  let rearms = 0;
  try {
    for (;;) {
      const rc = dm.dm_resume();
      if (rc !== 0) return { kind: 'refused', rc, detail: `dm_resume returned ${rc}` };
      const out = waitOutcome(RESUME_WAIT_MS);
      if (out.kind !== 'pause') return out;
      const snap = out.snapshot;
      if (snap.cause !== 1) {
        // Halt (cause 2), watchpoint, step-complete: not our hit.
        return { kind: 'interrupted', snapshot: snap, rearms };
      }
      const hitAddr = snap.hitAddress ?? snap.pc;
      if (armedUserAddrs.has(hitAddr)) {
        // A user breakpoint (including one at the target itself)
        // is reported as a breakpoint hit, not step-over done.
        return { kind: 'user-bp', snapshot: snap, rearms };
      }
      if (hitAddr !== target) {
        // Literal ebreak or another non-user entry.
        return { kind: 'interrupted', snapshot: snap, rearms };
      }
      const sp = snap.regs[2] >>> 0;
      if (spLanded(sp)) return { kind: 'target', snapshot: snap, rearms };
      if (sp < spAtCall && rearms < STEP_OVER_MAX_REARMS) {
        rearms++; // inner recursive frame: BP stays armed, run on
        continue;
      }
      // sp above the caller's frame (frame exited abnormally) or
      // re-arm cap: stop here and say so rather than run forever.
      return { kind: 'interrupted', snapshot: snap, rearms };
    }
  } finally {
    dm.dm_remove_bp(target | 0, BP_KIND_TEMP);
  }
}

// ---- Memory view (Phase 5): SBA window while paused ----
//
// Range honesty: design RAM is 0x0..RAM_SIZE (debug contract).
// Bytes outside it are null (rendered unreadable), never faked
// zeros; the first outside word is still issued to the SBA so
// the pane can state the DM's genuine sberror. A window
// straddling the RAM end shows the valid part and marks the
// rest. Uninitialized (X) RAM reads back through the poke path
// as whatever the module returns — X is indistinguishable from
// 0 there, a stated limitation, not hidden.

const MEMORY_WINDOW_MAX = 1024;

/** Leave the DM's SBA state clean after a memory-view operation:
 *  sberror is sticky (W1C) and a leftover error refuses every
 *  later SBA access — call-stack walk, step CMD poke — until
 *  cleared. The captured code is reported to the pane first. */
function sbaClearError(): void {
  dm.dm_write_dmreg(0x38, (1 << 22) | (2 << 17) | (7 << 12));
}

function readMemoryWindow(address: number, size: number): DebugMemoryWindow {
  const base = address >>> 0;
  const count = Math.max(1, Math.min(MEMORY_WINDOW_MAX, size | 0));
  const bytes: (number | null)[] = Array.from({ length: count }, () => null);
  let sberror: number | null = null;
  let firstBadAddr: number | null = null;
  let readable = 0;
  const firstWord = base & ~3;
  const lastWord = (base + count - 1) & ~3;
  for (let wordAddr = firstWord; wordAddr <= lastWord; wordAddr += 4) {
    if (wordAddr >= RAM_SIZE) {
      // One genuine SBA attempt at the first outside word so the
      // stated error is the DM's, then stop: every later word is
      // outside too.
      if (sberror === null) {
        const r = sbaReadWordChecked(wordAddr);
        sberror = r.sberror;
        firstBadAddr = wordAddr;
      }
      break;
    }
    const r = sbaReadWordChecked(wordAddr);
    if (r.value === null) {
      if (sberror === null) { sberror = r.sberror; firstBadAddr = wordAddr; }
      continue;
    }
    for (let i = 0; i < 4; i++) {
      const at = wordAddr + i;
      if (at >= base && at < base + count && at < RAM_SIZE) {
        bytes[at - base] = (r.value >>> (8 * i)) & 0xff;
        readable++;
      }
    }
  }
  let error: string | null = null;
  if (sberror !== null && firstBadAddr !== null) {
    const what = `SBA read at 0x${firstBadAddr.toString(16)} failed: ` +
      `sberror=${sberror} (${sbaErrorName(sberror)}; design RAM is ` +
      `0x0-0x${RAM_SIZE.toString(16)})`;
    error = readable === 0
      ? what
      : `${what} — bytes from 0x${Math.max(base, RAM_SIZE).toString(16)} ` +
        'are unreadable, the rest of the window is shown';
  }
  sbaClearError();
  return { base, size: count, bytes, error, sberror };
}

/** One memory edit with readback verification. Byte edits are a
 *  read-modify-write of the containing word; the readback is the
 *  byte/word re-read through SBA after the write. Any failure
 *  (out of range, unaligned word, not paused) is returned with
 *  its sberror, never silently dropped. */
function writeMemory(address: number, size: 1 | 4, value: number): DebugMemoryWrite {
  const addr = address >>> 0;
  const val = size === 1 ? value & 0xff : value >>> 0;
  const fail = (sberror: number, what: string): DebugMemoryWrite => {
    sbaClearError();
    return {
    address: addr, size, value: val, readback: null, ok: false,
    error: `${what} at 0x${addr.toString(16)} failed: sberror=${sberror} ` +
      `(${sbaErrorName(sberror)}; design RAM is 0x0-0x${RAM_SIZE.toString(16)})`,
    sberror,
    };
  };
  if (size === 4) {
    const w = sbaWriteWordChecked(addr, val);
    if (w.sberror !== 0) return fail(w.sberror, 'SBA write');
    const back = sbaReadWordChecked(addr);
    if (back.value === null) return fail(back.sberror, 'SBA readback');
    sbaClearError();
    return {
      address: addr, size, value: val, readback: back.value,
      ok: back.value === val,
      error: back.value === val ? null
        : `readback 0x${back.value.toString(16)} != written 0x${val.toString(16)}`,
      sberror: 0,
    };
  }
  const wordAddr = addr & ~3;
  const cur = sbaReadWordChecked(wordAddr);
  if (cur.value === null) return fail(cur.sberror, 'SBA read (byte edit)');
  const shift = 8 * (addr & 3);
  const merged = ((cur.value & ~(0xff << shift)) | (val << shift)) >>> 0;
  const w = sbaWriteWordChecked(wordAddr, merged);
  if (w.sberror !== 0) return fail(w.sberror, 'SBA write (byte edit)');
  const back = sbaReadWordChecked(wordAddr);
  if (back.value === null) return fail(back.sberror, 'SBA readback');
  const readback = (back.value >>> shift) & 0xff;
  sbaClearError();
  return {
    address: addr, size, value: val, readback,
    ok: readback === val,
    error: readback === val ? null
      : `readback 0x${readback.toString(16)} != written 0x${val.toString(16)}`,
    sberror: 0,
  };
}

// ---- Disassembly (Phase 5): vendored rv-isa decode in host_sym ----
//
// Window: 24 rows. Follow mode decodes forward from PC-64 and
// keeps the result only when a row lands exactly on PC (true
// instruction boundaries, context before PC); otherwise it
// restarts at PC — a window that desynced on compressed code is
// never presented as aligned. A go-to address decodes forward
// from there (boundary is the user's responsibility, stated in
// the pane note). Words come via SBA while paused with the same
// range honesty as the memory view: outside RAM is an unreadable
// row with the DM's genuine sberror, never a fabricated decode.
// Illegal encodings render as .word/.half with the error named;
// an encoding legal only on the other base (needs-rv64 /
// only-rv32) shows that base's text with the error named.
//
// ORIG substitution (UI-13): v1 breakpoints are PC-match, so a
// patched ebreak does not occur in the normal flow. If the DM
// BP flag (RAM 0x3010) is set and a displayed word is ebreak
// (0x00100073), the row decodes the ORIG word (RAM 0x300c)
// instead and is marked substituted. The DM RAM layout holds a
// single ORIG slot with no address, so while the flag is set a
// literal ebreak in the window would substitute too — inherent
// to the layout, and the marker says so on the row.

const DISASM_ROWS = 24;
const DISASM_CONTEXT_BYTES = 64;
const EBREAK_WORD = 0x00100073;
const DM_ORIG_ADDR = 0x300c;
const DM_BP_FLAG_ADDR = 0x3010;

function readDisassembly(address: number | null): DebugDisassembly {
  const pc = dm.dm_pc() >>> 0;
  const wordCache = new Map<number, SbaResult>();
  // Record, not bare lets: assignments happen inside closures.
  const bad: { sberror: number | null; addr: number | null } =
    { sberror: null, addr: null };
  const readAligned = (addr: number): SbaResult => {
    const hit = wordCache.get(addr);
    if (hit) return hit;
    // Issued unconditionally: the first outside word returns the
    // DM's genuine sberror=2, as in the memory view.
    const r = sbaReadWordChecked(addr);
    wordCache.set(addr, r);
    if (r.value === null && bad.sberror === null) {
      bad.sberror = r.sberror;
      bad.addr = addr;
    }
    return r;
  };
  // 32 instruction bits at addr (addr even), spanning two SBA
  // words when addr is 2 mod 4. Null when any needed word is
  // unreadable.
  const readInstrBits = (addr: number): number | null => {
    const lo = readAligned(addr & ~3);
    if (lo.value === null) return null;
    if ((addr & 2) === 0) return lo.value >>> 0;
    const hi = readAligned((addr & ~3) + 4);
    if (hi.value === null) return null;
    return ((lo.value >>> 16) | ((hi.value & 0xffff) << 16)) >>> 0;
  };

  const origWord = sbaReadWord(DM_ORIG_ADDR);
  const bpFlag = sbaReadWord(DM_BP_FLAG_ADDR);
  const substitutionArmed = bpFlag !== null && bpFlag !== 0 && origWord !== null;

  const decodeRow = (addr: number): DebugDisasmRow => {
    const base: DebugDisasmRow = {
      address: addr,
      word: null,
      len: 4,
      mnemonic: null,
      text: null,
      error: 'unreadable',
      label: functionLabels.get(addr) ?? null,
      location: lookup(addr),
      current: addr === pc,
      substituted: false,
      origWord: null,
    };
    const bits = readInstrBits(addr);
    if (bits === null || !sym) return base;
    let shown = bits;
    if (substitutionArmed && bits === EBREAK_WORD) {
      shown = origWord! >>> 0;
      base.substituted = true;
      base.origWord = shown;
    }
    try {
      const doc = readSym(sym.sym_disassemble(addr | 0, shown | 0));
      base.len = doc.len === 2 ? 2 : 4;
      base.word = base.len === 2 ? bits & 0xffff : bits;
      base.mnemonic = doc.mnemonic ?? null;
      base.text = doc.text ?? null;
      base.error = doc.error ?? null;
    } catch {
      base.word = bits;
      base.error = 'illegal';
    }
    return base;
  };

  const buildForward = (start: number, count: number): DebugDisasmRow[] => {
    const rows: DebugDisasmRow[] = [];
    let addr = start >>> 0;
    while (rows.length < count) {
      const row = decodeRow(addr);
      rows.push(row);
      addr = (addr + row.len) >>> 0;
      // One unreadable row states the failure; marching through
      // unreadable space row by row adds nothing.
      if (row.error === 'unreadable') break;
    }
    return rows;
  };

  let rows: DebugDisasmRow[];
  if (address !== null) {
    rows = buildForward(address & ~1, DISASM_ROWS);
  } else {
    const contextStart = Math.max(0, (pc & ~3) - DISASM_CONTEXT_BYTES);
    const probe = buildForward(contextStart, DISASM_ROWS + DISASM_CONTEXT_BYTES / 2);
    const pcIndex = probe.findIndex((r) => r.address === pc);
    if (pcIndex >= 0) {
      const from = Math.max(0, pcIndex - 8);
      rows = probe.slice(from, from + DISASM_ROWS);
      if (!rows.some((r) => r.address === pc)) rows = buildForward(pc, DISASM_ROWS);
    } else {
      rows = buildForward(pc, DISASM_ROWS);
    }
  }

  let error: string | null = null;
  if (bad.sberror !== null && bad.addr !== null) {
    error = `SBA read at 0x${bad.addr.toString(16)} failed: ` +
      `sberror=${bad.sberror} (${sbaErrorName(bad.sberror)}; design RAM is ` +
      `0x0-0x${RAM_SIZE.toString(16)})`;
  }
  sbaClearError();
  return {
    base: rows.length > 0 ? rows[0].address : (address ?? pc) >>> 0,
    pc,
    rows,
    error,
    sberror: bad.sberror,
  };
}

function postStepOverOutcome(
  out: WaitOutcome | { kind: 'refused'; rc: number; detail: string },
  detailOverride?: string,
): void {
  if (out.kind === 'pause') {
    post({
      type: 'pause',
      snapshot: out.snapshot,
      entry: false,
      detail: detailOverride ?? out.detail,
    });
  } else if (out.kind === 'terminal') {
    post({ type: 'terminal', snapshot: out.snapshot });
  } else if (out.kind === 'refused') {
    post({ type: 'refused', command: 'step-over', rc: out.rc, detail: out.detail });
  } else {
    post({
      type: 'timeout',
      phase: 'step-over',
      detail: `no pause within ${STEP_WAIT_MS} ms (step-over single step)`,
    });
  }
}

function stepOver(): void {
  if (dm.dm_pause_shim_cause() === 5) {
    post({
      type: 'refused', command: 'step-over', rc: -4,
      detail: 'step-over refused at reset halt (first instruction would lose its writeback); resume first',
      snapshot: snapshot(false),
    });
    return;
  }
  releaseEntryBreakpoint();
  const startPc = dm.dm_pc() >>> 0;
  const startLoc = lookup(startPc);
  const sourceMode = elfMode === 'source' &&
    !!startLoc?.file && startLoc.line !== null;
  let rearmsTotal = 0;
  let steps = 0;

  for (;;) {
    const pc = dm.dm_pc() >>> 0;
    const sp = dm.dm_cache_reg(2) >>> 0;
    const ra = dm.dm_cache_reg(1) >>> 0;
    const instr = decodeInstr(pc);
    if (!instr) {
      post({
        type: 'refused', command: 'step-over', rc: -6,
        detail: `step-over: cannot read instruction at 0x${pc.toString(16)} (outside design RAM?)`,
        snapshot: snapshot(false),
      });
      return;
    }

    if (instr.kind !== 'other') {
      const target = instr.kind === 'call' ? (pc + instr.len) >>> 0 : ra;
      const spAtCall = sp;
      // Call: land when sp is restored to the caller's frame.
      // Return/tail: land in the caller (sp at or above ours);
      // the first hit at ra is the caller by construction.
      const spLanded = instr.kind === 'call'
        ? (s: number) => s >= spAtCall
        : (s: number) => s >= spAtCall;
      if (target === 0) {
        post({
          type: 'refused', command: 'step-over', rc: -6,
          detail: 'step-over: return address is 0; use Step or Resume',
          snapshot: snapshot(false),
        });
        return;
      }
      const r = runToTarget(target, spAtCall, spLanded);
      if (r.kind === 'slots-full') {
        post({
          type: 'refused', command: 'step-over', rc: -7,
          detail: 'step-over needs a free breakpoint slot for the return address, ' +
            'but all 32 slots hold enabled breakpoints; disable one first ' +
            '(no breakpoint was displaced)',
          snapshot: snapshot(false),
        });
        return;
      }
      if (r.kind === 'target') {
        rearmsTotal += r.rearms;
        if (!sourceMode) {
          postStepOverOutcome(
            { kind: 'pause', snapshot: r.snapshot, detail: '' },
            rearmsTotal > 0
              ? `step-over: ignored ${rearmsTotal} inner-frame return(s) (sp discrimination)`
              : '',
          );
          return;
        }
        // Source mode: a call return can land on the same line
        // (another call follows); keep going until the line moves.
        const loc = lookup(r.snapshot.pc);
        if (!loc?.file || loc.line === null ||
            loc.file !== startLoc!.file || loc.line !== startLoc!.line) {
          postStepOverOutcome(
            { kind: 'pause', snapshot: r.snapshot, detail: '' },
            rearmsTotal > 0
              ? `step-over: ignored ${rearmsTotal} inner-frame return(s) (sp discrimination)`
              : '',
          );
          return;
        }
        continue;
      }
      if (r.kind === 'user-bp') {
        postStepOverOutcome(
          { kind: 'pause', snapshot: r.snapshot, detail: '' },
          'step-over interrupted by breakpoint hit',
        );
        return;
      }
      if (r.kind === 'interrupted') {
        postStepOverOutcome(
          { kind: 'pause', snapshot: r.snapshot, detail: '' },
          r.snapshot.cause === 8
            ? 'step-over interrupted by watchpoint hit'
            : 'step-over interrupted',
        );
        return;
      }
      postStepOverOutcome(r);
      return;
    }

    // Plain instruction: single-step. In address/function mode
    // that completes the step-over; in source mode repeat until
    // the source line changes.
    const out = stepOnce();
    steps++;
    if (out.kind !== 'pause') {
      postStepOverOutcome(out);
      return;
    }
    if (out.snapshot.cause === 8) {
      postStepOverOutcome(out, 'step-over interrupted by watchpoint hit');
      return;
    }
    if (out.snapshot.cause === 1) {
      const hitAddr = out.snapshot.hitAddress ?? out.snapshot.pc;
      postStepOverOutcome(
        out,
        armedUserAddrs.has(hitAddr)
          ? 'step-over interrupted by breakpoint hit'
          : 'step-over interrupted',
      );
      return;
    }
    if (!sourceMode) {
      postStepOverOutcome(out, '');
      return;
    }
    const loc = lookup(out.snapshot.pc);
    if (!loc?.file || loc.line === null ||
        loc.file !== startLoc!.file || loc.line !== startLoc!.line) {
      postStepOverOutcome(
        out,
        rearmsTotal > 0
          ? `step-over: ignored ${rearmsTotal} inner-frame return(s) (sp discrimination)`
          : '',
      );
      return;
    }
    if (steps >= STEP_OVER_MAX_STEPS) {
      postStepOverOutcome(
        out,
        `step-over stopped: source line did not change within ${STEP_OVER_MAX_STEPS} steps`,
      );
      return;
    }
  }
}

/** Store the one write watchpoint into ring[50] (0 = disabled).
 *  The module caches it at simulation start and re-reads it on
 *  every resume from a pause, so storing while paused takes
 *  effect on the next resume; storing before the sim starts
 *  (init) arms it from the first instruction. It consumes no
 *  breakpoint slot. */
function applyWatchpoint(wp: DebugWatchpoint | null): void {
  if (!ring) return;
  Atomics.store(ring, 50, wp?.enabled ? wp.address | 0 : 0);
}

async function init(req: Extract<DmWorkerRequest, { type: 'init' }>): Promise<void> {
  ring = new Int32Array(req.ringSab);
  // Arm the watchpoint before anything else: the sim worker is
  // started only after this worker reports ready, and the
  // module reads ring[50] at cbStartOfSimulation.
  applyWatchpoint(req.watchpoint ?? null);
  const bpTable = new Int32Array(req.bpSab);
  entryPc = req.entryPc >>> 0;
  entryMode = req.entryMode;
  const r = ring;
  const imports = {
    env: {
      ring_load: (idx: number) => Atomics.load(r, idx),
      ring_store: (idx: number, val: number) => { Atomics.store(r, idx, val); },
      // BP-table SAB transport for the DM-owned breakpoint set.
      bp_load: (idx: number) => Atomics.load(bpTable, idx),
      bp_store: (idx: number, val: number) => { Atomics.store(bpTable, idx, val); },
      ring_notify: (idx: number, count: number) =>
        Atomics.notify(r, idx, count === 2147483647 ? Infinity : count),
      ring_wait: (idx: number, expected: number, timeoutMs: number) => {
        const res = Atomics.wait(r, idx, expected, timeoutMs);
        return res === 'ok' ? 0 : res === 'not-equal' ? 1 : 2;
      },
      host_now_ms: () => BigInt(Date.now()),
      // Native UI does not use the GDB channel; instantiation
      // still requires the imports.
      gdb_rx_read: () => -1,
      gdb_rx_peek: () => -1,
      gdb_rx_wait: () => 2,
      gdb_tx_write: () => -1,
      gdb_tx_flush: () => 0,
    },
  };
  dm = (await WebAssembly.instantiate(req.dmBytes, imports)).instance.exports;
  let detail = '';
  elfMode = 'address';
  if (req.symBytes) {
    // host_sym is also the disassembler (vendored rv-isa), so it
    // loads even with no ELF: decode then defaults to the RV32
    // base. The ELF load below is what sets symLoaded/elfMode.
    sym = (await WebAssembly.instantiate(req.symBytes, {})).instance.exports;
  }
  if (sym && req.elfBytes) {
    const elf = new Uint8Array(req.elfBytes);
    const ptr = sym.sym_input_reserve(elf.length);
    new Uint8Array(sym.memory.buffer, ptr, elf.length).set(elf);
    const status = sym.sym_load_elf(elf.length);
    const doc = readSym(sym.sym_output_len());
    symLoaded = status === 0 && doc?.ok === true;
    if (!symLoaded) {
      detail = `symbol load failed (status ${status}): ${JSON.stringify(doc)}`;
    } else {
      // Detection from the artifact itself (grill 4): never claim
      // source-level debugging the ELF cannot support.
      elfMode = doc.hasLineInfo && doc.lineRowCount > 0
        ? 'source'
        : doc.functionCount > 0 ? 'function' : 'address';
      // Symbol-address sanity against the contract RAM range.
      try {
        const fns = readSym(sym.sym_list_functions());
        for (const f of fns?.functions ?? []) {
          if (typeof f?.address === 'number') {
            functionEntries.add(f.address >>> 0);
            if (typeof f?.name === 'string' && f.name) {
              functionLabels.set(f.address >>> 0, f.name);
            }
          }
        }
        const outside = (fns?.functions ?? [])
          .filter((f: any) => typeof f?.address === 'number' &&
            (f.address < 0 || f.address >= RAM_SIZE));
        if (outside.length > 0) {
          const names = outside.slice(0, 4)
            .map((f: any) => `${f.name}@0x${(f.address >>> 0).toString(16)}`)
            .join(', ');
          detail = `ELF function symbols outside design RAM (0x0-0x${RAM_SIZE.toString(16)}): ${names}` +
            (outside.length > 4 ? ` (+${outside.length - 4} more)` : '') +
            ' — ELF may not match this design';
        }
      } catch { /* sanity check only; lookups stay honest */ }
    }
  }
  if (dm.dm_attach() !== 0) throw new Error('dm_attach: ring control slot is not idle');
  dm.dm_write_dmreg(0x10, 1); // DMCONTROL dmactive
  // Resolve user breakpoints against the session ELF first: the
  // entry mode depends on how many slots they actually take
  // (unresolved breakpoints consume none; one at e_entry needs
  // no extra slot). 32 enabled non-entry breakpoints leave no
  // slot for the entry BP -> reset-halt fallback (grills 3+5).
  bpDefinitions = req.breakpoints ?? [];
  bpResolutions = resolveBreakpoints(bpDefinitions);
  let entryFallbackSlotsFull = false;
  if (entryMode === 'breakpoint') {
    const nonEntry = [...desiredUserAddrs()].filter((a) => a !== entryPc).length;
    if (nonEntry >= 32) {
      entryMode = 'reset-halt';
      entryFallbackSlotsFull = true;
    }
  }
  const bpDetail = reconcileBreakpoints();
  if (bpDetail) detail = detail ? `${detail}; ${bpDetail}` : bpDetail;
  if (entryMode === 'breakpoint' && !entryArmed && !entryCoveredByUser) {
    throw new Error(`could not arm entry breakpoint at 0x${entryPc.toString(16)}`);
  }
  if (entryMode === 'reset-halt') {
    // Reset-halt fallback: halt_req held before the sim starts;
    // the module deposits it from cbStartOfSimulation.
    Atomics.store(r, 41, 1);
  }
  dm.dm_session_start();
  post({
    type: 'ready',
    symLoaded,
    elfMode,
    detail,
    entryMode,
    entryFallbackSlotsFull,
    breakpointResolutions: bpResolutions,
  });
}

self.onmessage = async (ev: MessageEvent<DmWorkerRequest>) => {
  const req = ev.data;
  try {
    switch (req.type) {
      case 'init':
        await init(req);
        return;
      case 'set-breakpoints': {
        const detail = applyBreakpoints(req.breakpoints);
        post({ type: 'breakpoints', breakpointResolutions: bpResolutions, detail });
        return;
      }
      case 'set-watchpoint':
        // Posted only while paused; the module re-reads ring[50]
        // on the resume that follows.
        applyWatchpoint(req.watchpoint);
        return;
      case 'wait-entry':
        waitForPause('entry', ENTRY_WAIT_MS);
        return;
      case 'resume': {
        releaseEntryBreakpoint();
        const rc = dm.dm_resume();
        if (rc !== 0) {
          post({ type: 'refused', command: 'resume', rc, detail: `dm_resume returned ${rc}` });
          return;
        }
        waitForPause('resume', RESUME_WAIT_MS);
        return;
      }
      case 'step': {
        releaseEntryBreakpoint();
        const out = stepOnce();
        if (out.kind === 'refused') {
          post({ type: 'refused', command: 'step', rc: out.rc, detail: out.detail });
          return;
        }
        if (out.kind === 'pause') {
          post({ type: 'pause', snapshot: out.snapshot, entry: false, detail: out.detail });
        } else if (out.kind === 'terminal') {
          post({ type: 'terminal', snapshot: out.snapshot });
        } else {
          post({
            type: 'timeout', phase: 'step',
            detail: `no pause within ${STEP_WAIT_MS} ms (step)`,
          });
        }
        return;
      }
      case 'step-over':
        stepOver();
        return;
      case 'abort':
        dm.dm_abort();
        waitForPause('abort', ABORT_WAIT_MS);
        return;
      case 'read-memory':
        post({ type: 'memory', id: req.id, window: readMemoryWindow(req.address, req.size) });
        return;
      case 'write-memory':
        post({
          type: 'memory-write', id: req.id,
          result: writeMemory(req.address, req.size, req.value),
        });
        return;
      case 'read-disassembly':
        post({
          type: 'disassembly', id: req.id,
          disassembly: readDisassembly(req.address),
        });
        return;
    }
  } catch (e: any) {
    post({ type: 'error', message: String(e?.stack ?? e?.message ?? e) });
  }
};
