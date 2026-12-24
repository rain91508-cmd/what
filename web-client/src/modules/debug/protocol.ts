// Debug session wire protocol between the main thread, the DM/symbol
// worker, and the simulation worker (Phase 5 item 5.1).
//
// The DM worker blocks in dm_wait_pause (Atomics.wait) while the sim
// runs, so it cannot receive messages then. Halt and Stop therefore
// go through the ring from the main thread (halt_req slot [41]:
// a sequence counter on both rings -- increment per request,
// baselined by the sim at pause publish so a Halt tapped right
// after Resume lands instead of being consumed by the exiting
// pause);
// Resume/Step/Abort are posted to the DM worker only while paused,
// when it is idle. See debugSession.ts for the state machine.

import type { BreakpointResolution, DebugBreakpoint } from './breakpoints';
import type { DebugWatchpoint } from './watchpoint';

export type { BreakpointResolution, DebugBreakpoint, DebugWatchpoint };

export interface DebugLocation {
  function: string | null;
  file: string | null;
  line: number | null;
  alternateLines: number[];
}

/** One frame of the s0/ra-chain heuristic (Phase 5 call stack).
 *  Frame 0 is the current PC; caller frames carry the return
 *  address in `pc` and the call instruction in `callSitePc`
 *  (location resolves the call site, i.e. the calling line).
 *  `s0` is the frame pointer the walk used for this frame.
 *  There are no per-frame registers: the snapshot registers are
 *  the current frame's only. */
export interface DebugFrame {
  index: number;
  pc: number;
  callSitePc: number | null;
  s0: number;
  current: boolean;
  location: DebugLocation | null;
}

export type CallStackEndReason =
  | 'ra-zero'
  | 's0-zero'
  | 's0-invalid'
  | 's0-nonmonotonic'
  | 'ra-outside-ram'
  | 'depth-cap'
  | 'sba-failed';

export interface DebugCallStack {
  frames: DebugFrame[];
  /** Why the walk stopped; always stated, never a silently
   *  short stack presented as complete. */
  endReason: CallStackEndReason;
  /** Offending s0/ra value for the invalid/nonmonotonic/outside
   *  reasons, the frame cap for depth-cap, else null. */
  endValue: number | null;
}

export interface DebugSnapshot {
  /** Pause PC. JS number: exact below 2^53 (the stated bound;
   *  ring v2 carries pc lo/hi, the worker combines them). */
  pc: number;
  /** Ring cause: 0 timed, 1 breakpoint/ebreak, 2 halt/resethalt,
   *  3 step-complete, 4 done, 5 timeout, 6 trap, 7 aborted,
   *  8 watchpoint. */
  cause: number;
  /** Shim dcsr.cause at a pause (-1 when unknown/terminal). */
  shimCause: number;
  hitId: number;
  /** Address in the hit slot, or null when hitId is not a slot. */
  hitAddress: number | null;
  /** Watchpoint hit (cause 8): watched address and the store
   *  data (ring[52]/[51]), read at the pause. WP-as-halt-entry:
   *  the store has retired and pc is the next instruction.
   *  Null for every other cause. */
  watchpointHit: {
    address: number;
    /** Store data as a number: exact for RV32; for RV64 values
     *  at/above 2^53 it is approximate — use dataHex. */
    data: number;
    /** Exact 64-bit store data, `0x` + 16 hex digits. Ring v2
     *  (Verilator/RV64) only; absent on the Icarus path. */
    dataHex?: string;
  } | null;
  countInstr: number;
  timePs: number;
  seq: number;
  /** Register low halves (full values on RV32). Kept for UI
   *  compatibility; on RV64 use regsHex for exact values. */
  regs: number[];
  /** Exact 64-bit registers, `0x` + 16 hex digits each (x0 is
   *  all-zero). Ring v2 (Verilator/RV64) only; absent on the
   *  Icarus path, where `regs` is already exact. */
  regsHex?: string[];
  location: DebugLocation | null;
  /** s0/ra call stack walked while paused; null at a terminal
   *  state (SBA reads are paused-only). */
  callStack: DebugCallStack | null;
}

export type EntryMode = 'breakpoint' | 'reset-halt';

/** One memory-view window read via SBA while paused (Phase 5
 *  memory view). `bytes[i]` is null when that byte is unreadable
 *  (outside design RAM or an SBA error) — never a fabricated 0.
 *  `error` states the SBA failure for a fully unreadable window,
 *  or the partial-coverage note for a window straddling the RAM
 *  end. */
export interface DebugMemoryWindow {
  base: number;
  size: number;
  bytes: (number | null)[];
  error: string | null;
  /** sbcs.sberror from the failing access, when one was issued. */
  sberror: number | null;
}

/** Result of one memory edit: the value written and the value
 *  read back through SBA. `ok` only when the write succeeded and
 *  the readback equals the written value. */
export interface DebugMemoryWrite {
  address: number;
  size: 1 | 4;
  value: number;
  readback: number | null;
  ok: boolean;
  error: string | null;
  sberror: number | null;
}

/** Result of one register poke (abstract Access Register
 *  command, regno 0x1000+reg) with abstract-read readback.
 *  `valueHex`/`readbackHex` are exact (`0x` + 8 digits RV32,
 *  16 digits RV64) — never JS numbers, so RV64 values at/above
 *  2^53 stay exact. `ok` only when the write command succeeded
 *  (cmderr=0) and the readback equals the written value.
 *  `cmderr` is abstractcs.cmderr from the failing command. */
export interface DebugRegisterWrite {
  reg: number;
  valueHex: string;
  readbackHex: string | null;
  ok: boolean;
  error: string | null;
  cmderr: number | null;
}

/** One disassembly row (Phase 5 disassembly, vendored rv-isa
 *  decoder in host_sym). `text` is mnemonic + operands; it is
 *  null for an illegal encoding or an unreadable word — never a
 *  fabricated mnemonic. `error` names the honest failure:
 *  illegal encoding, legal only on the other base
 *  (needs-rv64 / only-rv32, text shows that base's decode), or
 *  unreadable (outside design RAM / SBA error). `substituted`
 *  marks the UI-13 ORIG substitution: the word in memory is a
 *  patched ebreak and the row shows the original instruction
 *  from the DM ORIG slot instead. */
export interface DebugDisasmRow {
  address: number;
  /** Raw instruction bits as read (halfword zero-extended when
   *  len is 2); null when unreadable. */
  word: number | null;
  len: 2 | 4;
  mnemonic: string | null;
  text: string | null;
  error: 'illegal' | 'needs-rv64' | 'only-rv32' | 'unreadable' | null;
  /** Function name when this address is a known function entry. */
  label: string | null;
  location: DebugLocation | null;
  current: boolean;
  substituted: boolean;
  /** The ORIG word shown instead of the patched ebreak. */
  origWord: number | null;
}

/** One disassembly window read via SBA while paused. In follow
 *  mode the window is built around the pause PC (context before
 *  it when decode-forward from PC-64 lands exactly on PC);
 *  a go-to address decodes forward from there. */
export interface DebugDisassembly {
  /** Address of the first row. */
  base: number;
  /** Pause PC the window was built for. */
  pc: number;
  rows: DebugDisasmRow[];
  /** SBA failure note for unreadable rows, when one was issued. */
  error: string | null;
  sberror: number | null;
}

/** What the session ELF actually provides (item 5.3 detection):
 *  DWARF line info, function symbols only, or neither. */
export type ElfMode = 'source' | 'function' | 'address';

// ---- main -> DM worker ----
export type DmWorkerRequest =
  | {
      type: 'init';
      ringSab: SharedArrayBuffer;
      /** BP-table SAB: 32 PC slots + generation at [32], shared
       *  host DM <-> sim worker (ring has no free slots). */
      bpSab: SharedArrayBuffer;
      dmBytes: ArrayBuffer;
      symBytes: ArrayBuffer | null;
      elfBytes: ArrayBuffer | null;
      entryPc: number;
      entryMode: EntryMode;
      breakpoints: DebugBreakpoint[];
      /** The one write watchpoint armed at entry (ring[50] is
       *  stored before the sim starts, so a write before the
       *  entry pause is caught too). Null = none. */
      watchpoint: DebugWatchpoint | null;
      /** Ring-v2 session (Verilator or ratchet; 192 slots, BP
       *  SAB 96): present only for a ring-v2 debug session.
       *  Entry is always reset-halt (pause at e_entry; no
       *  entry breakpoint slot is consumed) regardless of
       *  `entryMode`. ramBase/ramSize bound SBA, the call-stack
       *  walk, and memory/disassembly ranges. Addresses are JS
       *  numbers, exact below 2^53. Absent = Icarus ring v1,
       *  behaviour unchanged. */
      verilator?: { xlen: 32 | 64; ramBase: number; ramSize: number };
    }
  | { type: 'set-breakpoints'; breakpoints: DebugBreakpoint[] }
  // Live watchpoint change: posted only while paused (the
  // module re-reads ring[50] on resume); the session queues it
  // while running, like breakpoint updates.
  | { type: 'set-watchpoint'; watchpoint: DebugWatchpoint | null }
  | { type: 'wait-entry' }
  | { type: 'resume' }
  | { type: 'step' }
  | { type: 'step-over' }
  | { type: 'abort' }
  // Memory view: posted only while paused (the worker blocks in
  // dm_wait_pause while running; a queued message would execute
  // at the next pause, which is never what the user asked for).
  | { type: 'read-memory'; id: number; address: number; size: number }
  | { type: 'write-memory'; id: number; address: number; size: 1 | 4; value: number }
  // Register poke: same paused-only rule. valueHex exact hex
  // (8 digits RV32 / up to 16 RV64); worker validates width.
  | { type: 'write-register'; id: number; reg: number; valueHex: string }
  // Disassembly: same paused-only rule. address null = follow
  // the pause PC; an explicit address decodes forward from there.
  | { type: 'read-disassembly'; id: number; address: number | null };

// ---- DM worker -> main ----
export type DmWorkerEvent =
  | {
      type: 'ready';
      symLoaded: boolean;
      elfMode: ElfMode;
      detail: string;
      /** Actual entry mode after breakpoint resolution: 32 enabled
       *  non-entry breakpoints leave no slot for the entry BP, so
       *  entry falls back to reset-halt (grills 3+5). */
      entryMode: EntryMode;
      entryFallbackSlotsFull: boolean;
      breakpointResolutions: BreakpointResolution[];
    }
  | { type: 'breakpoints'; breakpointResolutions: BreakpointResolution[]; detail: string }
  | { type: 'pause'; snapshot: DebugSnapshot; entry: boolean; detail: string }
  | { type: 'terminal'; snapshot: DebugSnapshot }
  | { type: 'timeout'; phase: string; detail: string }
  | { type: 'refused'; command: string; rc: number; detail: string; snapshot?: DebugSnapshot }
  | { type: 'memory'; id: number; window: DebugMemoryWindow }
  | { type: 'memory-write'; id: number; result: DebugMemoryWrite }
  // snapshot present on success: same pause, registers (and the
  // s0/ra call stack) refreshed from the DM cache after the poke.
  | { type: 'register-write'; id: number; result: DebugRegisterWrite; snapshot?: DebugSnapshot }
  | { type: 'disassembly'; id: number; disassembly: DebugDisassembly }
  | { type: 'error'; message: string };

// ---- main -> sim worker ----
/** Icarus debug sim: vvp design + dbg_vpi side module. */
export interface SimWorkerRunRequest {
  type: 'run';
  baseUrl: string;
  ringSab: SharedArrayBuffer;
  designBytes: ArrayBuffer;
  firmwareHexBytes: ArrayBuffer;
  dbgVpiBytes: ArrayBuffer;
  timeoutCycles: number;
  /** Waveform snapshot on halt (auto-flush), live: dedicated
   *  options SAB shared host<->sim worker; Int32[0] is the
   *  checkbox state. The host writes it immediately on toggle
   *  (even while the sim worker is blocked in Atomics.wait) and
   *  the dbg_vpi EM_JS hook reads it at each pause, so toggling
   *  mid-session applies at the next qualifying pause — no
   *  restart. The dbg_vpi module posts an 'fst-snapshot' (or
   *  'fst-snapshot-note') event at every pause except
   *  step-complete while Int32[0] is set. */
  optionsSab: SharedArrayBuffer;
  /** BP-table SAB (32 PC slots + generation), exposed to the
   *  dbg_vpi module as globalThis.__dbg_bp. */
  bpSab: SharedArrayBuffer;
}

/** Ring-v2 debug sim (phase 4; Verilator or ratchet):
 *  `designBytes` is
 *  build/sim-debug.wasm (the debug harness variant with
 *  env.ring_* and env.bp_load imports — their presence is the
 *  debug-capable artifact check), `firmwareHexBytes` the
 *  firmware hex seeded into RAM at ramBase. Ring SAB is v2
 *  (192 Int32), BP SAB is 96 Int32 (lo [0..31], generation
 *  [32], hi [33..64]); optionsSab carries the same live
 *  snapshot checkbox as the Icarus path. UART stdout streams
 *  as 'stdout' events to the Simulate tab. */
export interface SimWorkerRunVerilatorRequest {
  type: 'run-verilator';
  baseUrl: string;
  ringSab: SharedArrayBuffer;
  bpSab: SharedArrayBuffer;
  optionsSab: SharedArrayBuffer;
  /** sim-debug.wasm bytes. */
  designBytes: ArrayBuffer;
  firmwareHexBytes: ArrayBuffer;
  timeoutCycles: number;
  /** Session geometry, when the sim worker needs it (firmware
   *  seeding / ring publication); the DM worker publishes
   *  ram base/size/entry into ring [112..117] itself. */
  verilator?: {
    xlen: 32 | 64;
    ramBase: number;
    ramSize: number;
    entryPc: number;
  };
}

export type SimWorkerRequest =
  | SimWorkerRunRequest
  | SimWorkerRunVerilatorRequest;

// ---- sim worker -> main ----
export type SimWorkerEvent =
  | { type: 'stdout'; text: string }
  | { type: 'stderr'; text: string }
  // Posted by the dbg_vpi module itself (EM_JS) from the sim
  // worker at a pause, before it blocks in Atomics.wait, only
  // when the live options SAB checkbox state was set and the
  // pause cause is not
  // step-complete (3). `dump` is the raw MEMFS dump.fst prefix
  // (ends with an in-progress SKIP block or a partial block);
  // `sidecar` is the geometry+blackout+hierarchy finalization
  // blocks. `endTimePs` is the last flushed section end and may
  // lag `haltTimePs` — the synthesized waveform ends at
  // endTimePs, never claim otherwise.
  // Verilator sessions reuse this event with different payload
  // semantics: `dump` is a COMPLETE FST file (flushed at the
  // pause) and `sidecar` is empty (zero bytes) — no synthesis
  // step; endTimePs == haltTimePs.
  | {
      type: 'fst-snapshot';
      cause: number;
      seq: number;
      haltTimePs: number;
      endTimePs: number;
      dump: ArrayBuffer;
      sidecar: ArrayBuffer;
    }
  // The module declined to snapshot this pause (dump too large
  // to post, or snapshot unavailable); `detail` states why and
  // `size` carries the dump size for 'too-large' when known.
  | {
      type: 'fst-snapshot-note';
      kind: 'too-large' | 'unavailable';
      detail: string;
      size?: number;
    }
  | { type: 'done'; rc: number; fst: ArrayBuffer | null }
  | { type: 'error'; message: string };
