// Debug session manager (Phase 5 item 5.1): the core loop in the
// real client against the scratch artifacts.
//
// Shape (grills 1-7, 2026-12-11): one main-module vvp for batch
// and debug; dbg_vpi.wasm side module fetched only when a debug
// session starts and loaded via -m; entry breakpoint at the ELF
// e_entry (reset-halt fallback without a usable ELF); entry via
// DM/ring, simulation finish timeout via the TB plusarg; project
// compile defaults for design + ELF (the generic picker is item
// 5.3 — DebugSessionOptions is where it will feed in); ELF is the
// firmware source, RAM hex derived from it.
//
// Artifacts (scratch builds copied into the client tree):
//   public/icarus/vvp.js + vvp.wasm  main-module simulator
//     (spike-dynload/out; replaces the stock vvp — batch runs the
//     same simulator without ever fetching debug code)
//   public/debug/dbg_vpi.wasm        VPI side module (15,760 B)
//   public/debug/host_dm.wasm        host DM (99,520 B)
//   public/debug/host_sym.wasm       symbol layer + disassembly
//                                    (348,254 B; vendored rv-isa
//                                    decoder, see THIRD-PARTY-NOTICES.txt)
// Item 2.3 productionization (clean rebuild, in-vvp ABI-version
// check) is still owed; here the client checks presence + wasm
// magic at fetch time and records that gap.

import * as projectService from '../sim/projectService';
import * as projectStore from '../sim/projectStore';
import { elfToHex, parseElfEntry } from '../sim/elfToHex';
import { synthesizeSnapshot } from './fstSnapshot';
import type {
  BreakpointResolution,
  DebugBreakpoint,
  DebugDisassembly,
  DebugMemoryWindow,
  DebugMemoryWrite,
  DebugRegisterWrite,
  DebugSnapshot,
  DebugWatchpoint,
  DmWorkerEvent,
  ElfMode,
  EntryMode,
  SimWorkerEvent,
} from './protocol';

export type { ElfMode };

/** Where a picker artifact comes from (item 5.3): a project file
 *  (compile outputs by default), an explicit user-chosen upload,
 *  or no ELF at all (firmware-hex fallback, address-only). */
export type DebugArtifactSource =
  | { kind: 'project'; path: string }
  | { kind: 'upload'; name: string; bytes: Uint8Array }
  | { kind: 'none' };

export function artifactLabel(src: DebugArtifactSource): string {
  return src.kind === 'project' ? src.path
    : src.kind === 'upload' ? `upload:${src.name}` : '(none)';
}

export type DebugStatus =
  | 'idle' | 'starting' | 'running' | 'paused' | 'stopping'
  | 'finished' | 'trapped' | 'timeout' | 'dm-timeout'
  | 'stopped' | 'project-closed' | 'error';

export interface DebugState {
  status: DebugStatus;
  projectName: string | null;
  designPath: string;
  elfPath: string;
  /** Picker selection identity; Restart with a changed selection
   *  starts a fresh session instead of reusing the old artifacts. */
  selectionKey: string;
  /** Detected ELF capability (source/function/address). */
  elfMode: ElfMode | null;
  entryPc: number | null;
  entryMode: EntryMode | null;
  /** Entry fell back to reset-halt because 32 enabled user
   *  breakpoints took every slot (grills 3+5). */
  entryFallbackSlotsFull: boolean;
  breakpointResolutions: BreakpointResolution[];
  /** User breakpoints whose address the current pause hit. */
  hitBreakpointIds: string[];
  /** A watchpoint change made while running, queued until the
   *  next pause (the module re-reads ring[50] on resume). The
   *  tab states it instead of pretending it is already armed. */
  watchpointPending: boolean;
  snapshot: DebugSnapshot | null;
  detail: string;
  /** Increments on every pause; drives source reveal/highlight. */
  pauseSeq: number;
  /** Memory-view window (Phase 5): last SBA read while paused.
   *  `stale` once execution resumes or terminates — the bytes
   *  are then last-pause data and the pane labels them so.
   *  `changed` lists byte indices differing from the previous
   *  window at the same base/size (diff vs previous pause, or
   *  vs pre-edit bytes after a write refresh). */
  memory: (DebugMemoryWindow & {
    pauseSeq: number;
    stale: boolean;
    changed: number[];
  }) | null;
  /** Last memory edit result with its SBA readback. */
  memoryWrite: DebugMemoryWrite | null;
  /** Last register poke result with its abstract-read readback.
   *  Cleared when execution leaves the pause it was made at. */
  registerWrite: DebugRegisterWrite | null;
  /** Disassembly window (Phase 5): last SBA read while paused,
   *  around the pause PC in follow mode or at a go-to address.
   *  `stale` once execution resumes or terminates — the rows are
   *  then last-pause data and the pane labels them so. */
  disassembly: (DebugDisassembly & {
    pauseSeq: number;
    stale: boolean;
    followPc: boolean;
  }) | null;
  /** Waveform snapshot on halt (auto-flush): the last snapshot
   *  outcome this session. `endTimePs` is where the registered
   *  waveform actually ends (last flushed section) and may lag
   *  `haltTimePs`; `note` is non-null when the last pause
   *  produced no snapshot (too large / unavailable / synthesis
   *  failed) — the previous snapshot's times are then preserved
   *  so the tab can say what the waveform still shows. Null
   *  until the first snapshot event (feature off, or no
   *  qualifying pause yet). Reset on start. */
  fstSnapshot: {
    endTimePs: number;
    haltTimePs: number;
    seq: number;
    sizeBytes: number;
    note: string | null;
  } | null;
  /** Phase 4: this session runs a Verilator sim-debug.wasm
   *  (ring v2, RV64 regs as hex, RAM poke cache caveat in the
   *  memory pane). False for Icarus sessions and for ratchet
   *  ring-v2 sessions (RV32, RAM at 0, no cache caveat). */
  verilatorDebug: boolean;
}

export interface DebugSessionOptions {
  projectName: string;
  /** Generic picker (item 5.3). Defaults: project compile outputs
   *  build/sim.vvp + build/hello.elf, so Debug stays one click. */
  designSource?: DebugArtifactSource;
  elfSource?: DebugArtifactSource;
  selectionKey?: string;
  firmwareHexPath?: string;
  /** TB watchdog limit in non-debug cycles (+timeout_cycles). */
  timeoutCycles?: number;
  /** User breakpoints armed at entry (item 5.2). */
  breakpoints?: DebugBreakpoint[];
  /** The one write watchpoint armed at entry (Phase 5 final
   *  item); separate mechanism, consumes no breakpoint slot. */
  watchpoint?: DebugWatchpoint | null;
  /** Waveform snapshot on halt (auto-flush): register a
   *  waveform ending at the last flushed section at every pause
   *  (step-complete via host-debounced request). Initial
   *  checkbox state; toggling
   *  mid-session applies live via the options SAB
   *  (updateFstSnapshotOnHalt). */
  fstSnapshotOnHalt?: boolean;
}

const LIVE: DebugStatus[] = ['starting', 'running', 'paused', 'stopping'];
const RAM_SIZE = 131072;
const DEFAULT_TIMEOUT_CYCLES = 1000000;

type Listener = (s: DebugState) => void;
type WaveformHandler = (fst: Uint8Array, fstName: string, projectName: string) => void;
/** Debug UART output routing: App line-buffers worker chunks into
 *  the shared message Console. 'start' fires once per session
 *  start; 'output' carries raw worker stdout/stderr chunks. */
export type DebugConsoleEvent =
  | { type: 'start'; projectName: string }
  | { type: 'output'; projectName: string; stream: 'stdout' | 'stderr'; text: string };
type ConsoleHandler = (e: DebugConsoleEvent) => void;

function baseUrl(): string {
  const base = import.meta.env.BASE_URL || '/';
  const url = new URL(base, window.location.href).href;
  return url.endsWith('/') ? url : url + '/';
}

async function fetchDebugArtifact(name: string): Promise<ArrayBuffer> {
  const res = await fetch(`${baseUrl()}debug/${name}`, { cache: 'no-cache' });
  if (!res.ok) throw new Error(`debug artifact ${name}: HTTP ${res.status}`);
  const buf = await res.arrayBuffer();
  const magic = new Uint8Array(buf.slice(0, 4));
  if (buf.byteLength < 8 || magic[0] !== 0x00 || magic[1] !== 0x61 ||
      magic[2] !== 0x73 || magic[3] !== 0x6d) {
    throw new Error(`debug artifact ${name}: not a wasm module (${buf.byteLength} bytes)`);
  }
  return buf;
}

// ---- Phase 4 ring-v2 debug helpers (Verilator + ratchet) ----

/** Env imports a sim-debug.wasm must carry (the ring-v2 debug
 *  harness transport, harness_debug.cpp for Verilator and the
 *  equivalent ratchet harness). Presence is the
 *  debug-capable-artifact detection; absence is a named
 *  missing-contract refusal at session start. */
const REQUIRED_DEBUG_IMPORTS = [
  'ring_load', 'ring_store', 'ring_wait', 'ring_notify',
  'bp_load', 'options_load', 'fst_snapshot',
];

interface ElfInfo {
  xlen: 32 | 64;
  entry: number;
  /** PT_LOAD extent [minVaddr, maxEnd). */
  minVaddr: number;
  maxEnd: number;
}

function parseElfInfo(bytes: Uint8Array): ElfInfo {
  if (bytes.length < 64 || bytes[0] !== 0x7f || bytes[1] !== 0x45 ||
      bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw new Error('not an ELF file');
  }
  if (bytes[5] !== 1) throw new Error('only little-endian ELF is supported');
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const cls = bytes[4];
  if (cls !== 1 && cls !== 2) throw new Error(`bad ELF class ${cls}`);
  const entry = parseElfEntry(bytes);
  const phoff = cls === 1 ? dv.getUint32(28, true) : Number(dv.getBigUint64(32, true));
  const phentsize = dv.getUint16(cls === 1 ? 42 : 54, true);
  const phnum = dv.getUint16(cls === 1 ? 44 : 56, true);
  let minVaddr = Infinity;
  let maxEnd = 0;
  for (let i = 0; i < phnum; i++) {
    const off = phoff + i * phentsize;
    if (off + phentsize > bytes.length) break;
    const pType = dv.getUint32(off, true);
    if (pType !== 1) continue; // PT_LOAD
    const vaddr = cls === 1
      ? dv.getUint32(off + 8, true) : Number(dv.getBigUint64(off + 16, true));
    const memsz = cls === 1
      ? dv.getUint32(off + 20, true) : Number(dv.getBigUint64(off + 40, true));
    if (memsz === 0) continue;
    if (vaddr < minVaddr) minVaddr = vaddr;
    if (vaddr + memsz > maxEnd) maxEnd = vaddr + memsz;
  }
  if (!Number.isFinite(minVaddr)) throw new Error('ELF has no PT_LOAD segments');
  return { xlen: cls === 2 ? 64 : 32, entry, minVaddr, maxEnd };
}

function deriveRamGeometry(
  info: ElfInfo,
  hintBase: number,
  hintSize: number,
): { ramBase: number; ramSize: number } {
  const hasHint = hintSize > 0;
  const ramBase = hasHint ? hintBase : Math.floor(info.minVaddr / 0x1000) * 0x1000;
  const extent = info.maxEnd - ramBase;
  const ramSize = hasHint
    ? hintSize
    : Math.max(1024 * 1024, Math.ceil(extent / 65536) * 65536);
  return { ramBase, ramSize };
}

/** Ratchet-shaped project: backend setting, or the seeded
 *  what-ratchet/ tree (a Makefile project that seeded the
 *  ratchet sources without recording the backend). */
function isRatchetProject(projectName: string): boolean {
  const proj = projectService.getCurrent();
  return !!proj && proj.name === projectName &&
    (proj.manifest.backend === 'ratchet' ||
      (proj.tree ?? []).some((e) => e.path === 'what-ratchet' ||
        e.path.startsWith('what-ratchet/')));
}

async function readMakefileText(
  proj: NonNullable<ReturnType<typeof projectService.getCurrent>>,
): Promise<string | null> {
  for (const path of ['Makefile', 'makefile']) {
    const open = proj.explorerFiles.find((f) => f.path === path);
    const content = open?.content
      ? open.content
      : await projectStore.readProjectFile(proj.name, path);
    if (content !== null) return content;
  }
  return null;
}

class DebugSessionManager {
  private state: DebugState = {
    status: 'idle',
    projectName: null,
    designPath: 'build/sim.vvp',
    elfPath: 'build/hello.elf',
    selectionKey: '',
    elfMode: null,
    entryPc: null,
    entryMode: null,
    entryFallbackSlotsFull: false,
    breakpointResolutions: [],
    hitBreakpointIds: [],
    watchpointPending: false,
    snapshot: null,
    detail: '',
    pauseSeq: 0,
    memory: null,
    memoryWrite: null,
    registerWrite: null,
    disassembly: null,
    fstSnapshot: null,
    verilatorDebug: false,
  };
  private listeners = new Set<Listener>();
  private waveformHandler: WaveformHandler | null = null;
  private consoleHandler: ConsoleHandler | null = null;
  private generation = 0;
  private dmWorker: Worker | null = null;
  private simWorker: Worker | null = null;
  private ring: Int32Array | null = null;
  /** Halt tapped during 'starting' before the ring existed
   *  (build window): queued and applied at ring creation, where
   *  the entry pause satisfies it -- never silently dropped. */
  private haltIntentQueued = false;
  /** Live debug options SAB shared with the sim worker;
   *  Int32[0] = waveform-snapshot checkbox. The host writes it
   *  on toggle (works while the sim worker is blocked in
   *  Atomics.wait); dbg_vpi reads it at each pause. */
  private options: Int32Array | null = null;
  private lastOptions: DebugSessionOptions | null = null;
  private stopReason: 'stopped' | 'project-closed' | 'dm-timeout' | null = null;
  private stopRequested = false;
  private dmTerminal = false;
  private simDone = false;
  private breakpoints: DebugBreakpoint[] = [];
  private breakpointSyncPending = false;
  private watchpoint: DebugWatchpoint | null = null;
  private watchpointSyncPending = false;
  /** Final-'done' waveform registered. Snapshots never set
   *  this: the final FST must always register and replace any
   *  snapshot, however many snapshots preceded it. */
  private waveformSent = false;
  /** Trailing-edge timer (350 ms) for step-complete waveform
   *  snapshots: rapid/hold-to-step coalesces to one snapshot of
   *  the latest pause instead of a flush+transfer per step; a
   *  deliberate single step updates the wave ~350 ms after the
   *  pause. */
  private stepSnapshotTimer: ReturnType<typeof setTimeout> | null = null;
  private missingWiring = new Set<string>();
  private missingWiringTimer: ReturnType<typeof setTimeout> | null = null;
  private timers: ReturnType<typeof setTimeout>[] = [];
  /** Last requested memory window; re-read at every pause so the
   *  pane refreshes without the user asking. Kept across
   *  sessions (bytes are cleared on start). */
  private memoryRequest: { address: number; size: number } | null = null;
  private memorySeq = 0;
  /** Disassembly go-to address; null follows the pause PC
   *  (the default). Re-read at every pause; an explicit go-to
   *  detaches and stays detached across pauses until the pc
   *  button reattaches. Reset to following on every session
   *  start/Restart, so a new session always tracks the PC. */
  private disasmAddress: number | null = null;
  /** Phase 4 Verilator session: addresses are not truncated to
   *  32 bits (RAM at 0x8000_0000, RV64). Mirrors
   *  state.verilatorDebug for the address-normalizing methods. */
  private verilatorSession = false;
  /** Aborts an in-flight sim-debug.wasm build (make debug /
   *  backend compile) when Stop lands during 'starting'. */
  private buildAbort: AbortController | null = null;

  getState(): DebugState {
    return this.state;
  }

  isLive(): boolean {
    return LIVE.includes(this.state.status);
  }

  subscribe(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  setWaveformHandler(fn: WaveformHandler | null): void {
    this.waveformHandler = fn;
  }

  setConsoleHandler(fn: ConsoleHandler | null): void {
    this.consoleHandler = fn;
  }

  private set(patch: Partial<DebugState>): void {
    this.state = { ...this.state, ...patch };
    for (const l of this.listeners) l(this.state);
  }

  private appendConsole(stream: 'stdout' | 'stderr', text: string): void {
    if (this.state.projectName) {
      this.consoleHandler?.({
        type: 'output', projectName: this.state.projectName, stream, text,
      });
    }
  }

  private later(ms: number, fn: () => void): void {
    this.timers.push(setTimeout(fn, ms));
  }

  private clearTimers(): void {
    for (const t of this.timers) clearTimeout(t);
    this.timers = [];
  }

  private cleanupWorkers(): void {
    this.cancelStepSnapshot();
    this.clearTimers();
    if (this.missingWiringTimer) clearTimeout(this.missingWiringTimer);
    this.missingWiringTimer = null;
    this.dmWorker?.terminate();
    this.simWorker?.terminate();
    this.dmWorker = null;
    this.simWorker = null;
    this.ring = null;
    this.options = null;
  }

  async start(options: DebugSessionOptions): Promise<void> {
    if (this.isLive()) return;
    const gen = ++this.generation;
    this.lastOptions = options;
    this.breakpoints = options.breakpoints ?? this.breakpoints;
    this.breakpointSyncPending = false;
    if (options.watchpoint !== undefined) this.watchpoint = options.watchpoint;
    this.watchpointSyncPending = false;
    this.disasmAddress = null;
    this.stopReason = null;
    this.stopRequested = false;
    this.haltIntentQueued = false;
    this.dmTerminal = false;
    this.simDone = false;
    this.waveformSent = false;
    this.missingWiring = new Set();
    const designSource = options.designSource ?? { kind: 'project', path: 'build/sim.vvp' } as const;
    const elfSource = options.elfSource ?? { kind: 'project', path: 'build/hello.elf' } as const;
    this.set({
      status: 'starting',
      projectName: options.projectName,
      designPath: artifactLabel(designSource),
      elfPath: artifactLabel(elfSource),
      selectionKey: options.selectionKey ?? '',
      elfMode: null,
      entryPc: null,
      entryMode: null,
      entryFallbackSlotsFull: false,
      breakpointResolutions: [],
      hitBreakpointIds: [],
      watchpointPending: false,
      snapshot: null,
      detail: '',
      pauseSeq: 0,
      memory: null,
      memoryWrite: null,
      registerWrite: null,
      disassembly: null,
      fstSnapshot: null,
      // Known from the picked artifact before async detection:
      // register width / placeholders are RV64 from the first
      // 'starting' frame, not only after runStartRingV2 — except
      // ratchet projects, whose ring-v2 session is RV32.
      verilatorDebug: designSource.kind === 'project' &&
        (designSource.path === 'build/sim-debug.wasm' ||
          designSource.path === 'build/sim.wasm') &&
        !isRatchetProject(options.projectName),
    });
    this.verilatorSession = false;
    this.consoleHandler?.({ type: 'start', projectName: options.projectName });
    try {
      await this.runStart(gen, options);
    } catch (e: any) {
      if (gen !== this.generation) return;
      this.cleanupWorkers();
      this.set({ status: 'error', detail: String(e?.message ?? e) });
    }
  }

  private async runStart(gen: number, options: DebugSessionOptions): Promise<void> {
    // C910 C1 is simulate-only: its debug unit is the proprietary
    // HAD, not RISC-V Sdext, so there is no dbg_* port contract to
    // build against yet (phase C3). A C910 Makefile project without
    // a `debug` target refuses by name here — before the picker /
    // Icarus fallthrough below and before the SAB check, which is
    // not the reason this project cannot debug. Detection is the
    // project name or a Makefile mention (the c910-hello example
    // carries both); a Makefile that gains a real `debug` target
    // (C3) passes through to the normal Makefile debug path.
    {
      const proj = projectService.getCurrent();
      if (proj && proj.name === options.projectName &&
          (proj.tree ?? []).some(
            (e) => e.path === 'Makefile' || e.path === 'makefile')) {
        const makefile = await readMakefileText(proj);
        const c910 = /c910/i.test(proj.name) ||
          (makefile !== null && /c910/i.test(makefile));
        // Same target shape shellService.makeGoalForButton accepts
        // for `make debug` (single target name, not `debug :=`).
        const hasDebugTarget = makefile !== null &&
          /^debug\s*:(?![=])/m.test(makefile);
        if (c910 && !hasDebugTarget) {
          throw new Error(
            'C910 debug is not available in C1 (simulate-only): ' +
            'the C910 debug unit is the proprietary HAD, not ' +
            'RISC-V Sdext, and this Makefile has no `debug` target ' +
            'building build/sim-debug.wasm — HAD debug is phase C3. ' +
            'Use Compile/Simulate and the waveform tab');
        }
      }
    }
    if (typeof SharedArrayBuffer === 'undefined' || !window.crossOriginIsolated) {
      throw new Error(
        'SharedArrayBuffer unavailable: this browser did not grant cross-origin isolation, ' +
        'so debug cannot halt/step. In-app browsers (Android WebView) deny isolation even ' +
        'with COOP/COEP headers — open this site in Chrome (or another full browser) to debug. ' +
        'Compile/Simulate/Wave are unaffected.',
      );
    }
    const designSource = options.designSource ?? { kind: 'project', path: 'build/sim.vvp' } as const;
    const elfSource = options.elfSource ?? { kind: 'project', path: 'build/hello.elf' } as const;
    const hexPath = options.firmwareHexPath ?? 'build/firmware.hex';
    // Default design = a project compile output: build/sim.vvp
    // (Icarus) or the Verilator artifacts build/sim-debug.wasm /
    // build/sim.wasm (picker defaults for Verilator-shaped
    // projects; sim.wasm pre-dates the first debug build). All
    // route through the artifact detection below.
    const isDefaultDesign = designSource.kind === 'project' &&
      (designSource.path === 'build/sim.vvp' ||
        designSource.path === 'build/sim-debug.wasm' ||
        designSource.path === 'build/sim.wasm');
    const isDefaultElf = elfSource.kind === 'project' &&
      elfSource.path === 'build/hello.elf';

    const readSource = async (src: DebugArtifactSource): Promise<Uint8Array | null> =>
      src.kind === 'project'
        ? projectStore.readProjectBytes(options.projectName, src.path)
        : src.kind === 'upload' ? src.bytes : null;

    // Ring-v2 debug detection (default design picker only; an
    // explicitly picked .vvp always takes the Icarus path):
    // ratchet Makefile projects, Verilator backend Tier A cva6,
    // or a Makefile project whose Makefile/tree is
    // Verilator-shaped. Scope is CVA6 Tier A + Makefile (G-D9)
    // + ratchet Makefile: other shapes refuse by name, never
    // fall through to Icarus.
    if (isDefaultDesign) {
      const proj = projectService.getCurrent();
      if (proj && proj.name === options.projectName) {
        const tree = proj.tree ?? [];
        const hasMakefile = tree.some(
          (e) => e.path === 'Makefile' || e.path === 'makefile');
        if (isRatchetProject(options.projectName)) {
          // Ratchet is Makefile-based only: a ratchet project
          // without a Makefile refuses by name (as Compile/
          // Simulate do), never falls through to Icarus. With a
          // Makefile it routes into the same ring-v2 session as
          // Verilator, kind 'ratchet' (RV32, RAM 128 KiB at 0;
          // docs/debug-contract.md "Ratchet backend").
          if (!hasMakefile) {
            throw new Error(
              'ratchet debug needs a Makefile with a `debug` target ' +
              'building build/sim-debug.wasm — ratchet projects are ' +
              'Makefile-based (docs/ratchet-backend.md); add one or ' +
              'use Compile/Simulate');
          }
          return this.runStartRingV2(gen, options, 'ratchet');
        }
        if (!hasMakefile && proj.manifest.backend === 'verilator') {
          if (proj.manifest.verilator.template !== 'cva6') {
            throw new Error(
              'Verilator debug currently supports the CVA6 Tier A ' +
              `template only (this project: template ` +
              `${JSON.stringify(proj.manifest.verilator.template || '(Tier B wrapper)')}) ` +
              '— use Compile/Simulate and the waveform tab');
          }
          return this.runStartRingV2(gen, options, 'backend');
        }
        if (hasMakefile) {
          const makefile = await readMakefileText(proj);
          const verilatorMakefile =
            tree.some((e) => e.path === 'build/sim.wasm' ||
              e.path === 'build/sim-debug.wasm' ||
              e.path === 'what-verilator' || e.path.startsWith('what-verilator/')) ||
            (makefile !== null &&
              /what-verilator|sim-debug\.wasm|build\/sim\.wasm/.test(makefile));
          if (verilatorMakefile) {
            return this.runStartRingV2(gen, options, 'makefile');
          }
        }
      }
    }
    if (designSource.kind === 'project' &&
        (designSource.path === 'build/sim-debug.wasm' ||
          designSource.path === 'build/sim.wasm')) {
      // A sim-debug/sim wasm artifact was picked but detection
      // above did not route it (not a supported ring-v2 shape):
      // refuse by name, never feed wasm to the Icarus path.
      throw new Error(
        `${designSource.path} is a Verilator/ratchet artifact but this ` +
        'project is not a supported debug shape (CVA6 Tier A backend, ' +
        'a Verilator Makefile project, or a ratchet Makefile project, ' +
        'each with a debug target) — pick a .vvp design ' +
        'or use Compile/Simulate');
    }
    let design = await readSource(designSource);
    // Compile-if-stale only for the default project outputs: an
    // explicitly picked design/ELF is used exactly as chosen, and
    // a missing explicit artifact is an honest error, never a
    // silent substitution with the project build.
    const stale = isDefaultDesign
      ? await projectService.isStale().catch(() => false)
      : false;
    if (isDefaultDesign && (!design || stale)) {
      const r = await projectService.compile();
      if (gen !== this.generation) return;
      if (!r.ok) throw new Error(`compile failed: ${r.error ?? 'unknown error'}`);
      design = await readSource(designSource);
    }
    if (!design) {
      throw new Error(
        `no design image at ${artifactLabel(designSource)}` +
        (isDefaultDesign ? ' — compile first' : ' — pick an existing compiled design (.vvp)'));
    }
    if (design.length === 0) {
      throw new Error(`design image at ${artifactLabel(designSource)} is empty`);
    }

    let elf = await readSource(elfSource);
    if (!elf && isDefaultElf && designSource.kind === 'project') {
      // Default ELF missing but the design was picked explicitly:
      // one compile attempt to produce the project outputs, then
      // fall through to the firmware-hex fallback below.
      const r = await projectService.compile().catch(() => null);
      if (gen !== this.generation) return;
      if (r?.ok) elf = await readSource(elfSource);
    }
    if (!elf && elfSource.kind !== 'none' && !isDefaultElf) {
      throw new Error(
        `no ELF at ${artifactLabel(elfSource)} — pick an existing ELF or (none)`);
    }
    let entryPc: number | null = null;
    let entryMode: EntryMode = 'reset-halt';
    let firmwareHex: Uint8Array;
    if (elf) {
      try {
        entryPc = parseElfEntry(elf);
      } catch (e: any) {
        throw new Error(
          `picked ELF ${artifactLabel(elfSource)} is not usable: ${e?.message ?? e}`);
      }
      if (entryPc <= 0 || entryPc >= RAM_SIZE || (entryPc & 3) !== 0) {
        throw new Error(
          `ELF entry 0x${(entryPc >>> 0).toString(16)} is outside the design RAM ` +
          `(0x0-0x${RAM_SIZE.toString(16)}, 4-aligned) — ELF may not match this design`);
      }
      try {
        firmwareHex = new TextEncoder().encode(elfToHex(elf, RAM_SIZE));
      } catch (e: any) {
        throw new Error(
          `cannot derive firmware image from ${artifactLabel(elfSource)}: ${e?.message ?? e}` +
          ' — ELF may not match this design');
      }
      entryMode = 'breakpoint';
    } else {
      const hex = await projectStore.readProjectBytes(options.projectName, hexPath);
      if (!hex) {
        throw new Error(
          `no ELF selected and no firmware hex at ${hexPath} — compile first or pick an ELF`);
      }
      firmwareHex = hex;
      this.set({ elfMode: 'address' });
    }
    if (gen !== this.generation) return;
    this.set({ entryPc, entryMode });

    // Debug code is fetched only now, never for batch Simulate.
    const [dbgVpiBytes, dmBytes, symBytes] = await Promise.all([
      fetchDebugArtifact('dbg_vpi.wasm'),
      fetchDebugArtifact('host_dm.wasm'),
      // host_sym is also the disassembler (vendored rv-isa), so
      // it is fetched even for an ELF-none session; without an
      // ELF the decoder defaults to the RV32 base.
      fetchDebugArtifact('host_sym.wasm'),
    ]);
    if (gen !== this.generation) return;

    const ringSab = new SharedArrayBuffer(64 * 4);
    this.ring = new Int32Array(ringSab);
    this.applyQueuedHaltIntent();
    // Options SAB: [0] waveform-snapshot opt-in, [1] immediate-
    // snapshot request counter (enable-while-paused).
    const optionsSab = new SharedArrayBuffer(8);
    this.options = new Int32Array(optionsSab);
    Atomics.store(this.options, 0, options.fstSnapshotOnHalt ? 1 : 0);
    // BP-table SAB: 32 breakpoint PC slots + generation at [32],
    // written by the host DM, read by the dbg_vpi module.
    const bpSab = new SharedArrayBuffer(33 * 4);

    const dmWorker = new Worker(
      new URL('../../workers/debugDmWorker.ts', import.meta.url),
      { type: 'module' },
    );
    this.dmWorker = dmWorker;
    const ready = new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('DM worker did not become ready')), 15000);
      dmWorker.addEventListener('message', (ev: MessageEvent<DmWorkerEvent>) => {
        if (ev.data.type === 'ready') {
          clearTimeout(timer);
          this.set({
            entryMode: ev.data.entryMode,
            elfMode: ev.data.elfMode,
            entryFallbackSlotsFull: ev.data.entryFallbackSlotsFull,
            breakpointResolutions: ev.data.breakpointResolutions,
            detail: ev.data.detail || this.state.detail,
          });
          resolve();
        } else if (ev.data.type === 'error') {
          clearTimeout(timer);
          reject(new Error(ev.data.message));
        }
      });
    });
    dmWorker.addEventListener('message', (ev: MessageEvent<DmWorkerEvent>) => {
      if (gen === this.generation) this.onDmEvent(gen, ev.data);
    });
    dmWorker.addEventListener('error', (ev) => {
      if (gen === this.generation) this.onWorkerError(gen, `DM worker: ${ev.message}`);
    });
    const elfBuf = elf
      ? (elf.buffer.slice(elf.byteOffset, elf.byteOffset + elf.byteLength) as ArrayBuffer)
      : null;
    dmWorker.postMessage(
      {
        type: 'init',
        ringSab,
        bpSab,
        dmBytes,
        symBytes,
        elfBytes: elfBuf,
        entryPc: entryPc ?? 0,
        entryMode,
        breakpoints: this.breakpoints,
        watchpoint: this.watchpoint,
      },
      [dmBytes, ...(symBytes ? [symBytes] : []), ...(elfBuf ? [elfBuf] : [])],
    );
    await ready;
    if (gen !== this.generation) return;

    const simWorker = new Worker(
      new URL('../../workers/debugSimWorker.ts', import.meta.url),
      { type: 'module' },
    );
    this.simWorker = simWorker;
    simWorker.addEventListener('message', (ev: MessageEvent<SimWorkerEvent>) => {
      if (gen === this.generation) this.onSimEvent(gen, ev.data);
    });
    simWorker.addEventListener('error', (ev) => {
      if (gen === this.generation) this.onWorkerError(gen, `sim worker: ${ev.message}`);
    });
    const designBuf = design.buffer.slice(
      design.byteOffset, design.byteOffset + design.byteLength,
    ) as ArrayBuffer;
    const hexBuf = firmwareHex.buffer.slice(
      firmwareHex.byteOffset, firmwareHex.byteOffset + firmwareHex.byteLength,
    ) as ArrayBuffer;
    simWorker.postMessage(
      {
        type: 'run',
        baseUrl: baseUrl(),
        ringSab,
        designBytes: designBuf,
        firmwareHexBytes: hexBuf,
        dbgVpiBytes,
        timeoutCycles: options.timeoutCycles ?? DEFAULT_TIMEOUT_CYCLES,
        optionsSab,
        bpSab,
      },
      [designBuf, hexBuf, dbgVpiBytes],
    );
    dmWorker.postMessage({ type: 'wait-entry' });
  }

  /** Ring-v2 debug start (Verilator CVA6 Tier A backend,
   *  Verilator Makefile project, or ratchet Makefile project):
   *  build sim-debug.wasm on first Debug start (backend:
   *  toolchain compile with harness_debug.cpp + trace,
   *  OPFS-cached; Makefile kinds: `make debug` convention),
   *  verify the env.ring_* contract by import inspection, derive
   *  the firmware hex from the ELF, and launch DM (ring-v2 mode)
   *  + sim worker (run-verilator). Entry is reset-halt (pause at
   *  e_entry before anything executes; no entry breakpoint
   *  slot). Ratchet geometry is fixed by contract: XLEN 32, RAM
   *  128 KiB at 0, firmware build/hello.elf seeded as
   *  build/firmware.hex (docs/debug-contract.md "Ratchet
   *  backend"). Absent debug target / artifact / imports are
   *  named refusals — never an Icarus fallthrough. */
  private async runStartRingV2(
    gen: number,
    options: DebugSessionOptions,
    kind: 'backend' | 'makefile' | 'ratchet',
  ): Promise<void> {
    const label = kind === 'ratchet' ? 'ratchet' : 'Verilator';
    const proj = projectService.getCurrent();
    if (!proj || proj.name !== options.projectName) {
      throw new Error(`${label} debug: project is not open`);
    }
    // Address non-truncation is a Verilator/RV64 need; ratchet
    // is RV32 with RAM at 0, so addresses normalize as Icarus.
    this.verilatorSession = kind !== 'ratchet';
    this.buildAbort = new AbortController();
    const buildSignal = this.buildAbort.signal;
    // Build progress heartbeat: the Makefile clang++ step is one
    // serial unity invocation that emits nothing for minutes, so
    // 'starting' with a static command line reads as hung (user
    // photo 2026-12-16). Detail carries elapsed time + last log
    // line, refreshed every second; a build exceeding the cap
    // aborts with a named timeout instead of starting forever.
    const BUILD_TIMEOUT_MS = 20 * 60 * 1000;
    const buildStartedAt = Date.now();
    let lastBuildLine = '';
    let buildTimedOut = false;
    const buildDetail = (): string => {
      const secs = Math.floor((Date.now() - buildStartedAt) / 1000);
      const elapsed = secs >= 60
        ? `${Math.floor(secs / 60)}m ${String(secs % 60).padStart(2, '0')}s`
        : `${secs}s`;
      const last = lastBuildLine.length > 160
        ? `${lastBuildLine.slice(0, 160)}…` : lastBuildLine;
      return `building sim-debug.wasm… ${elapsed} elapsed` +
        (last ? ` — ${last}` : '') +
        (this.haltIntentQueued
          ? ' (halt requested — will pause at entry)' : '');
    };
    const noteBuildLine = (text: string): void => {
      const line = text.trim().split('\n').filter(Boolean).pop();
      if (line) lastBuildLine = line;
      if (gen === this.generation) this.set({ detail: buildDetail() });
    };
    const heartbeat = setInterval(() => {
      if (gen !== this.generation) { clearInterval(heartbeat); return; }
      if (this.state.status === 'starting') {
        this.set({ detail: buildDetail() });
      }
    }, 1000);
    const buildTimer = setTimeout(() => {
      buildTimedOut = true;
      this.buildAbort?.abort();
    }, BUILD_TIMEOUT_MS);
    const stopBuildClock = (): void => {
      clearInterval(heartbeat);
      clearTimeout(buildTimer);
    };
    const buildTimeoutError = (): Error => new Error(
      `building sim-debug.wasm timed out after ${BUILD_TIMEOUT_MS / 60000} minutes ` +
      `(last step: ${lastBuildLine.slice(0, 200) || 'none'}) — ` +
      'the build was aborted; Compile first, then Debug, or check the Console');
    this.set({
      // RV64 placeholders / cache caveat are Verilator-only;
      // ratchet shows RV32 registers and RAM-at-0 placeholders.
      verilatorDebug: kind !== 'ratchet',
      designPath: 'build/sim-debug.wasm',
      detail: buildDetail(),
    });
    const manifest = proj.manifest;
    const elfSource = options.elfSource ?? { kind: 'project', path: 'build/hello.elf' } as const;

    const resolveElf = async (): Promise<{ bytes: Uint8Array; path: string }> => {
      if (elfSource.kind === 'upload') {
        return { bytes: elfSource.bytes, path: artifactLabel(elfSource) };
      }
      if (elfSource.kind === 'none') {
        throw new Error(
          `${label} debug needs a firmware ELF (entry, symbols, RAM image) — pick one`);
      }
      const candidates: string[] = [];
      if (elfSource.kind === 'project') candidates.push(elfSource.path);
      if (kind === 'ratchet') {
        // Contract firmware path; no manifest/include fallbacks.
        candidates.push('build/hello.elf');
      } else {
        if (manifest.verilator.firmware) candidates.push(manifest.verilator.firmware);
        candidates.push('build/hello.elf', 'include/firmware/hello.elf');
      }
      for (const path of [...new Set(candidates)]) {
        const bytes = await projectStore.readProjectBytes(options.projectName, path);
        if (bytes && bytes.length > 0) return { bytes, path };
      }
      throw new Error(
        `no firmware ELF found (looked for ${[...new Set(candidates)].join(', ')}) ` +
        (kind === 'ratchet'
          ? '— `make debug` must also build build/hello.elf'
          : '— build the firmware first or set the firmware path in project settings'));
    };

    let design: Uint8Array;
    let elf: { bytes: Uint8Array; path: string };
    try {
    if (kind !== 'backend') {
      const shell = await import('../shell/shellService');
      if (!await shell.hasMakeDebugTarget()) {
        throw new Error(kind === 'ratchet'
          ? 'Makefile has no debug target — ratchet debug runs `make debug` ' +
            'expecting build/sim-debug.wasm with env.ring_* imports ' +
            '(docs/debug-contract.md "Ratchet backend"); ' +
            'add that target or use Compile/Simulate'
          : 'Makefile has no debug target — Verilator debug runs `make debug` ' +
            'expecting build/sim-debug.wasm (harness_debug.cpp, env.ring_* imports); ' +
            'add that target or use Compile/Simulate');
      }
      await projectService.saveAllFiles();
      const r = await shell.runMakeDebugTarget((l) => {
        if (gen !== this.generation) return;
        this.appendConsole(l.stream, l.text + '\n');
        noteBuildLine(l.text);
      }, buildSignal);
      if (gen !== this.generation) return;
      if (!r.ok) {
        const tail = r.lines.slice(-3).map((l) => l.text).join(' | ');
        throw new Error(`make debug failed${tail ? `: ${tail}` : ''}`);
      }
      await projectService.refreshTree().catch(() => undefined);
      const built = await projectStore.readProjectBytes(
        options.projectName, 'build/sim-debug.wasm');
      if (!built || built.length === 0) {
        throw new Error(
          'make debug succeeded but produced no build/sim-debug.wasm — ' +
          'the debug target must build that artifact');
      }
      design = built;
      elf = await resolveElf();
    } else {
      await projectService.saveAllFiles();
      elf = await resolveElf();
      const info0 = parseElfInfo(elf.bytes);
      const geometry0 = deriveRamGeometry(
        info0, manifest.verilator.ramBase, manifest.verilator.ramSize);
      const includeFiles: Array<{ dir: string; name: string; content: string }> = [];
      for (const inc of manifest.includeFiles) {
        const text = await projectStore.readProjectFile(
          options.projectName, projectStore.includeRelPath(inc.dir, inc.name));
        if (text !== null) includeFiles.push({ dir: inc.dir, name: inc.name, content: text });
      }
      const { compileProjectVerilatorDebug } = await import('../sim/verilatorProject');
      const result = await compileProjectVerilatorDebug(
        manifest,
        proj.files.map((f) => ({ name: f.name, content: f.content })),
        includeFiles,
        (stream, text) => {
          if (gen !== this.generation) return;
          this.appendConsole(stream, text.endsWith('\n') ? text : text + '\n');
          noteBuildLine(text);
        },
        info0.xlen,
        buildSignal,
        { ...geometry0, entryPc: info0.entry },
      );
      if (gen !== this.generation) return;
      design = result.wasm;
      // Persist beside the simulate artifact for inspection; the
      // session runs the in-memory bytes either way.
      await projectStore.writeProjectBytes(
        options.projectName, 'build/sim-debug.wasm', design).catch(() => undefined);
      await projectService.refreshTree().catch(() => undefined);
    }
    } catch (e) {
      stopBuildClock();
      if (buildTimedOut && gen === this.generation) throw buildTimeoutError();
      throw e;
    }
    stopBuildClock();
    if (buildTimedOut && gen === this.generation) throw buildTimeoutError();
    if (gen !== this.generation) return;
    // Named transition so the Console/detail show the simulator
    // actually launches after clang, not just the last build line.
    this.appendConsole('stdout',
      `[debug] build ok: build/sim-debug.wasm (${design.byteLength} bytes) — launching simulator\n`);
    this.set({ detail: 'launching simulator (sim-debug.wasm)…' });

    // Contract detection from the artifact itself.
    let envImports: string[];
    try {
      const mod = await WebAssembly.compile(
        design.buffer.slice(design.byteOffset, design.byteOffset + design.byteLength) as ArrayBuffer);
      envImports = WebAssembly.Module.imports(mod)
        .filter((i) => i.module === 'env').map((i) => i.name);
    } catch (e: any) {
      throw new Error(`build/sim-debug.wasm is not a valid wasm module: ${e?.message ?? e}`);
    }
    const missing = REQUIRED_DEBUG_IMPORTS.filter((n) => !envImports.includes(n));
    if (missing.length) {
      throw new Error(kind === 'ratchet'
        ? 'build/sim-debug.wasm does not implement the ratchet debug contract: ' +
          `missing env imports ${missing.map((n) => `env.${n}`).join(', ')} ` +
          '(the debug harness must declare the env.ring_*/bp_load/' +
          'options_load/fst_snapshot imports — docs/debug-contract.md ' +
          '"Ratchet backend"; a plain sim.wasm cannot debug)'
        : 'build/sim-debug.wasm does not implement the Verilator debug contract: ' +
          `missing env imports ${missing.map((n) => `env.${n}`).join(', ')} ` +
          '(link harness_debug.cpp with --allow-undefined; a plain sim.wasm cannot debug)');
    }

    // ELF -> RAM geometry + firmware image. Ratchet geometry is
    // fixed by contract (XLEN 32, RAM 128 KiB at 0). Verilator:
    // explicit manifest RAM hints also apply to Makefile demos;
    // otherwise derive from PT_LOAD.
    const info = parseElfInfo(elf.bytes);
    if (kind === 'ratchet' && info.xlen !== 32) {
      throw new Error(
        `ratchet debug is RV32 only (this ELF is ${info.xlen}-bit) — ` +
        'ELF may not match this design');
    }
    const rawVerilator = manifest.raw.verilator;
    const rawRamSize = rawVerilator && typeof rawVerilator === 'object'
      ? (rawVerilator as Record<string, unknown>).ramSize
      : undefined;
    const useManifestRamHint = kind === 'backend' ||
      (kind === 'makefile' &&
        typeof rawRamSize === 'number' && Number.isFinite(rawRamSize) && rawRamSize > 0);
    const { ramBase, ramSize } = kind === 'ratchet'
      ? { ramBase: 0, ramSize: RAM_SIZE }
      : deriveRamGeometry(
          info,
          useManifestRamHint ? manifest.verilator.ramBase : 0,
          useManifestRamHint ? manifest.verilator.ramSize : 0);
    if (info.entry < ramBase || info.entry >= ramBase + ramSize || (info.entry & 1) !== 0) {
      throw new Error(
        `ELF entry 0x${info.entry.toString(16)} is outside design RAM ` +
        `0x${ramBase.toString(16)}+0x${ramSize.toString(16)} — ELF may not match this design`);
    }
    // Firmware image derived from the ELF (never the project's
    // build/firmware.hex file, so RAM and symbols cannot drift);
    // the sim worker seeds it as firmware.hex/firmware64.hex and
    // build/firmware.hex (the ratchet contract path).
    const { firmwareSeedFiles } = await import('../sim/verilatorProject');
    let firmwareHex: Uint8Array;
    try {
      const seedManifest = {
        ...manifest,
        verilator: {
          ...manifest.verilator, ramBase, ramSize, firmware: 'build/hello.elf',
        },
      };
      const seed = firmwareSeedFiles(seedManifest, elf.bytes);
      const imageName = info.xlen === 64 ? 'firmware64.hex' : 'firmware.hex';
      firmwareHex = seed[imageName] ?? seed['firmware.hex'];
      if (!firmwareHex) throw new Error(`${imageName} derivation produced nothing`);
    } catch (e: any) {
      throw new Error(
        `cannot derive firmware image from ${elf.path}: ${e?.message ?? e}` +
        ' — ELF may not match this design');
    }
    this.set({ entryPc: info.entry, entryMode: 'reset-halt', elfPath: elf.path, detail: '' });

    const [dmBytes, symBytes] = await Promise.all([
      fetchDebugArtifact('host_dm.wasm'),
      fetchDebugArtifact('host_sym.wasm'),
    ]);
    if (gen !== this.generation) return;

    // Ring v2: 192 Int32 (0 control, 41 halt, 50 wp lo, 64 pc_hi,
    // 69 wp hi, 76 resume_mode, 79 xlen, 80..111 regs_hi,
    // 112..117 ram/entry). BP SAB 96 (0..31 lo, 32 gen, 33..64 hi).
    const ringSab = new SharedArrayBuffer(192 * 4);
    this.ring = new Int32Array(ringSab);
    this.applyQueuedHaltIntent();
    const optionsSab = new SharedArrayBuffer(8);
    this.options = new Int32Array(optionsSab);
    Atomics.store(this.options, 0, options.fstSnapshotOnHalt ? 1 : 0);
    const bpSab = new SharedArrayBuffer(96 * 4);

    const dmWorker = new Worker(
      new URL('../../workers/debugDmWorker.ts', import.meta.url),
      { type: 'module' },
    );
    this.dmWorker = dmWorker;
    const ready = new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('DM worker did not become ready')), 15000);
      dmWorker.addEventListener('message', (ev: MessageEvent<DmWorkerEvent>) => {
        if (ev.data.type === 'ready') {
          clearTimeout(timer);
          this.set({
            entryMode: ev.data.entryMode,
            elfMode: ev.data.elfMode,
            entryFallbackSlotsFull: ev.data.entryFallbackSlotsFull,
            breakpointResolutions: ev.data.breakpointResolutions,
            detail: ev.data.detail || this.state.detail,
          });
          resolve();
        } else if (ev.data.type === 'error') {
          clearTimeout(timer);
          reject(new Error(ev.data.message));
        }
      });
    });
    dmWorker.addEventListener('message', (ev: MessageEvent<DmWorkerEvent>) => {
      if (gen === this.generation) this.onDmEvent(gen, ev.data);
    });
    dmWorker.addEventListener('error', (ev) => {
      if (gen === this.generation) this.onWorkerError(gen, `DM worker: ${ev.message}`);
    });
    const elfBuf = elf.bytes.buffer.slice(
      elf.bytes.byteOffset, elf.bytes.byteOffset + elf.bytes.byteLength,
    ) as ArrayBuffer;
    dmWorker.postMessage(
      {
        type: 'init',
        ringSab,
        bpSab,
        dmBytes,
        symBytes,
        elfBytes: elfBuf,
        entryPc: info.entry,
        entryMode: 'reset-halt',
        breakpoints: this.breakpoints,
        watchpoint: this.watchpoint,
        verilator: { xlen: info.xlen, ramBase, ramSize },
      },
      [dmBytes, symBytes, elfBuf],
    );
    await ready;
    if (gen !== this.generation) return;

    const simWorker = new Worker(
      new URL('../../workers/debugSimWorker.ts', import.meta.url),
      { type: 'module' },
    );
    this.simWorker = simWorker;
    simWorker.addEventListener('message', (ev: MessageEvent<SimWorkerEvent>) => {
      if (gen === this.generation) this.onSimEvent(gen, ev.data);
    });
    simWorker.addEventListener('error', (ev) => {
      if (gen === this.generation) this.onWorkerError(gen, `sim worker: ${ev.message}`);
    });
    const designBuf = design.buffer.slice(
      design.byteOffset, design.byteOffset + design.byteLength,
    ) as ArrayBuffer;
    const hexBuf = firmwareHex.buffer.slice(
      firmwareHex.byteOffset, firmwareHex.byteOffset + firmwareHex.byteLength,
    ) as ArrayBuffer;
    simWorker.postMessage(
      {
        type: 'run-verilator',
        baseUrl: baseUrl(),
        verilator: { xlen: info.xlen, ramBase, ramSize, entryPc: info.entry },
        ringSab,
        bpSab,
        optionsSab,
        designBytes: designBuf,
        firmwareHexBytes: hexBuf,
        timeoutCycles: options.timeoutCycles ?? DEFAULT_TIMEOUT_CYCLES,
      },
      [designBuf, hexBuf],
    );
    this.appendConsole('stdout',
      '[debug] simulator running in worker — waiting for entry halt\n');
    this.set({ detail: 'simulator running — waiting for entry halt…' });
    dmWorker.postMessage({ type: 'wait-entry' });
  }

  private onDmEvent(gen: number, e: DmWorkerEvent): void {
    switch (e.type) {
      case 'ready':
        return;
      case 'breakpoints': {
        this.breakpointSyncPending = false;
        this.set({
          breakpointResolutions: e.breakpointResolutions,
          detail: e.detail || this.state.detail,
        });
        return;
      }
      case 'pause': {
        const hitAddr = e.snapshot.hitAddress ?? e.snapshot.pc;
        const hitBreakpointIds = e.snapshot.cause === 1
          ? this.breakpoints
              .filter((bp) => bp.enabled)
              .filter((bp) => {
                const r = this.state.breakpointResolutions.find((x) => x.id === bp.id);
                return r?.status === 'resolved' && r.address === hitAddr;
              })
              .map((bp) => bp.id)
          : [];
        this.set({
          snapshot: e.snapshot,
          pauseSeq: this.state.pauseSeq + 1,
          detail: e.detail || '',
          hitBreakpointIds,
        });
        if (this.breakpointSyncPending && this.dmWorker) {
          this.breakpointSyncPending = false;
          this.dmWorker.postMessage({ type: 'set-breakpoints', breakpoints: this.breakpoints });
        }
        this.flushWatchpointSync();
        if (this.stopRequested) {
          this.set({ status: 'stopping' });
          this.dmWorker?.postMessage({ type: 'abort' });
        } else {
          this.set({ status: 'paused' });
          this.refreshMemory();
          this.refreshDisassembly();
          // Step-complete pauses do not snapshot in the module
          // (frequent; each flush segments the dump). The host
          // requests one after a short quiet period instead, so
          // a deliberate step updates the wave promptly while
          // rapid stepping coalesces to the latest pause.
          if (e.snapshot.cause === 3) this.scheduleStepSnapshot(gen);
          else this.cancelStepSnapshot();
        }
        return;
      }
      case 'terminal': {
        this.cancelStepSnapshot();
        this.dmTerminal = true;
        const cause = e.snapshot.cause;
        let status: DebugStatus;
        if (this.stopReason) status = this.stopReason;
        else if (cause === 4) status = 'finished';
        else if (cause === 6) status = 'trapped';
        else if (cause === 5) status = 'timeout';
        else if (cause === 7) status = 'stopped';
        else status = 'error';
        this.set({
          status,
          snapshot: e.snapshot,
          // Terminal bytes are last-pause data, labeled stale.
          ...(this.state.memory
            ? { memory: { ...this.state.memory, stale: true } }
            : {}),
          ...(this.state.disassembly
            ? { disassembly: { ...this.state.disassembly, stale: true } }
            : {}),
          // Terminal: prior pause detail / hit marks do not carry
          // over; only the never-paused explanation is kept.
          hitBreakpointIds: [],
          detail: status === 'error'
            ? `terminal cause ${cause}`
            : this.state.pauseSeq === 0 && !this.stopReason
              ? (this.state.entryMode === 'breakpoint' && this.state.entryPc !== null
                  ? `entry breakpoint at 0x${this.state.entryPc.toString(16)} never hit before the program ended — ELF may not match this design`
                  : 'reset halt was not reached before the program ended — design may not implement the debug contract')
              : '',
        });
        this.maybeFinish(gen);
        return;
      }
      case 'timeout': {
        // DM watchdog: halt, then abort at the pause; if nothing
        // answers, terminate the workers and name the state.
        this.set({ detail: e.detail });
        void this.stopInternal('dm-timeout');
        return;
      }
      case 'refused':
        // A step-over can refuse after advancing (slots full at a
        // call mid-line); the worker sends the current snapshot so
        // the tab never shows a stale PC.
        this.set({
          status: 'paused',
          detail: e.detail,
          ...(e.snapshot
            ? { snapshot: e.snapshot, pauseSeq: this.state.pauseSeq + 1 }
            : {}),
        });
        this.refreshMemory();
        this.refreshDisassembly();
        return;
      case 'memory': {
        const prev = this.state.memory;
        const w = e.window;
        // Changed-byte highlight: diff against the previous
        // window only when it covered the same base/size.
        const changed: number[] = [];
        if (prev && prev.base === w.base && prev.size === w.size) {
          for (let i = 0; i < w.size; i++) {
            if (prev.bytes[i] !== null && w.bytes[i] !== null &&
                prev.bytes[i] !== w.bytes[i]) changed.push(i);
          }
        }
        this.set({
          memory: {
            ...w,
            pauseSeq: this.state.pauseSeq,
            // A read queued just before Resume executes at the
            // pause it was asked at; if execution has since
            // resumed, its bytes are already last-pause data.
            stale: this.state.status !== 'paused',
            changed,
          },
        });
        return;
      }
      case 'memory-write': {
        this.set({ memoryWrite: e.result });
        // Show the edited bytes (diff highlights them) when the
        // session is still paused at the edit.
        if (this.state.status === 'paused') {
          this.refreshMemory();
          this.refreshDisassembly();
        }
        return;
      }
      case 'register-write': {
        // Same pause: replace the snapshot (registers + call
        // stack refreshed after the poke) without bumping
        // pauseSeq — execution did not move, so no source
        // reveal or stale marking.
        this.set({
          registerWrite: e.result,
          ...(e.snapshot ? { snapshot: e.snapshot } : {}),
        });
        return;
      }
      case 'disassembly': {
        this.set({
          disassembly: {
            ...e.disassembly,
            pauseSeq: this.state.pauseSeq,
            stale: this.state.status !== 'paused',
            followPc: this.disasmAddress === null,
          },
        });
        return;
      }
      case 'error':
        this.onWorkerError(gen, e.message);
        return;
    }
  }

  private onSimEvent(gen: number, e: SimWorkerEvent): void {
    switch (e.type) {
      case 'stdout':
      case 'stderr': {
        this.appendConsole(e.type, e.text);
        // Missing-wiring detection (item 5.3): the module warns
        // once per absent contract handle at cbStartOfSimulation.
        // Before the first pause that means the picked design does
        // not implement the debug contract — fail clearly instead
        // of running a session that silently never pauses. The
        // short delay collects the whole warning burst.
        if (this.state.pauseSeq === 0 && !this.dmTerminal) {
          let found = false;
          for (const m of e.text.matchAll(/DBG_VPI: WARNING: no handle for (\S+)/g)) {
            this.missingWiring.add(m[1]);
            found = true;
          }
          if (/DBG_VPI: WARNING: ROM deposit failed/.test(e.text)) {
            this.missingWiring.add('soc_tb.rom[0:63] (ROM deposit failed)');
            found = true;
          }
          if (found && !this.missingWiringTimer) {
            this.missingWiringTimer = setTimeout(() => {
              this.missingWiringTimer = null;
              if (gen !== this.generation || this.state.pauseSeq > 0 ||
                  this.dmTerminal || !this.isLive()) return;
              const missing = [...this.missingWiring].sort().join(', ');
              this.cleanupWorkers();
              this.set({
                status: 'error',
                detail: `missing debug wiring in design ${this.state.designPath}: ` +
                  `no handle for ${missing} — the design does not implement ` +
                  'the debug contract (see docs/adapt-a-riscv-core.md ' +
                  'and docs/debug-contract.md in the WHAT repo)',
              });
            }, 400);
          }
        }
        return;
      }
      case 'fst-snapshot': {
        // Phase 4 Verilator snapshot v1: dump is a complete,
        // finalized FST and sidecar is empty — register directly.
        // Icarus snapshots carry a sidecar and synthesize.
        const bytes = e.sidecar.byteLength === 0
          ? new Uint8Array(e.dump)
          : synthesizeSnapshot(new Uint8Array(e.dump), new Uint8Array(e.sidecar));
        if (bytes && bytes.length > 0 && this.state.projectName) {
          // Registering replaces the project's waveform with
          // the snapshot; the final 'done' FST still registers
          // afterwards (waveformSent gates only that one).
          this.waveformHandler?.(bytes, 'dump.fst', this.state.projectName);
          this.set({
            fstSnapshot: {
              endTimePs: e.endTimePs,
              haltTimePs: e.haltTimePs,
              seq: e.seq,
              sizeBytes: bytes.length,
              note: null,
            },
          });
        } else {
          const prev = this.state.fstSnapshot;
          this.set({
            fstSnapshot: {
              endTimePs: prev?.endTimePs ?? e.endTimePs,
              haltTimePs: prev?.haltTimePs ?? e.haltTimePs,
              seq: prev?.seq ?? e.seq,
              sizeBytes: prev?.sizeBytes ?? 0,
              note: bytes && bytes.length > 0
                ? 'waveform snapshot not registered: no project for this session'
                : 'waveform snapshot could not be assembled from the ' +
                  'dump prefix (no complete value-change section yet, ' +
                  'or malformed sidecar); waveform unchanged',
            },
          });
        }
        return;
      }
      case 'fst-snapshot-note': {
        const prev = this.state.fstSnapshot;
        this.set({
          fstSnapshot: {
            endTimePs: prev?.endTimePs ?? 0,
            haltTimePs: prev?.haltTimePs ?? 0,
            seq: prev?.seq ?? 0,
            sizeBytes: prev?.sizeBytes ?? 0,
            note: e.size !== undefined
              ? `${e.detail} (${e.size} bytes)`
              : e.detail,
          },
        });
        return;
      }
      case 'done': {
        this.simDone = true;
        if (e.fst && !this.waveformSent && this.state.projectName) {
          this.waveformSent = true;
          this.waveformHandler?.(new Uint8Array(e.fst), 'dump.fst', this.state.projectName);
        }
        if (!this.dmTerminal && this.isLive()) {
          // The module sets control=finished before $finish, so
          // the DM terminal should follow immediately; bound it.
          this.later(3000, () => {
            if (gen !== this.generation || this.dmTerminal) return;
            this.cleanupWorkers();
            this.set({
              status: this.stopReason ?? 'dm-timeout',
              detail: this.state.detail || 'simulation ended without a DM terminal state',
            });
          });
        }
        this.maybeFinish(gen);
        return;
      }
      case 'error':
        this.onWorkerError(gen, e.message);
        return;
    }
  }

  private onWorkerError(gen: number, message: string): void {
    if (gen !== this.generation) return;
    this.cleanupWorkers();
    this.set({ status: 'error', detail: message });
  }

  private maybeFinish(gen: number): void {
    if (gen !== this.generation) return;
    if (this.dmTerminal && this.simDone) {
      this.cleanupWorkers();
      return;
    }
    if (this.dmTerminal && !this.simDone) {
      this.later(5000, () => {
        if (gen !== this.generation || this.simDone) return;
        this.cleanupWorkers();
        if (this.state.status === 'stopping') {
          this.set({ status: this.stopReason ?? 'stopped' });
        }
      });
    }
  }

  halt(): void {
    if (this.state.status !== 'running' && this.state.status !== 'starting') return;
    if (!this.ring) {
      // Build window: no ring yet. Queue the intent; it is
      // applied when the ring is created and satisfied by the
      // entry pause, instead of being silently dropped.
      this.haltIntentQueued = true;
      this.set({ detail: 'halt requested — will pause at entry when the build finishes' });
      return;
    }
    this.requestHalt();
  }

  private applyQueuedHaltIntent(): void {
    if (!this.haltIntentQueued) return;
    this.haltIntentQueued = false;
    this.requestHalt();
  }

  private requestHalt(): void {
    if (!this.ring) return;
    // [41] is a halt sequence counter on both rings (v2 harness
    // and v1 dbg_vpi). Incrementing (never storing a level) is
    // what lets a Halt tapped right after Resume survive the
    // sim exiting the pause: the sim baselines the counter at
    // pause publish, so this increment stays outstanding and
    // lands instead of being consumed by the exiting pause.
    Atomics.add(this.ring, 41, 1);
    Atomics.notify(this.ring, 0, Infinity);
  }

  /** Live breakpoint update. While paused the DM worker is idle
   *  and applies it at once; while running it blocks in
   *  dm_wait_pause, so the update queues and is posted on the
   *  next pause (and always before a resume/step message, so
   *  worker message order applies it first). The module re-reads
   *  the BP set on resume either way. */
  updateBreakpoints(breakpoints: DebugBreakpoint[]): void {
    this.breakpoints = breakpoints;
    if (this.lastOptions) this.lastOptions = { ...this.lastOptions, breakpoints };
    if (!this.isLive() || !this.dmWorker) return;
    if (this.state.status === 'paused') {
      this.dmWorker.postMessage({ type: 'set-breakpoints', breakpoints });
    } else {
      this.breakpointSyncPending = true;
    }
  }

  /** Live watchpoint update, same queue rule as breakpoints:
   *  applied at once while paused (module re-reads ring[50] on
   *  the next resume), queued while running and flushed on the
   *  next pause and before any resume/step message. */
  updateWatchpoint(watchpoint: DebugWatchpoint | null): void {
    this.watchpoint = watchpoint;
    if (this.lastOptions) this.lastOptions = { ...this.lastOptions, watchpoint };
    if (!this.isLive() || !this.dmWorker) return;
    if (this.state.status === 'paused') {
      this.dmWorker.postMessage({ type: 'set-watchpoint', watchpoint });
      this.set({ watchpointPending: false });
    } else {
      this.watchpointSyncPending = true;
      this.set({ watchpointPending: true });
    }
  }

  /** Live waveform-snapshot toggle: write the options SAB the
   *  dbg_vpi hook reads at each pause. Enabling while paused
   *  also requests an immediate snapshot of the CURRENT pause
   *  (options[1] request counter + ring notify wakes the module's
   *  wait loop with cmd 6); enabling while running applies at
   *  the next qualifying pause. No restart either way.
   *  lastOptions is updated too so Restart reuses the value. */
  updateFstSnapshotOnHalt(enabled: boolean): void {
    if (this.options) Atomics.store(this.options, 0, enabled ? 1 : 0);
    if (!enabled) this.cancelStepSnapshot();
    if (enabled) this.requestImmediateSnapshot();
    if (this.lastOptions) {
      this.lastOptions = { ...this.lastOptions, fstSnapshotOnHalt: enabled };
    }
  }

  /** Request a snapshot of the current pause (options[1] counter
   *  + ring notify wakes the module's wait loop with cmd 6; the
   *  module snapshots forced, step-complete included). No-op
   *  unless paused with the checkbox on. */
  private requestImmediateSnapshot(): void {
    if (!this.options || !this.ring) return;
    if (Atomics.load(this.options, 0) !== 1) return;
    if (this.state.status !== 'paused') return;
    const control = Atomics.load(this.ring, 0);
    if (control !== 2 && control !== 5) return;
    Atomics.add(this.options, 1, 1);
    Atomics.notify(this.ring, 0);
  }

  private scheduleStepSnapshot(gen: number): void {
    this.cancelStepSnapshot();
    if (!this.options || Atomics.load(this.options, 0) !== 1) return;
    this.stepSnapshotTimer = setTimeout(() => {
      this.stepSnapshotTimer = null;
      if (gen !== this.generation) return;
      this.requestImmediateSnapshot();
    }, 350);
  }

  private cancelStepSnapshot(): void {
    if (this.stepSnapshotTimer) {
      clearTimeout(this.stepSnapshotTimer);
      this.stepSnapshotTimer = null;
    }
  }

  private flushWatchpointSync(): void {
    if (this.watchpointSyncPending && this.dmWorker) {
      this.watchpointSyncPending = false;
      this.dmWorker.postMessage({ type: 'set-watchpoint', watchpoint: this.watchpoint });
      this.set({ watchpointPending: false });
    }
  }

  private flushBreakpointSync(): void {
    if (this.breakpointSyncPending && this.dmWorker) {
      this.breakpointSyncPending = false;
      this.dmWorker.postMessage({ type: 'set-breakpoints', breakpoints: this.breakpoints });
    }
  }

  private markMemoryStale(): void {
    if (this.state.memory && !this.state.memory.stale) {
      this.set({ memory: { ...this.state.memory, stale: true } });
    }
    if (this.state.disassembly && !this.state.disassembly.stale) {
      this.set({ disassembly: { ...this.state.disassembly, stale: true } });
    }
  }

  /** Re-read the disassembly window; paused-only, same rule as
   *  the memory view. Follow mode (no go-to address) rebuilds
   *  around the new pause PC, so the marker follows execution. */
  private refreshDisassembly(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.dmWorker.postMessage({
      type: 'read-disassembly',
      id: ++this.memorySeq,
      address: this.disasmAddress,
    });
  }

  /** Disassembly go-to-address; null (pc button) reattaches to
   *  following the pause PC. An explicit address detaches and
   *  stays detached across pauses/steps until pc is pressed.
   *  Reads now when paused, else at the next pause. */
  readDisassembly(address: number | null): void {
    this.disasmAddress = address === null ? null
      : this.verilatorSession ? address : address >>> 0;
    this.refreshDisassembly();
  }

  /** Re-read the requested window; paused-only (the DM worker
   *  blocks while running, so a queued read would execute at a
   *  later pause the user did not ask about). */
  private refreshMemory(): void {
    if (this.state.status !== 'paused' || !this.dmWorker || !this.memoryRequest) return;
    this.dmWorker.postMessage({
      type: 'read-memory',
      id: ++this.memorySeq,
      address: this.memoryRequest.address,
      size: this.memoryRequest.size,
    });
  }

  /** Memory view go-to-address. Records the window (re-read at
   *  every later pause) and reads it now when paused; while
   *  running/terminal the pane keeps its labeled stale bytes
   *  until the next pause refreshes them. */
  readMemory(address: number, size = 256): void {
    this.memoryRequest = {
      address: this.verilatorSession ? address : address >>> 0, size,
    };
    this.refreshMemory();
  }

  /** Memory edit (byte or word) with SBA readback verification.
   *  Paused-only; a refusal is stated in the pane, never queued
   *  behind a resume. */
  writeMemory(address: number, size: 1 | 4, value: number): void {
    if (this.state.status !== 'paused' || !this.dmWorker) {
      this.set({
        memoryWrite: {
          address: this.verilatorSession ? address : address >>> 0,
          size, value: value >>> 0,
          readback: null, ok: false,
          error: 'memory edits are paused-only (session is not paused)',
          sberror: null,
        },
      });
      return;
    }
    this.dmWorker.postMessage({
      type: 'write-memory',
      id: ++this.memorySeq,
      address: this.verilatorSession ? address : address >>> 0,
      size,
      value: value >>> 0,
    });
  }

  /** Register poke (abstract Access Register command) with
   *  readback verification. Paused-only, like memory edits: a
   *  refusal is stated in the registers pane, never queued
   *  behind a resume (the DM worker blocks while running, so a
   *  queued poke would land at a later pause). */
  writeRegister(reg: number, valueHex: string): void {
    if (this.state.status !== 'paused' || !this.dmWorker) {
      this.set({
        registerWrite: {
          reg, valueHex, readbackHex: null, ok: false,
          error: 'register edits are paused-only (session is not paused)',
          cmderr: null,
        },
      });
      return;
    }
    this.dmWorker.postMessage({
      type: 'write-register',
      id: ++this.memorySeq,
      reg,
      valueHex,
    });
  }

  resume(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [], registerWrite: null });
    this.dmWorker.postMessage({ type: 'resume' });
  }

  step(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [], registerWrite: null });
    this.dmWorker.postMessage({ type: 'step' });
  }

  stepOver(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [], registerWrite: null });
    this.dmWorker.postMessage({ type: 'step-over' });
  }

  async stop(reason: 'stopped' | 'project-closed' = 'stopped'): Promise<void> {
    await this.stopInternal(reason);
  }

  private async stopInternal(
    reason: 'stopped' | 'project-closed' | 'dm-timeout',
  ): Promise<void> {
    if (!this.isLive()) return;
    const gen = this.generation;
    this.stopReason = reason;
    if (this.state.status === 'starting' && !this.dmWorker) {
      // Still compiling/fetching: invalidate the start.
      this.buildAbort?.abort();
      this.generation++;
      this.cleanupWorkers();
      this.set({ status: reason });
      return;
    }
    this.set({ status: 'stopping' });
    // Control 5 is a poke request in flight (memory/disassembly
    // refresh at the pause): still paused, so abort directly —
    // the worker queues it behind the current read. Treating it
    // as running wedged Stop in halt-first, waiting for a pause
    // event that had already happened (found by p58 stop at a
    // watchpoint pause).
    const controlNow = this.ring ? Atomics.load(this.ring, 0) : -1;
    if (this.state.snapshot && this.ring && (controlNow === 2 || controlNow === 5)) {
      this.dmWorker?.postMessage({ type: 'abort' });
    } else {
      // Running (or entry wait): halt first, abort at the pause —
      // ABORT while running is dropped by the module.
      this.stopRequested = true;
      this.requestHalt();
      if (!this.ring) {
        this.cleanupWorkers();
        this.set({ status: reason });
        return;
      }
    }
    this.later(4000, () => {
      if (gen !== this.generation || !this.isLive()) return;
      this.cleanupWorkers();
      this.set({ status: reason === 'stopped' ? 'dm-timeout' : reason });
    });
  }

  /** Restart in place. With explicit options (picker selection
   *  changed) the new artifacts are used; without, the previous
   *  session's choices are reused exactly. */
  async restart(newOptions?: DebugSessionOptions): Promise<void> {
    const options = newOptions ?? this.lastOptions;
    if (!options) return;
    if (this.isLive()) {
      await this.stopInternal('stopped');
      const deadline = Date.now() + 5000;
      while (this.isLive() && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 50));
      }
      if (this.isLive()) {
        this.generation++;
        this.cleanupWorkers();
        this.set({ status: 'stopped' });
      }
      // A compile triggered by the old start may still be running.
      while (projectService.getCurrent()?.building) {
        await new Promise((r) => setTimeout(r, 100));
      }
    }
    await this.start(options);
  }
}

export const debugSession = new DebugSessionManager();
