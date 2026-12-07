// ============================================
// Local Simulation Service (main thread)
// ============================================
// Orchestrates the Icarus WASM toolchain stages (phase2-spec §5):
//   build:    ivlpp -> ivl(tgt-kdb) -> ivl(tgt-vvp)
//   simulate: vvp -fst
// Each stage runs in a fresh simWorker instance (fresh Emscripten module);
// this service only stages files, composes argv/configs, streams output
// lines to the caller, and collects artifacts. It knows nothing about
// OPFS projects or framework registration — callers own those.

export interface SimFile {
  /** project-relative name, e.g. "counter.v" */
  name: string;
  content: Uint8Array;
}

export interface SimSettings {
  top: string;
  generation: string; // "2005" | "2001" | "2012"
  defines: string[]; // "NAME" or "NAME=VALUE"
  includeDirs: string[]; // project-relative directory names
}

export interface StageLines {
  stdout: string[];
  stderr: string[];
}

export type LineSink = (stream: 'stdout' | 'stderr', line: string) => void;

export class SimStageError extends Error {
  stage: string;
  lines: StageLines;
  constructor(stage: string, message: string, lines: StageLines) {
    super(message);
    this.stage = stage;
    this.lines = lines;
  }
}

interface StageResult {
  rc: number;
  lines: StageLines;
  files: Map<string, Uint8Array>;
}

let nextStageId = 1;

async function runStage(
  stage: string,
  module: 'ivlpp' | 'ivl' | 'vvp',
  argv: string[],
  filesIn: Array<{ path: string; bytes: Uint8Array }>,
  filesOut: string[],
  collectSuffix: string | undefined,
  onLine?: LineSink,
  signal?: AbortSignal
): Promise<StageResult> {
  const worker = new Worker(new URL('../../workers/simWorker.ts', import.meta.url), {
    type: 'module',
  });
  try {
    const result = await new Promise<any>((resolve, reject) => {
      const onAbort = () => reject(new DOMException('cancelled', 'AbortError'));
      signal?.addEventListener('abort', onAbort, { once: true });
      worker.onmessage = (ev) => {
        signal?.removeEventListener('abort', onAbort);
        resolve(ev.data);
      };
      worker.onerror = (ev) => {
        signal?.removeEventListener('abort', onAbort);
        reject(new Error(ev.message || 'worker error'));
      };
      const files = filesIn.map((f) => ({
        path: f.path,
        bytes: f.bytes.buffer.slice(
          f.bytes.byteOffset,
          f.bytes.byteOffset + f.bytes.byteLength
        ) as ArrayBuffer,
      }));
      worker.postMessage(
        {
          id: nextStageId++,
          baseUrl: new URL('/', self.location.href).href,
          module,
          argv,
          filesIn: files,
          filesOut,
          collectSuffix,
        },
        files.map((f) => f.bytes)
      );
    });
    const lines: StageLines = { stdout: result.stdout ?? [], stderr: result.stderr ?? [] };
    for (const l of lines.stdout) onLine?.('stdout', l);
    for (const l of lines.stderr) onLine?.('stderr', l);
    if (!result.ok) {
      throw new SimStageError(stage, result.error || 'stage failed', lines);
    }
    if (result.rc !== 0) {
      throw new SimStageError(stage, `${stage} exited with code ${result.rc}`, lines);
    }
    const files = new Map<string, Uint8Array>();
    for (const f of result.filesOut ?? []) {
      files.set(f.path, new Uint8Array(f.bytes));
    }
    return { rc: result.rc, lines, files };
  } finally {
    worker.terminate();
  }
}

const text = (s: string) => new TextEncoder().encode(s);

/** Stage the project sources into MEMFS layout (§5.3). */
function stageSources(
  sources: SimFile[],
  includeFiles: Array<{ dir: string; file: SimFile }>
): Array<{ path: string; bytes: Uint8Array }> {
  const staged = sources.map((f) => ({ path: `/src/${f.name}`, bytes: f.content }));
  for (const inc of includeFiles) {
    staged.push({ path: `/include/${inc.dir}/${inc.file.name}`, bytes: inc.file.content });
  }
  return staged;
}

export interface BuildResult {
  kdb: Uint8Array;
  vvp: Uint8Array;
  lines: StageLines;
}

export async function runBuild(
  sources: SimFile[],
  includeFiles: Array<{ dir: string; file: SimFile }>,
  settings: SimSettings,
  onLine?: LineSink,
  signal?: AbortSignal
): Promise<BuildResult> {
  const staged = stageSources(sources, includeFiles);
  const allLines: StageLines = { stdout: [], stderr: [] };
  const collect = (l: StageLines) => {
    allLines.stdout.push(...l.stdout);
    allLines.stderr.push(...l.stderr);
  };

  // ---- stage 1: ivlpp ----
  const ppArgv = ['-o/pre.v', '-L'];
  for (const d of settings.defines) ppArgv.push(`-D${d}`);
  for (const dir of settings.includeDirs) ppArgv.push(`-I/include/${dir}`);
  ppArgv.push(...sources.map((f) => `/src/${f.name}`));
  const pp = await runStage('ivlpp', 'ivlpp', ppArgv, staged, ['/pre.v'], undefined, onLine, signal);
  collect(pp.lines);
  const pre = pp.files.get('/pre.v');
  if (!pre) throw new SimStageError('ivlpp', 'ivlpp produced no output', pp.lines);

  // The KDB target reads the ORIGINAL sources (for its embedded file
  // contents), so the ivl stages get both /pre.v and the staged sources.
  const ivlFiles = [{ path: '/pre.v', bytes: pre }, ...staged];

  // The iverilog driver emits a fixed block of generation toggles
  // with every compile; mirror it so the in-browser build elaborates
  // exactly like a CLI build. no-interconnect is load-bearing for
  // tgt-kdb: with interconnect enabled, named port connections
  // elaborate through a buffer device instead of a shared nexus, and
  // the KDB loses its PORT driver records (it gains bogus CONT_ASSIGN
  // self-loops instead).
  const GENERATION_TOGGLES =
    'generation:no-interconnect\ngeneration:assertions\ngeneration:xtypes\n' +
    'generation:io-range-error\ngeneration:no-strict-ca-eval\n' +
    'generation:no-strict-expr-width\ngeneration:shared-loop-index\n' +
    'generation:no-verilog-ams\ngeneration:strict-net-var-declaration\n' +
    'generation:strict-parameter-declaration\ngeneration:icarus-misc\n';

  // ---- stage 2: ivl (tgt-kdb) ----
  const rootLine = settings.top ? `root:${settings.top}\n` : '';
  const kdbConf =
    `basedir:/\ngeneration:${settings.generation}\ngeneration:no-specify\n${GENERATION_TOGGLES}` +
    `${rootLine}out:/design.kdb\niwidth:32\nwidthcap:65536\nflag:DLL=kdb.tgt\n`;
  const kdbStage = await runStage(
    'ivl-kdb',
    'ivl',
    ['-C/ivl_kdb.conf', '--', '/pre.v'],
    [...ivlFiles, { path: '/ivl_kdb.conf', bytes: text(kdbConf) }],
    ['/design.kdb'],
    undefined,
    onLine,
    signal
  );
  collect(kdbStage.lines);
  const kdb = kdbStage.files.get('/design.kdb');
  if (!kdb) throw new SimStageError('ivl-kdb', 'compiler produced no KDB', kdbStage.lines);

  // ---- stage 3: ivl (tgt-vvp) ----
  const vvpConf =
    `basedir:/\nmodule:system.vpi\ngeneration:${settings.generation}\ngeneration:no-specify\n${GENERATION_TOGGLES}` +
    `${rootLine}out:/sim.vvp\niwidth:32\nwidthcap:65536\nfunctor:cprop\nfunctor:nodangle\nflag:DLL=vvp.tgt\n`;
  const vvpStage = await runStage(
    'ivl-vvp',
    'ivl',
    ['-C/ivl_vvp.conf', '--', '/pre.v'],
    [...ivlFiles, { path: '/ivl_vvp.conf', bytes: text(vvpConf) }],
    ['/sim.vvp'],
    undefined,
    onLine,
    signal
  );
  collect(vvpStage.lines);
  const vvp = vvpStage.files.get('/sim.vvp');
  if (!vvp) throw new SimStageError('ivl-vvp', 'compiler produced no sim image', vvpStage.lines);

  return { kdb, vvp, lines: allLines };
}

export interface SimResult {
  fstName: string;
  fst: Uint8Array;
  lines: StageLines;
}

export async function runSimulation(
  vvpImage: Uint8Array,
  onLine?: LineSink,
  signal?: AbortSignal
): Promise<SimResult> {
  const stage = await runStage(
    'vvp',
    'vvp',
    ['/sim.vvp', '-fst'],
    [{ path: '/sim.vvp', bytes: vvpImage }],
    [],
    '.fst',
    onLine,
    signal
  );
  for (const [path, bytes] of stage.files) {
    if (path.endsWith('.fst')) {
      return { fstName: path.slice(1), fst: bytes, lines: stage.lines };
    }
  }
  throw new SimStageError('vvp', 'simulation produced no FST file', stage.lines);
}
