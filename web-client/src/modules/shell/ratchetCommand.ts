// Shell `ratchet-expand` / `ratchet-frontend` / `ratchet-run`
// commands + Ratchet seed sources (phase 2 + Variant B frontend).
//
// The expander and the Variant B frontend are WASI preview1
// programs shipped as public assets (ratchet/ratchet-expand.wasm,
// ratchet/ratchet-frontend.wasm, HTTP-cached; built from the
// Ratchet repo, no proc-macro host needed) and run under the same
// WASI shim as `wasirun` (runVerilatorToolTask 'runSim': project
// tree as the "." preopen, argv[0] supplied by the shim, dirty
// files returned). Arguments pass through untouched — the CLI
// contract is each tool's own. `ratchet-frontend emit-tb-wasm
// <model.rs> <out.wasm>` additionally writes the `<out.wasm>.json`
// sidecar descriptor table beside the model wasm.
//
// `ratchet-run <model.wasm> <firmware.hex> [dump.fst]
// [design.kdb]` executes a frontend-emitted model wasm under the
// vendored JS host (ratchet/host/{ratchet-host,elab,fst,kdb}.mjs,
// lazy-fetched) — no rustc in the loop. The construct contract
// it drives is the demos' SocCL shape (any cpu component type),
// documented on runRatchetRun below; models that do not match
// it refuse by name.
//
// The seed is the vendored Ratchet runtime sources listed in
// ratchet/seed-files.json, fetched on first reference and keyed
// under RATCHET_SEED_PREFIX in the tool VFS (the what-verilator/
// pattern), so a Makefile can compile a model against e.g.
// what-ratchet/ratchet/src/lib.rs with the shell rustc. Seeded
// files are inputs only; shellService never writes them back.
import { runVerilatorToolTask } from '../sim/verilatorToolchain';

/**
 * VFS prefix under which the vendored Ratchet sources are seeded
 * for shell rustc/ratchet-expand commands that reference it.
 */
export const RATCHET_SEED_PREFIX = 'what-ratchet/';

function normalizeBase(base: string): string {
  return base.endsWith('/') ? base : `${base}/`;
}

/**
 * Fetch one ratchet asset, refusing HTML. A missing file under
 * public/ratchet/ is answered by the SPA fallback with index.html
 * and HTTP 200; seeding that as a .rs source (or running it as
 * wasm) turns a packaging bug into baffling tool errors. Name it
 * at fetch time instead (fetchRuntimeFile pattern).
 */
async function fetchRatchetFile(
  base: string,
  path: string,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const url = `${normalizeBase(base)}ratchet/${path}`;
  const response = await fetch(url, { signal });
  if (!response.ok) {
    throw new Error(`Ratchet asset fetch failed: ${response.status} ${url}`);
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  const contentType = response.headers.get('content-type') ?? '';
  const head = new TextDecoder().decode(bytes.subarray(0, 64)).trimStart().toLowerCase();
  if (
    contentType.includes('text/html') ||
    head.startsWith('<!doctype html') ||
    head.startsWith('<html')
  ) {
    throw new Error(
      `Ratchet asset ${path} returned HTML (SPA fallback?) instead of the vendored file at ${url}; refusing to use it`,
    );
  }
  return bytes;
}

/**
 * Fetch the vendored Ratchet seed sources (ratchet/seed-files.json
 * manifest, .rs files) keyed by RATCHET_SEED_PREFIX paths.
 */
export async function fetchRatchetSeed(
  base: string,
  signal?: AbortSignal,
): Promise<Record<string, Uint8Array>> {
  const manifestBytes = await fetchRatchetFile(base, 'seed-files.json', signal);
  let manifest: string[] | { files?: string[] };
  try {
    manifest = JSON.parse(new TextDecoder().decode(manifestBytes)) as
      | string[]
      | { files?: string[] };
  } catch {
    throw new Error(
      `Ratchet seed manifest is not valid JSON: ${normalizeBase(base)}ratchet/seed-files.json`,
    );
  }
  const listed = Array.isArray(manifest) ? manifest : (manifest.files ?? []);
  const paths = listed.filter(
    (path) =>
      typeof path === 'string' &&
      !path.startsWith('/') &&
      !path.split('/').includes('..') &&
      // .md/.txt/.xsd: include_str! targets (twox-hash
      // README.md, ratchet-formal ucis.rs's ucis-1.0.xsd).
      /\.(?:rs|md|txt|xsd)$/.test(path),
  );
  if (!paths.length) {
    throw new Error('Ratchet seed manifest lists no .rs files (packaging skew?)');
  }
  const out: Record<string, Uint8Array> = {};
  const queue = [...paths];
  const fetchOne = async (): Promise<void> => {
    for (;;) {
      const path = queue.shift();
      if (!path) return;
      out[`${RATCHET_SEED_PREFIX}${path}`] = await fetchRatchetFile(base, path, signal);
    }
  };
  await Promise.all(Array.from({ length: Math.min(8, paths.length) }, fetchOne));
  return out;
}

export interface RatchetExpandResult {
  exitCode: number;
  /** New/changed files in the preopen (runSim dirty files). */
  files: Record<string, Uint8Array>;
  /** Trap message, when the guest trapped instead of exiting. */
  error?: string;
}

type RatchetWasiOpts = {
  base: string;
  onLog: (stream: 'stdout' | 'stderr', text: string) => void;
  signal?: AbortSignal;
};

/** Run one shipped Ratchet WASI tool over the project tree. */
async function runRatchetWasiTool(
  asset: string,
  args: string[],
  files: Record<string, Uint8Array>,
  opts: RatchetWasiOpts,
): Promise<RatchetExpandResult> {
  const wasm = await fetchRatchetFile(opts.base, asset, opts.signal);
  // HTML refusal above is necessary but not sufficient for a binary
  // asset (an SPA fallback could serve other text); check the magic.
  if (
    wasm.byteLength < 4 ||
    wasm[0] !== 0x00 || wasm[1] !== 0x61 || wasm[2] !== 0x73 || wasm[3] !== 0x6d
  ) {
    throw new Error(
      `Ratchet asset ${asset} is not a wasm module (${wasm.byteLength} bytes); refusing to run it`,
    );
  }
  return runVerilatorToolTask(
    'runSim',
    { args, files, wasm, onLog: opts.onLog },
    opts.signal,
  );
}

/**
 * Run ratchet-expand.wasm as a WASI program over the project tree.
 * Args pass through as the guest argv (the runSim shim supplies
 * argv[0]); files it writes come back in result.files.
 */
export async function runRatchetExpand(
  args: string[],
  files: Record<string, Uint8Array>,
  opts: RatchetWasiOpts,
): Promise<RatchetExpandResult> {
  return runRatchetWasiTool('ratchet-expand.wasm', args, files, opts);
}

/**
 * Run ratchet-frontend.wasm (Variant B frontend) as a WASI program
 * over the project tree, e.g. `emit-tb-wasm src/model.rs
 * build/model.wasm`, which writes build/model.wasm plus its
 * build/model.wasm.json sidecar; both come back in result.files.
 */
export async function runRatchetFrontend(
  args: string[],
  files: Record<string, Uint8Array>,
  opts: RatchetWasiOpts,
): Promise<RatchetExpandResult> {
  return runRatchetWasiTool('ratchet-frontend.wasm', args, files, opts);
}

// ------------------------------------------------------------------
// ratchet-run: frontend-emitted model wasm under the vendored JS
// host (ratchet/host/*.mjs).
// ------------------------------------------------------------------

interface HostLayout {
  size: number;
  field_offsets: Map<string, number>;
}
interface HostComp {
  name: string;
  desc: { name: string };
  instance: number;
}
interface RatchetHostLike {
  instantiate(bytes: Uint8Array): Promise<unknown>;
  alloc(size: number, align: number): number;
  simNew(out: number): void;
  simAt(addr: number): { comps: HostComp[] };
  callMethod(
    symbol: string, selfPtr: number, argPtrs: number[], outSize: number,
  ): number;
  typeLayout(key: string): HostLayout | null;
  elaborateSim(sim: unknown): unknown;
  makeSimRef(): { sim: number; simRef: number };
  makeVecU32(words: number[]): number;
  emitKdb(sim: unknown, project: string): Uint8Array;
  startTrace(sim: unknown, path: string): { defs: unknown[] };
  finishTrace(sim: unknown): Uint8Array | null;
  tickSim(sim: unknown, closure: null): void;
  dv(): DataView;
  u8(): Uint8Array;
  readU64(addr: number): number;
  readBytes(addr: number, len: number): Uint8Array;
  writeU64(addr: number, v: number): void;
}

let hostModulePromise: Promise<{ RatchetHost: new (sidecar: unknown) => RatchetHostLike }> | null = null;

/**
 * Load the vendored JS host. The four .mjs files import each
 * other relatively, so fetch them (HTML-refusing, like every
 * ratchet asset) and rewrite the relative specifiers to blob
 * URLs; that also sidesteps static-host .mjs MIME variance.
 */
function loadRatchetHost(base: string, signal?: AbortSignal) {
  if (!hostModulePromise) {
    hostModulePromise = (async () => {
      const [elab, fst, kdb, host] = await Promise.all(
        ['host/elab.mjs', 'host/fst.mjs', 'host/kdb.mjs',
         'host/ratchet-host.mjs'].map(
          async (p) => new TextDecoder().decode(
            await fetchRatchetFile(base, p, signal)),
        ),
      );
      const blobUrl = (text: string) => URL.createObjectURL(
        new Blob([text], { type: 'text/javascript' }));
      const elabUrl = blobUrl(elab);
      const fstUrl = blobUrl(fst);
      const kdbText = kdb.replace("from './elab.mjs'", `from '${elabUrl}'`);
      const kdbUrl = blobUrl(kdbText);
      const hostText = host
        .replace("from './elab.mjs'", `from '${elabUrl}'`)
        .replace("from './fst.mjs'", `from '${fstUrl}'`)
        .replace("from './kdb.mjs'", `from '${kdbUrl}'`);
      if (kdbText.includes("'./elab.mjs'") ||
          hostText.includes("'./elab.mjs'") ||
          hostText.includes("'./fst.mjs'") ||
          hostText.includes("'./kdb.mjs'")) {
        throw new Error(
          'vendored ratchet host imports drifted (expected ./elab.mjs + ./fst.mjs + ./kdb.mjs); refusing to load it');
      }
      return import(/* @vite-ignore */ blobUrl(hostText));
    })();
    // A failed load (offline, packaging skew) must not poison
    // later commands in the session.
    hostModulePromise.catch(() => { hostModulePromise = null; });
  }
  return hostModulePromise;
}

/** Parse an elf2hex firmware image like the model's load_firmware. */
function parseFirmwareHex(text: string, path: string): number[] {
  const words: number[] = [];
  for (const raw of text.split('\n')) {
    const line = raw.trim();
    if (!line || line.startsWith('//')) continue;
    if (!/^[0-9a-fA-F]{1,8}$/.test(line)) {
      throw new Error(`ratchet-run: bad firmware hex word ${words.length} in ${path}: ${line}`);
    }
    words.push(parseInt(line, 16) >>> 0);
  }
  while (words.length && words[words.length - 1] === 0) words.pop();
  return words;
}

export interface RatchetRunResult {
  exitCode: number;
  /** The FST dump / KDB, keyed by project path, when requested. */
  files: Record<string, Uint8Array>;
}

/**
 * Run a frontend-emitted model wasm to completion.
 *
 * Construct contract (the ratchet-picorv32 / ratchet-cv32e40p
 * SocCL shape; anything else refuses by name):
 *   - sidecar `<model.wasm>.json` beside the model, with a plain
 *     method `SocCL.construct(sim: &mut Sim, memory: Vec<u32>)`;
 *   - registered components named `cpu` (any cpu component type:
 *     its descriptor is discovered from the registered `cpu`
 *     component and its layout read as `s_<desc.name>`, with
 *     fields reg_pc, count_instr, trap; count_cycle optional)
 *     and `tb` (SocTbCL: fields code, uart, uart_len, done,
 *     resetn); the summary line is labelled by cpu descriptor
 *     (Picorv32CL -> `picorv32`, a CV32E40P descriptor ->
 *     `cv32e40p`, anything else by its descriptor name);
 *   - firmware passed as construct's Vec<u32> (host makeVecU32;
 *     canonical Vec header {cap, ptr, len}; construct deposits
 *     it into tb.code itself, capacity checked against the
 *     field layout first), UART streamed from tb.uart/uart_len,
 *     run ends on tb.done, resetn&&cpu.trap, or the
 *     200000-cycle watchdog — the batch harness's (src/main.rs)
 *     terminals and summary. With kdbPath, host.emitKdb writes
 *     the design database (project "soc_tb", as the rustc
 *     harness) after elaboration, before the run.
 */
export async function runRatchetRun(
  modelWasm: Uint8Array,
  sidecarText: string,
  firmwareHex: string,
  opts: {
    base: string;
    modelPath: string;
    firmwarePath: string;
    fstPath?: string;
    kdbPath?: string;
    onLog: (text: string) => void;
    signal?: AbortSignal;
  },
): Promise<RatchetRunResult> {
  const refuse = (what: string): never => {
    throw new Error(`ratchet-run: ${opts.modelPath} ${what}; refusing to run it`);
  };
  let sidecar: {
    runtime?: {
      plain_methods?: {
        comp: string; name: string; symbol: string; ret_key: string;
        args?: { name: string }[];
      }[];
    };
  };
  try {
    sidecar = JSON.parse(sidecarText);
  } catch {
    sidecar = refuse(`sidecar ${opts.modelPath}.json is not valid JSON`);
  }
  const construct = (sidecar!.runtime?.plain_methods ?? []).find(
    (m) => m.comp === 'SocCL' && m.name === 'construct');
  if (!construct) {
    refuse('has no SocCL.construct plain method in its sidecar ' +
      '(ratchet-run drives SocCL::construct(&mut Sim, Vec<u32>); ' +
      'emit it with `ratchet-frontend emit-tb-wasm`)');
  }
  if ((construct!.args ?? []).map((a) => a.name).join(',') !== 'sim,memory') {
    refuse(`SocCL.construct takes (${(construct!.args ?? []).map((a) => a.name).join(', ')}), ` +
      'not (sim, memory)');
  }
  const words = parseFirmwareHex(firmwareHex, opts.firmwarePath);

  const { RatchetHost } = await loadRatchetHost(opts.base, opts.signal);
  const host = new RatchetHost(sidecar);
  await host.instantiate(modelWasm);

  const layoutOf = (key: string, fields: string[]): HostLayout => {
    const layout = host.typeLayout(key);
    if (!layout) refuse(`has no ${key} type layout in its sidecar`);
    for (const f of fields) {
      if (!layout!.field_offsets.has(f)) {
        refuse(`${key} has no field ${f} (ratchet-run needs ${fields.join('/')})`);
      }
    }
    return layout!;
  };
  const tbLayout = layoutOf('s_SocTbCL',
    ['code', 'uart', 'uart_len', 'done', 'resetn']);
  // The cpu layout is not known until construct registers the
  // `cpu` component and reveals its descriptor (below).
  // CompHandle return: canonical 16 bytes (host layoutOfKey
  // computes h_* lazily; typeLayout only exposes precomputed
  // types, so a handle key legitimately reads null there).
  const retSize = host.typeLayout(construct!.ret_key)?.size
    ?? (construct!.ret_key.startsWith('h_') ? 16 : null);
  if (retSize === null) {
    refuse(`has no ${construct!.ret_key} return layout`);
  }
  // tb.code capacity is the gap to the next field in the layout;
  // construct asserts the same bound, refuse by name first.
  const codeOff = tbLayout.field_offsets.get('code')!;
  const nextOff = Math.min(
    ...[...tbLayout.field_offsets.values()].filter((o) => o > codeOff),
    tbLayout.size);
  const capacity = Math.floor((nextOff - codeOff) / 4);
  if (words.length > capacity) {
    throw new Error(
      `ratchet-run: firmware ${words.length} words exceeds SocTbCL code capacity ${capacity} words; refusing to run it`);
  }

  // SocCL::construct(&mut Sim, Vec<u32>) via the host's
  // supported container helpers (canonical Vec header
  // {cap, ptr, len}; a hand-written guessed order silently
  // deposits nothing).
  const { sim: simCell, simRef } = host.makeSimRef();
  host.callMethod(
    construct!.symbol, 0, [simRef, host.makeVecU32(words)], retSize!);

  const sim = host.simAt(simCell);
  const compOf = (name: string, descName: string): HostComp => {
    const comp = sim.comps.find((c) => c.name === name)
      ?? sim.comps.find((c) => c.desc.name === descName);
    if (!comp) {
      refuse(`registered no ${name} (${descName}) component ` +
        `(registered: ${sim.comps.map((c) => c.name).join(', ') || 'none'})`);
    }
    return comp!;
  };
  const tb = compOf('tb', 'SocTbCL');
  // Any cpu component type: discover the descriptor of the
  // component registered as `cpu` (Picorv32CL, a CV32E40P
  // component, …) and read its layout as s_<desc.name>. With no
  // `cpu` name, fall back to a unique non-tb component whose
  // layout carries the cpu fields (the old Picorv32CL-by-type
  // lookup, generalized); zero or several candidates refuse.
  const cpuFields = ['reg_pc', 'count_instr', 'trap'];
  const namedCpu = sim.comps.filter((c) => c.name === 'cpu');
  if (namedCpu.length > 1) {
    refuse(`registered ${namedCpu.length} components named cpu ` +
      `(${namedCpu.map((c) => c.desc.name).join(', ')}); ` +
      'ratchet-run needs exactly one');
  }
  const cpu = namedCpu[0] ?? (() => {
    const candidates = sim.comps.filter((c) => c !== tb &&
      cpuFields.every((f) =>
        host.typeLayout(`s_${c.desc.name}`)?.field_offsets.has(f)));
    if (candidates.length !== 1) {
      refuse('registered no cpu component ' +
        `(registered: ${sim.comps.map((c) => c.name).join(', ') || 'none'}; ` +
        `ratchet-run needs a component named cpu with fields ` +
        `${cpuFields.join('/')})`);
    }
    return candidates[0];
  })();
  const cpuLayout = layoutOf(`s_${cpu.desc.name}`, cpuFields);
  // Summary label by cpu descriptor, not by registration name.
  const cpuDescKey = cpu.desc.name.toLowerCase().replace(/[^a-z0-9]/g, '');
  const cpuLabel = cpuDescKey.includes('picorv32') ? 'picorv32'
    : cpuDescKey.includes('cv32e40p') ? 'cv32e40p'
    : cpu.desc.name;

  host.elaborateSim(sim);
  const files: Record<string, Uint8Array> = {};
  if (opts.kdbPath) {
    // Host-side KDB from elaborated registration state (the
    // instance hierarchy is runtime state); project name matches
    // the rustc harness so adoption/driver tracing are identical.
    files[opts.kdbPath] = host.emitKdb(sim, 'soc_tb');
  }
  let traceSignals: number | null = null;
  if (opts.fstPath) {
    traceSignals = host.startTrace(sim, opts.fstPath).defs.length;
  }

  const uartOff = tbLayout.field_offsets.get('uart')!;
  const uartLenOff = tbLayout.field_offsets.get('uart_len')!;
  const doneOff = tbLayout.field_offsets.get('done')!;
  const resetnOff = tbLayout.field_offsets.get('resetn')!;
  const trapOff = cpuLayout.field_offsets.get('trap')!;
  let cycles = 0;
  let uartPrinted = 0;
  let terminal: 'done' | 'trap' | 'timeout' = 'timeout';
  for (;;) {
    host.tickSim(sim, null);
    cycles += 1;
    const len = host.dv().getUint32(tb.instance + uartLenOff, true);
    if (len > uartPrinted) {
      opts.onLog(new TextDecoder().decode(
        host.readBytes(tb.instance + uartOff + uartPrinted, len - uartPrinted)));
      uartPrinted = len;
    }
    if (host.u8()[tb.instance + doneOff]) { terminal = 'done'; break; }
    if (host.u8()[tb.instance + resetnOff] && host.u8()[cpu.instance + trapOff]) {
      terminal = 'trap';
      break;
    }
    if (cycles >= 200_000) break;
    // Keep the page responsive on long runs; honour cancellation.
    if (cycles % 4096 === 0) {
      if (opts.signal?.aborted) {
        if (opts.fstPath) host.finishTrace(sim);
        throw new DOMException('ratchet-run aborted', 'AbortError');
      }
      await new Promise((r) => setTimeout(r, 0));
    }
  }

  if (opts.fstPath) {
    const fst = host.finishTrace(sim);
    if (!fst) throw new Error('ratchet-run: trace produced no FST bytes');
    files[opts.fstPath] = fst;
  }
  opts.onLog(
    terminal === 'done' ? '\nDONE: program signalled completion\n'
    : terminal === 'trap' ? '\nCPU TRAP: illegal instruction or misaligned access\n'
    : '\nTIMEOUT: program did not finish\n');
  const pc = host.dv().getUint32(
    cpu.instance + cpuLayout.field_offsets.get('reg_pc')!, true);
  const countInstr = host.readU64(
    cpu.instance + cpuLayout.field_offsets.get('count_instr')!);
  const countCycleOff = cpuLayout.field_offsets.get('count_cycle');
  const countCycle = countCycleOff === undefined ? null
    : host.readU64(cpu.instance + countCycleOff);
  opts.onLog(
    `${cpuLabel}: ${cycles} cycles, pc=0x${pc.toString(16).padStart(8, '0')} ` +
    `count_instr=${countInstr}` +
    (countCycle === null ? '' : ` count_cycle=${countCycle}`) + '\n');
  if (opts.kdbPath) {
    opts.onLog(
      `${opts.kdbPath}: ${files[opts.kdbPath].byteLength} bytes\n`);
  }
  if (opts.fstPath) {
    opts.onLog(
      `${opts.fstPath}: ${files[opts.fstPath].byteLength} bytes, ${traceSignals} signals\n`);
  }
  return { exitCode: terminal === 'done' ? 0 : 1, files };
}
