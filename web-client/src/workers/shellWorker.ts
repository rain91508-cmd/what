/// <reference lib="webworker" />
// Shell worker: one wasi-sh guest per command line. The store is a
// persistentFs (hydrate-and-flush) over a WebAccessFS rooted at the
// OPFS directory handle the page posts in: the open project's folder,
// or a scratch folder when no project is open.
//
// Two lessons from the Phase 0 spike are baked in:
//  - A wasi-sh worker hosts exactly one guest, so this worker is
//    created fresh per line and terminated after the flush.
//  - The write-back queue holds the buffer it was handed, and the
//    shim hands it a view into the guest's live WASM memory — so
//    writeSync copies the buffer at this boundary (copyWrites),
//    or small writes land on OPFS as garbage.
//
// Phase 2 adds the Icarus tools as host builtins. The stage builds
// are MODULARIZE factories with callMain exported, so a builtin can
// run a stage synchronously: instances are warmed ahead of time
// (instantiation is async; callMain is not), one instance per call,
// refilled in the background. Sub-spike spike_tools.py proved two
// instances of one stage plus a second stage in a single realm.
import { serve } from 'wasi-sh/worker';
import { persistentFs } from 'wasi-sh/fs';
import { WebAccess } from '@zenfs/dom';

let dirResolve: (h: FileSystemDirectoryHandle) => void = () => {};
const dirPromise = new Promise<FileSystemDirectoryHandle>((r) => { dirResolve = r; });
let currentStore: { flush(): Promise<void> } | null = null;

self.addEventListener('message', (e: MessageEvent) => {
  const d = e.data as { type?: string; handle?: FileSystemDirectoryHandle } | null;
  if (d?.type === 'shell-dir' && d.handle) dirResolve(d.handle);
  if (d?.type === 'shell-flush') {
    void (async () => {
      try {
        if (currentStore) await currentStore.flush();
        self.postMessage({ type: 'shell-flushed', ok: true });
      } catch (err) {
        self.postMessage({
          type: 'shell-flushed',
          ok: false,
          error: String((err as Error)?.message || err),
        });
      }
    })();
  }
});

function copyWrites<T extends object>(store: T): T {
  return new Proxy(store, {
    get(target, key) {
      if (key === 'writeSync') {
        return (path: string, buffer: Uint8Array, offset: number) =>
          (target as { writeSync(p: string, b: Uint8Array, o: number): void })
            .writeSync(path, buffer.slice(), offset);
      }
      const value = (target as Record<string | symbol, unknown>)[key];
      return typeof value === 'function' ? value.bind(target) : value;
    },
  });
}

// ------------------------------------------------------------------
// Icarus stage pool
// ------------------------------------------------------------------

const ENC = new TextEncoder();

interface StageModule {
  FS: {
    writeFile(path: string, data: Uint8Array | string): void;
    readFile(path: string): Uint8Array;
    mkdir(path: string): void;
    readdir(path: string): string[];
    chdir?(path: string): void;
  };
  callMain(argv: string[]): number;
}

type StageName = 'ivlpp' | 'ivl' | 'vvp';
const pools: Record<StageName, StageModule[]> = { ivlpp: [], ivl: [], vvp: [] };
let stageOut: ((s: string) => void) | null = null;
let stageErr: ((s: string) => void) | null = null;

function baseUrl(): string {
  return new URL('/', self.location.href).href;
}

// Instantiations are serialized through one chain: the Emscripten
// glue is not reentrant while an instance is initializing, and two
// inits in flight in one realm cross-wire (the vvp target then
// loses its statically linked system.vpi module).
let warmChain: Promise<void> = Promise.resolve();

function warm(stage: StageName): Promise<void> {
  warmChain = warmChain.then(async () => {
    try {
      const init = (await import(/* @vite-ignore */ `${baseUrl()}icarus/${stage}.js`)).default;
      const mod = (await init({
        print: (s: string) => { if (stageOut) stageOut(s + '\n'); },
        printErr: (s: string) => { if (stageErr) stageErr(s + '\n'); },
        locateFile: (path: string) => `${baseUrl()}icarus/${path}`,
      })) as StageModule;
      pools[stage].push(mod);
    } catch {
      // Pool stays short; the builtin reports the tool as unavailable.
    }
  });
  return warmChain;
}

function take(stage: StageName): StageModule | null {
  const mod = pools[stage].shift() ?? null;
  if (mod) {
    void warm(stage);
    void warm(stage);
  }
  return mod;
}

function memMkdirP(mod: StageModule, path: string): void {
  const parts = path.split('/').filter(Boolean);
  let cur = '';
  for (const part of parts) {
    cur += '/' + part;
    try { mod.FS.mkdir(cur); } catch { /* already exists */ }
  }
}

function memWrite(mod: StageModule, path: string, bytes: Uint8Array): void {
  const dir = path.slice(0, path.lastIndexOf('/'));
  if (dir) memMkdirP(mod, dir);
  mod.FS.writeFile(path, bytes);
}

function memRead(mod: StageModule, path: string): Uint8Array | null {
  try {
    return mod.FS.readFile(path);
  } catch {
    return null;
  }
}

// Minimal POSIX-style path join/normalize for guest paths.
function absPath(cwd: string, p: string): string {
  const parts = (p.startsWith('/') ? p : `${cwd}/${p}`).split('/');
  const out: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') out.pop();
    else out.push(part);
  }
  return '/' + out.join('/');
}

interface HostCtx {
  argv: string[];
  cwd: string;
  stdout(bytes: Uint8Array): void;
  stderr(bytes: Uint8Array): void;
  fs: {
    read(p: string): Uint8Array | null;
    write(p: string, data: Uint8Array): boolean;
    exists(p: string): boolean;
  };
}

function runStageSync(
  ctx: HostCtx,
  mod: StageModule,
  argv: string[],
): number {
  stageOut = (s) => ctx.stdout(ENC.encode(s));
  stageErr = (s) => ctx.stderr(ENC.encode(s));
  try {
    return mod.callMain(argv);
  } finally {
    stageOut = null;
    stageErr = null;
  }
}

// The iverilog driver's fixed generation-toggle block, mirrored from
// simService so shell builds elaborate exactly like button builds.
// no-interconnect is load-bearing for tgt-kdb's PORT drivers.
const GENERATION_TOGGLES =
  'generation:no-interconnect\ngeneration:assertions\ngeneration:xtypes\n' +
  'generation:io-range-error\ngeneration:no-strict-ca-eval\n' +
  'generation:no-strict-expr-width\ngeneration:shared-loop-index\n' +
  'generation:no-verilog-ams\ngeneration:strict-net-var-declaration\n' +
  'generation:strict-parameter-declaration\ngeneration:icarus-misc\n';

function iverilogBuiltin(ctx: HostCtx): number {
  const args = ctx.argv.slice(1);
  let out = 'a.out';
  let target = 'vvp';
  let generation = '2005';
  const tops: string[] = [];
  const defines: string[] = [];
  const incDirs: string[] = [];
  const sources: string[] = [];
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`iverilog: ${msg}\n`));
    return 1;
  };
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    const glued = (flag: string) =>
      a === flag ? args[++i] : a.startsWith(flag) ? a.slice(flag.length) : undefined;
    let v: string | undefined;
    if ((v = glued('-o')) !== undefined) out = v;
    else if ((v = glued('-s')) !== undefined) tops.push(v);
    else if ((v = glued('-t')) !== undefined) target = v;
    else if ((v = glued('-D')) !== undefined) defines.push(v);
    else if ((v = glued('-I')) !== undefined) incDirs.push(v);
    else if (a.startsWith('-g')) generation = a.slice(2) || generation;
    else if (a === '-i' || a === '-Wall') { /* accepted, no effect here */ }
    else if (a === '-h' || a === '--help') {
      ctx.stdout(ENC.encode(
        'usage: iverilog [-o out] [-s top]... [-t kdb|vvp] [-g2005|-g2012]\n' +
        '                 [-Dname[=value]]... [-Idir]... source...\n'));
      return 0;
    } else if (a === '-V' || a === '--version') {
      ctx.stdout(ENC.encode('Icarus Verilog (WHAT in-browser build)\n'));
      return 0;
    } else if (a.startsWith('-')) {
      return fail(`unsupported option ${a}`);
    } else {
      sources.push(a);
    }
  }
  if (!out || [...tops, ...defines, ...incDirs].some((x) => x === undefined)) {
    return fail('missing option argument');
  }
  if (sources.length === 0) return fail('no source files');
  if (target !== 'kdb' && target !== 'vvp') {
    return fail(`target ${target} is not available in this build (have: kdb, vvp)`);
  }
  // Read the sources from the shell filesystem.
  const staged: Array<{ path: string; bytes: Uint8Array }> = [];
  for (const src of sources) {
    const data = ctx.fs.read(src);
    if (!data) return fail(`${src}: no such file`);
    staged.push({ path: absPath(ctx.cwd, src), bytes: data });
  }
  // Stage 1: preprocess.
  const pp = take('ivlpp');
  if (!pp) return fail('tool engine not available (ivlpp failed to load)');
  for (const f of staged) memWrite(pp, f.path, f.bytes);
  const ppArgv = ['-o/pre.v', '-L'];
  for (const d of defines) ppArgv.push(`-D${d}`);
  for (const d of incDirs) ppArgv.push(`-I${absPath(ctx.cwd, d)}`);
  ppArgv.push(...staged.map((f) => f.path));
  let rc = runStageSync(ctx, pp, ppArgv);
  if (rc !== 0) return rc;
  const pre = memRead(pp, '/pre.v');
  if (!pre) return fail('preprocessor produced no output');
  // Stage 2: elaborate/codegen with the chosen target.
  const iv = take('ivl');
  if (!iv) return fail('tool engine not available (ivl failed to load)');
  memWrite(iv, '/pre.v', pre);
  for (const f of staged) memWrite(iv, f.path, f.bytes);
  const absOut = absPath(ctx.cwd, out);
  const rootLines = tops.map((t) => `root:${t}\n`).join('');
  const conf = target === 'kdb'
    ? `basedir:/\ngeneration:${generation}\ngeneration:no-specify\n${GENERATION_TOGGLES}` +
      `${rootLines}out:${absOut}\niwidth:32\nwidthcap:65536\nflag:DLL=kdb.tgt\n`
    : `basedir:/\nmodule:system.vpi\ngeneration:${generation}\ngeneration:no-specify\n${GENERATION_TOGGLES}` +
      `${rootLines}out:${absOut}\niwidth:32\nwidthcap:65536\nfunctor:cprop\nfunctor:nodangle\nflag:DLL=vvp.tgt\n`;
  memWrite(iv, '/ivl.conf', ENC.encode(conf));
  // The target opens the output file itself; MEMFS does not create
  // parent directories, so the output's directory must exist first.
  const outDir = absOut.slice(0, absOut.lastIndexOf('/'));
  if (outDir) memMkdirP(iv, outDir);
  rc = runStageSync(ctx, iv, ['-C/ivl.conf', '--', '/pre.v']);
  if (rc !== 0) return rc;
  const outBytes = memRead(iv, absOut);
  if (!outBytes) return fail(`compiler produced no output (${out})`);
  if (!ctx.fs.write(out, outBytes)) return fail(`cannot write ${out}`);
  return 0;
}

function vvpBuiltin(ctx: HostCtx): number {
  const args = ctx.argv.slice(1);
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`vvp: ${msg}\n`));
    return 1;
  };
  const designIdx = args.findIndex((a) => !a.startsWith('-') && !a.startsWith('+'));
  if (designIdx === -1) {
    ctx.stderr(ENC.encode('usage: vvp [-fst|-vcd] design.vvp [plusargs]\n'));
    return 1;
  }
  const design = args[designIdx];
  const data = ctx.fs.read(design);
  if (!data) return fail(`${design}: no such file`);
  const vv = take('vvp');
  if (!vv) return fail('tool engine not available (vvp failed to load)');
  const absDesign = absPath(ctx.cwd, design);
  memWrite(vv, absDesign, data);
  // Run with the MEMFS cwd at the shell cwd, so a relative $dumpfile
  // lands where the user expects.
  const cwdParts = ctx.cwd.split('/').filter(Boolean);
  let cur = '';
  for (const part of cwdParts) {
    cur += '/' + part;
    try { vv.FS.mkdir(cur); } catch { /* already exists */ }
  }
  try { vv.FS.chdir?.(ctx.cwd); } catch { /* dumps land at MEMFS root */ }
  const hasDumper = args.some((a) => a === '-fst' || a === '-vcd' || a === '-lxt' || a === '-lxt2' || a === '-none');
  const argv = args.map((a, i) => (i === designIdx ? absDesign : a));
  if (!hasDumper) argv.push('-fst');
  const rc = runStageSync(ctx, vv, argv);
  // Sweep produced waveform files back into the shell filesystem.
  const sweepDirs = [...new Set([ctx.cwd, '/'])];
  for (const dir of sweepDirs) {
    let names: string[] = [];
    try { names = vv.FS.readdir(dir); } catch { /* unreadable */ }
    for (const name of names) {
      if (!/\.(fst|vcd|lxt|lxt2)$/.test(name)) continue;
      const bytes = memRead(vv, (dir === '/' ? '' : dir) + '/' + name);
      if (bytes) ctx.fs.write(name, bytes);
    }
  }
  return rc;
}

// ------------------------------------------------------------------

serve({
  async fs() {
    const handle = await dirPromise;
    const backing = await WebAccess.create({ handle });
    const store = await persistentFs(backing, {
      onError: (err: Error) =>
        self.postMessage({ type: 'shell-fs-error', error: String(err?.message || err) }),
    });
    currentStore = store;
    return copyWrites(store);
  },
  async builtins() {
    // Warm two instances of each stage before the guest starts, so a
    // tool call never has to wait on async instantiation.
    await dirPromise;
    await warm('ivlpp');
    await warm('ivlpp');
    await warm('ivl');
    await warm('ivl');
    await warm('vvp');
    await warm('vvp');
    return {
      // Reports the guest's live cwd/env to the page after each line,
      // so the REPL can persist them across one-shot guests.
      __sync(ctx: { cwd: string; env: Record<string, string> }) {
        self.postMessage({ type: 'shell-state', cwd: ctx.cwd, env: { ...ctx.env } });
        return 0;
      },
      iverilog: iverilogBuiltin,
      vvp: vvpBuiltin,
    };
  },
});
