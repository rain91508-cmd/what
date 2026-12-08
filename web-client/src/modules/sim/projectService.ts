// ============================================
// Local Project Service
// ============================================
// Owns the currently open local project (phase2-spec §3.9/§3.10): its
// manifest, in-memory file contents with dirty flags, compile/simulate
// runs (via simService), build artifacts, staleness, and run logs.
// Framework effects (loading the KDB, opening the waveform) are emitted
// as events; App subscribes and performs them, so this module stays free
// of KDB/wave manager dependencies.

import * as store from './projectStore';
import { runBuild, runSimulation, SimStageError } from './simService';
import type { ProjectManifest } from './projectStore';

export interface LogLine {
  stream: 'stdout' | 'stderr';
  text: string;
}

export interface ProjectFileState {
  name: string;
  content: string;
  savedContent: string;
}

export interface LastBuild {
  toolVersion: string;
  manifestHash: string;
  fileHashes: Record<string, string>;
}

export interface OpenProject {
  name: string;
  manifest: ProjectManifest;
  readOnly: boolean;
  files: ProjectFileState[];
  compileLog: LogLine[];
  simulateLog: LogLine[];
  building: boolean;
  simulating: boolean;
  /** nonce increments on every finished run; App raises tabs off it. */
  lastOutcome: { kind: 'compile' | 'simulate'; ok: boolean; nonce: number } | null;
  /** KDB fileId -> src file name, set by App after KDB registration. */
  kdbFileMap: Map<number, string> | null;
}

export const TOOL_VERSION = 'icarus-what-1';

type Listener = () => void;
type ProjectEvent =
  | { type: 'kdbReady'; kdb: Uint8Array }
  | { type: 'waveReady'; fst: Uint8Array; fstName: string }
  | { type: 'beforeRunSave' };

const listeners = new Set<Listener>();
const eventListeners = new Set<(e: ProjectEvent) => void>();

let current: OpenProject | null = null;
let version = 0;
let runNonce = 0;
let abort: AbortController | null = null;
/** Shell registers its make runner here; compile()/simulate()
 * delegate to it when the project carries a Makefile. */
let makeRunner: ((
  kind: 'compile' | 'simulate',
) => Promise<{
  handled: boolean;
  ok: boolean;
  lines: Array<{ stream: 'stdout' | 'stderr'; text: string }>;
}>) | null = null;
export function setMakeRunner(
  fn: typeof makeRunner,
): void {
  makeRunner = fn;
}

/** App registers its §3.10 state capture here; called before exit/runs. */
let stateCapture: (() => unknown | null) | null = null;

function notify() {
  version++;
  for (const l of listeners) l();
}
function emit(e: ProjectEvent) {
  for (const l of eventListeners) l(e);
}

export function subscribe(l: Listener): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}
export function onEvent(l: (e: ProjectEvent) => void): () => void {
  eventListeners.add(l);
  return () => eventListeners.delete(l);
}
export function getVersion(): number {
  return version;
}
export function getCurrent(): OpenProject | null {
  return current;
}
export function setStateCapture(fn: (() => unknown | null) | null) {
  stateCapture = fn;
}

// ---------- hashing / staleness ----------

function hashText(s: string): string {
  // cyrb53 — a staleness indicator, not a security hash.
  let h1 = 0xdeadbeef ^ s.length;
  let h2 = 0x41c6ce57 ^ s.length;
  for (let i = 0; i < s.length; i++) {
    const ch = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 2654435761);
    h2 = Math.imul(h2 ^ ch, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return (h2 >>> 0).toString(16) + (h1 >>> 0).toString(16);
}

function manifestHash(m: ProjectManifest): string {
  return hashText(
    JSON.stringify([m.top, m.generation, m.defines, m.includeDirs, m.files, m.includeFiles])
  );
}

async function readLastBuild(name: string): Promise<LastBuild | null> {
  const text = await store.readArtifactText(name, 'last-build.json');
  if (!text) return null;
  try {
    return JSON.parse(text) as LastBuild;
  } catch {
    return null;
  }
}

export async function isStale(): Promise<boolean> {
  if (!current) return false;
  const lb = await readLastBuild(current.name);
  if (!lb) return true;
  if (lb.toolVersion !== TOOL_VERSION) return true;
  if (lb.manifestHash !== manifestHash(current.manifest)) return true;
  for (const f of current.files) {
    if (lb.fileHashes[f.name] !== hashText(f.content)) return true;
  }
  return Object.keys(lb.fileHashes).length !== current.files.length;
}

// ---------- open / close ----------

export async function enterProject(name: string): Promise<OpenProject> {
  const manifest = await store.loadManifest(name);
  const files: ProjectFileState[] = [];
  for (const f of manifest.files) {
    const content = (await store.readProjectFile(name, store.srcRelPath(f))) ?? '';
    files.push({ name: f, content, savedContent: content });
  }
  const compileText = await store.readArtifactText(name, 'compile.log');
  const simText = await store.readArtifactText(name, 'simulate.log');
  const toLines = (t: string | null): LogLine[] =>
    t ? t.split('\n').filter((x) => x.length > 0).map((text) => ({ stream: 'stdout' as const, text })) : [];
  current = {
    name,
    manifest,
    readOnly: manifest.format > 1,
    files,
    compileLog: toLines(compileText),
    simulateLog: toLines(simText),
    building: false,
    simulating: false,
    lastOutcome: null,
    kdbFileMap: null,
  };
  notify();
  return current;
}

export async function persistState(): Promise<void> {
  if (!current || !stateCapture) return;
  const state = stateCapture();
  if (state !== null && state !== undefined) {
    await store.writeProjectState(current.name, state).catch(() => undefined);
  }
}

export async function exitProject(): Promise<void> {
  if (!current) return;
  await persistState();
  await persistLogs();
  current = null;
  notify();
}

async function persistLogs(): Promise<void> {
  if (!current) return;
  const fmt = (lines: LogLine[]) => lines.map((l) => l.text).join('\n');
  await store.writeArtifact(current.name, 'compile.log', fmt(current.compileLog)).catch(() => undefined);
  await store.writeArtifact(current.name, 'simulate.log', fmt(current.simulateLog)).catch(() => undefined);
}

// ---------- file operations ----------

function fileOf(name: string): ProjectFileState {
  const f = current?.files.find((x) => x.name === name);
  if (!f) throw new Error(`no such project file: ${name}`);
  return f;
}

export function updateFileContent(name: string, content: string) {
  const f = fileOf(name);
  if (f.content === content) return;
  f.content = content;
  notify();
}

export function isDirty(name: string): boolean {
  const f = fileOf(name);
  return f.content !== f.savedContent;
}

export function anyDirty(): boolean {
  return !!current && current.files.some((f) => f.content !== f.savedContent);
}

export async function saveFile(name: string): Promise<void> {
  if (!current) return;
  const f = fileOf(name);
  await store.writeProjectFile(current.name, store.srcRelPath(name), f.content);
  f.savedContent = f.content;
  notify();
}

export async function saveAllFiles(): Promise<void> {
  if (!current) return;
  for (const f of current.files) {
    if (f.content !== f.savedContent) await saveFile(f.name);
  }
}

// Re-read source files from OPFS after an external writer (the shell)
// changed them. Files with unsaved editor edits are left alone.
export async function refreshCleanFilesFromDisk(): Promise<boolean> {
  if (!current) return false;
  let changed = false;
  for (const f of current.files) {
    if (f.content !== f.savedContent) continue;
    const text = await store.readProjectFile(current.name, store.srcRelPath(f.name));
    if (text !== null && text !== f.savedContent) {
      f.content = text;
      f.savedContent = text;
      changed = true;
    }
  }
  if (changed) notify();
  return changed;
}

export async function addFile(name: string, content = ''): Promise<void> {
  if (!current || current.readOnly) return;
  if (current.files.some((f) => f.name === name)) throw new Error(`file exists: ${name}`);
  await store.writeProjectFile(current.name, store.srcRelPath(name), content);
  current.files.push({ name, content, savedContent: content });
  current.manifest.files.push(name);
  await store.saveManifest(current.name, current.manifest);
  notify();
}

export async function removeFile(name: string): Promise<void> {
  if (!current || current.readOnly) return;
  await store.deleteProjectFile(current.name, store.srcRelPath(name));
  current.files = current.files.filter((f) => f.name !== name);
  current.manifest.files = current.manifest.files.filter((f) => f !== name);
  await store.saveManifest(current.name, current.manifest);
  notify();
}

export async function renameFile(oldName: string, newName: string): Promise<void> {
  if (!current || current.readOnly) return;
  const f = fileOf(oldName);
  await store.writeProjectFile(current.name, store.srcRelPath(newName), f.content);
  await store.deleteProjectFile(current.name, store.srcRelPath(oldName));
  f.name = newName;
  f.savedContent = f.content;
  current.manifest.files = current.manifest.files.map((x) => (x === oldName ? newName : x));
  await store.saveManifest(current.name, current.manifest);
  notify();
}

export async function moveFile(name: string, delta: -1 | 1): Promise<void> {
  if (!current || current.readOnly) return;
  const arr = current.manifest.files;
  const i = arr.indexOf(name);
  const j = i + delta;
  if (i < 0 || j < 0 || j >= arr.length) return;
  [arr[i], arr[j]] = [arr[j], arr[i]];
  current.files.sort((a, b) => arr.indexOf(a.name) - arr.indexOf(b.name));
  await store.saveManifest(current.name, current.manifest);
  notify();
}

export async function updateSettings(patch: Partial<{
  top: string;
  generation: string;
  defines: string[];
  includeDirs: string[];
}>): Promise<void> {
  if (!current || current.readOnly) return;
  Object.assign(current.manifest, patch);
  await store.saveManifest(current.name, current.manifest);
  notify();
}

// ---------- compile / simulate ----------

export function hasDumpfile(): boolean {
  if (!current) return false;
  return current.files.some((f) => /\$dumpfile\s*\(/.test(f.content));
}

async function checkQuota(): Promise<void> {
  const { usage, quota } = await store.storageEstimate();
  if (!quota) return;
  const projBytes = current
    ? current.files.reduce((s, f) => s + f.content.length, 0)
    : 0;
  const free = quota - usage;
  const need = Math.max(10 * 1024 * 1024, 3 * projBytes);
  if (free < need) {
    throw new Error(
      `not enough browser storage for a build (free ${(free / 1048576).toFixed(1)} MB, need ${(need / 1048576).toFixed(1)} MB)`
    );
  }
}

export interface RunResult {
  ok: boolean;
  error?: string;
}

export async function compile(): Promise<RunResult> {
  if (!current || current.building) return { ok: false, error: 'busy' };
  const proj = current;
  proj.building = true;
  proj.compileLog = [{ stream: 'stdout', text: `— compile ${proj.name} —` }];
  notify();
  abort = new AbortController();
  try {
    await persistState();
    await saveAllFiles();
    await checkQuota();
    if (makeRunner) {
      const viaMake = await makeRunner('compile').catch(() => null);
      if (viaMake?.handled) {
        for (const l of viaMake.lines) proj.compileLog.push(l);
        proj.compileLog.push({
          stream: viaMake.ok ? 'stdout' : 'stderr',
          text: viaMake.ok ? '— compile ok (make) —' : '— compile failed (make) —',
        });
        proj.lastOutcome = { kind: 'compile', ok: viaMake.ok, nonce: ++runNonce };
        await persistLogs();
        notify();
        return { ok: viaMake.ok, error: viaMake.ok ? undefined : 'make failed' };
      }
    }
    const includeFiles: Array<{ dir: string; file: { name: string; content: Uint8Array } }> = [];
    for (const inc of proj.manifest.includeFiles) {
      const text = await store.readProjectFile(proj.name, store.includeRelPath(inc.dir, inc.name));
      if (text !== null) {
        includeFiles.push({
          dir: inc.dir,
          file: { name: inc.name, content: new TextEncoder().encode(text) },
        });
      }
    }
    const result = await runBuild(
      proj.files.map((f) => ({ name: f.name, content: new TextEncoder().encode(f.content) })),
      includeFiles,
      {
        top: proj.manifest.top,
        generation: proj.manifest.generation,
        defines: proj.manifest.defines,
        includeDirs: proj.manifest.includeDirs,
      },
      (stream, text) => {
        proj.compileLog.push({ stream, text });
        notify();
      },
      abort.signal
    );
    await store.writeArtifact(proj.name, 'design.kdb', result.kdb);
    await store.writeArtifact(proj.name, 'sim.vvp', result.vvp);
    const lb: LastBuild = {
      toolVersion: TOOL_VERSION,
      manifestHash: manifestHash(proj.manifest),
      fileHashes: Object.fromEntries(proj.files.map((f) => [f.name, hashText(f.content)])),
    };
    await store.writeArtifact(proj.name, 'last-build.json', JSON.stringify(lb, null, 2));
    proj.compileLog.push({ stream: 'stdout', text: '— compile ok —' });
    proj.lastOutcome = { kind: 'compile', ok: true, nonce: ++runNonce };
    await persistLogs();
    notify();
    emit({ type: 'kdbReady', kdb: result.kdb });
    return { ok: true };
  } catch (e: any) {
    if (e?.name === 'AbortError') {
      proj.compileLog.push({ stream: 'stderr', text: '— compile stopped —' });
      proj.lastOutcome = { kind: 'compile', ok: false, nonce: ++runNonce };
      await persistLogs();
      notify();
      return { ok: false, error: 'stopped' };
    }
    const lines = e instanceof SimStageError ? e.lines : null;
    if (lines) {
      for (const t of lines.stdout) proj.compileLog.push({ stream: 'stdout', text: t });
      for (const t of lines.stderr) proj.compileLog.push({ stream: 'stderr', text: t });
    }
    proj.compileLog.push({ stream: 'stderr', text: `— compile failed: ${e?.message ?? e} —` });
    proj.lastOutcome = { kind: 'compile', ok: false, nonce: ++runNonce };
    await persistLogs();
    notify();
    return { ok: false, error: String(e?.message ?? e) };
  } finally {
    proj.building = false;
    abort = null;
    notify();
  }
}

export async function simulate(): Promise<RunResult> {
  if (!current || current.simulating || current.building) return { ok: false, error: 'busy' };
  const proj = current;
  if (makeRunner) {
    // The recipes read the files from disk, so unsaved editor
    // changes must be flushed before delegating.
    await persistState();
    await saveAllFiles();
    const viaMake = await makeRunner('simulate').catch(() => null);
    if (viaMake?.handled) {
      proj.simulating = true;
      proj.simulateLog = [{ stream: 'stdout', text: `— simulate ${proj.name} (make) —` }];
      notify();
      try {
        for (const l of viaMake.lines) proj.simulateLog.push(l);
        proj.simulateLog.push({
          stream: viaMake.ok ? 'stdout' : 'stderr',
          text: viaMake.ok ? '— simulate ok (make) —' : '— simulate failed (make) —',
        });
        proj.lastOutcome = { kind: 'simulate', ok: viaMake.ok, nonce: ++runNonce };
        await persistLogs();
        notify();
        return { ok: viaMake.ok, error: viaMake.ok ? undefined : 'make failed' };
      } finally {
        proj.simulating = false;
        notify();
      }
    }
  }
  if (await isStale()) {
    const r = await compile();
    if (!r.ok) return r;
  }
  proj.simulating = true;
  proj.simulateLog = [{ stream: 'stdout', text: `— simulate ${proj.name} —` }];
  notify();
  abort = new AbortController();
  try {
    await persistState();
    const vvp = await store.readArtifact(proj.name, 'sim.vvp');
    if (!vvp) throw new Error('no sim image — compile first');
    const result = await runSimulation(
      vvp,
      (stream, text) => {
        proj.simulateLog.push({ stream, text });
        notify();
      },
      abort.signal
    );
    await store.writeArtifact(proj.name, 'dump.fst', result.fst);
    proj.simulateLog.push({ stream: 'stdout', text: '— simulate ok —' });
    proj.lastOutcome = { kind: 'simulate', ok: true, nonce: ++runNonce };
    await persistLogs();
    notify();
    emit({ type: 'waveReady', fst: result.fst, fstName: result.fstName });
    return { ok: true };
  } catch (e: any) {
    if (e?.name === 'AbortError') {
      proj.simulateLog.push({ stream: 'stderr', text: '— simulate stopped —' });
      proj.lastOutcome = { kind: 'simulate', ok: false, nonce: ++runNonce };
      await persistLogs();
      notify();
      return { ok: false, error: 'stopped' };
    }
    const lines = e instanceof SimStageError ? e.lines : null;
    if (lines) {
      for (const t of lines.stdout) proj.simulateLog.push({ stream: 'stdout', text: t });
      for (const t of lines.stderr) proj.simulateLog.push({ stream: 'stderr', text: t });
    }
    proj.simulateLog.push({ stream: 'stderr', text: `— simulate failed: ${e?.message ?? e} —` });
    proj.lastOutcome = { kind: 'simulate', ok: false, nonce: ++runNonce };
    await persistLogs();
    notify();
    return { ok: false, error: String(e?.message ?? e) };
  } finally {
    proj.simulating = false;
    abort = null;
    notify();
  }
}

// A build produced in the shell (the iverilog/vvp builtins) landed
// artifacts in the project folder: adopt them like a button build.
// The KDB becomes the canonical build artifact, last-build is
// refreshed when the sim image is also there (so Simulate does not
// rebuild over the shell's outputs), and the framework events are
// the same ones compile()/simulate() emit.
export async function noteShellArtifacts(input: {
  kdb?: Uint8Array;
  simVvpPresent: boolean;
  fst?: { name: string; bytes: Uint8Array };
}): Promise<void> {
  if (!current) return;
  if (input.kdb) {
    await store.writeArtifact(current.name, 'design.kdb', input.kdb);
    if (input.simVvpPresent) {
      const lb: LastBuild = {
        toolVersion: TOOL_VERSION,
        manifestHash: manifestHash(current.manifest),
        fileHashes: Object.fromEntries(
          current.files.map((f) => [f.name, hashText(f.content)]),
        ),
      };
      await store.writeArtifact(current.name, 'last-build.json', JSON.stringify(lb, null, 2));
    }
    emit({ type: 'kdbReady', kdb: input.kdb });
  }
  if (input.fst) {
    await store.writeArtifact(current.name, input.fst.name, input.fst.bytes);
    emit({ type: 'waveReady', fst: input.fst.bytes, fstName: input.fst.name });
  }
}

export function stopCurrent() {
  abort?.abort();
}

export function setKdbFileMap(map: Map<number, string> | null) {
  if (!current) return;
  current.kdbFileMap = map;
  notify();
}
