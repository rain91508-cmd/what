// Page-side shell service: a line-at-a-time REPL over wasi-sh's
// batch run(). Each line runs in a fresh worker (a wasi-sh worker
// hosts exactly one guest); the service owns the state that must
// survive across lines — cwd, environment, history, scrollback —
// and the durability contract: after every run the worker flushes
// its OPFS store and only then is terminated.
import { run } from 'wasi-sh';
import * as projectService from '../sim/projectService';
import * as store from '../sim/projectStore';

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
  'iverilog', 'vvp', 'make', 'tcc', 'tcc32', 'tcc64', 'elf2hex', 'js',
].filter((v, i, a) => a.indexOf(v) === i);

type Listener = () => void;
const listeners = new Set<Listener>();
const outputListeners = new Set<(text: string) => void>();

let cwd = '/';
let env: Record<string, string> = {};
let scrollback = '';
let history: string[] = [];
let running: { worker: Worker } | null = null;
let projectKey: string | null | undefined = undefined;
// Relative paths in the current root (files and dirs), for completion.
let pathCache: string[] = [];

function notify() {
  for (const l of listeners) l();
}

function emitText(text: string) {
  if (!text) return;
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

// Signatures of the project's *.kdb / *.fst files as last seen; the
// first walk after a project opens only sets the baseline, so a
// shell build is detected by the change it makes, not by artifacts
// that were already there.
let artifactBaseline: Map<string, ArtifactSig> | null = null;

async function refreshPathCache(): Promise<void> {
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
    await noteArtifacts(artifacts);
  } catch {
    pathCache = [];
  }
}

// Artifacts a shell tool run produced or replaced are adopted by
// the project: projectService re-registers the KDB / wave through
// the same events the Compile/Simulate buttons use.
async function noteArtifacts(
  found: Map<string, { sig: ArtifactSig; handle: FileSystemFileHandle }>,
): Promise<void> {
  if (!projectService.getCurrent()) {
    artifactBaseline = null;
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
  artifactBaseline = new Map([...found].map(([k, v]) => [k, v.sig]));
  if (!changedKdb.length && !changedFst.length) return;
  const read = async (rel: string) =>
    new Uint8Array(await (await found.get(rel)!.handle.getFile()).arrayBuffer());
  let kdb: Uint8Array | undefined;
  if (changedKdb.length) {
    const rel = changedKdb.includes('build/design.kdb')
      ? 'build/design.kdb'
      : changedKdb[changedKdb.length - 1];
    kdb = await read(rel);
  }
  let fst: { name: string; bytes: Uint8Array } | undefined;
  if (changedFst.length) {
    const rel = changedFst.sort(
      (a, b) => found.get(b)!.sig.mtime - found.get(a)!.sig.mtime,
    )[0];
    fst = { name: rel.split('/').pop()!, bytes: await read(rel) };
  }
  await projectService.noteShellArtifacts({
    kdb,
    simVvpPresent: pathCache.includes('build/sim.vvp'),
    fst,
  });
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
    emitText(`\n--- shell root: ${key ? `project "${key}"` : 'scratch folder'} ---\n`);
    void refreshPathCache();
    notify();
  }
}

projectService.subscribe(checkProjectSwitch);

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

let captureSink: ((text: string) => void) | null = null;

export async function runLine(
  line: string,
  capture?: (text: string) => void,
): Promise<number> {
  if (running) return -1;
  checkProjectSwitch();
  if (line.trim()) {
    history.push(line);
    if (history.length > 200) history.shift();
  }
  // Block until the tools this line needs have downloaded (they
  // fetch in the background from app start; this only waits when
  // the user outruns the downloads).
  const needed = await toolsNeededFor(line);
  const pending = [...needed].filter((id) => toolStates.get(id)!.status !== 'ready');
  if (pending.length) {
    emitText(
      `[shell] waiting for tool download: ${pending.map((id) => toolStates.get(id)!.label).join(', ')}…\n`,
    );
  }
  await Promise.all([...needed].map((id) => ensureTool(id)));
  const handle = await rootHandle();
  const worker = new Worker(
    new URL('../../workers/shellWorker.ts', import.meta.url),
    { type: 'module' },
  );
  running = { worker };
  notify();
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
      emitText(`\n[shell] filesystem error: ${d.error}\n`);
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
  captureSink = capture ?? null;
  try {
    const res = await run({
      worker,
      command: wrapped,
      env,
      wasm: BUSYBOX_URL,
      onOutput: (bytes: Uint8Array) => {
        const text = dec.decode(bytes, { stream: true });
        emitText(text);
        captureSink?.(text);
      },
    });
    // If the line itself called exit, __sync never ran; don't hang.
    await Promise.race([statePromise, delay(500)]);
    worker.postMessage({ type: 'shell-flush' });
    // 30 s, not 10: a line that renames a directory decomposes
    // into dozens of backing ops (see renameViaPrimitives in the
    // worker), and the queue drains them serially — on a loaded
    // machine that legitimately takes longer than 10 s, and a
    // false 'did not confirm' warning trains users to ignore
    // the real one. The data lands either way; this wait is
    // what makes 'confirmed' mean confirmed.
    const flushed = await Promise.race([
      flushPromise,
      delay(30000).then(() => ({ ok: false, error: 'timed out' })),
    ]);
    if (!flushed.ok) {
      emitText(`\n[shell] warning: filesystem flush did not confirm${flushed.error ? `: ${flushed.error}` : ''}\n`);
    }
    // Files the shell changed are now on OPFS; pull them into the
    // project model (files being edited in the UI are left alone).
    void projectService.refreshCleanFilesFromDisk();
    void projectService.refreshTree();
    void refreshPathCache();
    return res.exitCode;
  } finally {
    captureSink = null;
    running = null;
    worker.terminate();
    notify();
  }
}

export function interrupt() {
  if (!running) return;
  running.worker.terminate();
  running = null;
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

async function runMakeForButton(
  kind: 'compile' | 'simulate',
  onLine?: (l: { stream: 'stdout' | 'stderr'; text: string }) => void,
): Promise<{ handled: boolean; ok: boolean; lines: Array<{ stream: 'stdout' | 'stderr'; text: string }> }> {
  const cur = projectService.getCurrent();
  if (!cur) return { handled: false, ok: false, lines: [] };
  let makefile = await store.readProjectFile(cur.name, 'Makefile');
  if (makefile === null) makefile = await store.readProjectFile(cur.name, 'makefile');
  if (makefile === null) return { handled: false, ok: false, lines: [] };
  const targets = new Set<string>();
  let defaultGoal: string | null = null;
  for (const raw of makefile.split('\n')) {
    if (raw.startsWith('\t')) continue;
    const m = raw.match(/^([A-Za-z0-9_.][A-Za-z0-9_./-]*)\s*:(?![=])\s*(.*)$/);
    if (!m) continue;
    targets.add(m[1]);
    if (!defaultGoal && !m[1].startsWith('.')) defaultGoal = m[1];
  }
  let goal: string | null = null;
  if (kind === 'compile') goal = targets.has('compile') ? 'compile' : defaultGoal;
  else if (targets.has('sim')) goal = 'sim';
  else if (targets.has('simulate')) goal = 'simulate';
  if (!goal) return { handled: false, ok: false, lines: [] };
  // Wait for any interactive shell command to finish first.
  for (let i = 0; i < 120 && running; i++) {
    await new Promise((r) => setTimeout(r, 500));
  }
  if (running) return { handled: false, ok: false, lines: [] };
  emitText(`\n--- ${kind} via make: make ${goal} ---\n`);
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
  const code = await runLine(`make ${goal}`, feed);
  if (carry) {
    const line = { stream: 'stdout' as const, text: carry };
    lines.push(line);
    onLine?.(line);
  }
  return { handled: true, ok: code === 0, lines };
}

projectService.setMakeRunner(runMakeForButton);

// Background tool downloads: sequential and quiet; a failure is
// carried in the tool state and retried by the next command that
// needs the tool.
setTimeout(() => {
  void (async () => {
    for (const t of TOOLS) {
      try {
        await ensureTool(t.id);
      } catch {
        /* the state carries the error */
      }
    }
  })();
}, 1500);
