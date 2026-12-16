// Project-level Verilator backend flow (phase 2): adapts an open
// project's manifest/files to the phase-1 toolchain API
// (compileVerilator/runVerilatorSim), Tier A template injection, and
// per-run firmware seeding. projectService owns logs/artifacts/events;
// this module owns the backend specifics.

import type { ProjectManifest } from './projectStore';
import { elfToHexAt } from './elfToHex';

export interface VerilatorProjectFile {
  name: string;
  content: string;
}

export type LogSink = (stream: 'stdout' | 'stderr', text: string) => void;

/** Tier A templates shipped in public/verilator/templates/. */
export const TIER_A_TEMPLATES: Record<string, { file: string; top: string }> = {
  picorv32: { file: 'what_tier_a_picorv32.sv', top: 'soc' },
  cva6: { file: 'what_tier_a_cva6.sv', top: 'soc' },
};

/**
 * Toolchain package base override for mirrors/self-hosting and local
 * E2E (CDN unreachable): localStorage 'what:toolchainBase', same layout
 * as the CDN (verilator-wasm/, @yowasp/clang/). Unset = pinned CDN.
 */
export function toolchainBaseOverride(): string | undefined {
  try {
    return localStorage.getItem('what:toolchainBase') ?? undefined;
  } catch {
    return undefined;
  }
}

const enc = new TextEncoder();

/**
 * Compile the project with the Verilator backend. Sources keep their
 * project-relative paths (src/…, include/<dir>/…) so diagnostics map
 * to file:line in the project. A Tier A template, when selected, is
 * fetched and injected as what_tier_a.sv (its content is in the model
 * cache key, so template updates invalidate cached models).
 */
export async function compileProjectVerilator(
  manifest: ProjectManifest,
  files: VerilatorProjectFile[],
  includeFiles: Array<{ dir: string; name: string; content: string }>,
  onLog: LogSink,
  signal?: AbortSignal,
  opts?: { debug?: boolean; xlen?: number; ramBase?: number; ramSize?: number; entryPc?: number },
): Promise<{ wasm: Uint8Array; cacheHit: boolean; kdb?: Uint8Array }> {
  const { compileVerilator } = await import('./verilatorToolchain');
  const v = manifest.verilator;
  const fileSet: Record<string, Uint8Array> = {};
  for (const f of files) fileSet[`src/${f.name}`] = enc.encode(f.content);
  for (const inc of includeFiles) {
    fileSet[`include/${inc.dir}/${inc.name}`] = enc.encode(inc.content);
  }
  const sources = files
    .map((f) => `src/${f.name}`)
    .filter((p) => /\.(v|sv)$/i.test(p));

  let top = manifest.top;
  const defines = [...manifest.defines];
  if (v.template) {
    const template = TIER_A_TEMPLATES[v.template];
    if (!template) {
      throw new Error(
        `unknown Verilator Tier A template ${JSON.stringify(v.template)} ` +
          `(known: ${Object.keys(TIER_A_TEMPLATES).join(', ')})`,
      );
    }
    const response = await fetch(`/verilator/templates/${template.file}`, { signal });
    if (!response.ok) {
      throw new Error(`Tier A template fetch failed: ${response.status} ${template.file}`);
    }
    fileSet['what_tier_a.sv'] = new Uint8Array(await response.arrayBuffer());
    sources.push('what_tier_a.sv');
    if (!top) top = template.top;
    defines.push(`WHAT_RAM_SIZE=${v.ramSize}`);
    onLog('stdout', `[verilator] Tier A template ${v.template} (top ${top})`);
  }
  if (!top) {
    throw new Error(
      'no top module set — set the wrapper top in project settings ' +
        '(Tier B contract ports: clk/rst in, uart_valid/uart_data/done out)',
    );
  }
  if (!sources.length) throw new Error('no Verilog/SystemVerilog sources in project');

  const includeDirs = [
    ...new Set([
      ...manifest.includeDirs.map((d) => `include/${d}`),
      ...includeFiles.map((inc) => `include/${inc.dir}`),
    ]),
  ];

  let lastProgress = '';
  const result = await compileVerilator(
    fileSet,
    {
      top,
      sources,
      defines,
      includeDirs,
      // Debug variant always traces (snapshot-on-halt v1).
      trace: opts?.debug ? true : v.trace,
      traceDepth: v.traceDepth,
      debug: opts?.debug,
      dbgPorts: v.template === 'cva6',
      xlen: opts?.xlen,
      ramBase: opts?.ramBase,
      ramSize: opts?.ramSize,
      entryPc: opts?.entryPc,
      kdb: opts?.debug ? false : undefined,
      timeoutCycles: v.timeoutCycles,
      resetCycles: v.resetCycles,
      toolchainBase: toolchainBaseOverride(),
    },
    {
      onProgress: (p) => {
        const line =
          p.stage === 'compile' && p.total
            ? `[verilator] compile ${p.done ?? 0}/${p.total}`
            : p.message
              ? `[verilator] ${p.message}`
              : '';
        // Progress lines replace, not accumulate: only stage changes
        // and coarse compile fractions reach the log.
        if (line && line !== lastProgress) {
          if (p.stage !== 'compile' || (p.done ?? 0) === 0 || p.done === p.total) {
            onLog('stdout', line);
          }
          lastProgress = line;
        }
      },
      onLog: (stream, text) => {
        for (const line of text.split('\n')) {
          if (line.trim()) onLog(stream, line);
        }
      },
    },
    signal,
  );
  onLog(
    'stdout',
    `[verilator] model ${result.wasm.byteLength} bytes` +
      `${result.cacheHit ? ' (cache hit)' : ''}, ` +
      `${(result.timings.totalMs / 1000).toFixed(1)}s`,
  );
  return { wasm: result.wasm, cacheHit: result.cacheHit, kdb: result.kdb };
}

/**
 * Firmware seed files for a run, from the manifest firmware path
 * contents: an ELF derives firmware.hex (word image at ramBase) and
 * firmware.bin (raw image) so either template style loads; a .hex or
 * .bin seeds as-is. Firmware is seeded per run, never compiled in.
 */
export function firmwareSeedFiles(
  manifest: ProjectManifest,
  firmwareBytes: Uint8Array | null,
  firmwarePath = manifest.verilator.firmware,
): Record<string, Uint8Array> {
  const v = manifest.verilator;
  if (!firmwarePath) return {};
  if (!firmwareBytes) {
    throw new Error(
      `firmware ${firmwarePath} not found — build it first or fix the path in project settings`,
    );
  }
  if (/\.hex$/i.test(firmwarePath)) return { 'firmware.hex': firmwareBytes };
  if (/\.bin$/i.test(firmwarePath)) return { 'firmware.bin': firmwareBytes };
  // ELF (default): derive both images from the one firmware source.
  const hex = elfToHexAt(firmwareBytes, v.ramBase, v.ramSize);
  const words = hex
    .split('\n')
    .filter((l) => /^[0-9a-f]{8}$/.test(l))
    .map((l) => parseInt(l, 16));
  const bin = new Uint8Array(words.length * 4);
  const dv = new DataView(bin.buffer);
  words.forEach((w, i) => dv.setUint32(i * 4, w, true));
  const hex64: string[] = [];
  for (let i = 0; i < words.length; i += 2) {
    const lo = words[i] >>> 0;
    const hi = (words[i + 1] ?? 0) >>> 0;
    hex64.push(hi.toString(16).padStart(8, '0') + lo.toString(16).padStart(8, '0'));
  }
  return {
    'firmware.hex': enc.encode(hex),
    'firmware64.hex': enc.encode(hex64.join('\n') + '\n'),
    'firmware.bin': bin,
  };
}

export interface VerilatorProjectRun {
  /** Console lines (UART + harness final line), in order. */
  lines: string[];
  done: boolean;
  timeout: boolean;
  cycles: number | null;
  fst: Uint8Array | null;
  error?: string;
}

/** Run a compiled model; UART output streams to onLog line-buffered. */
export async function runProjectVerilator(
  manifest: ProjectManifest,
  wasm: Uint8Array,
  firmwareBytes: Uint8Array | null,
  onLog: LogSink,
  signal?: AbortSignal,
  firmwarePath?: string,
): Promise<VerilatorProjectRun> {
  const { runVerilatorSim } = await import('./verilatorToolchain');
  const seed = firmwareSeedFiles(manifest, firmwareBytes, firmwarePath);
  const lines: string[] = [];
  let pending = '';
  const emitText = (text: string) => {
    pending += text;
    let idx: number;
    while ((idx = pending.indexOf('\n')) >= 0) {
      const line = pending.slice(0, idx);
      pending = pending.slice(idx + 1);
      lines.push(line);
      onLog('stdout', line);
    }
  };
  const result = await runVerilatorSim(
    wasm,
    {
      files: seed,
      onLog: (stream, text) => {
        if (stream === 'stdout') emitText(text);
        else {
          for (const line of text.split('\n')) {
            if (line.trim()) onLog('stderr', line);
          }
        }
      },
    },
    signal,
  );
  if (pending.trim()) {
    lines.push(pending);
    onLog('stdout', pending);
  }
  return {
    lines,
    done: result.done,
    timeout: result.timeout,
    cycles: result.cycles,
    fst: result.files['wave.fst'] ?? null,
    error: result.error,
  };
}

/**
 * Phase 4: build the debug variant (sim-debug.wasm) for a backend
 * project on first Debug start. Same sources/template as Compile;
 * only the harness TU (harness_debug.cpp), trace forcing, and the
 * env-import link differ, and the OPFS model cache keys the variant
 * separately, so repeat Debug starts are cache hits. The caller
 * (debugSession) checks the artifact's env.ring_* imports before
 * launch; a wrapper without the dbg_* contract ports fails this
 * build in clang naming the missing ports.
 */
export async function compileProjectVerilatorDebug(
  manifest: ProjectManifest,
  files: VerilatorProjectFile[],
  includeFiles: Array<{ dir: string; name: string; content: string }>,
  onLog: LogSink,
  xlen: number,
  signal?: AbortSignal,
  geometry?: { ramBase: number; ramSize: number; entryPc: number },
): Promise<{ wasm: Uint8Array; cacheHit: boolean }> {
  const result = await compileProjectVerilator(
    manifest, files, includeFiles, onLog, signal,
    { debug: true, xlen, ...geometry },
  );
  return { wasm: result.wasm, cacheHit: result.cacheHit };
}
