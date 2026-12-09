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

// Tools are lazy (Phase 4): the page downloads the tool engines in
// the background and posts, per command line, which tools that line
// needs together with their wasm bytes. Only those are warmed
// before the guest starts; a line that uses no tool never waits.
interface ToolsMsg {
  tools: string[];
  bytes: Record<string, ArrayBuffer>;
}
let toolsResolve: (m: ToolsMsg) => void = () => {};
const toolsPromise = new Promise<ToolsMsg>((r) => { toolsResolve = r; });
interface ShellStore {
  flush(): Promise<void>;
  statSync(path: string): { size: number; mtimeMs: number; mode: number };
  readdirSync(path: string): string[];
}
let currentStore: ShellStore | null = null;

self.addEventListener('message', (e: MessageEvent) => {
  const d = e.data as {
    type?: string; handle?: FileSystemDirectoryHandle;
    tools?: string[]; bytes?: Record<string, ArrayBuffer>;
  } | null;
  if (d?.type === 'shell-dir' && d.handle) dirResolve(d.handle);
  if (d?.type === 'shell-tools') {
    toolsResolve({ tools: d.tools ?? [], bytes: d.bytes ?? {} });
  }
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

interface SyncStore {
  statSync(path: string): { size: number; mode: number; mtimeMs: number; atimeMs: number; uid: number; gid: number };
  readdirSync(path: string): string[];
  readSync(path: string, buffer: Uint8Array, start: number, end: number): void;
  writeSync(path: string, buffer: Uint8Array, offset: number): void;
  createFileSync(path: string, options: { mode: number; uid: number; gid: number }): void;
  unlinkSync(path: string): void;
  mkdirSync(path: string, options: { mode: number; uid: number; gid: number }): void;
  rmdirSync(path: string): void;
  touchSync(path: string, metadata: Record<string, number>): void;
  renameSync(from: string, to: string): void;
}

/**
 * Rename, decomposed into create/write/unlink primitives.
 *
 * The backing store's own rename never completes its OPFS sync
 * (flush() hangs past the service's 10 s timeout), so any guest
 * command that renames — mv, sed -i, temp-file-and-rename tools —
 * silently lost the whole line's writes. The primitives below are
 * the ops the backend syncs reliably (make outputs, redirects),
 * so a rename expressed in them persists. The destination's
 * replacement follows rename(2): a file replaces a file, an empty
 * directory replaces a directory. The source's mtime is carried
 * over, so a moved file does not look freshly edited to make.
 */
function renameViaPrimitives(store: SyncStore, from: string, to: string): void {
  if (from === to) return;
  const isDirMode = (mode: number) => (mode & 0o170000) === 0o040000;
  const st = store.statSync(from);
  let dst: { mode: number } | null = null;
  try {
    dst = store.statSync(to);
  } catch {
    dst = null;
  }
  if (dst) {
    if (isDirMode(dst.mode)) store.rmdirSync(to);
    else store.unlinkSync(to);
  }
  const copyFile = (src: string, dest: string, size: number, mtimeMs: number, atimeMs: number) => {
    const buf = new Uint8Array(size);
    if (size) store.readSync(src, buf, 0, size);
    const sst = store.statSync(src);
    store.createFileSync(dest, { mode: sst.mode & 0o7777, uid: sst.uid || 0, gid: sst.gid || 0 });
    if (size) store.writeSync(dest, buf.slice(), 0);
    try {
      store.touchSync(dest, { mtimeMs, atimeMs });
    } catch {
      /* metadata is best-effort; the bytes are the rename */
    }
  };
  if (!isDirMode(st.mode)) {
    copyFile(from, to, st.size, st.mtimeMs, st.atimeMs);
    store.unlinkSync(from);
    return;
  }
  const dirs: string[] = [];
  const files: Array<{ rel: string; size: number; mtimeMs: number; atimeMs: number }> = [];
  const walk = (rel: string) => {
    const abs = rel ? `${from}/${rel}` : from;
    for (const name of store.readdirSync(abs)) {
      const childRel = rel ? `${rel}/${name}` : name;
      const cs = store.statSync(`${from}/${childRel}`);
      if (isDirMode(cs.mode)) {
        dirs.push(childRel);
        walk(childRel);
      } else {
        files.push({ rel: childRel, size: cs.size, mtimeMs: cs.mtimeMs, atimeMs: cs.atimeMs });
      }
    }
  };
  walk('');
  const dirOpts = { mode: st.mode & 0o7777, uid: st.uid || 0, gid: st.gid || 0 };
  store.mkdirSync(to, dirOpts);
  for (const d of dirs) store.mkdirSync(`${to}/${d}`, dirOpts);
  for (const f of files) copyFile(`${from}/${f.rel}`, `${to}/${f.rel}`, f.size, f.mtimeMs, f.atimeMs);
  for (const f of files) store.unlinkSync(`${from}/${f.rel}`);
  for (const d of [...dirs].reverse()) store.rmdirSync(`${from}/${d}`);
  store.rmdirSync(from);
}

function copyWrites<T extends object>(store: T): T {
  return new Proxy(store, {
    get(target, key) {
      if (key === 'writeSync') {
        return (path: string, buffer: Uint8Array, offset: number) =>
          (target as { writeSync(p: string, b: Uint8Array, o: number): void })
            .writeSync(path, buffer.slice(), offset);
      }
      if (key === 'renameSync') {
        return (from: string, to: string) => {
          try {
            renameViaPrimitives(target as unknown as SyncStore, from, to);
          } catch (err) {
            self.postMessage({
              type: 'shell-fs-error',
              error: `rename ${from} -> ${to}: ${String((err as Error)?.message || err)}`,
            });
            throw err;
          }
        };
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

type StageName = 'ivlpp' | 'ivl' | 'vvp' | 'tcc64' | 'tcc32';
const pools: Record<StageName, StageModule[]> = {
  ivlpp: [], ivl: [], vvp: [], tcc64: [], tcc32: [],
};
// Wasm bytes the page downloaded and handed over for this line's
// tools; when present they are fed to the factory as wasmBinary so
// the worker does not fetch the engine again.
const toolBytes: Partial<Record<StageName, ArrayBuffer>> = {};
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

const TCC_HEADERS = [
  'float.h', 'stdalign.h', 'stdarg.h', 'stdatomic.h', 'stdbool.h',
  'stddef.h', 'stdnoreturn.h', 'tccdefs.h', 'tgmath.h', 'varargs.h',
];

// A fresh TCC instance needs its runtime files in MEMFS: the
// compiler's own headers under /tcc/include and the target's
// libtcc1.a under /tcc/lib (the paths are compiled into the build).
async function prepareTcc(mod: StageModule, target: 'tcc64' | 'tcc32'): Promise<void> {
  memMkdirP(mod, '/tcc/include');
  memMkdirP(mod, '/tcc/lib');
  for (const h of TCC_HEADERS) {
    const res = await fetch(`${baseUrl()}tcc/include/${h}`);
    if (res.ok) mod.FS.writeFile(`/tcc/include/${h}`, new Uint8Array(await res.arrayBuffer()));
  }
  const lib = target === 'tcc64' ? 'riscv64-libtcc1.a' : 'riscv32-libtcc1.a';
  const res = await fetch(`${baseUrl()}tcc/lib/${lib}`);
  if (res.ok) mod.FS.writeFile(`/tcc/lib/${lib}`, new Uint8Array(await res.arrayBuffer()));
}

function warm(stage: StageName): Promise<void> {
  warmChain = warmChain.then(async () => {
    try {
      const isTcc = stage === 'tcc64' || stage === 'tcc32';
      const dir = isTcc ? 'tcc' : 'icarus';
      const init = (await import(/* @vite-ignore */ `${baseUrl()}${dir}/${stage}.js`)).default;
      const cfg: Record<string, unknown> = {
        print: (s: string) => { if (stageOut) stageOut(s + '\n'); },
        printErr: (s: string) => { if (stageErr) stageErr(s + '\n'); },
        locateFile: (path: string) => `${baseUrl()}${dir}/${path}`,
      };
      if (toolBytes[stage]) cfg.wasmBinary = toolBytes[stage];
      const mod = (await init(cfg)) as StageModule;
      if (isTcc) await prepareTcc(mod, stage as 'tcc64' | 'tcc32');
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
    list(p: string): string[] | null;
    stat(p: string): { type: 'dir' | 'file'; size: number } | null;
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
  // Stage the files sitting next to the design (bounded): a
  // testbench's $readmemh / $readmem / $fopen data files live
  // there and would otherwise not exist in MEMFS.
  const designDir = design.includes('/')
    ? design.slice(0, design.lastIndexOf('/'))
    : '.';
  let stagedBytes = 0;
  for (const name of (ctx.fs.list(designDir) ?? []).slice(0, 64)) {
    if (name === design.split('/').pop()) continue;
    const rel = designDir === '.' ? name : `${designDir}/${name}`;
    const st = ctx.fs.stat(rel);
    if (!st || st.type !== 'file' || st.size > 4 * 1024 * 1024) continue;
    if (stagedBytes + st.size > 16 * 1024 * 1024) break;
    const bytes = ctx.fs.read(rel);
    if (bytes) {
      memWrite(vv, absPath(ctx.cwd, rel), bytes);
      stagedBytes += bytes.byteLength;
    }
  }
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
// make: the planner half of the make builtin (see shellService for
// the driver half, a shell function that executes the plan).
// ------------------------------------------------------------------

interface PlanLine {
  flags: string; // 's' = silent, 'i' = ignore errors
  text: string;
}

class MakeError extends Error {}

function storeStat(path: string): { size: number; mtimeMs: number; mode: number } | null {
  if (!currentStore) return null;
  try {
    return currentStore.statSync(path);
  } catch {
    return null;
  }
}

function storeList(path: string): string[] {
  if (!currentStore) return [];
  try {
    return currentStore.readdirSync(path);
  } catch {
    return [];
  }
}

function globToRegExp(pat: string): RegExp {
  const esc = pat.replace(/[.+^${}()|[\]\\]/g, '\\$&')
    .replace(/\*/g, '[^/]*').replace(/\?/g, '[^/]');
  return new RegExp(`^${esc}$`);
}

interface MakeRule {
  target: string;
  prereqs: string[];
  recipe: string[];
  pattern: boolean;
}

class MakePlan {
  vars = new Map<string, string>();
  overrides = new Map<string, string>();
  rules = new Map<string, MakeRule>();
  patternRules: MakeRule[] = [];
  phony = new Set<string>();
  defaultGoal: string | null = null;
  plan: PlanLine[] = [];
  rebuilt = new Set<string>();
  visiting = new Set<string>();
  warnedShell = false;
  force = false;
  ctx: HostCtx;

  constructor(ctx: HostCtx) {
    this.ctx = ctx;
    for (const [k, v] of Object.entries((ctx as unknown as { env: Record<string, string> }).env ?? {})) {
      this.vars.set(k, v);
    }
  }

  abs(p: string): string {
    return absPath(this.ctx.cwd, p);
  }

  exists(p: string): boolean {
    return storeStat(this.abs(p)) !== null;
  }

  mtime(p: string): number | null {
    const st = storeStat(this.abs(p));
    return st ? st.mtimeMs : null;
  }

  // ---- expansion ----
  expand(s: string, auto?: Record<string, string>): string {
    let out = '';
    let i = 0;
    while (i < s.length) {
      const c = s[i];
      if (c !== '$' || i + 1 >= s.length) { out += c; i++; continue; }
      const n = s[i + 1];
      if (n === '$') { out += '$'; i += 2; continue; }
      if (n === '(' || n === '{') {
        const close = n === '(' ? ')' : '}';
        let depth = 1;
        let j = i + 2;
        while (j < s.length && depth > 0) {
          if (s[j] === n) depth++;
          else if (s[j] === close) depth--;
          j++;
        }
        const inner = s.slice(i + 2, j - 1);
        out += this.expandInner(inner, auto);
        i = j;
        continue;
      }
      // Single-letter variable: $@ $< $^ $* or $x.
      out += this.lookup(n, auto);
      i += 2;
    }
    return out;
  }

  lookup(name: string, auto?: Record<string, string>): string {
    if (auto && name in auto) return auto[name];
    if (this.overrides.has(name)) return this.expand(this.overrides.get(name)!);
    if (this.vars.has(name)) return this.expand(this.vars.get(name)!);
    return '';
  }

  expandInner(inner: string, auto?: Record<string, string>): string {
    const sp = inner.search(/[\s:]/);
    const head = sp === -1 ? inner : inner.slice(0, sp);
    const rest = sp === -1 ? '' : inner.slice(sp).trimStart();
    const FUNCTIONS = ['wildcard', 'patsubst', 'subst', 'notdir', 'dir', 'basename',
      'addsuffix', 'addprefix', 'filter', 'filter-out', 'sort', 'words',
      'firstword', 'lastword', 'shell'];
    if (!FUNCTIONS.includes(head)) {
      // $(VAR:pat=repl) substitution reference, or a plain variable.
      const colon = inner.indexOf(':');
      if (colon > 0 && inner.indexOf('=', colon) > colon) {
        const varName = inner.slice(0, colon);
        const eq = inner.indexOf('=', colon);
        const pat = this.expand(inner.slice(colon + 1, eq), auto);
        const repl = this.expand(inner.slice(eq + 1), auto);
        return this.patsubst(pat, repl, this.lookup(varName, auto));
      }
      return this.lookup(this.expand(inner, auto), auto);
    }
    if (head === 'shell') {
      if (!this.warnedShell) {
        this.warnedShell = true;
        this.ctx.stderr(ENC.encode('make: $(shell ...) is not supported in the shell make; expanding to empty\n'));
      }
      return '';
    }
    // Split function arguments on top-level commas.
    const args: string[] = [];
    let depth = 0;
    let cur = '';
    for (const ch of rest) {
      if (ch === '(' || ch === '{') depth++;
      if (ch === ')' || ch === '}') depth--;
      if (ch === ',' && depth === 0) { args.push(cur); cur = ''; } else cur += ch;
    }
    args.push(cur);
    const ex = (x: string) => this.expand(x.trim(), auto);
    const words = (x: string) => ex(x).split(/\s+/).filter(Boolean);
    switch (head) {
      case 'wildcard': {
        const out: string[] = [];
        for (const pat of words(args[0] ?? '')) {
          const slash = pat.lastIndexOf('/');
          const dir = slash >= 0 ? pat.slice(0, slash + 1) : '';
          const base = slash >= 0 ? pat.slice(slash + 1) : pat;
          const re = globToRegExp(base);
          for (const name of storeList(this.abs(dir || '.'))) {
            if (re.test(name)) out.push(dir + name);
          }
        }
        return out.sort().join(' ');
      }
      case 'patsubst': return this.patsubst(ex(args[0] ?? ''), ex(args[1] ?? ''), ex(args[2] ?? ''));
      case 'subst': {
        const from = ex(args[0] ?? '');
        const to = ex(args[1] ?? '');
        return from ? ex(args[2] ?? '').split(from).join(to) : ex(args[2] ?? '');
      }
      case 'notdir': return words(args[0] ?? '').map((w) => w.slice(w.lastIndexOf('/') + 1)).join(' ');
      case 'dir': return words(args[0] ?? '').map((w) => {
        const i = w.lastIndexOf('/');
        return i >= 0 ? w.slice(0, i + 1) : './';
      }).join(' ');
      case 'basename': return words(args[0] ?? '').map((w) => {
        const d = w.lastIndexOf('.');
        const s = w.lastIndexOf('/');
        return d > s ? w.slice(0, d) : w;
      }).join(' ');
      case 'addsuffix': { const suf = ex(args[0] ?? ''); return words(args[1] ?? '').map((w) => w + suf).join(' '); }
      case 'addprefix': { const pre = ex(args[0] ?? ''); return words(args[1] ?? '').map((w) => pre + w).join(' '); }
      case 'filter': {
        const pats = words(args[0] ?? '').map(globToRegExp);
        return words(args[1] ?? '').filter((w) => pats.some((re) => re.test(w))).join(' ');
      }
      case 'filter-out': {
        const pats = words(args[0] ?? '').map(globToRegExp);
        return words(args[1] ?? '').filter((w) => !pats.some((re) => re.test(w))).join(' ');
      }
      case 'sort': return words(args[0] ?? '').sort().join(' ');
      case 'words': return String(words(args[0] ?? '').length);
      case 'firstword': return words(args[0] ?? '')[0] ?? '';
      case 'lastword': { const w = words(args[0] ?? ''); return w[w.length - 1] ?? ''; }
      default: return '';
    }
  }

  patsubst(pat: string, repl: string, text: string): string {
    const words = text.split(/\s+/).filter(Boolean);
    const pct = pat.indexOf('%');
    return words.map((w) => {
      if (pct === -1) return w === pat ? repl : w;
      const pre = pat.slice(0, pct);
      const post = pat.slice(pct + 1);
      if (w.length >= pre.length + post.length && w.startsWith(pre) && w.endsWith(post)) {
        const stem = w.slice(pre.length, w.length - post.length);
        return repl.replace('%', stem);
      }
      return w;
    }).join(' ');
  }

  // ---- parsing ----
  parse(text: string): void {
    // Join continuation lines.
    const joined = text.replace(/\\\r?\n/g, ' ');
    let current: MakeRule[] = [];
    for (const rawLine of joined.split('\n')) {
      if (rawLine.startsWith('\t')) {
        if (current.length === 0) {
          throw new MakeError('recipe commences before first target');
        }
        for (const rule of current) rule.recipe.push(rawLine.slice(1));
        continue;
      }
      let line = rawLine;
      const hash = line.indexOf('#');
      if (hash >= 0) line = line.slice(0, hash);
      line = line.trim();
      if (!line) continue;
      if (/^(ifeq|ifneq|ifdef|ifndef|else|endif)\b/.test(line)) {
        throw new MakeError('conditionals are not supported in the shell make');
      }
      if (/^include\b/.test(line)) {
        this.ctx.stderr(ENC.encode('make: include directives are ignored by the shell make\n'));
        continue;
      }
      const assign = line.match(/^([A-Za-z0-9_.-]+)\s*(\?=|\+=|:=|=)\s*(.*)$/);
      if (assign && !line.includes(': ')) {
        const [, name, op, value] = assign;
        if (op === '?=') {
          if (!this.vars.has(name) && !this.overrides.has(name)) this.vars.set(name, value);
        } else if (op === '+=') {
          const prev = this.overrides.get(name) ?? this.vars.get(name) ?? '';
          this.vars.set(name, prev ? `${prev} ${value}` : value);
        } else {
          this.vars.set(name, value);
        }
        current = [];
        continue;
      }
      const colon = line.indexOf(':');
      if (colon === -1) throw new MakeError(`missing separator in '${line}'`);
      const targetsPart = line.slice(0, colon).trim();
      let restPart = line.slice(colon + 1);
      let inlineRecipe: string | null = null;
      const semi = restPart.indexOf(';');
      if (semi >= 0) {
        inlineRecipe = restPart.slice(semi + 1).trim();
        restPart = restPart.slice(0, semi);
      }
      const targets = this.expand(targetsPart).split(/\s+/).filter(Boolean);
      const prereqs = this.expand(restPart.trim()).split(/\s+/).filter(Boolean);
      if (targets.length === 1 && targets[0] === '.PHONY') {
        for (const p of prereqs) this.phony.add(p);
        current = [];
        continue;
      }
      if (targets.length === 1 && targets[0] === '.DEFAULT_GOAL') {
        current = [];
        continue;
      }
      current = [];
      for (const target of targets) {
        const rule: MakeRule = {
          target,
          prereqs: [...prereqs],
          recipe: inlineRecipe ? [inlineRecipe] : [],
          pattern: target.includes('%'),
        };
        if (rule.pattern) this.patternRules.push(rule);
        else {
          // A second rule for the same target merges prerequisites
          // and replaces the recipe if it brings one.
          const prev = this.rules.get(target);
          if (prev) {
            prev.prereqs.push(...rule.prereqs);
            if (rule.recipe.length) prev.recipe = rule.recipe;
            current.push(prev);
          } else {
            this.rules.set(target, rule);
            current.push(rule);
          }
          if (!this.defaultGoal && !target.startsWith('.')) this.defaultGoal = target;
        }
      }
    }
    const dg = this.lookup('.DEFAULT_GOAL');
    if (dg) this.defaultGoal = dg.split(/\s+/)[0];
  }

  // ---- building ----
  findRule(target: string): { rule: MakeRule; stem: string } | null {
    const exact = this.rules.get(target);
    if (exact) return { rule: exact, stem: '' };
    for (const rule of this.patternRules) {
      const pct = rule.target.indexOf('%');
      const pre = rule.target.slice(0, pct);
      const post = rule.target.slice(pct + 1);
      if (target.length >= pre.length + post.length && target.startsWith(pre) && target.endsWith(post)) {
        const stem = target.slice(pre.length, target.length - post.length);
        return {
          rule: {
            target,
            prereqs: rule.prereqs.map((p) => p.replace('%', stem)),
            recipe: rule.recipe,
            pattern: true,
          },
          stem,
        };
      }
    }
    return null;
  }

  build(target: string): void {
    if (this.visiting.has(target)) {
      throw new MakeError(`circular dependency on '${target}'`);
    }
    const found = this.findRule(target);
    if (!found) {
      if (this.exists(target) || this.phony.has(target)) return;
      throw new MakeError(`No rule to make target '${target}'`);
    }
    const { rule, stem } = found;
    this.visiting.add(target);
    for (const p of rule.prereqs) this.build(p);
    this.visiting.delete(target);
    const tMtime = this.mtime(target);
    let stale = this.force || this.phony.has(target) || tMtime === null;
    if (!stale) {
      for (const p of rule.prereqs) {
        if (this.phony.has(p) || this.rebuilt.has(p)) { stale = true; break; }
        const pMtime = this.mtime(p);
        if (pMtime !== null && tMtime !== null && pMtime > tMtime) { stale = true; break; }
      }
    }
    if (!stale) {
      if (rule.recipe.length) {
        this.ctx.stdout(ENC.encode(`make: '${target}' is up to date.\n`));
      }
      return;
    }
    if (!rule.recipe.length) return;
    const auto: Record<string, string> = {
      '@': target,
      '<': rule.prereqs[0] ?? '',
      '^': [...new Set(rule.prereqs)].join(' '),
      '*': stem,
    };
    for (const raw of rule.recipe) {
      let flags = '';
      let body = raw;
      while (body.startsWith('@') || body.startsWith('-') || body.startsWith('+')) {
        if (body[0] === '@') flags += 's';
        else if (body[0] === '-') flags += 'i';
        body = body.slice(1);
      }
      const text = this.expand(body, auto).trim();
      if (text) this.plan.push({ flags, text });
    }
    this.rebuilt.add(target);
  }
}

function makePlanBuiltin(ctx: HostCtx): number {
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`make: *** ${msg}\n`));
    return 2;
  };
  let makefile = 'Makefile';
  let explicitFile = false;
  let dryRun = false;
  let silent = false;
  const goals: string[] = [];
  const mk = new MakePlan(ctx);
  const args = ctx.argv.slice(1);
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '-f') { makefile = args[++i] ?? makefile; explicitFile = true; }
    else if (a.startsWith('-f')) { makefile = a.slice(2); explicitFile = true; }
    else if (a === '-n' || a === '--dry-run') dryRun = true;
    else if (a === '-B' || a === '--always-make') mk.force = true;
    else if (a === '-s' || a === '--silent') silent = true;
    else if (a.startsWith('-')) return fail(`unsupported option ${a}`);
    else if (/^[A-Za-z0-9_.-]+=/.test(a)) {
      const eq = a.indexOf('=');
      mk.overrides.set(a.slice(0, eq), a.slice(eq + 1));
    } else goals.push(a);
  }
  let data = ctx.fs.read(makefile);
  if (!data && !explicitFile) {
    makefile = 'makefile';
    data = ctx.fs.read(makefile);
  }
  if (!data) return fail('no makefile found');
  try {
    mk.parse(new TextDecoder().decode(data));
    const targets = goals.length ? goals : mk.defaultGoal ? [mk.defaultGoal] : [];
    if (!targets.length) return fail('no targets');
    for (const t of targets) mk.build(t);
  } catch (e) {
    if (e instanceof MakeError) return fail(e.message);
    throw e;
  }
  if (dryRun) {
    for (const line of mk.plan) ctx.stdout(ENC.encode(line.text + '\n'));
    // The driver function still reads (and removes) the plan file.
    ctx.fs.write('/.make-plan', ENC.encode(''));
    return 0;
  }
  if (silent) for (const line of mk.plan) line.flags += 's';
  // The flags field is never empty ('-' when none): a plan line
  // starting with a tab would be read as one field by the driver.
  const body = mk.plan.map((l) => `${l.flags || '-'}\t${l.text}`).join('\n');
  ctx.fs.write('/.make-plan', ENC.encode(body ? body + '\n' : ''));
  return 0;
}



// ------------------------------------------------------------------
// elf2hex: a small pure-JS tool (no wasm engine, always loaded).
// Converts a linked ELF (32/64-bit, little-endian) into a
// $readmemh word image for a memory loaded at address 0: PT_LOAD
// segments land at their virtual addresses, gaps and bss are
// zero-filled, and word 0 is patched with a `jal x0, entry`
// trampoline so a core resetting to 0 reaches the ELF entry point
// wherever the linker placed it.
// ------------------------------------------------------------------

function elfToHex(bytes: Uint8Array, minSize: number): string {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const bad = (msg: string) => new Error(msg);
  if (bytes.length < 64 || bytes[0] !== 0x7f || bytes[1] !== 0x45 ||
      bytes[2] !== 0x4c || bytes[3] !== 0x46) {
    throw bad('not an ELF file');
  }
  if (bytes[5] !== 1) throw bad('only little-endian ELF is supported');
  const cls = bytes[4];
  let entry = 0;
  let phoff = 0;
  let phentsize = 0;
  let phnum = 0;
  if (cls === 1) {
    entry = dv.getUint32(24, true);
    phoff = dv.getUint32(28, true);
    phentsize = dv.getUint16(42, true);
    phnum = dv.getUint16(44, true);
  } else if (cls === 2) {
    entry = Number(dv.getBigUint64(24, true));
    phoff = Number(dv.getBigUint64(32, true));
    phentsize = dv.getUint16(54, true);
    phnum = dv.getUint16(56, true);
  } else {
    throw bad(`bad ELF class ${cls}`);
  }
  interface Seg { off: number; vaddr: number; filesz: number; memsz: number }
  const segs: Seg[] = [];
  let maxEnd = 0;
  for (let i = 0; i < phnum; i++) {
    const off = phoff + i * phentsize;
    let pType = 0, pOff = 0, pVaddr = 0, pFilesz = 0, pMemsz = 0;
    if (cls === 1) {
      pType = dv.getUint32(off, true);
      pOff = dv.getUint32(off + 4, true);
      pVaddr = dv.getUint32(off + 8, true);
      pFilesz = dv.getUint32(off + 16, true);
      pMemsz = dv.getUint32(off + 20, true);
    } else {
      pType = dv.getUint32(off, true);
      pOff = Number(dv.getBigUint64(off + 8, true));
      pVaddr = Number(dv.getBigUint64(off + 16, true));
      pFilesz = Number(dv.getBigUint64(off + 32, true));
      pMemsz = Number(dv.getBigUint64(off + 40, true));
    }
    if (pType !== 1) continue; // PT_LOAD only
    segs.push({ off: pOff, vaddr: pVaddr, filesz: pFilesz, memsz: pMemsz });
    if (pVaddr + pMemsz > maxEnd) maxEnd = pVaddr + pMemsz;
  }
  if (!segs.length) throw bad('no PT_LOAD segments');
  if (minSize > 0 && maxEnd > minSize) {
    throw bad(`image needs ${maxEnd} bytes, more than --size ${minSize}`);
  }
  const wordCount = Math.ceil(Math.max(maxEnd, minSize) / 4);
  const words = new Uint32Array(wordCount);
  for (const seg of segs) {
    for (let i = 0; i < seg.filesz; i++) {
      const addr = seg.vaddr + i;
      words[addr >> 2] |= bytes[seg.off + i] << (8 * (addr & 3));
    }
  }
  if (entry !== 0) {
    if (entry >= 0x100000 || (entry & 3) !== 0) {
      throw bad(`entry 0x${entry.toString(16)} is out of trampoline range (needs 4-aligned, below 1 MiB)`);
    }
    const imm = entry;
    const word = (((imm >> 20) & 1) << 31) | (((imm >> 1) & 0x3ff) << 21) |
      (((imm >> 11) & 1) << 20) | (((imm >> 12) & 0xff) << 12) | 0x6f;
    words[0] = word >>> 0;
  }
  const lines = [`// elf2hex: ${wordCount} words, entry 0x${entry.toString(16)}`];
  for (const w of words) lines.push(w.toString(16).padStart(8, '0'));
  return lines.join('\n') + '\n';
}

function elf2hexBuiltin(ctx: HostCtx): number {
  const args = ctx.argv.slice(1);
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`elf2hex: ${msg}\n`));
    return 1;
  };
  let size = 0;
  const files: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--size') size = parseInt(args[++i] ?? '0', 0) || 0;
    else if (a.startsWith('--size=')) size = parseInt(a.slice(7), 0) || 0;
    else if (a === '-h' || a === '--help') {
      ctx.stdout(ENC.encode('usage: elf2hex [--size bytes] in.elf out.hex\n'));
      return 0;
    } else if (a.startsWith('-')) return fail(`unknown option ${a}`);
    else files.push(a);
  }
  if (files.length !== 2) {
    ctx.stderr(ENC.encode('usage: elf2hex [--size bytes] in.elf out.hex\n'));
    return 1;
  }
  const data = ctx.fs.read(files[0]);
  if (!data) return fail(`${files[0]}: no such file`);
  try {
    const hex = elfToHex(data, size);
    if (!ctx.fs.write(files[1], ENC.encode(hex))) {
      return fail(`cannot write ${files[1]}`);
    }
  } catch (e) {
    return fail((e as Error).message);
  }
  return 0;
}

// ------------------------------------------------------------------
// js: run a JavaScript file against the shell's filesystem —
// `js script.js [args...]`. Host builtins are synchronous, so the
// script runs synchronously in this worker with a small Node-like
// surface:
//
//   argv              [scriptPath, ...args]
//   env               the shell's environment
//   fs.readFile(p)    utf8 text (throws when missing)
//   fs.readBytes(p)   Uint8Array
//   fs.writeFile(p, string | Uint8Array)
//   fs.exists(p)      boolean
//   fs.list(p)        entry names ([] for a missing dir)
//   fs.stat(p)        { size, isDirectory } | null
//   print(...) / console.log(...)    to stdout
//   console.error(...) / console.warn(...)  to stderr
//   exit(code)        end the script with a status
//
// Paths resolve against the shell cwd, like every builtin. No
// async: a script whose top level returns a promise is an error.
// This is the escape hatch that lets a Makefile recipe do text
// work the toolbox lacks (generators, converters, report
// scrapers) without another wasm tool.
// ------------------------------------------------------------------

class JsExit extends Error {
  constructor(public code: number) {
    super(`exit ${code}`);
  }
}

function jsBuiltin(ctx: HostCtx): number {
  const args = ctx.argv.slice(1);
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`js: ${msg}\n`));
    return 1;
  };
  if (!args.length) return fail('usage: js <script.js> [args...]');
  const [script, ...rest] = args;
  const bytes = ctx.fs.read(script);
  if (!bytes) return fail(`${script}: no such file`);
  const source = new TextDecoder().decode(bytes);
  const render = (vals: unknown[]) =>
    vals.map((v) => (typeof v === 'string' ? v : String(v))).join(' ');
  const print = (...vals: unknown[]) => ctx.stdout(ENC.encode(`${render(vals)}\n`));
  const printErr = (...vals: unknown[]) => ctx.stderr(ENC.encode(`${render(vals)}\n`));
  const scriptFs = {
    readFile: (p: string): string => {
      const b = ctx.fs.read(p);
      if (!b) throw new Error(`${p}: no such file`);
      return new TextDecoder().decode(b);
    },
    readBytes: (p: string): Uint8Array => {
      const b = ctx.fs.read(p);
      if (!b) throw new Error(`${p}: no such file`);
      return b;
    },
    writeFile: (p: string, data: string | Uint8Array): void => {
      const b = typeof data === 'string' ? ENC.encode(data) : data;
      if (!ctx.fs.write(p, b)) throw new Error(`${p}: cannot write`);
    },
    exists: (p: string): boolean => ctx.fs.exists(p),
    list: (p: string): string[] => ctx.fs.list(p) ?? [],
    stat: (p: string): { size: number; isDirectory: boolean } | null => {
      const st = ctx.fs.stat(p);
      return st ? { size: st.size, isDirectory: st.type === 'dir' } : null;
    },
  };
  try {
    const fn = new Function(
      'argv', 'env', 'fs', 'print', 'console', 'exit',
      source,
    ) as (
      argv: string[],
      env: Record<string, string>,
      fs: typeof scriptFs,
      print: (...vals: unknown[]) => void,
      console: {
        log: (...vals: unknown[]) => void;
        error: (...vals: unknown[]) => void;
        warn: (...vals: unknown[]) => void;
      },
      exit: (code?: number) => never,
    ) => unknown;
    const result = fn(
      [script, ...rest],
      (ctx as { env?: Record<string, string> }).env ?? {},
      scriptFs,
      print,
      { log: print, error: printErr, warn: printErr },
      (code = 0) => { throw new JsExit(code | 0); },
    );
    if (result && typeof (result as { then?: unknown }).then === 'function') {
      return fail('async scripts are not supported (top-level promise returned)');
    }
    return 0;
  } catch (e) {
    if (e instanceof JsExit) return e.code;
    return fail(`${script}: ${(e as Error)?.message || e}`);
  }
}

// ------------------------------------------------------------------
// TCC: a one-target-per-binary C compiler (sellicott tree, which
// carries both RISC-V backends; upstream TCC is riscv64-only).
// `tcc` defaults to the 64-bit target; tcc32/tcc64 pick explicitly.
// The builtin stages sources and -I trees from the shell filesystem
// into the instance's MEMFS, passes the rest of the command line
// through, and writes the -o product back. Headers and libtcc1.a
// were staged at warm time (prepareTcc). There is no RISC-V libc
// in the browser build: hosted links fail at the missing crt/libc,
// freestanding (-nostdlib) links work.
// ------------------------------------------------------------------

function tccBuiltin(ctx: HostCtx, target: 'tcc64' | 'tcc32'): number {
  const args = ctx.argv.slice(1);
  const fail = (msg: string) => {
    ctx.stderr(ENC.encode(`tcc: ${msg}\n`));
    return 1;
  };
  let out: string | null = null;
  let compileOnly = false;
  let preprocessOnly = false;
  const sources: string[] = [];
  const incDirs: string[] = [];
  const extraFiles: string[] = [];
  const VALUE_OPTS = new Set([
    '-o', '-I', '-D', '-L', '-l', '-B', '-MF', '-MT', '-x',
    '-include', '-isystem', '-idirafter',
  ]);
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '-run') return fail('-run is not available in the browser build');
    if (a === '-c') compileOnly = true;
    else if (a === '-E') preprocessOnly = true;
    else if (a === '-o') out = args[++i] ?? null;
    else if (a.startsWith('-o') && a.length > 2) out = a.slice(2);
    else if (a === '-I') { if (i + 1 < args.length) incDirs.push(args[i + 1]); i++; }
    else if (a.startsWith('-I') && a.length > 2) incDirs.push(a.slice(2));
    else if (a === '-include') { if (i + 1 < args.length) extraFiles.push(args[i + 1]); i++; }
    else if (VALUE_OPTS.has(a)) i++;
    else if (!a.startsWith('-')) sources.push(a);
  }
  if (sources.length === 0) {
    ctx.stderr(ENC.encode(
      'usage: tcc [-c] [-o out] [-Idir]... [-Dname]... [-nostdlib] file.c...\n' +
      '       tcc64 = RISC-V 64 target, tcc32 = RISC-V 32 target (tcc = tcc64)\n'));
    return 1;
  }
  const mod = take(target);
  if (!mod) {
    return fail(`${target} engine is not loaded (tools download in the background; try again shortly)`);
  }
  const stageFile = (rel: string): string | null => {
    const data = ctx.fs.read(rel);
    if (!data) return null;
    const abs = absPath(ctx.cwd, rel);
    memWrite(mod, abs, data);
    return abs;
  };
  const srcAbs: string[] = [];
  for (const src of sources) {
    const abs = stageFile(src);
    if (!abs) return fail(`${src}: no such file`);
    srcAbs.push(abs);
  }
  for (const f of extraFiles) {
    if (!stageFile(f)) return fail(`${f}: no such file`);
  }
  // Stage each -I tree so #include finds project headers.
  const incAbs: string[] = [];
  for (const dir of incDirs) {
    const walk = (rel: string, depth: number) => {
      const names = ctx.fs.list(rel);
      if (!names) return;
      for (const n of names) {
        const child = rel.endsWith('/') ? rel + n : `${rel}/${n}`;
        const st = ctx.fs.stat(child);
        if (!st) continue;
        if (st.type === 'dir') { if (depth < 4) walk(child, depth + 1); }
        else stageFile(child);
      }
    };
    walk(dir, 0);
    incAbs.push(absPath(ctx.cwd, dir));
  }
  // Run from the shell cwd inside MEMFS, like vvp.
  const cwdParts = ctx.cwd.split('/').filter(Boolean);
  let cur = '';
  for (const part of cwdParts) {
    cur += '/' + part;
    try { mod.FS.mkdir(cur); } catch { /* already exists */ }
  }
  try { mod.FS.chdir?.(ctx.cwd); } catch { /* stay at root */ }
  // Rebuild argv with absolute paths for everything staged.
  const srcQueue = [...srcAbs];
  const incQueue = [...incAbs];
  const argv: string[] = [];
  const absOut = absPath(ctx.cwd, out ?? 'a.out');
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '-o') { argv.push('-o', absOut); i++; }
    else if (a.startsWith('-o') && a.length > 2) argv.push('-o', absOut);
    else if (a === '-I') { argv.push('-I', incQueue.shift() ?? a); i++; }
    else if (a.startsWith('-I') && a.length > 2) argv.push('-I' + (incQueue.shift() ?? a.slice(2)));
    else if (a === '-include') { argv.push('-include', absPath(ctx.cwd, args[i + 1] ?? '')); i++; }
    else if (!a.startsWith('-')) argv.push(srcQueue.shift() ?? a);
    else argv.push(a);
  }
  // The output's parent directories must exist in MEMFS first:
  // Emscripten's fopen does not create them, so a -o into a
  // subdirectory fails with ENOENT.
  {
    const dir = absOut.slice(0, absOut.lastIndexOf('/'));
    if (dir) memMkdirP(mod, dir);
  }
  const rc = runStageSync(ctx, mod, argv);
  if (preprocessOnly || rc !== 0) return rc;
  const candidates = [absOut];
  if (compileOnly && out === null && sources.length === 1) {
    const base = sources[0].split('/').pop()!.replace(/\.[^.]*$/, '');
    candidates.push(absPath(ctx.cwd, `${base}.o`));
  }
  for (const cand of candidates) {
    const bytes = memRead(mod, cand);
    if (bytes) {
      const rel = cand === absOut ? (out ?? 'a.out') : cand.slice(ctx.cwd === '/' ? 1 : ctx.cwd.length + 1);
      if (!ctx.fs.write(rel, bytes)) return fail(`cannot write ${rel}`);
      return 0;
    }
  }
  return fail('compiler produced no output');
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
    currentStore = store as unknown as ShellStore;
    return copyWrites(store);
  },
  async builtins() {
    // Warm the tools this line needs (two instances each) before
    // the guest starts, so a tool call never waits on async
    // instantiation. The page posts the manifest before the run;
    // if it somehow never arrives, fall back to warming everything.
    await dirPromise;
    const msg = await Promise.race([
      toolsPromise,
      new Promise<ToolsMsg>((r) =>
        setTimeout(() => r({ tools: ['icarus', 'tcc64', 'tcc32'], bytes: {} }), 1500)),
    ]);
    for (const [k, v] of Object.entries(msg.bytes)) {
      toolBytes[k as StageName] = v;
    }
    const want = new Set(msg.tools);
    if (want.has('icarus')) {
      await warm('ivlpp');
      await warm('ivlpp');
      await warm('ivl');
      await warm('ivl');
      await warm('vvp');
      await warm('vvp');
    }
    if (want.has('tcc64')) {
      await warm('tcc64');
      await warm('tcc64');
    }
    if (want.has('tcc32')) {
      await warm('tcc32');
      await warm('tcc32');
    }
    return {
      // Reports the guest's live cwd/env to the page after each line,
      // so the REPL can persist them across one-shot guests.
      __sync(ctx: { cwd: string; env: Record<string, string> }) {
        self.postMessage({ type: 'shell-state', cwd: ctx.cwd, env: { ...ctx.env } });
        return 0;
      },
      iverilog: iverilogBuiltin,
      vvp: vvpBuiltin,
      elf2hex: elf2hexBuiltin,
      js: jsBuiltin,
      tcc: (ctx: HostCtx) => tccBuiltin(ctx, 'tcc64'),
      tcc64: (ctx: HostCtx) => tccBuiltin(ctx, 'tcc64'),
      tcc32: (ctx: HostCtx) => tccBuiltin(ctx, 'tcc32'),
      __make_plan: makePlanBuiltin,
      // The interactive `make` is a shell function (it has to run
      // recipe lines in the live shell); this builtin only fires
      // where the function is not defined, e.g. inside a script.
      make(ctx: HostCtx) {
        ctx.stderr(ENC.encode(
          'make: recipes run through the interactive shell driver; run make at the prompt\n'));
        return 1;
      },
    };
  },
});
