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
    disassembly: null,
    fstSnapshot: null,
  };
  private listeners = new Set<Listener>();
  private waveformHandler: WaveformHandler | null = null;
  private consoleHandler: ConsoleHandler | null = null;
  private generation = 0;
  private dmWorker: Worker | null = null;
  private simWorker: Worker | null = null;
  private ring: Int32Array | null = null;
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
      disassembly: null,
      fstSnapshot: null,
    });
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
    if (typeof SharedArrayBuffer === 'undefined' || !window.crossOriginIsolated) {
      throw new Error('SharedArrayBuffer unavailable (page is not cross-origin isolated); debug sessions need COOP/COEP');
    }
    const designSource = options.designSource ?? { kind: 'project', path: 'build/sim.vvp' } as const;
    const elfSource = options.elfSource ?? { kind: 'project', path: 'build/hello.elf' } as const;
    const hexPath = options.firmwareHexPath ?? 'build/firmware.hex';
    const isDefaultDesign = designSource.kind === 'project' &&
      designSource.path === 'build/sim.vvp';
    const isDefaultElf = elfSource.kind === 'project' &&
      elfSource.path === 'build/hello.elf';

    const readSource = async (src: DebugArtifactSource): Promise<Uint8Array | null> =>
      src.kind === 'project'
        ? projectStore.readProjectBytes(options.projectName, src.path)
        : src.kind === 'upload' ? src.bytes : null;

    let design = await readSource(designSource);
    // Honest refusal for Verilator projects (backend or Makefile
    // shell flow): debug is phase 4, not implemented — name it
    // immediately instead of running a full compile and then
    // reporting a missing sim.vvp as "compile first".
    if (isDefaultDesign && !design) {
      const proj = projectService.getCurrent();
      const tree = proj?.tree ?? [];
      const verilatorProject = proj?.manifest.backend === 'verilator' ||
        tree.some((e) => e.path === 'build/sim.wasm') ||
        tree.some((e) => e.path === 'what-verilator' || e.path.startsWith('what-verilator/'));
      if (verilatorProject) {
        throw new Error(
          'debug is not yet supported for Verilator projects ' +
          '(phase 4) — use Compile/Simulate and the waveform tab');
      }
    }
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
          detail: status === 'error'
            ? `terminal cause ${cause}`
            : this.state.pauseSeq === 0 && !this.stopReason
              ? (this.state.entryMode === 'breakpoint' && this.state.entryPc !== null
                  ? `entry breakpoint at 0x${this.state.entryPc.toString(16)} never hit before the program ended — ELF may not match this design`
                  : 'reset halt was not reached before the program ended — design may not implement the debug contract')
              : this.state.detail,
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
        const bytes = synthesizeSnapshot(
          new Uint8Array(e.dump), new Uint8Array(e.sidecar));
        if (bytes && this.state.projectName) {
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
              note: bytes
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
    this.requestHalt();
  }

  private requestHalt(): void {
    if (!this.ring) return;
    Atomics.store(this.ring, 41, 1);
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
    this.disasmAddress = address === null ? null : address >>> 0;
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
    this.memoryRequest = { address: address >>> 0, size };
    this.refreshMemory();
  }

  /** Memory edit (byte or word) with SBA readback verification.
   *  Paused-only; a refusal is stated in the pane, never queued
   *  behind a resume. */
  writeMemory(address: number, size: 1 | 4, value: number): void {
    if (this.state.status !== 'paused' || !this.dmWorker) {
      this.set({
        memoryWrite: {
          address: address >>> 0, size, value: value >>> 0,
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
      address: address >>> 0,
      size,
      value: value >>> 0,
    });
  }

  resume(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [] });
    this.dmWorker.postMessage({ type: 'resume' });
  }

  step(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [] });
    this.dmWorker.postMessage({ type: 'step' });
  }

  stepOver(): void {
    if (this.state.status !== 'paused' || !this.dmWorker) return;
    this.cancelStepSnapshot();
    this.flushBreakpointSync();
    this.flushWatchpointSync();
    this.markMemoryStale();
    this.set({ status: 'running', detail: '', hitBreakpointIds: [] });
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
