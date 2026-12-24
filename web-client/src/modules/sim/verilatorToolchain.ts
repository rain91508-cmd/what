// Verilator WASM toolchain backend (phase 1, simulate only).
//
// Pipeline: verilator-wasm (--cc) -> @yowasp/clang (unity or per-TU pool)
// -> sim.wasm, run under a WASI shim in verilatorWorker. Toolchain packages
// are lazy-loaded from jsDelivr at pinned versions (yosysWorker precedent,
// grill G4 hybrid: CDN toolchain, vendored runtime under public/verilator/).
// Compiled models are cached in OPFS (modelCache, grill G5).
//
// Wrapper contract (Tier A generic and Tier B user wrapper alike):
//   inputs clk, rst; outputs uart_valid, uart_data[7:0], done.
// The vendored harness prints UART bytes to stdout and ends with
// "WHAT_DONE cycles=<n>" or "WHAT_TIMEOUT cycles=<n>"; with trace enabled
// it also writes wave.fst into the WASI preopen.

import { getCachedKdb, getCachedModel, putCachedKdb, putCachedModel } from './modelCache';
import type { KdbStats } from './verilatorKdb';
export type { KdbStats } from './verilatorKdb';

// Exact pins. verilator-wasm and the vendored runtime move together, one
// commit, with phase-1 verification re-run (plan §2.3). Never bump one alone.
export const VERILATOR_WASM_VERSION = '1.1.1';
export const CLANG_VERSION = '22.0.0-git20695-13';
/**
 * Firmware-only RISC-V clang: rain91508-cmd/yowasp-clang release
 * 22.0.0-git20542-5 (LLVM 22.1.0, WebAssembly+RISCV targets),
 * served gzipped from /riscv-clang/ via the tools-lazy-vN GitHub
 * prerelease, not git (tools/lazy-tools.json, docs/lazy-tools.md).
 * It cannot replace the pinned model clang (missing WASI sysroot
 * headers; model TUs fail) -- shell `riscv-clang` only, lazy-loaded
 * on first firmware compile, HTTP-cached thereafter.
 */
export const RISCV_CLANG_VERSION = '22.0.0-git20542-5';
/** Vendored runtime + harness revision; part of the model cache key. */
export const VERILATOR_RUNTIME_VERSION = '5';
export const HARNESS_VERSION = '5';

export const TOOLCHAIN_CDN_BASE = 'https://cdn.jsdelivr.net/npm/';
/** Generated C++ below this size compiles as one unity TU (plan §2.4). */
const UNITY_THRESHOLD_BYTES = 2 * 1024 * 1024;
/** Compile worker pool cap (grill G9). */
const MAX_COMPILE_WORKERS = 4;
const DEFAULT_TIMEOUT_CYCLES = 10_000_000;
const DEFAULT_RESET_CYCLES = 10;
const DEFAULT_TRACE_DEPTH = 2;

// ---------------------------------------------------------------------------
// Worker protocol (implemented by src/workers/verilatorWorker.ts)
// ---------------------------------------------------------------------------

export type VerilatorWorkerTask = 'verilate' | 'clang' | 'riscvClang' | 'runSim' | 'kdb' | 'kdbConvert';

export interface VerilatorWorkerRequest {
  id: number;
  type: VerilatorWorkerTask;
  /** verilate/clang argv (clang argv[0] is 'clang++'). */
  args?: string[];
  /** verilate/clang input VFS, or runSim preopen seed files. */
  files?: Record<string, ArrayBuffer>;
  /** runSim model bytes. */
  wasm?: ArrayBuffer;
  /**
   * Override base URL for the toolchain packages, replacing the pinned CDN
   * URLs. Layout under the base: verilator-wasm/dist/index.mjs and
   * @yowasp/clang/gen/bundle.js (i.e. a node_modules/ directory). For local
   * E2E and mirrors; the pinned versions are then the mirror's problem.
   */
  toolchainBase?: string;
  /**
   * runSim only: SMT bridge SAB (docs/z3.md). Present only when
   * the guest imports env.smt_eval; the worker provides that one
   * env import backed by this buffer, all other env imports stay
   * unprovidable.
   */
  smtSab?: SharedArrayBuffer;
  /** kdb task: wrapper top module name. */
  top?: string;
}

export type VerilatorWorkerEvent =
  | { id: number; type: 'log'; stream: 'stdout' | 'stderr'; text: string }
  | { id: number; type: 'progress'; total: number; done: number }
  | { id: number; type: 'done'; result: VerilatorWorkerResult }
  | { id: number; type: 'error'; error: string; exitCode?: number; stderr?: string };

export interface VerilatorWorkerResult {
  /** verilate exit code (non-zero is a result, not a worker error). */
  exitCode?: number;
  stdout?: string;
  stderr?: string;
  /** verilate: generated files; clang: new/changed files; runSim: preopen outputs. */
  files?: Record<string, ArrayBuffer>;
  /** runSim stdout capture. */
  output?: string;
  /** runSim exit code (-1 on trap, with `error` set). */
  code?: number;
  error?: string;
  /** kdb task statistics. */
  kdbStats?: KdbStats;
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

export interface VerilatorCompileOptions {
  /** Wrapper top module name (contract ports clk/rst/uart_valid/uart_data/done). */
  top: string;
  /** Source paths within `files`, in compile order. Default: *.v/*.sv keys. */
  sources?: string[];
  defines?: string[];
  includeDirs?: string[];
  /** Selective FST tracing (grill G3: waveform in v1). */
  trace?: boolean;
  traceDepth?: number;
  /** Baked into the harness; part of the cache key. */
  timeoutCycles?: number;
  resetCycles?: number;
  /** Toolchain package base override (see VerilatorWorkerRequest). */
  toolchainBase?: string;
  /**
   * Base URL of the vendored runtime tree. Default '/verilator/' (manifest
   * at <base>runtime-files.json, harness at <base>harness/harness.cpp).
   * A trailing 'runtime/' is stripped for convenience.
   */
  runtimeBase?: string;
  /** OPFS model cache, default on (grill G5). */
  cache?: boolean;
  /** Generate KDB on compile, default on, failure non-fatal (G-K1). */
  kdb?: boolean;
  /**
   * Phase 4 debug variant: compile harness/harness_debug.cpp instead
   * of harness.cpp, force FST trace (snapshot-on-halt v1), and link
   * with --allow-undefined so the harness's env.ring_*, bp_*, options_* and
   * fst_snapshot imports stay as imports for the debug sim worker to
   * provide. The result is a sim-debug.wasm: never runnable by
   * Simulate/wasirun (they refuse env imports by name). Part of the
   * model cache key, so debug and simulate models cache separately.
   */
  debug?: boolean;
  /** Wrapper carries dbg_* ports (Tier A cva6): simulate harness ties them off. */
  dbgPorts?: boolean;
  /** Debug harness WHAT_XLEN define (32 or 64; default 64). */
  xlen?: number;
  /** Debug harness RAM geometry defines (WHAT_RAM_BASE/SIZE/ENTRY);
   *  defaults in harness_debug.cpp are the CVA6 Tier A values. */
  ramBase?: number;
  ramSize?: number;
  entryPc?: number;
  /**
   * Generated-C++ size below which compilation is one unity TU (default
   * 2 MiB); above it, per-TU across a pool of up to 4 clang workers.
   * Not part of the cache key: both modes produce the same model.
   */
  unityThresholdBytes?: number;
}

export type VerilatorStage =
  | 'cache'
  | 'fetch-runtime'
  | 'verilate'
  | 'compile'
  | 'link'
  | 'kdb'
  | 'done';

export interface VerilatorProgress {
  stage: VerilatorStage;
  message?: string;
  /** Units completed / total where meaningful (files, TUs, download bytes). */
  done?: number;
  total?: number;
}

export interface VerilatorCallbacks {
  onProgress?: (progress: VerilatorProgress) => void;
  onLog?: (stream: 'stdout' | 'stderr', text: string) => void;
}

export interface VerilatorDiagnostic {
  source: 'verilator' | 'clang';
  severity: 'error' | 'warning' | 'note' | 'info';
  file?: string;
  line?: number;
  column?: number;
  message: string;
  raw: string;
}

export interface VerilatorTimings {
  totalMs: number;
  cacheMs?: number;
  fetchRuntimeMs?: number;
  verilateMs?: number;
  compileMs?: number;
  linkMs?: number;
  kdbMs?: number;
}

export interface VerilatorCompileResult {
  wasm: Uint8Array;
  cacheHit: boolean;
  /** Model cache key (SHA-256 hex). */
  key: string;
  diagnostics: VerilatorDiagnostic[];
  warningCount: number;
  timings: VerilatorTimings;
  /** Generated KDB bytes (absent when generation failed; see kdbError). */
  kdb?: Uint8Array;
  kdbStats?: KdbStats;
  /** Non-fatal KDB generation failure (grill G-K1). */
  kdbError?: string;
}

export class VerilatorCompileError extends Error {
  readonly stage: VerilatorStage;
  readonly diagnostics: VerilatorDiagnostic[];
  constructor(stage: VerilatorStage, message: string, diagnostics: VerilatorDiagnostic[] = []) {
    super(message);
    this.name = 'VerilatorCompileError';
    this.stage = stage;
    this.diagnostics = diagnostics;
  }
}

export interface VerilatorRunOptions {
  /** argv after argv[0]='sim'. */
  args?: string[];
  /** Files seeded into the WASI preopen ('.'). */
  files?: Record<string, Uint8Array>;
  onLog?: (stream: 'stdout' | 'stderr', text: string) => void;
}

export interface VerilatorRunResult {
  output: string;
  stderr: string;
  code: number;
  /** Files created/modified in the preopen (wave.fst when tracing). */
  files: Record<string, Uint8Array>;
  /** Parsed from the harness final line; null if absent (trap/killed). */
  done: boolean;
  timeout: boolean;
  cycles: number | null;
  error?: string;
}

// ---------------------------------------------------------------------------
// Diagnostics parsing
// ---------------------------------------------------------------------------

const VERILATOR_DIAG_RE =
  /^%(Error|Warning)(?:-([A-Z0-9_]+))?:\s*(?:([^:\s][^:]*):(\d+)(?::(\d+))?:\s*)?(.*)$/;
const CLANG_DIAG_RE =
  /^(.+?):(\d+)(?::(\d+))?:\s*(fatal error|error|warning|note):\s*(.*)$/;
const TOOL_DIAG_RE = /^(?:wasm-ld|clang(?:\+\+)?|ld):\s*(error|warning):\s*(.*)$/;

/** Parse verilator/clang stderr into file:line diagnostics where possible. */
export function parseDiagnostics(
  text: string,
  source: 'verilator' | 'clang',
): VerilatorDiagnostic[] {
  const diagnostics: VerilatorDiagnostic[] = [];
  for (const rawLine of text.split('\n')) {
    const line = rawLine.trimEnd();
    if (!line.trim()) continue;
    if (source === 'verilator') {
      const m = VERILATOR_DIAG_RE.exec(line.trim());
      if (m) {
        const message = m[6] ?? '';
        // "%Warning: Exiting due to N warning(s)" is a summary, not a finding.
        if (/^Exiting due to \d+ (warning|error)/.test(message)) continue;
        diagnostics.push({
          source,
          severity: m[1] === 'Error' ? 'error' : 'warning',
          file: m[3],
          line: m[4] ? Number(m[4]) : undefined,
          column: m[5] ? Number(m[5]) : undefined,
          message: m[2] ? `${m[2]}: ${message}` : message,
          raw: line,
        });
        continue;
      }
    }
    const clang = CLANG_DIAG_RE.exec(line.trim());
    if (clang) {
      diagnostics.push({
        source,
        severity: clang[4].includes('error')
          ? 'error'
          : clang[4] === 'warning'
            ? 'warning'
            : 'note',
        file: clang[1],
        line: Number(clang[2]),
        column: clang[3] ? Number(clang[3]) : undefined,
        message: clang[5],
        raw: line,
      });
      continue;
    }
    const tool = TOOL_DIAG_RE.exec(line.trim());
    if (tool) {
      diagnostics.push({
        source,
        severity: tool[1] === 'error' ? 'error' : 'warning',
        message: tool[2],
        raw: line,
      });
    }
  }
  return diagnostics;
}

function formatDiagnostic(d: VerilatorDiagnostic): string {
  const where = d.file
    ? `${d.file}${d.line ? `:${d.line}` : ''}${d.column ? `:${d.column}` : ''}: `
    : '';
  return `[${d.source}] ${where}${d.severity}: ${d.message}\n`;
}

/**
 * Emit diagnostics to the log without flooding it: every error, the first
 * few warnings verbatim, then a one-line warnings summary (plan §2.6).
 */
function reportDiagnostics(
  diagnostics: VerilatorDiagnostic[],
  callbacks: VerilatorCallbacks,
): void {
  const MAX_WARNING_LINES = 20;
  let warningsShown = 0;
  let warningCount = 0;
  for (const d of diagnostics) {
    if (d.severity === 'warning') {
      warningCount++;
      if (warningsShown >= MAX_WARNING_LINES) continue;
      warningsShown++;
    }
    callbacks.onLog?.(d.severity === 'error' ? 'stderr' : 'stdout', formatDiagnostic(d));
  }
  if (warningCount > warningsShown) {
    callbacks.onLog?.(
      'stdout',
      `[verilator] … and ${warningCount - warningsShown} more warning(s) ` +
        `(${warningCount} total)\n`,
    );
  } else if (warningCount > 0) {
    callbacks.onLog?.('stdout', `[verilator] ${warningCount} warning(s)\n`);
  }
}

// ---------------------------------------------------------------------------
// Cache key
// ---------------------------------------------------------------------------

interface NormalizedOptions {
  top: string;
  sources: string[];
  defines: string[];
  includeDirs: string[];
  trace: boolean;
  traceDepth: number;
  timeoutCycles: number;
  resetCycles: number;
  debug: boolean;
  dbgPorts: boolean;
  xlen: number;
  ramBase?: number;
  ramSize?: number;
  entryPc?: number;
}

function normalizeOptions(
  files: Record<string, Uint8Array>,
  opts: VerilatorCompileOptions,
): NormalizedOptions {
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(opts.top)) {
    throw new VerilatorCompileError(
      'verilate',
      `invalid Verilator top module name: ${JSON.stringify(opts.top)}`,
    );
  }
  const sources = opts.sources ?? Object.keys(files).filter((p) => /\.(v|sv)$/i.test(p));
  if (!sources.length) {
    throw new VerilatorCompileError('verilate', 'no Verilog/SystemVerilog sources to verilate');
  }
  for (const source of sources) {
    if (!files[source]) {
      throw new VerilatorCompileError('verilate', `source not in file set: ${source}`);
    }
  }
  const debug = opts.debug ?? false;
  const xlen = opts.xlen ?? 64;
  if (xlen !== 32 && xlen !== 64) {
    throw new VerilatorCompileError('verilate', `invalid WHAT_XLEN ${xlen} (32 or 64)`);
  }
  return {
    top: opts.top,
    sources,
    defines: opts.defines ?? [],
    includeDirs: opts.includeDirs ?? [],
    // Snapshot-on-halt v1: the debug harness always traces.
    trace: debug ? true : (opts.trace ?? false),
    traceDepth: opts.traceDepth ?? DEFAULT_TRACE_DEPTH,
    timeoutCycles: opts.timeoutCycles ?? DEFAULT_TIMEOUT_CYCLES,
    resetCycles: opts.resetCycles ?? DEFAULT_RESET_CYCLES,
    debug,
    dbgPorts: opts.dbgPorts ?? false,
    xlen,
    ramBase: opts.ramBase,
    ramSize: opts.ramSize,
    entryPc: opts.entryPc,
  };
}

function verilatorArgs(o: NormalizedOptions): string[] {
  return [
    '--cc',
    '--top-module', o.top,
    '-O3',
    '--x-assign', 'fast',
    '--x-initial', 'fast',
    '-Wno-fatal',
    '--Mdir', 'obj',
    ...(o.trace ? ['--trace-fst', '--trace-depth', String(o.traceDepth)] : []),
    ...o.defines.map((d) => `-D${d}`),
    ...o.includeDirs.map((d) => `+incdir+${d}`),
    ...o.sources,
  ];
}

function kdbArgs(o: NormalizedOptions): string[] {
  return [
    '--json-only',
    '--top-module', o.top,
    '-Wno-fatal',
    '--Mdir', 'obj',
    ...o.defines.map((d) => `-D${d}`),
    ...o.includeDirs.map((d) => `+incdir+${d}`),
    ...o.sources,
  ];
}

function clangFlags(o: NormalizedOptions): string[] {
  return [
    '-O2',
    '-std=c++17',
    '-fno-exceptions',
    '-fno-threadsafe-statics',
    '-DVL_IGNORE_UNKNOWN_ARCH',
    ...(o.trace ? ['-DVM_TRACE=1', '-DVM_TRACE_FST=1', '-DWHAT_TRACE_FST=1'] : ['-DVM_TRACE=0']),
    `-DWHAT_RESET_CYCLES=${o.resetCycles}`,
    `-DWHAT_TIMEOUT_CYCLES=${o.timeoutCycles}`,
    ...(o.dbgPorts ? ['-DWHAT_DBG_PORTS=1'] : []),
    ...(o.debug ? [
      '-DWHAT_DEBUG_HARNESS=1', `-DWHAT_XLEN=${o.xlen}`,
      ...(o.ramBase !== undefined ? [`-DWHAT_RAM_BASE=0x${o.ramBase.toString(16)}ull`] : []),
      ...(o.ramSize !== undefined ? [`-DWHAT_RAM_SIZE=0x${o.ramSize.toString(16)}ull`] : []),
      ...(o.entryPc !== undefined ? [`-DWHAT_ENTRY=0x${o.entryPc.toString(16)}ull`] : []),
    ] : []),
    '-include', 'cstdint',
    '-Iobj',
    '-Iruntime',
    '-Iruntime/vltstd',
    ...(o.trace ? ['-Ideps'] : []),
  ];
}

/** SHA-256 over sources + flags + toolchain pins + harness/runtime version. */
export async function computeModelCacheKey(
  files: Record<string, Uint8Array>,
  opts: VerilatorCompileOptions,
): Promise<string> {
  const o = normalizeOptions(files, opts);
  const header = JSON.stringify({
    verilatorWasm: VERILATOR_WASM_VERSION,
    clang: CLANG_VERSION,
    runtime: VERILATOR_RUNTIME_VERSION,
    harness: HARNESS_VERSION,
    top: o.top,
    sources: o.sources,
    defines: o.defines,
    includeDirs: o.includeDirs,
    verilatorArgs: verilatorArgs(o),
    clangFlags: clangFlags(o),
    // Undefined (dropped by JSON) for simulate: existing model
    // cache keys stay valid; debug models key separately.
    debug: o.debug ? true : undefined,
    xlen: o.debug ? o.xlen : undefined,
  });
  const encoder = new TextEncoder();
  const chunks: Uint8Array[] = [encoder.encode(header)];
  for (const path of Object.keys(files).sort()) {
    chunks.push(encoder.encode(`\n${path}\0${files[path].byteLength}\0`));
    chunks.push(files[path]);
  }
  const total = chunks.reduce((sum, c) => sum + c.byteLength, 0);
  const joined = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  const digest = await crypto.subtle.digest('SHA-256', joined);
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, '0')).join('');
}

// ---------------------------------------------------------------------------
// Worker handle (one task at a time; terminate = cancel)
// ---------------------------------------------------------------------------

let nextRequestId = 1;

class ToolchainWorker {
  private worker: Worker;
  private pending: {
    id: number;
    resolve: (r: VerilatorWorkerResult) => void;
    reject: (e: Error) => void;
    onEvent?: (event: VerilatorWorkerEvent) => void;
    watchdog: ReturnType<typeof setTimeout>;
  } | null = null;
  private terminated = false;

  constructor() {
    this.worker = new Worker(new URL('../../workers/verilatorWorker.ts', import.meta.url), {
      type: 'module',
    });
    this.worker.addEventListener('message', (event: MessageEvent<VerilatorWorkerEvent>) => {
      const message = event.data;
      const pending = this.pending;
      if (!pending || message.id !== pending.id) return;
      if (message.type === 'done') {
        this.pending = null;
        clearTimeout(pending.watchdog);
        pending.resolve(message.result);
      } else if (message.type === 'error') {
        this.pending = null;
        clearTimeout(pending.watchdog);
        const error = new Error(message.error) as Error & {
          exitCode?: number;
          stderr?: string;
        };
        error.exitCode = message.exitCode;
        error.stderr = message.stderr;
        pending.reject(error);
      } else {
        pending.onEvent?.(message);
      }
    });
    const failPending = (message: string) => {
      const pending = this.pending;
      this.pending = null;
      if (pending) {
        clearTimeout(pending.watchdog);
        pending.reject(new Error(message));
      }
    };
    this.worker.addEventListener('error', (event: ErrorEvent) => {
      failPending(event.message || 'Verilator worker failed');
    });
    this.worker.addEventListener('messageerror', () => {
      failPending('Verilator worker message could not be deserialized');
    });
  }

  call(
    request: Omit<VerilatorWorkerRequest, 'id'>,
    transfer: Transferable[],
    onEvent?: (event: VerilatorWorkerEvent) => void,
    timeoutMs = 15 * 60 * 1000,
  ): Promise<VerilatorWorkerResult> {
    if (this.terminated) return Promise.reject(new DOMException('cancelled', 'AbortError'));
    if (this.pending) return Promise.reject(new Error('Verilator worker already busy'));
    const id = nextRequestId++;
    return new Promise<VerilatorWorkerResult>((resolve, reject) => {
      // Watchdog: a toolchain WASM that loops or dies silently
      // (OOM kill with no error event) must surface as a named
      // error, never an indefinite 'starting' (2026-12-16 hang).
      const watchdog = setTimeout(() => {
        if (this.pending?.id !== id) return;
        this.pending = null;
        this.terminated = true;
        this.worker.terminate();
        reject(new Error(
          `Verilator toolchain task '${request.type}' timed out after ` +
          `${Math.round(timeoutMs / 60000)} minutes with no result — ` +
          'the worker was terminated; retry, or Compile first then Debug'));
      }, timeoutMs);
      this.pending = { id, resolve, reject, onEvent, watchdog };
      this.worker.postMessage({ ...request, id }, transfer);
    });
  }

  terminate(): void {
    if (this.terminated) return;
    this.terminated = true;
    const pending = this.pending;
    this.pending = null;
    if (pending) clearTimeout(pending.watchdog);
    this.worker.terminate();
    pending?.reject(new DOMException('cancelled', 'AbortError'));
  }
}

function toTransferableFiles(
  files: Record<string, Uint8Array>,
): { files: Record<string, ArrayBuffer>; transfer: ArrayBuffer[] } {
  const out: Record<string, ArrayBuffer> = {};
  for (const [path, bytes] of Object.entries(files)) {
    out[path] = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    ) as ArrayBuffer;
  }
  return { files: out, transfer: Object.values(out) };
}

function fromTransferableFiles(
  files: Record<string, ArrayBuffer> | undefined,
): Record<string, Uint8Array> {
  const out: Record<string, Uint8Array> = {};
  for (const [path, buffer] of Object.entries(files ?? {})) out[path] = new Uint8Array(buffer);
  return out;
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new DOMException('cancelled', 'AbortError');
}

// ---------------------------------------------------------------------------
// Vendored runtime fetch
// ---------------------------------------------------------------------------

function normalizeRuntimeBase(runtimeBase?: string): string {
  let base = runtimeBase ?? '/verilator/';
  if (!base.endsWith('/')) base += '/';
  if (base.endsWith('/runtime/')) base = base.slice(0, -'runtime/'.length);
  return base;
}

/** Runtime TUs compiled into every model (trace stack only when tracing). */
function runtimeTus(trace: boolean): string[] {
  return [
    'runtime/verilated.cpp',
    'runtime/verilated_threads.cpp',
    ...(trace ? ['runtime/verilated_fst_c.cpp', 'deps/compress_shim.cpp'] : []),
  ];
}

/**
 * Runtime .cpp files #included by a TU rather than compiled separately
 * (verilated_fst_c.cpp includes the fstcpp sources). They must be seeded
 * into the clang VFS but never listed as TUs (duplicate symbols).
 */
function runtimeIncludedCpps(trace: boolean): string[] {
  return trace
    ? [
        'runtime/fstcpp/fstcpp_variable_info.cpp',
        'runtime/fstcpp/fstcpp_writer.cpp',
        // deps/compress_shim.cpp #includes the vendored LZ4/miniz .c
        // sources; seed them, never compile as separate TUs.
        'deps/lz4.c',
        'deps/miniz.c',
        'deps/miniz_tdef.c',
      ]
    : [];
}

/**
 * Fetch one vendored runtime file, refusing HTML. A missing file under
 * public/verilator/ is answered by the SPA fallback with index.html and
 * HTTP 200; seeding that as a header/source turns a packaging bug into
 * baffling clang errors. Name it at fetch time instead.
 */
async function fetchRuntimeFile(
  base: string,
  path: string,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const response = await fetch(`${base}${path}`, { signal });
  if (!response.ok) {
    throw new VerilatorCompileError(
      'fetch-runtime',
      `Verilator runtime fetch failed: ${response.status} ${base}${path}`,
    );
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  const contentType = response.headers.get('content-type') ?? '';
  const head = new TextDecoder().decode(bytes.subarray(0, 64)).trimStart().toLowerCase();
  if (
    contentType.includes('text/html') ||
    head.startsWith('<!doctype html') ||
    head.startsWith('<html')
  ) {
    throw new VerilatorCompileError(
      'fetch-runtime',
      `Verilator runtime file ${path} returned HTML (SPA fallback?) instead of the vendored file at ${base}${path}; refusing to seed it`,
    );
  }
  return bytes;
}

async function fetchRuntimeManifest(
  base: string,
  signal?: AbortSignal,
): Promise<string[]> {
  const bytes = await fetchRuntimeFile(base, 'runtime-files.json', signal);
  let manifest: string[] | { files?: string[] };
  try {
    manifest = JSON.parse(new TextDecoder().decode(bytes)) as
      | string[]
      | { files?: string[] };
  } catch {
    throw new VerilatorCompileError(
      'fetch-runtime',
      `Verilator runtime manifest is not valid JSON: ${base}runtime-files.json`,
    );
  }
  return Array.isArray(manifest) ? manifest : (manifest.files ?? []);
}

async function fetchRuntime(
  runtimeBase: string | undefined,
  trace: boolean,
  callbacks: VerilatorCallbacks,
  signal?: AbortSignal,
  debug = false,
): Promise<Record<string, Uint8Array>> {
  const base = normalizeRuntimeBase(runtimeBase);
  const listed = await fetchRuntimeManifest(base, signal);
  const tus = new Set([...runtimeTus(trace), ...runtimeIncludedCpps(trace)]);
  // Seed only what clang needs: headers + the runtime TUs we compile.
  const wanted = listed.filter(
    (path) =>
      !path.startsWith('/') &&
      !path.split('/').includes('..') &&
      (/\.(h|hpp)$/.test(path) || tus.has(path)),
  );
  for (const tu of tus) {
    if (!wanted.includes(tu)) {
      throw new VerilatorCompileError(
        'fetch-runtime',
        `Verilator runtime manifest is missing ${tu} (runtime/harness skew?)`,
      );
    }
  }
  const paths = [...wanted, debug ? 'harness/harness_debug.cpp' : 'harness/harness.cpp'];
  const out: Record<string, Uint8Array> = {};
  let done = 0;
  const queue = [...paths];
  const fetchOne = async (): Promise<void> => {
    for (;;) {
      const path = queue.shift();
      if (!path) return;
      out[path] = await fetchRuntimeFile(base, path, signal);
      done++;
      callbacks.onProgress?.({ stage: 'fetch-runtime', done, total: paths.length });
    }
  };
  await Promise.all(Array.from({ length: Math.min(8, paths.length) }, fetchOne));
  return out;
}

/**
 * VFS prefix under which the vendored runtime/harness/templates are
 * seeded for shell verilator/clang commands that reference it, e.g.
 * `-Iwhat-verilator/runtime what-verilator/harness/harness.cpp`.
 * Seeded files are inputs only; they are never written back to the
 * project. Single pin source: the same public/verilator tree (and
 * PIN.json) the Compile pipeline uses.
 */
export const VERILATOR_SEED_PREFIX = 'what-verilator/';

const SEED_TEMPLATES = ['templates/what_tier_a_picorv32.sv', 'templates/what_tier_a_cva6.sv'];

/**
 * Fetch the full vendored seed tree (runtime headers+sources, deps,
 * harness, Tier A templates) keyed by VERILATOR_SEED_PREFIX paths.
 * Unlike fetchRuntime (compile pipeline, trace-filtered), this seeds
 * everything a Makefile might reference, trace or not.
 */
export async function fetchVerilatorSeed(
  runtimeBase?: string,
  signal?: AbortSignal,
): Promise<Record<string, Uint8Array>> {
  const base = normalizeRuntimeBase(runtimeBase);
  const listed = await fetchRuntimeManifest(base, signal);
  const wanted = listed.filter(
    (path) =>
      !path.startsWith('/') &&
      !path.split('/').includes('..') &&
      // .c included: deps/compress_shim.cpp #includes lz4.c/miniz*.c.
      /\.(h|hpp|c|cpp)$/.test(path),
  );
  const paths = [...wanted, 'harness/harness.cpp', ...SEED_TEMPLATES];
  const out: Record<string, Uint8Array> = {};
  const queue = [...paths];
  const fetchOne = async (): Promise<void> => {
    for (;;) {
      const path = queue.shift();
      if (!path) return;
      out[`${VERILATOR_SEED_PREFIX}${path}`] = await fetchRuntimeFile(base, path, signal);
    }
  };
  await Promise.all(Array.from({ length: Math.min(8, paths.length) }, fetchOne));
  // Phase 4: seed the debug harness beside harness.cpp so a Makefile
  // `debug` target can reference
  // what-verilator/harness/harness_debug.cpp. Optional in the seed:
  // a tree without it still seeds for Simulate, and a debug target
  // referencing it then fails in make/clang naming the missing file.
  try {
    out[`${VERILATOR_SEED_PREFIX}harness/harness_debug.cpp`] =
      await fetchRuntimeFile(base, 'harness/harness_debug.cpp', signal);
  } catch (error) {
    if ((error as Error)?.name === 'AbortError') throw error;
  }
  return out;
}

// ---------------------------------------------------------------------------
// Compile orchestration
// ---------------------------------------------------------------------------


/**
 * KDB generation in an isolated worker (G-K1/G-K3): --json-only second
 * run + streaming conversion. Never throws except AbortError; failure
 * is returned as kdbError and compile proceeds without a KDB.
 */
async function generateKdb(
  files: Record<string, Uint8Array>,
  o: NormalizedOptions,
  opts: VerilatorCompileOptions,
  callbacks: VerilatorCallbacks,
  signal?: AbortSignal,
  registerWorker?: (w: ToolchainWorker) => void,
): Promise<{ kdb?: Uint8Array; kdbStats?: KdbStats; kdbError?: string; kdbMs: number }> {
  const start = performance.now();
  const worker = new ToolchainWorker();
  registerWorker?.(worker);
  const onAbort = () => worker.terminate();
  signal?.addEventListener('abort', onAbort, { once: true });
  try {
    callbacks.onProgress?.({ stage: 'kdb', message: 'Generating KDB (verilator --json-only)' });
    const input = toTransferableFiles(files);
    const result = await worker.call(
      {
        type: 'kdb',
        args: kdbArgs(o),
        files: input.files,
        top: o.top,
        toolchainBase: opts.toolchainBase,
      },
      input.transfer,
    );
    const kdb = fromTransferableFiles(result.files)['design.kdb'];
    if (!kdb) throw new Error('KDB worker returned no design.kdb');
    const stats = result.kdbStats;
    callbacks.onLog?.(
      'stdout',
      `[verilator] KDB generated: ${kdb.byteLength} bytes` +
        (stats
          ? `, ${stats.defs} defs, ${stats.instances} instances, ` +
            `${stats.sigdefs} signal defs, ${stats.drivers} drivers` +
            (stats.driversDropped ? ' (drivers dropped: over cap)' : '')
          : '') +
        '\n',
    );
    return { kdb, kdbStats: stats, kdbMs: performance.now() - start };
  } catch (error) {
    if ((error as Error)?.name === 'AbortError') throw error;
    const message = (error as Error)?.message ?? String(error);
    callbacks.onLog?.('stderr', `[verilator] KDB generation failed (non-fatal): ${message}\n`);
    return { kdbError: message, kdbMs: performance.now() - start };
  } finally {
    signal?.removeEventListener('abort', onAbort);
    worker.terminate();
  }
}

export async function compileVerilator(
  files: Record<string, Uint8Array>,
  opts: VerilatorCompileOptions,
  callbacks: VerilatorCallbacks = {},
  signal?: AbortSignal,
): Promise<VerilatorCompileResult> {
  const totalStart = performance.now();
  const timings: VerilatorTimings = { totalMs: 0 };
  const o = normalizeOptions(files, opts);
  throwIfAborted(signal);

  const key = await computeModelCacheKey(files, opts);
  if (opts.cache !== false) {
    const cacheStart = performance.now();
    callbacks.onProgress?.({ stage: 'cache', message: 'Checking compiled-model cache' });
    const cached = await getCachedModel(key);
    timings.cacheMs = performance.now() - cacheStart;
    throwIfAborted(signal);
    if (cached) {
      callbacks.onLog?.('stdout', `[verilator] compiled-model cache hit (${key.slice(0, 12)}…)\n`);
      let kdb: Uint8Array | undefined;
      let kdbStats: KdbStats | undefined;
      let kdbError: string | undefined;
      if (opts.kdb !== false && !o.debug) {
        kdb = (await getCachedKdb(key)) ?? undefined;
        if (kdb) {
          callbacks.onLog?.('stdout', `[verilator] KDB cache hit (${kdb.byteLength} bytes)\n`);
        } else {
          // Entry predates KDB generation (or converter rev changed):
          // generate once, non-fatally, and store beside the model.
          const gen = await generateKdb(files, o, opts, callbacks, signal);
          kdb = gen.kdb; kdbStats = gen.kdbStats; kdbError = gen.kdbError;
          timings.kdbMs = gen.kdbMs;
          if (kdb) await putCachedKdb(key, kdb);
        }
      }
      callbacks.onProgress?.({ stage: 'done', message: 'Cache hit' });
      timings.totalMs = performance.now() - totalStart;
      return {
        wasm: cached, cacheHit: true, key, diagnostics: [], warningCount: 0,
        timings, kdb, kdbStats, kdbError,
      };
    }
  }

  const workers = new Set<ToolchainWorker>();
  const spawn = (): ToolchainWorker => {
    const worker = new ToolchainWorker();
    workers.add(worker);
    return worker;
  };
  const onAbort = () => {
    for (const worker of workers) worker.terminate();
  };
  signal?.addEventListener('abort', onAbort, { once: true });

  const diagnostics: VerilatorDiagnostic[] = [];
  try {
    // Fetch vendored runtime + harness.
    const fetchStart = performance.now();
    callbacks.onProgress?.({ stage: 'fetch-runtime', message: 'Fetching Verilator runtime' });
    const runtime = await fetchRuntime(opts.runtimeBase, o.trace, callbacks, signal, o.debug);
    timings.fetchRuntimeMs = performance.now() - fetchStart;
    throwIfAborted(signal);

    // Verilate.
    const verilateStart = performance.now();
    callbacks.onProgress?.({
      stage: 'verilate',
      message: `Verilating ${o.top} (verilator-wasm ${VERILATOR_WASM_VERSION})`,
    });
    let verilateStderr = '';
    const verilateWorker = spawn();
    const input = toTransferableFiles(files);
    const verilateResult = await verilateWorker.call(
      {
        type: 'verilate',
        args: verilatorArgs(o),
        files: input.files,
        toolchainBase: opts.toolchainBase,
      },
      input.transfer,
      (event) => {
        if (event.type === 'log') {
          // Verilator's stdout is its build report; diagnostics are stderr.
          // The report is not forwarded (verilator-wasm decodes it with
          // spaced characters); a summary line is logged below instead.
          if (event.stream === 'stderr') verilateStderr += event.text;
        } else if (event.type === 'progress') {
          callbacks.onProgress?.({ stage: 'verilate', done: event.done, total: event.total });
        }
      },
    );
    verilateWorker.terminate();
    workers.delete(verilateWorker);
    timings.verilateMs = performance.now() - verilateStart;
    const verilateDiagnostics = parseDiagnostics(
      verilateResult.stderr ?? verilateStderr,
      'verilator',
    );
    diagnostics.push(...verilateDiagnostics);
    reportDiagnostics(verilateDiagnostics, callbacks);
    if (verilateResult.exitCode !== 0) {
      const first = verilateDiagnostics.find((d) => d.severity === 'error');
      throw new VerilatorCompileError(
        'verilate',
        `verilator failed (exit ${verilateResult.exitCode})` +
          (first ? `: ${formatDiagnostic(first).trim()}` : ''),
        diagnostics,
      );
    }
    const generated = fromTransferableFiles(verilateResult.files);
    const generatedTus = Object.keys(generated)
      .filter((p) => p.endsWith('.cpp'))
      .sort();
    if (!generatedTus.length) {
      throw new VerilatorCompileError('verilate', 'verilator produced no C++ model', diagnostics);
    }
    const generatedBytes = generatedTus.reduce((sum, p) => sum + generated[p].byteLength, 0);
    callbacks.onLog?.(
      'stdout',
      `[verilator] verilated ${o.top}: ${generatedTus.length} C++ files, ` +
        `${Math.round(generatedBytes / 1024)} KiB\n`,
    );
    throwIfAborted(signal);

    // KDB generation runs in its own worker in parallel with clang;
    // awaited after link. Non-fatal on failure (G-K1).
    const kdbPromise =
      opts.kdb === false || o.debug
        ? null
        : generateKdb(files, o, opts, callbacks, signal, (w) => workers.add(w));
    // Mark handled now; the await after link still observes rejection.
    void kdbPromise?.catch(() => undefined);

    // Assemble the clang file set: generated model + runtime + harness + shim.
    const harnessPath = o.debug ? 'harness/harness_debug.cpp' : 'harness/harness.cpp';
    const harness = runtime[harnessPath];
    if (!harness) {
      throw new VerilatorCompileError('fetch-runtime', `${harnessPath} missing from runtime`);
    }
    const compileFiles: Record<string, Uint8Array> = { ...generated };
    for (const [path, bytes] of Object.entries(runtime)) {
      if (path !== harnessPath) compileFiles[path] = bytes;
    }
    compileFiles['harness.cpp'] = harness;
    compileFiles['what_top.h'] = new TextEncoder().encode(
      `#pragma once\n#define WHAT_TOP_HEADER "V${o.top}.h"\n` +
        `#define WHAT_TOP_CLASS V${o.top}\n#define WHAT_TOP_NAME "${o.top}"\n#include WHAT_TOP_HEADER\n`,
    );
    const flags = clangFlags(o);
    const tus = [...runtimeTus(o.trace), ...generatedTus, 'harness.cpp'];

    const runClang = async (
      worker: ToolchainWorker,
      stage: 'compile' | 'link',
      args: string[],
      seed: Record<string, Uint8Array>,
    ): Promise<Record<string, Uint8Array>> => {
      let stderr = '';
      const packed = toTransferableFiles(seed);
      try {
        const result = await worker.call(
          { type: 'clang', args, files: packed.files, toolchainBase: opts.toolchainBase },
          packed.transfer,
          (event) => {
            if (event.type === 'log') {
              if (event.stream === 'stderr') stderr += event.text;
              else callbacks.onLog?.('stdout', event.text);
            } else if (event.type === 'progress') {
              callbacks.onProgress?.({ stage, done: event.done, total: event.total });
            }
          },
        );
        const clangDiagnostics = parseDiagnostics(result.stderr ?? stderr, 'clang');
        diagnostics.push(...clangDiagnostics);
        reportDiagnostics(clangDiagnostics, callbacks);
        return fromTransferableFiles(result.files);
      } catch (error) {
        if ((error as Error)?.name === 'AbortError') throw error;
        const text = (error as { stderr?: string }).stderr ?? stderr;
        const clangDiagnostics = parseDiagnostics(text, 'clang');
        diagnostics.push(...clangDiagnostics);
        reportDiagnostics(clangDiagnostics, callbacks);
        const first = clangDiagnostics.find((d) => d.severity === 'error');
        throw new VerilatorCompileError(
          stage,
          `clang ${stage} failed` +
            (first ? `: ${formatDiagnostic(first).trim()}` : `: ${(error as Error).message}`),
          diagnostics,
        );
      }
    };

    // Compile: unity for small models, per-TU pool (cap 4) for large ones.
    const compileStart = performance.now();
    let wasm: Uint8Array;
    if (generatedBytes < (opts.unityThresholdBytes ?? UNITY_THRESHOLD_BYTES)) {
      callbacks.onProgress?.({
        stage: 'compile',
        message: `Compiling model (unity, clang ${CLANG_VERSION})`,
        done: 0,
        total: 1,
      });
      const unity = tus.map((tu) => `#include "${tu}"`).join('\n') + '\n';
      const seed = { ...compileFiles, 'unity.cpp': new TextEncoder().encode(unity) };
      const worker = spawn();
      const outputs = await runClang(
        worker,
        'compile',
        ['clang++', ...flags, ...(o.debug ? ['-Wl,--allow-undefined'] : []), 'unity.cpp', '-o', 'sim.wasm'],
        seed,
      );
      worker.terminate();
      workers.delete(worker);
      timings.compileMs = performance.now() - compileStart;
      callbacks.onProgress?.({ stage: 'compile', done: 1, total: 1 });
      if (!outputs['sim.wasm']) {
        throw new VerilatorCompileError('compile', 'clang produced no sim.wasm', diagnostics);
      }
      wasm = outputs['sim.wasm'];
    } else {
      callbacks.onProgress?.({
        stage: 'compile',
        message: `Compiling ${tus.length} translation units`,
        done: 0,
        total: tus.length,
      });
      // Per-TU seed: headers + #included runtime cpps + the one TU
      // (other generated/runtime .cpp files stay out).
      const headers: Record<string, Uint8Array> = {};
      const included = new Set(runtimeIncludedCpps(o.trace));
      for (const [path, bytes] of Object.entries(compileFiles)) {
        if (/\.(h|hpp)$/.test(path) || included.has(path)) headers[path] = bytes;
      }
      const poolSize = Math.min(
        MAX_COMPILE_WORKERS,
        tus.length,
        Math.max(1, navigator.hardwareConcurrency || 1),
      );
      const pool = Array.from({ length: poolSize }, spawn);
      const objects: Record<string, Uint8Array> = {};
      let nextTu = 0;
      let doneTus = 0;
      await Promise.all(
        pool.map(async (worker) => {
          for (;;) {
            const index = nextTu++;
            if (index >= tus.length) return;
            throwIfAborted(signal);
            const tu = tus[index];
            const objectName = `tu_${index}.o`;
            const outputs = await runClang(
              worker,
              'compile',
              ['clang++', ...flags, '-c', tu, '-o', objectName],
              { ...headers, [tu]: compileFiles[tu] },
            );
            if (!outputs[objectName]) {
              throw new VerilatorCompileError(
                'compile',
                `clang produced no object for ${tu}`,
                diagnostics,
              );
            }
            objects[objectName] = outputs[objectName];
            doneTus++;
            callbacks.onProgress?.({ stage: 'compile', done: doneTus, total: tus.length });
          }
        }),
      );
      timings.compileMs = performance.now() - compileStart;
      throwIfAborted(signal);

      const linkStart = performance.now();
      callbacks.onProgress?.({ stage: 'link', message: 'Linking sim.wasm' });
      const outputs = await runClang(
        pool[0],
        'link',
        ['clang++', '-O2', ...(o.debug ? ['-Wl,--allow-undefined'] : []), ...Object.keys(objects).sort(), '-o', 'sim.wasm'],
        objects,
      );
      timings.linkMs = performance.now() - linkStart;
      if (!outputs['sim.wasm']) {
        throw new VerilatorCompileError('link', 'link produced no sim.wasm', diagnostics);
      }
      wasm = outputs['sim.wasm'];
    }
    throwIfAborted(signal);

    const kdbResult = kdbPromise ? await kdbPromise : undefined;
    if (kdbResult) timings.kdbMs = kdbResult.kdbMs;
    throwIfAborted(signal);

    if (opts.cache !== false) {
      // No partial cache on cancel: the store happens only after a complete
      // link, and an abort landing during it still leaves a whole entry
      // (temp+rename in modelCache) rather than a torn one.
      await putCachedModel(key, wasm, {
        top: o.top,
        trace: o.trace,
        verilatorWasm: VERILATOR_WASM_VERSION,
        clang: CLANG_VERSION,
        runtime: VERILATOR_RUNTIME_VERSION,
        harness: HARNESS_VERSION,
      });
      if (kdbResult?.kdb) await putCachedKdb(key, kdbResult.kdb);
    }
    callbacks.onProgress?.({ stage: 'done', message: 'Compiled' });
    timings.totalMs = performance.now() - totalStart;
    return {
      wasm,
      cacheHit: false,
      key,
      diagnostics,
      warningCount: diagnostics.filter((d) => d.severity === 'warning').length,
      timings,
      kdb: kdbResult?.kdb,
      kdbStats: kdbResult?.kdbStats,
      kdbError: kdbResult?.kdbError,
    };
  } finally {
    signal?.removeEventListener('abort', onAbort);
    for (const worker of workers) worker.terminate();
  }
}

// ---------------------------------------------------------------------------
// Run
// ---------------------------------------------------------------------------

export function parseHarnessResult(output: string): {
  done: boolean;
  timeout: boolean;
  cycles: number | null;
} {
  const done = /WHAT_DONE cycles=(\d+)/.exec(output);
  if (done) return { done: true, timeout: false, cycles: Number(done[1]) };
  const timeout = /WHAT_TIMEOUT cycles=(\d+)/.exec(output);
  if (timeout) return { done: false, timeout: true, cycles: Number(timeout[1]) };
  return { done: false, timeout: false, cycles: null };
}

/** Run a compiled model in a fresh worker under the WASI shim. */
export async function runVerilatorSim(
  wasm: Uint8Array,
  opts: VerilatorRunOptions = {},
  signal?: AbortSignal,
): Promise<VerilatorRunResult> {
  throwIfAborted(signal);
  const worker = new ToolchainWorker();
  const onAbort = () => worker.terminate();
  signal?.addEventListener('abort', onAbort, { once: true });
  try {
    const seed = toTransferableFiles(opts.files ?? {});
    const wasmBuffer = wasm.buffer.slice(
      wasm.byteOffset,
      wasm.byteOffset + wasm.byteLength,
    ) as ArrayBuffer;
    const result = await worker.call(
      { type: 'runSim', args: opts.args ?? [], files: seed.files, wasm: wasmBuffer },
      [...seed.transfer, wasmBuffer],
      (event) => {
        if (event.type === 'log') opts.onLog?.(event.stream, event.text);
      },
    );
    const output = result.output ?? '';
    return {
      output,
      stderr: result.stderr ?? '',
      code: result.code ?? -1,
      files: fromTransferableFiles(result.files),
      error: result.error,
      ...parseHarnessResult(output),
    };
  } finally {
    signal?.removeEventListener('abort', onAbort);
    worker.terminate();
  }
}

// ---------------------------------------------------------------------------
// Generic single-tool task (shell tab): one verilate / clang / runSim call
// in a fresh worker, same pinned packages and protocol as the pipeline.
// ---------------------------------------------------------------------------

export interface VerilatorToolTaskOptions {
  /** verilate/clang argv (clang argv[0] is 'clang' or 'clang++'); runSim argv. */
  args: string[];
  /** Input VFS (verilate/clang) or WASI preopen seed (runSim). */
  files?: Record<string, Uint8Array>;
  /** runSim model bytes. */
  wasm?: Uint8Array;
  toolchainBase?: string;
  /** runSim SMT bridge SAB, see VerilatorWorkerRequest.smtSab. */
  smtSab?: SharedArrayBuffer;
  onLog?: (stream: 'stdout' | 'stderr', text: string) => void;
  /** Toolchain package download progress (clang fetch). */
  onProgress?: (done: number, total: number) => void;
}

export interface VerilatorToolTaskResult {
  /** verilate exit code; clang 0 on success; runSim guest exit code. */
  exitCode: number;
  /** New/changed files (verilate: generated; clang: outputs; runSim: dirty preopen). */
  files: Record<string, Uint8Array>;
  /** runSim trap message, when exitCode is -1. */
  error?: string;
}


/**
 * Classify shell-clang compile flags for the per-TU split.
 * Returns the flags that must also reach the link step, or null
 * when a flag is outside the known-safe set -- the caller then
 * falls back to the unity invocation instead of silently
 * dropping a flag whose link semantics we do not know
 * (2026-12-16 per-TU audit).
 */
function perTuLinkCarryFlags(compileFlags: string[]): string[] | null {
  const carry: string[] = [];
  const separateArg = new Set([
    '-I', '-D', '-U', '-include', '-isystem', '-iquote', '-idirafter',
    '-imacros', '-std', '-target', '--target', '--sysroot', '-isysroot',
    '-x', '-MF', '-MT', '-MQ',
  ]);
  // Compile-only flags with no link-step meaning.
  const compileOnly = [
    /^-I/, /^-D/, /^-U/, /^-include$/, /^-isystem/, /^-iquote/,
    /^-idirafter/, /^-imacros/, /^-x$/, /^-MF$/, /^-MT$/, /^-MQ$/,
    /^-MMD$/, /^-MD$/, /^-MP$/, /^-MG$/, /^-W/, /^-w$/, /^-ansi$/,
    /^-pedantic/, /^-pipe$/, /^-nostdinc(\+\+)?$/,
    /^-f(no-)?(threadsafe-statics|strict-aliasing|wrapv|short-enums|short-wchar|signed-char|unsigned-char|common|omit-frame-pointer|unroll-loops|fast-math|math-errno|builtin|ident|semantic-interposition|color-diagnostics|caret-diagnostics)$/,
    /^-f(no-)?builtin-/, /^-finline/, /^-fvisibility-inlines-hidden$/,
    /^-f(debug|macro|file)-prefix-map=/, /^-fdiagnostics/,
    /^-fmessage-length/, /^-fshow-/, /^-fdata-sections$/,
    /^-ffunction-sections$/,
  ];
  // Flags that affect codegen AND the link; carried verbatim.
  const carryPatterns = [
    /^-O/, /^-std=/, /^--target=/, /^-flto/, /^-fsanitize/,
    /^-f(no-)?exceptions$/, /^-f(no-)?rtti$/, /^-g/, /^-m/,
    /^-stdlib=/, /^-static$/, /^-pie$/, /^-rdynamic$/,
    /^-f(no-)?(PIC|pic|PIE|pie)$/, /^-fvisibility=/,
    /^-fstack-protector/, /^--sysroot=/, /^-ffreestanding$/,
    /^-fno-plt$/, /^-pthread$/,
  ];
  for (let i = 0; i < compileFlags.length; i++) {
    const f = compileFlags[i];
    if (separateArg.has(f)) {
      const arg = compileFlags[i + 1];
      if (arg === undefined) return null;
      // Separate-argument forms of link-relevant flags ride along.
      if (['-std', '-target', '--target', '--sysroot', '-isysroot']
          .includes(f)) {
        carry.push(f, arg);
      }
      i++;
      continue;
    }
    if (carryPatterns.some((re) => re.test(f))) { carry.push(f); continue; }
    if (compileOnly.some((re) => re.test(f))) continue;
    return null; // unknown flag: unity, never a silent drop
  }
  return carry;
}

/**
 * Shell clang++ with many TUs (Makefile model build): compile
 * per-TU across a pool of up to 4 workers (G9 cap, same as the
 * backend pipeline) instead of one serial unity invocation in a
 * single WASM instance. The unity form emits nothing for minutes
 * and its memory accumulates across TUs -- the 2026-12-16
 * 'starting forever' hang at the sim-debug clang step. Per-TU
 * also gives progress lines the Debug detail heartbeat can show.
 * Returns null when the argv shape is not a plain multi-TU
 * compile+link (caller falls back to the single invocation).
 */
async function runShellClangPerTu(
  opts: VerilatorToolTaskOptions,
  signal?: AbortSignal,
): Promise<VerilatorToolTaskResult | null> {
  const argv = opts.args;
  const files = opts.files ?? {};
  if (argv.length < 2) return null;
  const sources: string[] = [];
  const linkInputs: string[] = [];
  const compileFlags: string[] = [];
  const linkFlags: string[] = [];
  let output: string | null = null;
  for (let i = 1; i < argv.length; i++) {
    const a = argv[i];
    if (a === '-o') { output = argv[++i] ?? null; continue; }
    if (a.startsWith('-o') && a.length > 2) { output = a.slice(2); continue; }
    if (a === '-c' || a === '-E' || a === '-S' || a === '-shared' ||
        a === '--version' || a === '-v') return null;
    if (/\.(?:cpp|cc|cxx|c)$/i.test(a) && !a.startsWith('-')) {
      sources.push(a); continue;
    }
    if (/\.(?:o|a)$/i.test(a) && !a.startsWith('-')) {
      linkInputs.push(a); continue;
    }
    if (a.startsWith('-Wl,') || a.startsWith('-l') || a.startsWith('-L') ||
        a === '-pthread' || a === '-s') {
      linkFlags.push(a);
      if (a === '-pthread') compileFlags.push(a);
      continue;
    }
    if (!a.startsWith('-')) return null; // unknown positional: unity
    compileFlags.push(a);
    // Flags taking a separate argument keep it with the flag.
    if (['-I', '-D', '-U', '-include', '-isystem', '-iquote', '-idirafter',
         '-imacros', '-std', '-target', '--target', '--sysroot',
         '-isysroot', '-x', '-MF', '-MT', '-MQ'].includes(a) &&
        i + 1 < argv.length) {
      compileFlags.push(argv[++i]);
    }
  }
  if (!output || sources.length < 5) return null;
  const totalBytes = sources.reduce(
    (n, src) => n + (files[src]?.byteLength ?? 0), 0);
  if (totalBytes < 2 * 1024 * 1024) return null;
  if (sources.some((src) => !files[src])) return null;
  // A named .o/.a absent from the VFS: refuse the shape up front
  // (unity reports it by name) instead of linking without it.
  if (linkInputs.some((input) => !files[input])) return null;
  const carryFlags = perTuLinkCarryFlags(compileFlags);
  if (!carryFlags) return null;

  const sourceSet = new Set(sources);
  // Per-TU VFS: headers and #included sources (compress_shim
  // includes lz4.c/miniz.c, fstcpp includes its .cpp parts),
  // plus this TU -- not the other model TUs or project RTL.
  // Shared seed: includable extensions (incl. template bodies
  // and data tables), non-listed source files, anything under
  // a -I directory, and the literal #include closure of the
  // TUs/headers (covers extensionless headers and a listed
  // source #included by another TU). The whole project is in
  // `files`, so seeding everything would copy RTL/firmware
  // into every worker; the closure keeps it to what is named.
  const includeDirs: string[] = [];
  for (let i = 0; i < compileFlags.length; i++) {
    const f = compileFlags[i];
    if (f === '-I' || f === '-isystem' || f === '-iquote') {
      if (compileFlags[i + 1]) includeDirs.push(compileFlags[i + 1]);
    } else if (f.startsWith('-I') && f.length > 2) {
      includeDirs.push(f.slice(2));
    }
  }
  const shared: Record<string, Uint8Array> = {};
  for (const [path, bytes] of Object.entries(files)) {
    if (sourceSet.has(path)) continue;
    if (/\.(?:h|hh|hpp|hxx|inc|inl|def|cfg|dat|tpp|ipp|tcc|txt|json|mem|hex|c|cpp|cc|cxx)$/i.test(path) ||
        path.startsWith('what-verilator/deps/') ||
        path.includes('/fstcpp/') || path.startsWith('what-verilator/runtime/vltstd/') ||
        includeDirs.some((dir) => {
          const d = dir.replace(/^\.\//, '').replace(/\/?$/, '/');
          return d !== '/' && path.startsWith(d);
        })) {
      shared[path] = bytes;
    }
  }
  // #include closure: seed every literally-included file that
  // exists in the project, even a listed TU or extensionless.
  const decoder = new TextDecoder();
  const scanned = new Set<string>();
  const queue = [...sources, ...Object.keys(shared)];
  while (queue.length > 0) {
    const path = queue.pop()!;
    if (scanned.has(path) || !files[path]) continue;
    scanned.add(path);
    if (files[path].byteLength > 8 * 1024 * 1024) continue;
    const text = decoder.decode(files[path]);
    for (const m of text.matchAll(/#\s*include\s*[<"]([^>"]+)[>"]/g)) {
      const inc = m[1];
      const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '';
      const candidates = [
        dir ? `${dir}/${inc}` : inc, inc,
        ...includeDirs.map((d) => `${d.replace(/\/$/, '')}/${inc}`),
      ];
      for (const cand of candidates) {
        const norm = cand.replace(/^\.\//, '');
        if (files[norm] && !shared[norm] && !sourceSet.has(norm)) {
          shared[norm] = files[norm];
          queue.push(norm);
        } else if (files[norm] && sourceSet.has(norm) && !shared[norm]) {
          // Listed TU #included by another TU: seed it too.
          shared[norm] = files[norm];
        }
      }
    }
  }
  const objects: Record<string, Uint8Array> = {};
  let done = 0;
  let next = 0;
  let failure: VerilatorToolTaskResult | null = null;
  // Cap by hardwareConcurrency like the backend pipeline: four
  // concurrent clang WASM workers is the memory-heaviest shape
  // on the device class where the original hang happened.
  const poolSize = Math.min(
    4, sources.length,
    Math.max(1, navigator.hardwareConcurrency || 1));
  // A TU failure aborts in-flight workers instead of waiting
  // for the rest (up to the watchdog).
  const poolAbort = new AbortController();
  const onExternalAbort = () => poolAbort.abort();
  signal?.addEventListener('abort', onExternalAbort, { once: true });
  const runOne = async (): Promise<void> => {
    while (next < sources.length && !failure) {
      throwIfAborted(poolAbort.signal);
      const idx = next++;
      const src = sources[idx];
      const obj = `__what_obj_${idx}.o`;
      const result = await runVerilatorToolTask('clang', {
        args: [argv[0], ...compileFlags, '-c', src, '-o', obj],
        files: { ...shared, [src]: files[src] },
        toolchainBase: opts.toolchainBase,
        onLog: opts.onLog,
        onProgress: opts.onProgress,
      }, poolAbort.signal);
      if (result.exitCode !== 0 || !result.files[obj]) {
        failure = { exitCode: result.exitCode || 1, files: {} };
        poolAbort.abort();
        return;
      }
      objects[obj] = result.files[obj];
      done++;
      opts.onLog?.('stderr',
        `[clang++] compiled ${done}/${sources.length} ${src}\n`);
    }
  };
  try {
    await Promise.all(Array.from({ length: poolSize }, () => runOne()));
  } catch (e) {
    if (!failure) throw e; // external abort; failure path below
  } finally {
    signal?.removeEventListener('abort', onExternalAbort);
  }
  if (failure) return failure;
  throwIfAborted(signal);
  opts.onLog?.('stderr', `[clang++] linking ${output}\n`);
  const linkFiles: Record<string, Uint8Array> = { ...objects };
  for (const input of linkInputs) {
    if (files[input]) linkFiles[input] = files[input];
  }
  // Known compile+link flags ride along (classified above;
  // unknown flags already fell back to unity).
  return runVerilatorToolTask('clang', {
    args: [argv[0], ...carryFlags, ...linkFlags,
           ...Object.keys(objects).sort(), ...linkInputs, '-o', output],
    files: linkFiles,
    toolchainBase: opts.toolchainBase,
    onLog: opts.onLog,
    onProgress: opts.onProgress,
  }, signal);
}

/**
 * Run one toolchain task. Tool-level failure (verilator/clang non-zero
 * exit) is a result, not a throw; package/worker failure throws, abort
 * throws AbortError. Log output streams via onLog and is not repeated
 * in the result.
 */
export async function runVerilatorToolTask(
  task: 'verilate' | 'clang' | 'riscvClang' | 'runSim',
  opts: VerilatorToolTaskOptions,
  signal?: AbortSignal,
): Promise<VerilatorToolTaskResult> {
  throwIfAborted(signal);
  if (task === 'clang') {
    const perTu = await runShellClangPerTu(opts, signal);
    if (perTu) return perTu;
  }
  const worker = new ToolchainWorker();
  const onAbort = () => worker.terminate();
  signal?.addEventListener('abort', onAbort, { once: true });
  try {
    const seed = toTransferableFiles(opts.files ?? {});
    const transfer = [...seed.transfer];
    let wasmBuffer: ArrayBuffer | undefined;
    if (opts.wasm) {
      wasmBuffer = opts.wasm.buffer.slice(
        opts.wasm.byteOffset,
        opts.wasm.byteOffset + opts.wasm.byteLength,
      ) as ArrayBuffer;
      transfer.push(wasmBuffer);
    }
    const result = await worker.call(
      {
        type: task,
        args: opts.args,
        files: seed.files,
        wasm: wasmBuffer,
        toolchainBase: opts.toolchainBase,
        smtSab: opts.smtSab,
      },
      transfer,
      (event) => {
        if (event.type === 'log') opts.onLog?.(event.stream, event.text);
        else if (event.type === 'progress') opts.onProgress?.(event.done, event.total);
      },
    );
    return {
      exitCode: result.exitCode ?? result.code ?? 0,
      files: fromTransferableFiles(result.files),
      error: result.error,
    };
  } catch (error) {
    // clang reports a non-zero exit as a worker error carrying exitCode;
    // that is a tool result, not a package/worker failure.
    const exitCode = (error as { exitCode?: unknown })?.exitCode;
    if (typeof exitCode === 'number') return { exitCode, files: {} };
    throw error;
  } finally {
    signal?.removeEventListener('abort', onAbort);
    worker.terminate();
  }
}

/**
 * Convert a verilator --json-only AST (tree + meta) to a KDB in an
 * isolated worker (shell `what-kdb` command). Sources are embedded
 * by path/basename match, same converter and caps as compile-time
 * KDB generation. Throws on failure (the shell reports it; unlike
 * compile-time generation this is an explicit user command).
 */
export async function convertKdbViaWorker(
  tree: Uint8Array,
  meta: Uint8Array,
  top: string,
  sources: Record<string, Uint8Array>,
  signal?: AbortSignal,
): Promise<{ kdb: Uint8Array; stats?: KdbStats }> {
  throwIfAborted(signal);
  const worker = new ToolchainWorker();
  const onAbort = () => worker.terminate();
  signal?.addEventListener('abort', onAbort, { once: true });
  try {
    const seed = toTransferableFiles({
      ...sources,
      '__what_tree.json': tree,
      '__what_meta.json': meta,
    });
    const result = await worker.call(
      { type: 'kdbConvert', files: seed.files, top },
      seed.transfer,
    );
    const kdb = fromTransferableFiles(result.files)['design.kdb'];
    if (!kdb) throw new Error('KDB converter returned no design.kdb');
    return { kdb, stats: result.kdbStats };
  } finally {
    signal?.removeEventListener('abort', onAbort);
    worker.terminate();
  }
}

// Re-exported so callers need one import for the backend surface.
export { clearModelCache, modelCacheStats } from './modelCache';
export type { ModelCacheStats } from './modelCache';
