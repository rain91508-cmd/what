// Page-side shell service: a line-at-a-time REPL over wasi-sh's
// batch run(). Each line runs in a fresh worker (a wasi-sh worker
// hosts exactly one guest); the service owns the state that must
// survive across lines — cwd, environment, history, scrollback —
// and the durability contract: after every run the worker flushes
// its OPFS store and only then is terminated.
import { run } from 'wasi-sh';
import * as projectService from '../sim/projectService';
import * as store from '../sim/projectStore';
import {
  runYosysCommandWorker,
  runYosysGateWorker,
  YOSYS_VERSION,
  type YosysGateSettings,
} from '../sim/yosysGates';
import { toolchainBaseOverride } from '../sim/verilatorProject';

const BUSYBOX_URL = `${import.meta.env.BASE_URL}shell/busybox.wasm`;
const SCROLLBACK_CAP = 512 * 1024;

// BusyBox applet + ash builtin names, for completion. (What the
// shipped toolbox actually provides; `command -v` in the shell is
// the ground truth.)
const COMMANDS = [
  'ash', 'sh', 'echo', 'printf', 'cat', 'ls', 'cp', 'mv', 'rm', 'mkdir',
  'rmdir', 'touch', 'ln', 'grep', 'egrep', 'fgrep', 'sed', 'awk', 'find',
  'sort', 'uniq', 'cut', 'tr', 'head', 'tail', 'wc', 'xargs', 'diff',
  'cmp', 'md5sum', 'sha256sum', 'tar', 'gzip', 'gunzip', 'zip', 'unzip',
  'chmod', 'stat', 'du', 'df', 'pwd', 'cd', 'env', 'export', 'set',
  'test', '[', 'true', 'false', 'sleep', 'date', 'basename', 'dirname',
  'readlink', 'realpath', 'seq', 'yes', 'tee', 'od', 'hexdump', 'strings',
  'vi', 'less', 'more', 'clear', 'history', 'type', 'command', 'which',
  'iverilog', 'vvp', 'make', 'yosys', 'tcc', 'tcc32', 'tcc64', 'elf2hex', 'js',
  'verilator', 'clang', 'clang++', 'riscv-clang', 'wasirun', 'what-kdb', 'rustc',
  'ratchet-expand', 'ratchet-frontend', 'ratchet-run', 'z3',
].filter((v, i, a) => a.indexOf(v) === i);

type Listener = () => void;
const listeners = new Set<Listener>();
const outputListeners = new Set<(text: string) => void>();

let cwd = '/';
let env: Record<string, string> = {};
let scrollback = '';
let history: string[] = [];
interface ActiveRun {
  worker?: Worker;
  cancelCurrent?: () => void;
  cancelled: boolean;
}
let running: ActiveRun | null = null;
let projectKey: string | null | undefined = undefined;
let suppressShellOutput = false;
// Relative paths in the current root (files and dirs), for completion.
let pathCache: string[] = [];

function notify() {
  for (const l of listeners) l();
}

function emitText(text: string) {
  if (!text || suppressShellOutput) return;
  scrollback += text;
  if (scrollback.length > SCROLLBACK_CAP) {
    scrollback = scrollback.slice(-Math.floor(SCROLLBACK_CAP * 0.75));
  }
  for (const l of outputListeners) l(text);
}

export function subscribe(l: Listener): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function onOutput(l: (text: string) => void): () => void {
  outputListeners.add(l);
  return () => outputListeners.delete(l);
}

export function getScrollback(): string {
  return scrollback;
}

export function getCwd(): string {
  return cwd;
}

export function getPrompt(): string {
  return `${cwd} $ `;
}

export function isRunning(): boolean {
  return running !== null;
}

export function getHistory(): string[] {
  return history;
}

function delay(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

async function rootHandle(): Promise<FileSystemDirectoryHandle> {
  const cur = projectService.getCurrent();
  if (cur) return store.getProjectDirHandle(cur.name);
  return store.getShellScratchDirHandle();
}

interface ArtifactSig {
  size: number;
  mtime: number;
}

async function readArtifactSignature(
  root: FileSystemDirectoryHandle,
  rel: string,
): Promise<ArtifactSig | null> {
  try {
    const parts = rel.split('/');
    let dir = root;
    for (const part of parts.slice(0, -1)) {
      dir = await dir.getDirectoryHandle(part);
    }
    const handle = await dir.getFileHandle(parts[parts.length - 1]);
    const file = await handle.getFile();
    return { size: file.size, mtime: file.lastModified };
  } catch {
    return null;
  }
}

// Signatures of the project's *.kdb / *.fst files as last seen; the
// first walk after a project opens only sets the baseline, so a
// shell build is detected by the change it makes, not by artifacts
// that were already there.
let artifactBaseline: Map<string, ArtifactSig> | null = null;
// Signatures actually adopted (registered), as opposed to merely
// baselined. A first scan that lands after a build would otherwise
// swallow the new artifacts into the baseline and adoption would
// never fire; the make-button path compares against this map.
const adoptedArtifacts = new Map<string, ArtifactSig>();
let pathCacheRefresh: Promise<void> = Promise.resolve();
let suppressKdbAdoption = false;

function sigEq(a: ArtifactSig | undefined, b: ArtifactSig): boolean {
  return !!a && a.size === b.size && a.mtime === b.mtime;
}

type ArtifactScan = Map<string, { sig: ArtifactSig; handle: FileSystemFileHandle }>;

async function scanArtifacts(root: FileSystemDirectoryHandle): Promise<ArtifactScan> {
  const artifacts: ArtifactScan = new Map();
  let seen = 0;
  const walk = async (dir: FileSystemDirectoryHandle, prefix: string, depth: number) => {
    if (depth > 6 || seen > 2000) return;
    for await (const entry of (dir as unknown as { values(): AsyncIterable<FileSystemHandle> }).values()) {
      seen++;
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.kind === 'file' && /\.(kdb|fst)$/.test(entry.name)) {
        const fh = entry as FileSystemFileHandle;
        const f = await fh.getFile();
        artifacts.set(rel, { sig: { size: f.size, mtime: f.lastModified }, handle: fh });
      }
      if (entry.kind === 'directory') {
        await walk(entry as FileSystemDirectoryHandle, rel, depth + 1);
      }
    }
  };
  await walk(root, '', 0);
  return artifacts;
}

async function refreshPathCache(): Promise<void> {
  const previousRefresh = pathCacheRefresh;
  let releaseRefresh!: () => void;
  pathCacheRefresh = new Promise<void>((resolve) => { releaseRefresh = resolve; });
  await previousRefresh;
  try {
    await refreshPathCacheNow();
  } finally {
    releaseRefresh();
  }
}

async function refreshPathCacheNow(): Promise<void> {
  try {
    const root = await rootHandle();
    const out: string[] = [];
    const artifacts = new Map<string, { sig: ArtifactSig; handle: FileSystemFileHandle }>();
    const walk = async (dir: FileSystemDirectoryHandle, prefix: string, depth: number) => {
      if (depth > 6 || out.length > 2000) return;
      for await (const entry of (dir as unknown as { values(): AsyncIterable<FileSystemHandle> }).values()) {
        const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
        out.push(rel + (entry.kind === 'directory' ? '/' : ''));
        if (entry.kind === 'file' && /\.(kdb|fst)$/.test(entry.name)) {
          const fh = entry as FileSystemFileHandle;
          const f = await fh.getFile();
          artifacts.set(rel, { sig: { size: f.size, mtime: f.lastModified }, handle: fh });
        }
        if (entry.kind === 'directory') {
          await walk(entry as FileSystemDirectoryHandle, rel, depth + 1);
        }
      }
    };
    await walk(root, '', 0);
    pathCache = out;
    await noteArtifacts(artifacts, root);
  } catch {
    pathCache = [];
  }
}

// Artifacts a shell tool run produced or replaced are adopted by
// the project: projectService re-registers the KDB / wave through
// the same events the Compile/Simulate buttons use.
async function noteArtifacts(
  found: Map<string, { sig: ArtifactSig; handle: FileSystemFileHandle }>,
  root: FileSystemDirectoryHandle,
): Promise<void> {
  if (!projectService.getCurrent()) {
    artifactBaseline = null;
    adoptedArtifacts.clear();
    return;
  }
  if (!artifactBaseline) {
    artifactBaseline = new Map([...found].map(([k, v]) => [k, v.sig]));
    return;
  }
  const changedKdb: string[] = [];
  const changedFst: string[] = [];
  for (const [rel, v] of found) {
    const prev = artifactBaseline.get(rel);
    if (!prev || prev.size !== v.sig.size || prev.mtime !== v.sig.mtime) {
      (rel.endsWith('.kdb') ? changedKdb : changedFst).push(rel);
    }
  }
  // A deleted build/design.kdb (e.g. the ratchet frontend compile
  // invalidating a KDB from the rustc path when the model changed)
  // must clear the loaded KDB, or the UI pairs a stale hierarchy
  // with the new waveform instead of browsing the FST itself.
  const kdbCleared = !suppressKdbAdoption
    && artifactBaseline.has('build/design.kdb')
    && !found.has('build/design.kdb');
  artifactBaseline = new Map([...found].map(([k, v]) => [k, v.sig]));
  if (!changedKdb.length && !changedFst.length && !kdbCleared) return;
  const read = async (rel: string) =>
    new Uint8Array(await (await found.get(rel)!.handle.getFile()).arrayBuffer());
  let kdb: Uint8Array | undefined;
  let kdbRel: string | undefined;
  if (changedKdb.length && !suppressKdbAdoption) {
    kdbRel = changedKdb.includes('build/design.kdb')
      ? 'build/design.kdb'
      : changedKdb[changedKdb.length - 1];
    kdb = await read(kdbRel);
  }
  let fst: { name: string; bytes: Uint8Array } | undefined;
  let fstRel: string | undefined;
  if (changedFst.length) {
    fstRel = changedFst.sort(
      (a, b) => found.get(b)!.sig.mtime - found.get(a)!.sig.mtime,
    )[0];
    fst = { name: fstRel.split('/').pop()!, bytes: await read(fstRel) };
  }
  if (kdb && kdbRel) adoptedArtifacts.set(kdbRel, found.get(kdbRel)!.sig);
  if (kdbCleared) adoptedArtifacts.delete('build/design.kdb');
  if (fst && fstRel) adoptedArtifacts.set(fstRel, found.get(fstRel)!.sig);
  await projectService.noteShellArtifacts({
    kdb,
    kdbCleared: kdbCleared && !kdb,
    simVvpPresent: pathCache.includes('build/sim.vvp'),
    fst,
  });
  if (fst) {
    const writtenRel = `build/${fst.name}`;
    const writtenSig = await readArtifactSignature(root, writtenRel);
    if (writtenSig) {
      artifactBaseline?.set(writtenRel, writtenSig);
      adoptedArtifacts.set(writtenRel, writtenSig);
    }
  }
  // noteShellArtifacts mirrors an imported KDB to build/design.kdb. If
  // that file was not part of this scan (e.g. the shell produced
  // build/gates.kdb), mark the mirrored copy as already observed so the
  // next command's scan does not register the same KDB a second time.
  if (kdb && artifactBaseline) {
    const canonicalSig = await readArtifactSignature(root, 'build/design.kdb');
    if (canonicalSig) {
      artifactBaseline.set('build/design.kdb', canonicalSig);
      // The mirror rewrote the canonical file (mtime bumped); mark
      // it adopted too, or adoptChangedArtifacts re-registers the
      // identical KDB at make end and the loader guard prints a
      // spurious "Project KDB failed to load".
      adoptedArtifacts.set('build/design.kdb', canonicalSig);
    }
  }
}

// Explicit adoption for the make-button path: artifacts that changed
// across the make run but were never adopted (e.g. the baseline scan
// landed after the build and swallowed them) are registered here, so
// Simulate always ends with the waveform loaded in the live session.
async function adoptChangedArtifacts(before: ArtifactScan): Promise<void> {
  if (!projectService.getCurrent()) return;
  const root = await rootHandle();
  const found = await scanArtifacts(root);
  const changed = [...found].filter(
    ([rel, v]) => !sigEq(before.get(rel)?.sig, v.sig) && !sigEq(adoptedArtifacts.get(rel), v.sig),
  );
  // Same KDB-deletion clear as noteArtifacts, for a baseline scan
  // that landed after the build and swallowed the deletion.
  const kdbCleared = !suppressKdbAdoption
    && before.has('build/design.kdb')
    && !found.has('build/design.kdb');
  if (!changed.length && !kdbCleared) return;
  const read = async (rel: string) =>
    new Uint8Array(await (await found.get(rel)!.handle.getFile()).arrayBuffer());
  const kdbEntry = changed.find(([rel]) => rel === 'build/design.kdb')
    ?? [...changed].reverse().find(([rel]) => rel.endsWith('.kdb'));
  const fstEntry = changed
    .filter(([rel]) => rel.endsWith('.fst'))
    .sort((a, b) => b[1].sig.mtime - a[1].sig.mtime)[0];
  const kdb = kdbEntry && !suppressKdbAdoption ? await read(kdbEntry[0]) : undefined;
  const fst = fstEntry
    ? { name: fstEntry[0].split('/').pop()!, bytes: await read(fstEntry[0]) }
    : undefined;
  if (!kdb && !fst && !kdbCleared) return;
  if (kdb && kdbEntry) adoptedArtifacts.set(kdbEntry[0], kdbEntry[1].sig);
  if (kdbCleared) adoptedArtifacts.delete('build/design.kdb');
  if (fst && fstEntry) adoptedArtifacts.set(fstEntry[0], fstEntry[1].sig);
  if (artifactBaseline) {
    for (const [rel, v] of found) artifactBaseline.set(rel, v.sig);
    if (kdbCleared) artifactBaseline.delete('build/design.kdb');
  }
  await projectService.noteShellArtifacts({
    kdb,
    kdbCleared: kdbCleared && !kdb,
    simVvpPresent: pathCache.includes('build/sim.vvp'),
    fst,
  });
  if (fst) {
    const writtenRel = `build/${fst.name}`;
    const writtenSig = await readArtifactSignature(root, writtenRel);
    if (writtenSig) {
      artifactBaseline?.set(writtenRel, writtenSig);
      adoptedArtifacts.set(writtenRel, writtenSig);
    }
  }
  // noteShellArtifacts mirrors the KDB onto build/design.kdb,
  // bumping its mtime; re-baseline baseline + adopted with the
  // canonical signature so a later scan does not re-adopt it.
  if (kdb) {
    const canonicalSig = await readArtifactSignature(root, 'build/design.kdb');
    if (canonicalSig) {
      artifactBaseline?.set('build/design.kdb', canonicalSig);
      adoptedArtifacts.set('build/design.kdb', canonicalSig);
    }
  }
}

function checkProjectSwitch() {
  const cur = projectService.getCurrent();
  const key = cur ? cur.name : null;
  if (projectKey === undefined) {
    projectKey = key;
    void refreshPathCache();
    return;
  }
  if (key !== projectKey) {
    projectKey = key;
    cwd = '/';
    env = {};
    artifactBaseline = null;
    adoptedArtifacts.clear();
    emitText(`\n--- shell root: ${key ? `project "${key}"` : 'scratch folder'} ---\n`);
    void refreshPathCache();
    notify();
  }
}

projectService.subscribe(checkProjectSwitch);

export async function refreshProjectArtifacts(): Promise<void> {
  checkProjectSwitch();
  await refreshPathCache();
}

export function completions(prefix: string, isCommand: boolean): string[] {
  if (isCommand) {
    return COMMANDS.filter((c) => c.startsWith(prefix));
  }
  const dir = prefix.includes('/') ? prefix.slice(0, prefix.lastIndexOf('/') + 1) : '';
  return pathCache
    .filter((p) => p.startsWith(prefix))
    .map((p) => p)
    .filter((p, i, a) => a.indexOf(p) === i)
    .slice(0, 64)
    .map((p) => (dir && p.startsWith(dir) ? p : p));
}

// The interactive half of make: __make_plan (a host builtin) only
// plans, because a builtin cannot re-enter the shell; this function
// executes the plan in the live shell, one subshell per recipe
// line, so recipes get pipes, globs and the tool builtins, and a
// failure stops the build with the recipe's exit code.
const MAKE_FUNCTION =
  'make() { __make_plan "$@" || return $?; __mk_rc=0; __mk_pwd=$PWD; ' +
  'while IFS="$(printf \'\\t\')" read -r __mk_flags __mk_line; do ' +
  'case "$__mk_flags" in *s*) ;; *) printf \'%s\\n\' "$__mk_line" ;; esac; ' +
  'eval "$__mk_line" < /dev/null; __mk_r=$?; ' +
  'if [ $__mk_r -ne 0 ]; then ' +
  'case "$__mk_flags" in *i*) ;; *) __mk_rc=$__mk_r; break ;; esac; ' +
  'fi; done < /.make-plan; cd "$__mk_pwd" 2>/dev/null; rm -f /.make-plan; return $__mk_rc; }\n';


// ------------------------------------------------------------------
// Tool downloads (Phase 4): the wasm tool engines are large (the
// Icarus stages ~3.2 MB, the two TCC builds ~0.8 MB), so they are
// fetched in the background once the app is up — first paint never
// waits on them. A command line that needs a tool blocks in
// runLine until that tool's download has finished, then the bytes
// are handed to the line's worker, which warms only those tools.
// ------------------------------------------------------------------

interface ToolDef {
  id: string;
  label: string;
  commands: string[];
  assets: string[];
  /**
   * Downloaded by the toolchain worker from the pinned CDN on first
   * use (silent, grill G7), not prefetched: no assets to fetch here,
   * state is driven by the command runner instead.
   */
  lazy?: boolean;
}

const TOOLS: ToolDef[] = [
  {
    id: 'icarus', label: 'Icarus Verilog', commands: ['iverilog', 'vvp'],
    assets: ['icarus/ivlpp.wasm', 'icarus/ivl.wasm', 'icarus/vvp.wasm'],
  },
  {
    id: 'tcc64', label: 'TCC (RISC-V 64)', commands: ['tcc', 'tcc64'],
    assets: ['tcc/tcc64.wasm'],
  },
  {
    id: 'tcc32', label: 'TCC (RISC-V 32)', commands: ['tcc32'],
    assets: ['tcc/tcc32.wasm'],
  },
  {
    id: 'verilator', label: 'Verilator', commands: ['verilator'],
    assets: [], lazy: true,
  },
  {
    id: 'clang', label: 'Clang (WASI)', commands: ['clang', 'clang++'],
    assets: [], lazy: true,
  },
  {
    id: 'riscv-clang', label: 'Clang (RISC-V firmware)',
    commands: ['riscv-clang'], assets: [], lazy: true,
  },
  {
    id: 'rustc', label: 'Rustc 1.98.1', commands: ['rustc'],
    assets: [], lazy: true,
  },
  {
    id: 'ratchet', label: 'Ratchet',
    commands: ['ratchet-expand', 'ratchet-frontend', 'ratchet-run'],
    assets: [], lazy: true,
  },
  {
    id: 'z3', label: 'Z3 5.5.0', commands: ['z3'],
    assets: [], lazy: true,
  },
];

export interface ToolState {
  id: string;
  label: string;
  status: 'idle' | 'downloading' | 'ready' | 'error';
  loaded: number;
  total: number;
}

const toolStates = new Map<string, ToolState>();
const toolBytesCache = new Map<string, Map<string, ArrayBuffer>>();
const toolPromises = new Map<string, Promise<void>>();
for (const t of TOOLS) {
  toolStates.set(t.id, { id: t.id, label: t.label, status: 'idle', loaded: 0, total: 0 });
}

export function getToolStates(): ToolState[] {
  return TOOLS.map((t) => toolStates.get(t.id)!);
}

function setToolState(id: string, patch: Partial<ToolState>) {
  Object.assign(toolStates.get(id)!, patch);
  notify();
}

function ensureTool(id: string): Promise<void> {
  const st = toolStates.get(id)!;
  if (st.status === 'ready') return Promise.resolve();
  // Lazy CDN tools download inside their worker on first command.
  if (TOOLS.find((t) => t.id === id)?.lazy) return Promise.resolve();
  const existing = toolPromises.get(id);
  if (existing) return existing;
  const def = TOOLS.find((t) => t.id === id)!;
  const p = (async () => {
    setToolState(id, { status: 'downloading', loaded: 0, total: 0 });
    const bytes = new Map<string, ArrayBuffer>();
    let total = 0;
    let loaded = 0;
    try {
      for (const asset of def.assets) {
        const res = await fetch(`${import.meta.env.BASE_URL}${asset}`);
        if (!res.ok) throw new Error(`${asset}: HTTP ${res.status}`);
        const len = Number(res.headers.get('content-length') || 0);
        total += len;
        setToolState(id, { total });
        if (res.body && len > 0) {
          const reader = res.body.getReader();
          const chunks: Uint8Array[] = [];
          let alen = 0;
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            chunks.push(value);
            alen += value.byteLength;
            loaded += value.byteLength;
            setToolState(id, { loaded });
          }
          const merged = new Uint8Array(alen);
          let off = 0;
          for (const c of chunks) {
            merged.set(c, off);
            off += c.byteLength;
          }
          bytes.set(asset, merged.buffer as ArrayBuffer);
        } else {
          const buf = await res.arrayBuffer();
          loaded += buf.byteLength;
          setToolState(id, { loaded });
          bytes.set(asset, buf);
        }
      }
      toolBytesCache.set(id, bytes);
      setToolState(id, { status: 'ready' });
    } catch {
      setToolState(id, { status: 'error' });
      toolPromises.delete(id); // a later command retries the download
    }
  })();
  toolPromises.set(id, p);
  return p;
}

// Which tools a command line needs: the line's own command names,
// plus — for make — the Makefile's text, and any project .sh file
// the line runs. Anything missed still fails safe in the worker
// with a "not loaded" message.
const COMMAND_TO_TOOL = new Map<string, string>();
for (const t of TOOLS) for (const c of t.commands) COMMAND_TO_TOOL.set(c, t.id);

async function toolsNeededFor(line: string): Promise<Set<string>> {
  const needed = new Set<string>();
  let sawMake = false;
  const scan = (text: string) => {
    for (const tok of text.split(/[^A-Za-z0-9_+./-]+/)) {
      const base = tok.split('/').pop()!;
      if (base === 'make') sawMake = true;
      const id = COMMAND_TO_TOOL.get(base);
      if (id) needed.add(id);
    }
  };
  scan(line);
  const cur = projectService.getCurrent();
  if (cur) {
    if (sawMake) {
      const mk = (await store.readProjectFile(cur.name, 'Makefile'))
        ?? (await store.readProjectFile(cur.name, 'makefile'));
      if (mk) scan(mk);
    }
    for (const tok of line.split(/[^A-Za-z0-9_+./-]+/)) {
      if (!tok.endsWith('.sh')) continue;
      const rel = tok.replace(/^\.\//, '').replace(/^\//, '');
      const text = await store.readProjectFile(cur.name, rel);
      if (text) scan(text);
    }
  }
  return needed;
}

function report(text: string, capture?: (text: string) => void): void {
  emitText(text);
  capture?.(text);
}

function isMakeCommand(line: string): boolean {
  return /^make(?:\s+[^;&|<>]+)?$/.test(line.trim());
}

function shellWords(text: string): string[] {
  const words: string[] = [];
  const re = /"((?:\\.|[^"\\])*)"|'([^']*)'|(\S+)/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(text))) {
    words.push((match[1] ?? match[2] ?? match[3]).replace(/\\(["\\])/g, '$1'));
  }
  return words;
}

async function runWorkerLine(
  line: string,
  active: ActiveRun,
  capture?: (text: string) => void,
  signal?: AbortSignal,
): Promise<number> {
  if (active.cancelled || signal?.aborted) return 130;
  const needed = await toolsNeededFor(line);
  if (active.cancelled || signal?.aborted) return 130;
  const pending = [...needed].filter(
    (id) => toolStates.get(id)!.status !== 'ready' && !TOOLS.find((t) => t.id === id)?.lazy,
  );
  if (pending.length) {
    report(`[shell] waiting for tool download: ${pending.map((id) => toolStates.get(id)!.label).join(', ')}…\n`, capture);
  }
  await Promise.all([...needed].map((id) => ensureTool(id)));
  if (active.cancelled || signal?.aborted) return 130;
  const handle = await rootHandle();
  if (active.cancelled || signal?.aborted) return 130;
  const worker = new Worker(
    new URL('../../workers/shellWorker.ts', import.meta.url),
    { type: 'module' },
  );
  active.worker = worker;
  let stateResolve: () => void = () => {};
  const statePromise = new Promise<void>((r) => { stateResolve = r; });
  let flushResolve: (r: { ok: boolean; error?: string }) => void = () => {};
  const flushPromise = new Promise<{ ok: boolean; error?: string }>((r) => { flushResolve = r; });
  worker.addEventListener('message', (e: MessageEvent) => {
    const d = e.data as {
      type?: string; cwd?: string; env?: Record<string, string>; ok?: boolean; error?: string;
    } | null;
    if (d?.type === 'shell-state') {
      cwd = d.cwd || '/';
      env = { ...(d.env || {}) };
      stateResolve();
    } else if (d?.type === 'shell-flushed') {
      flushResolve({ ok: !!d.ok, error: d.error });
    } else if (d?.type === 'shell-fs-error') {
      report(`\n[shell] filesystem error: ${d.error}\n`, capture);
    }
  });
  worker.postMessage({ type: 'shell-dir', handle });
  const toolBytesMsg: Record<string, ArrayBuffer> = {};
  for (const id of needed) {
    const per = toolBytesCache.get(id);
    if (!per) continue;
    for (const [asset, buf] of per) {
      toolBytesMsg[asset.split('/').pop()!.replace(/\.wasm$/, '')] = buf;
    }
  }
  worker.postMessage({ type: 'shell-tools', tools: [...needed], bytes: toolBytesMsg });
  const escapedCwd = cwd.replace(/(["$`\\])/g, '\\$1');
  const wrapped = `${MAKE_FUNCTION}cd "${escapedCwd}" 2>/dev/null; ${line}\n__rc=$?; __sync; exit $__rc`;
  const dec = new TextDecoder();
  let abortReject: (reason: unknown) => void = () => {};
  const aborted = new Promise<never>((_, reject) => { abortReject = reject; });
  let workerCancelled = false;
  const cancelWorker = () => {
    if (workerCancelled) return;
    workerCancelled = true;
    active.cancelled = true;
    worker.terminate();
    abortReject(new DOMException('cancelled', 'AbortError'));
  };
  active.cancelCurrent = cancelWorker;
  const onAbort = () => cancelWorker();
  signal?.addEventListener('abort', onAbort, { once: true });
  if (signal?.aborted) onAbort();
  try {
    let res: { exitCode: number };
    try {
      res = await Promise.race([run({
        worker,
        command: wrapped,
        env,
        wasm: BUSYBOX_URL,
        onOutput: (bytes: Uint8Array) => {
          const text = dec.decode(bytes, { stream: true });
          report(text, capture);
        },
      }), aborted]);
    } catch (error) {
      if (active.cancelled || signal?.aborted) return 130;
      throw error;
    }
    // If the line itself called exit, __sync never ran; don't hang.
    await Promise.race([statePromise, delay(500)]);
    worker.postMessage({ type: 'shell-flush' });
    // Confirm that shell writes reached OPFS before advancing to the next recipe.
    let flushed: { ok: boolean; error?: string };
    try {
      flushed = await Promise.race([
        flushPromise,
        delay(30000).then(() => ({ ok: false, error: 'timed out' })),
        aborted,
      ]);
    } catch {
      return 130;
    }
    if (!flushed.ok) {
      report(`\n[shell] warning: filesystem flush did not confirm${flushed.error ? `: ${flushed.error}` : ''}\n`, capture);
    }
    void projectService.refreshCleanFilesFromDisk();
    void projectService.refreshTree();
    await refreshPathCache();
    return res.exitCode;
  } finally {
    signal?.removeEventListener('abort', onAbort);
    if (active.worker === worker) active.worker = undefined;
    if (active.cancelCurrent === cancelWorker) active.cancelCurrent = undefined;
    worker.terminate();
    notify();
  }
}

async function runYosysSynthesis(
  args: string[],
  active: ActiveRun,
  capture?: (text: string) => void,
  signal?: AbortSignal,
): Promise<number> {
  const fail = (message: string) => {
    report(`[synth-gates] ${message}\n`, capture);
    return 1;
  };
  const project = projectService.getCurrent();
  if (!project) return fail('open a project before running synthesis');
  if (args.length > 2) return fail('usage: __what_yosys_synth_gates [liberty-file [cell-models.v]]');
  const liberty = args[0] || 'cmos_cells.lib';
  const cellModels = args[1] || 'cmos_cells.v';
  if (signal?.aborted || active.cancelled) return 130;
  try {
    await projectService.saveAllFiles();
    if (signal?.aborted || active.cancelled) return 130;
    const files: Record<string, Uint8Array> = {};
    const sourcePaths: string[] = [];
    for (const name of project.manifest.files) {
      const content = await store.readProjectFile(project.name, store.srcRelPath(name));
      if (content === null) return fail(`missing project source src/${name}`);
      const path = store.srcRelPath(name);
      files[path] = new TextEncoder().encode(content);
      sourcePaths.push(path);
    }
    if (!sourcePaths.length) return fail('project has no source files');
    for (const include of project.manifest.includeFiles) {
      const path = store.includeRelPath(include.dir, include.name);
      const content = await store.readProjectFile(project.name, path);
      if (content === null) return fail(`missing include file ${path}`);
      files[path] = new TextEncoder().encode(content);
    }
    const libertyText = await store.readProjectFile(project.name, liberty);
    if (libertyText === null) return fail(`missing Liberty library file ${liberty}`);
    files[liberty] = new TextEncoder().encode(libertyText);
    const modelsText = await store.readProjectFile(project.name, cellModels);
    if (modelsText === null) return fail(`missing Verilog cell models file ${cellModels}`);
    files[cellModels] = new TextEncoder().encode(modelsText);
    if (project.manifest.top && !/^[A-Za-z_][A-Za-z0-9_$]*$/.test(project.manifest.top)) {
      return fail(`invalid top module name: ${project.manifest.top}`);
    }
    const settings: YosysGateSettings = {
      top: project.manifest.top,
      generation: project.manifest.generation,
      defines: [...project.manifest.defines],
      includeDirs: project.manifest.includeDirs.map((dir) => `include/${dir.replace(/^\/+/, '')}`),
      sources: sourcePaths,
      liberty,
      cellModels,
      output: 'build/synth-gates.v',
    };
    if (signal?.aborted || active.cancelled) return 130;
    report(`[synth-gates] Yosys ${YOSYS_VERSION} — mapping ${sourcePaths.join(', ')}\n`, capture);
    const result = await runYosysGateWorker(
      { files, settings, toolchainBase: toolchainBaseOverride() },
      (_stream, text) => report(text, capture),
      signal,
      (cancel) => { active.cancelCurrent = cancel; },
    );
    if (active.cancelled || signal?.aborted) return 130;
    await store.writeArtifact(project.name, 'synth-gates.v', result.output);
    report(`[synth-gates] wrote build/synth-gates.v (${result.output.byteLength} bytes)\n`, capture);
    void projectService.refreshTree();
    await refreshPathCache();
    return 0;
  } catch (error) {
    if ((error as Error)?.name === 'AbortError' || active.cancelled || signal?.aborted) return 130;
    return fail((error as Error)?.message || String(error));
  } finally {
    active.cancelCurrent = undefined;
  }
}

const YOSYS_IGNORED_FILE_RE = /\.(?:kdb|fst|vvp|vcd|wasm|zip|tar|gz|png|jpe?g|gif|webp|pdf)$/i;

async function readShellToolFiles(
  root: FileSystemDirectoryHandle,
  ignored: RegExp,
): Promise<Record<string, Uint8Array>> {
  const files: Record<string, Uint8Array> = {};
  const walk = async (dir: FileSystemDirectoryHandle, prefix: string): Promise<void> => {
    for await (const entry of (dir as unknown as { values(): AsyncIterable<FileSystemHandle> }).values()) {
      const path = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.kind === 'directory') {
        if (entry.name === '.git' || entry.name === 'node_modules' || path === 'tmp/yosys-liberty-scl-cache') continue;
        await walk(entry as FileSystemDirectoryHandle, path);
        continue;
      }
      if (path === 'what-state.json' || path === '.make-plan' || ignored.test(path)) continue;
      const file = await (entry as FileSystemFileHandle).getFile();
      files[path] = new Uint8Array(await file.arrayBuffer());
    }
  };
  await walk(root, '');
  return files;
}

function isSafeYosysOutputPath(path: string): boolean {
  const parts = path.split('/');
  return !!path && !path.startsWith('/') &&
    !['what-project.json', 'what-state.json', '.make-plan'].includes(path) &&
    !parts.some(part => !part || part === '.' || part === '..');
}

async function writeShellToolFile(
  root: FileSystemDirectoryHandle,
  path: string,
  data: Uint8Array,
  label = 'Yosys',
): Promise<void> {
  const parts = path.split('/');
  if (!isSafeYosysOutputPath(path)) {
    throw new Error(`${label} output is not a project-relative path: ${path}`);
  }
  let dir = root;
  for (const part of parts.slice(0, -1)) dir = await dir.getDirectoryHandle(part, { create: true });
  const handle = await dir.getFileHandle(parts[parts.length - 1], { create: true });
  const writable = await handle.createWritable();
  const buffer = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) as ArrayBuffer;
  await writable.write(buffer);
  await writable.close();
}

async function runYosysCommand(
  argv: string[],
  active: ActiveRun,
  capture?: (text: string) => void,
  signal?: AbortSignal,
): Promise<number> {
  const fail = (message: string) => {
    report(`[yosys] ${message}\n`, capture);
    return 1;
  };
  if (signal?.aborted || active.cancelled) return 130;
  if (!argv.length) return fail('interactive mode is unavailable; pass Yosys arguments such as -s <script.ys> or -p <commands>');
  try {
    const project = projectService.getCurrent();
    if (project) await projectService.saveAllFiles();
    if (signal?.aborted || active.cancelled) return 130;
    const root = await rootHandle();
    const files = await readShellToolFiles(root, YOSYS_IGNORED_FILE_RE);
    report(`[yosys] Yosys ${YOSYS_VERSION} — ${argv.join(' ')}\n`, capture);
    const result = await runYosysCommandWorker(
      { argv, files, toolchainBase: toolchainBaseOverride() },
      (_stream, text) => report(text, capture),
      signal,
      (cancel) => { active.cancelCurrent = cancel; },
    );
    if (signal?.aborted || active.cancelled) return 130;

    const outputs = Object.entries(result.outputs);
    const unsafeOutput = outputs.find(([path]) => !isSafeYosysOutputPath(path));
    if (unsafeOutput) return fail(`refusing unsafe output path: ${unsafeOutput[0]}`);
    for (const [path, data] of outputs) {
      if (project) await store.writeProjectBytes(project.name, path, data);
      else await writeShellToolFile(root, path, data);
    }
    if (outputs.length) {
      report(`[yosys] wrote ${outputs.length} project file${outputs.length === 1 ? '' : 's'}: ${outputs.map(([path]) => path).join(', ')}\n`, capture);
    }
    if (project) {
      await projectService.refreshCleanFilesFromDisk();
      await projectService.refreshTree();
    }
    await refreshPathCache();
    return 0;
  } catch (error) {
    if ((error as Error)?.name === 'AbortError' || active.cancelled || signal?.aborted) return 130;
    return fail((error as Error)?.message || String(error));
  } finally {
    active.cancelCurrent = undefined;
  }
}

// ------------------------------------------------------------------
// Verilator / Clang shell commands: intercepted like yosys, run in
// the toolchain worker against the pinned CDN packages (silent
// first-use download, grill G7). The project tree is the VFS; paths
// are project-relative, with cwd-relative inputs resolved when they
// exist under the shell cwd. Outputs are written back to the
// project. wasirun executes a WASI .wasm (e.g. clang's output or a
// compiled sim model) under the same WASI shim as Simulate, with
// the project tree as its preopen.
// ------------------------------------------------------------------

const TOOLCHAIN_IGNORED_FILE_RE = /\.(?:kdb|fst|vvp|vcd|zip|tar|gz|png|jpe?g|gif|webp|pdf)$/i;

const VERILATOR_SHELL_HELP = `[verilator] usage: verilator [options] <sources...>
  Runs verilator-wasm (pinned, docs/verilator-backend.md) over the
  project files; generated files are written back to the project.
  Supported: --lint-only, --cc, --json-only and other frontend
  options. Not supported: --build / --hierarchical (they shell out
  to a C++ compiler; WASI has no subprocesses) — compile the
  generated C++ with the shell clang/clang++ instead, then run the
  resulting .wasm with wasirun. Referencing what-verilator/ in the
  arguments seeds the vendored runtime/harness/templates there
  (e.g. what-verilator/templates/what_tier_a_cva6.sv,
  -Iwhat-verilator/runtime, what-verilator/harness/harness.cpp);
  seeded files are inputs only and are not written back.
`;

const WHAT_KDB_SHELL_HELP = `[what-kdb] usage: what-kdb --top <module> <V<top>.tree.json> <V<top>.tree.meta.json> -o <out.kdb>
  Converts a verilator --json-only AST to a WHAT KDB (design viewer
  database), embedding project sources. Same converter and caps as
  Compile-time KDB generation. Example:
    verilator --json-only --top-module soc -Mdir build/obj src/*.sv
    what-kdb --top soc build/obj/Vsoc.tree.json build/obj/Vsoc.tree.meta.json -o build/design.kdb
`;

const RISCV_CLANG_SHELL_HELP = `[riscv-clang] usage: riscv-clang [clang options] <sources...>
  Firmware-only RISC-V clang (rain91508-cmd/yowasp-clang, pinned;
  docs/verilator-backend.md), lazy-loaded on first use (~29 MB,
  cached thereafter). Freestanding ELF example:
    riscv-clang --target=riscv64-unknown-elf -march=rv64imac -mabi=lp64 \
      -mcmodel=medany -O2 -g -ffreestanding -nostdlib -fuse-ld=lld \
      -B/usr/bin -Wl,--no-relax -Wl,-T,link.ld start.S hello.c -o build/hello.elf
  No RISC-V libc/compiler-rt: startup and linker script are the
  project's. For WASI/model compilation use clang/clang++ instead.
`;

const WASIRUN_SHELL_HELP = `[wasirun] usage: wasirun <file.wasm> [args...]
  Runs a WASI preview1 program (clang output, compiled sim model)
  with the project tree as its working directory; files it writes
  are written back to the project. No stdin. A guest importing
  env.smt_eval gets the z3 host bridge (docs/z3.md), lazy-loaded
  on first such run; other env imports refuse by name.
`;

const RUSTC_SHELL_HELP = `[rustc] usage: rustc [options] <source.rs> [-o <out.wasm>]
  Stable rustc 1.98.1 in the browser (wasm32-wasip1-threads host),
  lazy-loaded on first use (~63 MB gzip parts, OPFS-cached).
  Default target wasm32-wasip1; run the result with wasirun.
  No cargo, proc-macros, or external dependencies in v1 — refused
  by name. Driver check is not run in the browser.
  Referencing what-ratchet/ in the arguments seeds the vendored
  Ratchet sources there (inputs only, not written back).
  --crate-type rlib -o <out.rlib> results are OPFS-cached by
  source/args hash; a hit skips the compile.
`;

const Z3_SHELL_HELP = `[z3] usage: z3 <file.smt2>... | z3 - < file.smt2 | z3 --version
  Z3 5.5.0 SMT solver (official z3-solver build, docs/z3.md),
  lazy-loaded on first use (~9.4 MB gzip parts, OPFS-cached).
  Files evaluate in order on one fresh context; output is z3's
  verbatim. stdin is a redirection target file (no interactive
  stdin or pipe into intercepted commands). Exit 1 when z3
  prints an (error ...) line. Needs cross-origin isolation
  (COOP/COEP); refused by name without it. wasirun guests
  importing env.smt_eval get the same solver as a host bridge.
`;

const RATCHET_EXPAND_SHELL_HELP = `[ratchet-expand] usage: ratchet-expand --out-dir <dir> <files...>
  Expands Ratchet derive macros without a proc-macro host
  (ratchet-expand.wasm, lazy-loaded on first use, HTTP-cached);
  arguments pass through to the expander and files it writes are
  written back to the project. Referencing what-ratchet/ in the
  arguments seeds the vendored Ratchet sources there (inputs only,
  not written back), e.g. for a following rustc --extern against
  the seeded crate. Driver check is not run in the browser
  (syntactic checks only).
`;

const RATCHET_FRONTEND_SHELL_HELP = `[ratchet-frontend] usage: ratchet-frontend <args...>
  Variant B frontend (ratchet-frontend.wasm, lazy-loaded on first
  use, HTTP-cached); arguments pass through to the frontend and
  files it writes are written back to the project. The browser
  flow is: ratchet-frontend emit-tb-wasm <model.rs> <out.wasm>
  (writes <out.wasm> plus its <out.wasm>.json sidecar), then
  ratchet-run <out.wasm> <firmware.hex> [dump.fst] [design.kdb].
  Referencing
  what-ratchet/ in the arguments seeds the vendored Ratchet
  sources there (inputs only, not written back). Driver check is
  not run in the browser (syntactic checks only).
`;

const RATCHET_RUN_SHELL_HELP = `[ratchet-run] usage: ratchet-run <model.wasm> <firmware.hex> [dump.fst] [design.kdb]
  Runs a frontend-emitted model wasm (ratchet-frontend
  emit-tb-wasm; the <model.wasm>.json sidecar must sit beside it)
  under the vendored JS host (ratchet/host/*.mjs, lazy-loaded on
  first use) — no rustc in the loop. Drives the SocCL construct
  contract: SocCL::construct(&mut Sim, Vec<u32>) registering cpu
  (Picorv32CL) + tb (SocTbCL); construct deposits the firmware
  Vec into tb.code,
  UART streams to stdout, the run ends on tb.done / trap /
  200000-cycle watchdog and prints the picorv32 summary line.
  With [dump.fst], writes the FST waveform there; with
  [design.kdb], writes the KDB design database there (host
  emitKdb after elaboration, for hierarchy/driver tracing).
  Models missing the plain method, components, or fields refuse
  by name.
`;

/** Resolve a path argument against the shell cwd when it exists there. */
function resolveToolArg(
  arg: string,
  files: Record<string, Uint8Array>,
): string {
  if (!arg || arg.startsWith('/') || arg.startsWith('-')) return arg;
  const rel = cwd.replace(/^\//, '');
  if (!rel) return arg;
  const candidate = `${rel}/${arg.replace(/^\.\//, '')}`;
  const isDir = Object.keys(files).some((p) => p.startsWith(`${candidate}/`));
  return files[candidate] || isDir ? candidate : arg;
}

/**
 * Rewrite path arguments for the project-root VFS: existing inputs
 * under the shell cwd resolve there; explicit outputs (-o, -Mdir)
 * land under the cwd.
 */
function rewriteToolArgs(
  command: string,
  argv: string[],
  files: Record<string, Uint8Array>,
): string[] {
  const rel = cwd.replace(/^\//, '');
  const out: string[] = [];
  let sawMdir = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const outputFlag = arg === '-o' || arg === '-Mdir' || arg === '--Mdir';
    const includeFlag = ['-I', '-y', '-f', '-F', '-L'].includes(arg);
    if ((outputFlag || includeFlag) && i + 1 < argv.length) {
      const value = argv[++i];
      if (arg === '-Mdir' || arg === '--Mdir') sawMdir = true;
      out.push(
        arg,
        outputFlag && rel && !value.startsWith('/')
          ? `${rel}/${value.replace(/^\.\//, '')}`
          : resolveToolArg(value, files),
      );
      continue;
    }
    const attached = /^(-Mdir|--Mdir=|-o|-I|-y|-L)(.+)$/.exec(arg);
    if (attached) {
      const [, flag, value] = attached;
      if (flag.includes('Mdir')) sawMdir = true;
      const isOutput = flag.includes('Mdir') || flag === '-o';
      out.push(
        flag +
          (isOutput && rel && !value.startsWith('/')
            ? `${rel}/${value.replace(/^\.\//, '')}`
            : resolveToolArg(value, files)),
      );
      continue;
    }
    // Shell glob expansion against the project tree (the intercepted
    // command never reaches busybox ash, so e.g. build/obj/*.cpp in a
    // Makefile recipe expands here, at execution time).
    const resolved = resolveToolArg(arg, files);
    if (/[*?[]/.test(resolved) && !resolved.startsWith('-')) {
      const re = new RegExp(
        '^' +
          resolved
            .split('')
            .map((c) =>
              c === '*' ? '[^/]*' : c === '?' ? '[^/]' : c.replace(/[.+^${}()|\\]/g, '\\$&'),
            )
            .join('') +
          '$',
      );
      const matches = Object.keys(files).filter((p) => re.test(p)).sort();
      if (matches.length) {
        out.push(...matches);
        continue;
      }
    }
    out.push(resolved);
  }
  // Verilator's default obj_dir is VFS-root-relative; keep generated
  // C++ under the shell cwd like a native run would.
  if (
    command === 'verilator' && rel && !sawMdir &&
    argv.some((a) => a === '--cc' || a === '--json-only' || a === '--sc')
  ) {
    out.unshift('-Mdir', `${rel}/obj_dir`);
  }
  return out;
}

/**
 * Resolve the path values rewriteToolArgs does not know:
 * --extern name=path and -L [kind=]dir are inputs (resolved under
 * the shell cwd when they exist there, like other inputs);
 * --out-dir is an output (lands under the cwd, like -o; rustc and
 * ratchet-expand both take it). Result is still project-relative;
 * remapRustcArgs puts rustc's under /work.
 */
function resolveToolPathArgs(
  argv: string[],
  files: Record<string, Uint8Array>,
): string[] {
  const rel = cwd.replace(/^\//, '');
  const resolveInput = (value: string): string => {
    const eq = value.indexOf('=');
    if (eq < 0) return resolveToolArg(value, files);
    return `${value.slice(0, eq + 1)}${resolveToolArg(value.slice(eq + 1), files)}`;
  };
  const resolveOutputDir = (value: string): string =>
    rel && !value.startsWith('/') && !value.startsWith(`${rel}/`)
      ? `${rel}/${value.replace(/^\.\//, '')}`
      : value;
  const out: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if ((arg === '--extern' || arg === '-L') && i + 1 < argv.length) {
      out.push(arg, resolveInput(argv[++i]));
    } else if (arg === '--out-dir' && i + 1 < argv.length) {
      out.push(arg, resolveOutputDir(argv[++i]));
    } else if (arg.startsWith('--extern=')) {
      out.push(`--extern=${resolveInput(arg.slice('--extern='.length))}`);
    } else if (arg.startsWith('--out-dir=')) {
      out.push(`--out-dir=${resolveOutputDir(arg.slice('--out-dir='.length))}`);
    } else if (arg.startsWith('-L') && arg.length > 2) {
      out.push(`-L${resolveInput(arg.slice(2))}`);
    } else {
      out.push(arg);
    }
  }
  return out;
}

/**
 * Remap project-relative rustc path arguments into the /work
 * preopen: -o and --out-dir values, --extern name=path, -L
 * [kind=]dir, and bare source/artifact paths. Absolute paths and
 * non-path arguments pass through.
 */
function remapRustcArgs(argv: string[]): string[] {
  const work = (value: string): string =>
    value && !value.startsWith('/') ? `/work/${value.replace(/^\.\//, '')}` : value;
  const workValue = (value: string): string => {
    const eq = value.indexOf('=');
    if (eq < 0) return work(value);
    return `${value.slice(0, eq + 1)}${work(value.slice(eq + 1))}`;
  };
  const out: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if ((arg === '-o' || arg === '--out-dir') && i + 1 < argv.length) {
      out.push(arg, work(argv[++i]));
    } else if ((arg === '--extern' || arg === '-L') && i + 1 < argv.length) {
      out.push(arg, workValue(argv[++i]));
    } else if (arg.startsWith('--extern=')) {
      out.push(`--extern=${workValue(arg.slice('--extern='.length))}`);
    } else if (arg.startsWith('--out-dir=')) {
      out.push(`--out-dir=${work(arg.slice('--out-dir='.length))}`);
    } else if (arg.startsWith('-L') && arg.length > 2) {
      out.push(`-L${workValue(arg.slice(2))}`);
    } else if (arg.startsWith('-o') && arg.length > 2) {
      out.push(`-o${work(arg.slice(2))}`);
    } else if (!arg.startsWith('/') && !arg.startsWith('-') && /\.(?:rs|wasm|rlib|rmeta)$/.test(arg)) {
      out.push(work(arg));
    } else {
      out.push(arg);
    }
  }
  return out;
}

type ToolchainCommand = 'verilator' | 'clang' | 'clang++' | 'riscv-clang' | 'wasirun' | 'what-kdb' | 'rustc' | 'ratchet-expand' | 'ratchet-frontend' | 'ratchet-run' | 'z3';

async function runToolchainCommand(
  command: ToolchainCommand,
  argv: string[],
  active: ActiveRun,
  capture?: (text: string) => void,
  signal?: AbortSignal,
): Promise<number> {
  const label = command;
  const fail = (message: string) => {
    report(`[${label}] ${message}\n`, capture);
    return 1;
  };
  if (signal?.aborted || active.cancelled) return 130;
  if (command === 'verilator' && argv.length === 1 && ['-h', '--help'].includes(argv[0])) {
    report(VERILATOR_SHELL_HELP, capture);
    return 0;
  }
  if (command === 'riscv-clang' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(RISCV_CLANG_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'wasirun' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(WASIRUN_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'rustc' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(RUSTC_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'ratchet-expand' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(RATCHET_EXPAND_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'ratchet-frontend' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(RATCHET_FRONTEND_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'ratchet-run' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(RATCHET_RUN_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'z3' && argv.length === 1 && ['-h', '--help'].includes(argv[0])) {
    report(Z3_SHELL_HELP, capture);
    return 0;
  }
  if (command === 'what-kdb' && (!argv.length || ['-h', '--help'].includes(argv[0]))) {
    report(WHAT_KDB_SHELL_HELP, capture);
    return argv.length ? 0 : 1;
  }
  if (command === 'verilator') {
    const unsupported = argv.find((a) => a === '--build' || a === '--hierarchical');
    if (unsupported) {
      return fail(
        `${unsupported} is not supported in the browser (it shells out to a C++ ` +
          'compiler; WASI has no subprocesses). Use --cc, then clang/clang++, then wasirun.',
      );
    }
    if (!argv.length) {
      report(VERILATOR_SHELL_HELP, capture);
      return 1;
    }
  }
  const toolId =
    command === 'verilator' ? 'verilator'
    : command === 'riscv-clang' ? 'riscv-clang'
    : command === 'rustc' ? 'rustc'
    : command === 'ratchet-expand' || command === 'ratchet-frontend' ||
        command === 'ratchet-run' ? 'ratchet'
    : command === 'z3' ? 'z3'
    : command === 'wasirun' || command === 'what-kdb' ? null
    : 'clang';
  try {
    const project = projectService.getCurrent();
    if (project) await projectService.saveAllFiles();
    if (signal?.aborted || active.cancelled) return 130;
    const root = await rootHandle();
    const files = await readShellToolFiles(root, TOOLCHAIN_IGNORED_FILE_RE);
    const { runVerilatorToolTask, fetchVerilatorSeed, convertKdbViaWorker, VERILATOR_SEED_PREFIX } =
      await import('../sim/verilatorToolchain');
    const {
      fetchRatchetSeed, runRatchetExpand, runRatchetFrontend,
      runRatchetRun, RATCHET_SEED_PREFIX,
    } = await import('./ratchetCommand');
    // Seed the vendored runtime/harness/templates when referenced, so
    // a Makefile can compile generated C++ with standard commands.
    if (
      (command === 'verilator' || command === 'clang' || command === 'clang++') &&
      argv.some((a) => a.includes(VERILATOR_SEED_PREFIX))
    ) {
      Object.assign(files, await fetchVerilatorSeed(undefined, signal));
    }
    // Seed the vendored Ratchet sources when referenced, so a
    // Makefile can expand/compile against what-ratchet/ with
    // standard ratchet-expand/rustc commands.
    if (
      (command === 'rustc' || command === 'ratchet-expand' ||
        command === 'ratchet-frontend') &&
      argv.some((a) => a.includes(RATCHET_SEED_PREFIX))
    ) {
      Object.assign(files, await fetchRatchetSeed(import.meta.env.BASE_URL, signal));
    }
    if (toolId && toolStates.get(toolId)!.status !== 'ready') {
      setToolState(toolId, { status: 'downloading', loaded: 0, total: 0 });
    }
    const onLog = (_stream: 'stdout' | 'stderr', text: string) => report(text, capture);
    const onProgress = toolId
      ? (done: number, total: number) => setToolState(toolId, { loaded: done, total })
      : undefined;
    const base = toolchainBaseOverride();

    // The tool VFS creates output dirs but not their parents; seed a
    // placeholder so -Mdir build/obj and -o build/x.wasm work.
    // --out-dir names the directory itself, so seed inside it.
    const seedOutputDirs = (args: string[]) => {
      for (let i = 0; i < args.length; i++) {
        const outDir = /^--out-dir=(.+)$/.exec(args[i])?.[1]
          ?? (args[i] === '--out-dir' ? args[i + 1] : undefined);
        const m = /^(?:-Mdir|--Mdir=|-o)(.+)$/.exec(args[i]);
        const value = m ? m[1] : ['-Mdir', '--Mdir', '-o'].includes(args[i]) ? args[i + 1] : undefined;
        const dir = outDir
          ? outDir.replace(/\/$/, '')
          : value && value.includes('/')
            ? value.slice(0, value.lastIndexOf('/'))
            : undefined;
        if (dir && !Object.keys(files).some((p) => p.startsWith(`${dir}/`))) {
          files[`${dir}/.what-keep`] = new Uint8Array();
        }
      }
    };

    let result;
    if (command === 'what-kdb') {
      // what-kdb --top <module> <tree.json> <meta.json> -o <out.kdb>
      let top = '';
      let out = '';
      const positional: string[] = [];
      for (let i = 0; i < argv.length; i++) {
        const a = argv[i];
        if (a === '--top' || a === '--top-module') top = argv[++i] ?? '';
        else if (a.startsWith('--top=')) top = a.slice('--top='.length);
        else if (a === '-o') out = argv[++i] ?? '';
        else if (a.startsWith('-o')) out = a.slice(2);
        else if (a.startsWith('-')) return fail(`unknown option ${a}\n${WHAT_KDB_SHELL_HELP}`);
        else positional.push(a);
      }
      if (!top || positional.length !== 2 || !out) {
        report(WHAT_KDB_SHELL_HELP, capture);
        return 1;
      }
      const treePath = resolveToolArg(positional[0].replace(/^\//, ''), files);
      const metaPath = resolveToolArg(positional[1].replace(/^\//, ''), files);
      const tree = files[treePath];
      const meta = files[metaPath];
      if (!tree) return fail(`no such file: ${positional[0]}`);
      if (!meta) return fail(`no such file: ${positional[1]}`);
      const rel = cwd.replace(/^\//, '');
      const outPath = rel && !out.startsWith('/') ? `${rel}/${out.replace(/^\.\//, '')}` : out;
      const sources: Record<string, Uint8Array> = {};
      for (const [path, data] of Object.entries(files)) {
        if (/\.(?:v|sv|svh|vh)$/i.test(path)) sources[path] = data;
      }
      const converted = await convertKdbViaWorker(tree, meta, top, sources, signal);
      const stats = converted.stats;
      report(
        `[what-kdb] ${outPath}: ${converted.kdb.byteLength} bytes` +
          (stats
            ? `, ${stats.defs} defs, ${stats.instances} instances, ` +
              `${stats.sigdefs} signal defs, ${stats.drivers} drivers` +
              (stats.driversDropped ? ' (drivers dropped: over cap)' : '')
            : '') +
          '\n',
        capture,
      );
      result = { exitCode: 0, files: { [outPath]: converted.kdb } };
    } else if (command === 'wasirun') {
      const wasmPath = resolveToolArg(argv[0].replace(/^\//, ''), files);
      const wasm = files[wasmPath];
      if (!wasm) return fail(`no such file: ${argv[0]}`);
      // Phase 4: a debug artifact (sim-debug.wasm) imports
      // env.ring_*/bp_*/options_*/fst_snapshot, which only the
      // debug sim worker provides. Refuse by name instead of
      // trapping on instantiation. Any env.* import is unprovidable
      // by the WASI shim, so name them all.
      let wantsSmt = false;
      try {
        const mod = await WebAssembly.compile(wasm as BufferSource);
        const envImports = WebAssembly.Module.imports(mod)
          .filter((i) => i.module === 'env')
          .map((i) => `env.${i.name}`);
        // env.smt_eval is the one providable env import: the
        // generic SMT host bridge (docs/z3.md), backed by the
        // same z3 worker as the shell `z3` command. Every other
        // env import is still a debug artifact, refused by name.
        wantsSmt = envImports.includes('env.smt_eval');
        const unprovidable = envImports.filter((n) => n !== 'env.smt_eval');
        if (unprovidable.length) {
          return fail(
            `${argv[0]} is a debug artifact (imports ${unprovidable.join(', ')}); ` +
              'wasirun cannot provide the debug ring — run it from the Debug tab instead',
          );
        }
      } catch {
        return fail(`${argv[0]} is not a valid wasm module`);
      }
      const seed = { ...files };
      delete seed[wasmPath];
      if (wantsSmt) {
        const { createSmtBridge } = await import('./z3Command');
        if (toolStates.get('z3')!.status !== 'ready') {
          setToolState('z3', { status: 'downloading', loaded: 0, total: 0 });
        }
        const bridge = createSmtBridge({
          base: import.meta.env.BASE_URL,
          onLog,
          onProgress: (done, total) =>
            setToolState('z3', { loaded: done, total }),
          signal,
        });
        try {
          result = await runVerilatorToolTask(
            'runSim',
            {
              args: argv.slice(1), files: seed, wasm,
              toolchainBase: base, onLog, smtSab: bridge.sab,
            },
            signal,
          );
        } finally {
          bridge.close();
          setToolState('z3', { status: 'ready' });
        }
      } else {
        result = await runVerilatorToolTask(
          'runSim',
          { args: argv.slice(1), files: seed, wasm, toolchainBase: base, onLog },
          signal,
        );
      }
      if (result.error) report(`[wasirun] trap: ${result.error}\n`, capture);
    } else if (command === 'ratchet-expand') {
      const args = resolveToolPathArgs(rewriteToolArgs(command, argv, files), files);
      seedOutputDirs(args);
      report('[ratchet] driver check not run in browser (syntactic checks only)\n', capture);
      result = await runRatchetExpand(args, files, {
        base: import.meta.env.BASE_URL,
        onLog,
        signal,
      });
      if (result.error) report(`[ratchet-expand] trap: ${result.error}\n`, capture);
    } else if (command === 'ratchet-frontend') {
      const args = resolveToolPathArgs(rewriteToolArgs(command, argv, files), files);
      // Positional .wasm outputs (emit-tb-wasm <model.rs> <out.wasm>)
      // land under the shell cwd like -o outputs, and their parent
      // dir is seeded so the guest can create them (plus the
      // <out.wasm>.json sidecar beside them).
      const rel = cwd.replace(/^\//, '');
      for (let i = 0; i < args.length; i++) {
        if (/\.wasm$/.test(args[i]) && !files[args[i]] &&
            rel && !args[i].startsWith('/') &&
            !args[i].startsWith(`${rel}/`)) {
          args[i] = `${rel}/${args[i].replace(/^\.\//, '')}`;
        }
      }
      seedOutputDirs(args);
      for (const a of args) {
        if (/\.wasm$/.test(a) && a.includes('/')) {
          const dir = a.slice(0, a.lastIndexOf('/'));
          if (!Object.keys(files).some((p) => p.startsWith(`${dir}/`))) {
            files[`${dir}/.what-keep`] = new Uint8Array();
          }
        }
      }
      report('[ratchet] driver check not run in browser (syntactic checks only)\n', capture);
      result = await runRatchetFrontend(args, files, {
        base: import.meta.env.BASE_URL,
        onLog,
        signal,
      });
      if (result.error) report(`[ratchet-frontend] trap: ${result.error}\n`, capture);
    } else if (command === 'ratchet-run') {
      if (argv.length < 2 || argv.length > 4) {
        report(RATCHET_RUN_SHELL_HELP, capture);
        return 1;
      }
      const modelPath = resolveToolArg(argv[0].replace(/^\//, ''), files);
      const firmwarePath = resolveToolArg(argv[1].replace(/^\//, ''), files);
      const modelWasm = files[modelPath];
      if (!modelWasm) return fail(`no such file: ${argv[0]}`);
      const sidecar = files[`${modelPath}.json`];
      if (!sidecar) {
        return fail(
          `no such file: ${argv[0]}.json (the frontend sidecar; ` +
          'emit both with ratchet-frontend emit-tb-wasm)');
      }
      const firmware = files[firmwarePath];
      if (!firmware) return fail(`no such file: ${argv[1]}`);
      const rel = cwd.replace(/^\//, '');
      const outPath = (a: string | undefined) => a
        ? (rel && !a.startsWith('/')
            ? `${rel}/${a.replace(/^\.\//, '')}`
            : a.replace(/^\//, ''))
        : undefined;
      const fstPath = outPath(argv[2]);
      const kdbPath = outPath(argv[3]);
      result = await runRatchetRun(
        modelWasm,
        new TextDecoder().decode(sidecar),
        new TextDecoder().decode(firmware),
        {
          base: import.meta.env.BASE_URL,
          modelPath,
          firmwarePath,
          fstPath,
          kdbPath,
          onLog: (text) => report(text, capture),
          signal,
        },
      );
    } else if (command === 'rustc') {
      const args = resolveToolPathArgs(rewriteToolArgs(command, argv, files), files);
      seedOutputDirs(args);
      // v1 refusals, by name: cargo manifests with dependencies,
      // proc-macro attributes/crates in the sources being compiled.
      const manifest = files['Cargo.toml'] ?? files[`${cwd.replace(/^\//, '')}/Cargo.toml`];
      if (manifest && /^\s*\[(?:dependencies|dev-dependencies|build-dependencies)\]/m.test(new TextDecoder().decode(manifest))) {
        return fail('Cargo.toml dependencies are not supported by browser rustc v1 (no cargo); compile a single crate with vendored sources');
      }
      for (const a of args) {
        const data = files[a];
        // Seeded what-ratchet/deps/ sources are exempt: the vendored
        // proc-macro2/quote/syn chain (crg/formal, docs/z3.md) only
        // mentions proc_macro in doc comments and
        // #[cfg(feature = "proc-macro")]-gated externs, and the
        // Makefile compiles it with that feature off (fallback
        // implementation; no libproc_macro in wasm32-wasip1).
        if (/(^|\/)what-ratchet\/deps\//.test(a)) continue;
        if (data && /\.rs$/.test(a) && /#\[proc_macro|extern crate proc_macro/.test(new TextDecoder().decode(data))) {
          return fail(`${a}: proc-macros are not supported by browser rustc v1; pre-expand the model first`);
        }
      }
      report('[rustc] driver check not run in browser (syntactic checks only)\n', capture);
      const { runRustc, RUSTC_VERSION } = await import('./rustcCommand');
      const hasTarget = args.some((a) => a === '--target' || a.startsWith('--target='));
      const rustcArgs = [
        'rustc',
        ...(hasTarget ? [] : ['--target', 'wasm32-wasip1']),
        ...remapRustcArgs(args),
      ];

      // OPFS rlib cache (optimization only): --crate-type rlib with
      // an -o *.rlib output is keyed by rustc version, the
      // normalized args (sans -o value), the crate-root source and
      // its sibling .rs tree, and the extern/-L rlib bytes. A hit
      // skips the compile entirely; any cache failure is a miss.
      const crateTypes: string[] = [];
      let outPath: string | undefined;
      for (let i = 0; i < args.length; i++) {
        const a = args[i];
        if (a === '--crate-type' && i + 1 < args.length) crateTypes.push(...args[++i].split(','));
        else if (a.startsWith('--crate-type=')) crateTypes.push(...a.slice('--crate-type='.length).split(','));
        else if (a === '-o' && i + 1 < args.length) outPath = args[++i];
        else if (a.startsWith('-o') && a.length > 2) outPath = a.slice(2);
      }
      let cacheKey: string | null = null;
      if (crateTypes.includes('rlib') && outPath?.endsWith('.rlib')) {
        try {
          const { rlibCacheKey, getCachedRlib } = await import('./rlibCache');
          const normalized: string[] = [];
          for (let i = 1; i < rustcArgs.length; i++) {
            const a = rustcArgs[i];
            if (a === '-o') { i++; continue; }
            if (a.startsWith('-o') && a.length > 2) continue;
            // Lint levels don't change the rlib; excluding them
            // keeps --cap-lints allow from invalidating the cache.
            if (a === '--cap-lints') { i++; continue; }
            if (a.startsWith('--cap-lints=')) continue;
            if (/^-[AWDF]/.test(a)) continue;
            normalized.push(a);
          }
          const keyFiles = new Map<string, Uint8Array>();
          // Crate root: first bare .rs argument present in the VFS
          // (flag values like --extern name=path.rs carry '=').
          const source = args.find(
            (a) => a.endsWith('.rs') && !a.includes('=') && files[a],
          );
          if (source) {
            const dir = source.includes('/')
              ? source.slice(0, source.lastIndexOf('/'))
              : '';
            for (const [path, data] of Object.entries(files)) {
              if (path.endsWith('.rs') && (!dir || path.startsWith(`${dir}/`))) {
                keyFiles.set(path, data);
              }
            }
          }
          for (let i = 0; i < args.length; i++) {
            const a = args[i];
            const externValue = a === '--extern' ? args[++i]
              : a.startsWith('--extern=') ? a.slice('--extern='.length)
              : undefined;
            if (externValue) {
              const path = externValue.slice(externValue.indexOf('=') + 1);
              if (files[path]) keyFiles.set(path, files[path]);
              continue;
            }
            const libValue = a === '-L' ? args[++i]
              : a.startsWith('-L') && a.length > 2 ? a.slice(2)
              : undefined;
            if (libValue) {
              // [kind=]dir; transitive deps resolve from -L dirs, so
              // every rlib there is part of the key, not just the
              // named --extern ones.
              const kind = /^(?:dependency|crate|native|all)=/.exec(libValue);
              const dir = (kind ? libValue.slice(kind[0].length) : libValue).replace(/\/$/, '');
              for (const [path, data] of Object.entries(files)) {
                if (path.endsWith('.rlib') && path.startsWith(`${dir}/`)) {
                  keyFiles.set(path, data);
                }
              }
            }
          }
          cacheKey = await rlibCacheKey({
            rustcVersion: RUSTC_VERSION,
            args: normalized,
            files: [...keyFiles],
          });
          const hit = await getCachedRlib(cacheKey);
          if (hit) {
            report(`[rustc] rlib cache hit ${outPath}\n`, capture);
            result = { exitCode: 0, files: { [outPath]: hit } };
          } else {
            report(`[rustc] rlib cache miss ${outPath}\n`, capture);
          }
        } catch (error) {
          if ((error as Error)?.name === 'AbortError') throw error;
          cacheKey = null; // cache unavailable: compile uncached
        }
      }
      if (!result) {
        // Heartbeat: a full stdlib crate compiles for minutes in
        // the browser; name the wait instead of going silent.
        const started = Date.now();
        const heartbeat = setInterval(() => {
          report(
            `[rustc] still compiling (${Math.round((Date.now() - started) / 1000)}s)…\n`,
            capture,
          );
        }, 60000);
        try {
          result = await runRustc(rustcArgs, files, {
            base: import.meta.env.BASE_URL,
            onLog,
            onProgress: onProgress ?? (() => {}),
            signal,
          });
        } finally {
          clearInterval(heartbeat);
        }
        if (result.error) report(`[rustc] trap: ${result.error}\n`, capture);
        if (cacheKey && outPath && result.exitCode === 0 && result.files[outPath]) {
          const { putCachedRlib } = await import('./rlibCache');
          const stored = await putCachedRlib(cacheKey, result.files[outPath], {
            out: outPath,
            rustcVersion: RUSTC_VERSION,
          });
          report(
            stored
              ? `[rustc] rlib cache stored ${outPath} (${result.files[outPath].byteLength} bytes)\n`
              : `[rustc] rlib cache store skipped ${outPath}\n`,
            capture,
          );
        }
      }
    } else if (command === 'z3') {
      const { runZ3Command } = await import('./z3Command');
      result = await runZ3Command(argv, files, {
        base: import.meta.env.BASE_URL,
        onLog,
        onProgress: onProgress ?? (() => {}),
        signal,
        resolveArg: (arg) => resolveToolArg(arg, files),
        report: (text) => report(text, capture),
      });
    } else if (command === 'verilator') {
      const args = rewriteToolArgs(command, argv, files);
      seedOutputDirs(args);
      result = await runVerilatorToolTask(
        'verilate',
        { args, files, toolchainBase: base, onLog },
        signal,
      );
    } else {
      const args = rewriteToolArgs(command, argv, files);
      seedOutputDirs(args);
      result = await runVerilatorToolTask(
        command === 'riscv-clang' ? 'riscvClang' : 'clang',
        {
          args: [command === 'riscv-clang' ? 'clang' : command, ...args],
          files,
          toolchainBase: base,
          onLog,
          onProgress,
        },
        signal,
      );
    }
    if (toolId) setToolState(toolId, { status: 'ready' });
    if (signal?.aborted || active.cancelled) return 130;

    const outputs = Object.entries(result.files).filter(
      ([path, data]) => !path.endsWith('/.what-keep') &&
        !path.startsWith(VERILATOR_SEED_PREFIX) &&
        !path.startsWith(RATCHET_SEED_PREFIX) &&
        // ratchet-frontend's WASI parse cache lives in the preopen
        // (std::env::temp_dir panics on wasip1; patch-frontend.py);
        // it is scratch, never project content.
        !path.startsWith('.ratchet-frontend-cache/') &&
        (!files[path] || files[path].byteLength !== data.byteLength ||
          files[path].some((byte, i) => byte !== data[i])),
    );
    const unsafeOutput = outputs.find(([path]) => !isSafeYosysOutputPath(path));
    if (unsafeOutput) return fail(`refusing unsafe output path: ${unsafeOutput[0]}`);
    for (const [path, data] of outputs) {
      if (project) await store.writeProjectBytes(project.name, path, data);
      else await writeShellToolFile(root, path, data, label);
    }
    if (outputs.length) {
      report(
        `[${label}] wrote ${outputs.length} project file${outputs.length === 1 ? '' : 's'}: ` +
          `${outputs.map(([path]) => path).join(', ')}\n`,
        capture,
      );
    }
    if (project) {
      await projectService.refreshCleanFilesFromDisk();
      await projectService.refreshTree();
    }
    await refreshPathCache();
    return result.exitCode >= 0 && result.exitCode <= 255 ? result.exitCode : 1;
  } catch (error) {
    if ((error as Error)?.name === 'AbortError' || active.cancelled || signal?.aborted) {
      if (toolId && toolStates.get(toolId)!.status === 'downloading') {
        setToolState(toolId, { status: 'idle', loaded: 0, total: 0 });
      }
      return 130;
    }
    if (toolId) setToolState(toolId, { status: 'error' });
    return fail((error as Error)?.message || String(error));
  }
}

const TOOLCHAIN_COMMAND_RE = /^(verilator|clang\+\+|clang|riscv-clang|wasirun|what-kdb|rustc|ratchet-expand|ratchet-frontend|ratchet-run|z3)(?:\s+(.*))?$/;

async function runMakeCommand(
  line: string,
  active: ActiveRun,
  capture?: (text: string) => void,
  signal?: AbortSignal,
): Promise<number> {
  const args = line.trim().replace(/^make\s*/, '');
  const planCode = await runWorkerLine(`__make_plan${args ? ` ${args}` : ''}`, active, capture, signal);
  if (planCode !== 0) return planCode;
  const project = projectService.getCurrent();
  if (!project) return runWorkerLine(line, active, capture, signal);
  const planText = await store.readProjectFile(project.name, '.make-plan');
  await store.deleteProjectFile(project.name, '.make-plan').catch(() => undefined);
  if (!planText) return 0;
  for (const raw of planText.split('\n')) {
    if (!raw) continue;
    const separator = raw.indexOf('\t');
    const flags = separator < 0 ? '-' : raw.slice(0, separator);
    const command = separator < 0 ? raw : raw.slice(separator + 1);
    if (!command) continue;
    if (active.cancelled || signal?.aborted) return 130;
    if (!flags.includes('s')) report(`${command}\n`, capture);
    const asyncSynthesis = command.match(/^__what_yosys_synth_gates(?:\s+(.*))?$/);
    const yosysCommand = command.trim().match(/^yosys(?:\s+(.*))?$/);
    const toolchainCommand = command.trim().match(TOOLCHAIN_COMMAND_RE);
    const nestedMake = isMakeCommand(command);
    let code: number;
    if (asyncSynthesis) {
      code = await runYosysSynthesis(shellWords(asyncSynthesis[1] ?? ''), active, capture, signal);
    } else if (yosysCommand) {
      code = await runYosysCommand(shellWords(yosysCommand[1] ?? ''), active, capture, signal);
    } else if (toolchainCommand) {
      code = await runToolchainCommand(
        toolchainCommand[1] as ToolchainCommand,
        shellWords(toolchainCommand[2] ?? ''),
        active, capture, signal,
      );
    } else if (nestedMake) {
      code = await runMakeCommand(command, active, capture, signal);
    } else {
      code = await runWorkerLine(command, active, capture, signal);
    }
    if (code !== 0 && !flags.includes('i')) return code;
  }
  return 0;
}

export async function runLine(
  line: string,
  capture?: (text: string) => void,
  signal?: AbortSignal,
  options?: { adoptKdbArtifacts?: boolean; showInShell?: boolean },
): Promise<number> {
  if (running) return -1;
  checkProjectSwitch();
  if (line.trim() && options?.showInShell !== false) {
    history.push(line);
    if (history.length > 200) history.shift();
  }
  const active: ActiveRun = { cancelled: false };
  running = active;
  const previousSuppressShellOutput = suppressShellOutput;
  suppressShellOutput = options?.showInShell === false;
  suppressKdbAdoption = options?.adoptKdbArtifacts === false;
  notify();
  const onAbort = () => {
    active.cancelled = true;
    active.cancelCurrent?.();
    notify();
  };
  signal?.addEventListener('abort', onAbort, { once: true });
  if (signal?.aborted) onAbort();
  try {
    if (active.cancelled) return 130;
    if (projectService.getCurrent() && isMakeCommand(line)) {
      return await runMakeCommand(line, active, capture, signal);
    }
    const yosysCommand = line.trim().match(/^yosys(?:\s+(.*))?$/);
    if (yosysCommand) {
      return await runYosysCommand(shellWords(yosysCommand[1] ?? ''), active, capture, signal);
    }
    const toolchainCommand = line.trim().match(TOOLCHAIN_COMMAND_RE);
    if (toolchainCommand) {
      return await runToolchainCommand(
        toolchainCommand[1] as ToolchainCommand,
        shellWords(toolchainCommand[2] ?? ''),
        active, capture, signal,
      );
    }
    const asyncSynthesis = line.trim().match(/^__what_yosys_synth_gates(?:\s+(.*))?$/);
    if (asyncSynthesis && projectService.getCurrent()) {
      return await runYosysSynthesis(shellWords(asyncSynthesis[1] ?? ''), active, capture, signal);
    }
    return await runWorkerLine(line, active, capture, signal);
  } finally {
    signal?.removeEventListener('abort', onAbort);
    suppressKdbAdoption = false;
    suppressShellOutput = previousSuppressShellOutput;
    if (running === active) running = null;
    notify();
  }
}

export function interrupt() {
  if (!running) return;
  running.cancelled = true;
  running.cancelCurrent?.();
  running.worker?.terminate();
  emitText('^C\n');
  notify();
}

// ------------------------------------------------------------------
// Button delegation: when the project carries a Makefile, the
// Compile/Simulate buttons run it through the shell instead of the
// built-in pipeline. Compile uses the `compile` target when there
// is one, else the default goal; Simulate needs a `sim` or
// `simulate` target. Artifacts the recipes produce are adopted by
// the usual signature watch, so registration needs no extra wiring.
// ------------------------------------------------------------------

function makeGoalForButton(makefile: string, kind: 'compile' | 'simulate' | 'debug'): string | null {
  const targets = new Set<string>();
  let defaultGoal: string | null = null;
  for (const raw of makefile.split('\n')) {
    if (raw.startsWith('\t')) continue;
    const m = raw.match(/^([A-Za-z0-9_.][A-Za-z0-9_./-]*)\s*:(?![=])\s*(.*)$/);
    if (!m) continue;
    targets.add(m[1]);
    if (!defaultGoal && !m[1].startsWith('.')) defaultGoal = m[1];
  }
  if (kind === 'compile') return targets.has('compile') ? 'compile' : defaultGoal;
  // Phase 4 convention: `make debug` -> build/sim-debug.wasm.
  if (kind === 'debug') return targets.has('debug') ? 'debug' : null;
  if (targets.has('sim')) return 'sim';
  if (targets.has('simulate')) return 'simulate';
  return null;
}

async function readCurrentMakefile(): Promise<string | null> {
  const cur = projectService.getCurrent();
  if (!cur) return null;
  for (const path of ['Makefile', 'makefile']) {
    const open = cur.explorerFiles.find((f) => f.path === path);
    // An explorer entry with empty content must not mask the
    // on-disk Makefile: '' would parse to no targets and make
    // delegation would decline, falling through to Icarus.
    const content = open?.content
      ? open.content
      : await store.readProjectFile(cur.name, path);
    if (content !== null) return content;
  }
  return null;
}

/** True only when the project Makefile has a target used by the Simulate button. */
export async function hasMakeSimulationTarget(): Promise<boolean> {
  const makefile = await readCurrentMakefile();
  return makefile !== null && makeGoalForButton(makefile, 'simulate') !== null;
}

async function runMakeForButton(
  kind: 'compile' | 'simulate' | 'debug',
  onLine?: (l: { stream: 'stdout' | 'stderr'; text: string }) => void,
  signal?: AbortSignal,
): Promise<{ handled: boolean; ok: boolean; cancelled?: boolean; lines: Array<{ stream: 'stdout' | 'stderr'; text: string }> }> {
  const cur = projectService.getCurrent();
  if (!cur) return { handled: false, ok: false, lines: [] };
  const makefile = await readCurrentMakefile();
  if (makefile === null) return { handled: false, ok: false, lines: [] };
  const goal = makeGoalForButton(makefile, kind);
  if (!goal) {
    return {
      handled: true, ok: false,
      lines: [{ stream: 'stderr', text: `Makefile has no ${kind === 'compile' ? 'compile/default' : kind === 'debug' ? 'debug' : 'sim/simulate'} target` }],
    };
  }
  // Wait for any interactive shell command to finish first.
  for (let i = 0; i < 120 && running && !signal?.aborted; i++) {
    await new Promise((r) => setTimeout(r, 500));
  }
  if (signal?.aborted) return { handled: true, ok: false, cancelled: true, lines: [] };
  if (running) {
    return {
      handled: true, ok: false,
      lines: [{ stream: 'stderr', text: 'project shell is busy; finish its current command first' }],
    };
  }
  const chunks: string[] = [];
  const lines: Array<{ stream: 'stdout' | 'stderr'; text: string }> = [];
  let carry = '';
  const feed = (text: string) => {
    chunks.push(text);
    carry += text;
    let idx: number;
    while ((idx = carry.indexOf('\n')) >= 0) {
      const part = carry.slice(0, idx);
      carry = carry.slice(idx + 1);
      if (part) {
        const line = { stream: 'stdout' as const, text: part };
        lines.push(line);
        onLine?.(line);
      }
    }
  };
  const beforeArtifacts = await scanArtifacts(await rootHandle()).catch(
    () => new Map() as ArtifactScan,
  );
  const code = await runLine(`make ${goal}`, feed, signal, { showInShell: false });
  if (code === 0) {
    await refreshPathCache();
    await adoptChangedArtifacts(beforeArtifacts).catch(() => undefined);
  }
  if (carry) {
    const line = { stream: 'stdout' as const, text: carry };
    lines.push(line);
    onLine?.(line);
  }
  return { handled: true, ok: code === 0, cancelled: code === 130, lines };
}

projectService.setMakeRunner(runMakeForButton);

/** True only when the project Makefile has a `debug` target
 *  (phase 4 convention: `make debug` -> build/sim-debug.wasm). */
export async function hasMakeDebugTarget(): Promise<boolean> {
  const makefile = await readCurrentMakefile();
  return makefile !== null && makeGoalForButton(makefile, 'debug') !== null;
}

/**
 * Run `make debug` for a Debug-session start (phase 4), through the
 * same busy-wait + artifact-adoption path as the Compile/Simulate
 * buttons. handled=false only when there is no Makefile at all; a
 * Makefile without a debug target is handled=true, ok=false with
 * the named refusal in lines — never an Icarus fallthrough.
 */
export async function runMakeDebugTarget(
  onLine?: (l: { stream: 'stdout' | 'stderr'; text: string }) => void,
  signal?: AbortSignal,
): Promise<{ handled: boolean; ok: boolean; cancelled?: boolean; lines: Array<{ stream: 'stdout' | 'stderr'; text: string }> }> {
  return runMakeForButton('debug', onLine, signal);
}

// Background tool downloads: sequential and quiet; a failure is
// carried in the tool state and retried by the next command that
// needs the tool.
setTimeout(() => {
  void (async () => {
    for (const t of TOOLS) {
      if (t.lazy) continue; // first use downloads, silently (G7)
      try {
        await ensureTool(t.id);
      } catch {
        /* the state carries the error */
      }
    }
  })();
}, 1500);
