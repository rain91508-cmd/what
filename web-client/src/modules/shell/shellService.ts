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
  'iverilog', 'vvp', 'make',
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
  const handle = await rootHandle();
  const worker = new Worker(
    new URL('../../workers/shellWorker.ts', import.meta.url),
    { type: 'module' },
  );
  running = { worker };
  notify();
  let stateResolve: () => void = () => {};
  const statePromise = new Promise<void>((r) => { stateResolve = r; });
  let flushResolve: (ok: boolean) => void = () => {};
  const flushPromise = new Promise<boolean>((r) => { flushResolve = r; });
  worker.addEventListener('message', (e: MessageEvent) => {
    const d = e.data as {
      type?: string; cwd?: string; env?: Record<string, string>; ok?: boolean; error?: string;
    } | null;
    if (d?.type === 'shell-state') {
      cwd = d.cwd || '/';
      env = { ...(d.env || {}) };
      stateResolve();
    } else if (d?.type === 'shell-flushed') {
      flushResolve(!!d.ok);
    } else if (d?.type === 'shell-fs-error') {
      emitText(`\n[shell] filesystem error: ${d.error}\n`);
    }
  });
  worker.postMessage({ type: 'shell-dir', handle });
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
    const flushed = await Promise.race([flushPromise, delay(10000).then(() => false)]);
    if (!flushed) emitText('\n[shell] warning: filesystem flush did not confirm\n');
    // Files the shell changed are now on OPFS; pull them into the
    // project model (files being edited in the UI are left alone).
    void projectService.refreshCleanFilesFromDisk();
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
  const code = await runLine(`make ${goal}`, (text) => { chunks.push(text); });
  const lines: Array<{ stream: 'stdout' | 'stderr'; text: string }> = [];
  for (const part of chunks.join('').split('\n')) {
    if (part) lines.push({ stream: 'stdout', text: part });
  }
  return { handled: true, ok: code === 0, lines };
}

projectService.setMakeRunner(runMakeForButton);
