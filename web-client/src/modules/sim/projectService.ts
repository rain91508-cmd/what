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
import type { ProjectManifest, ProjectTreeEntry } from './projectStore';

export type { ProjectTreeEntry };

export interface LogLine {
  stream: 'stdout' | 'stderr';
  text: string;
}

export type ConsoleLogKind = 'compile' | 'simulate' | 'toolbar' | 'debug';

export interface ConsoleLogLine extends LogLine {
  kind: ConsoleLogKind;
  runId: number;
  sourceIndex?: number;
}

export interface ProjectFileState {
  name: string;
  content: string;
  savedContent: string;
}

/** An open non-manifest text file, keyed by project-relative path. */
export interface ExplorerFileState {
  path: string;
  content: string;
  savedContent: string;
  readOnly: boolean;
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
  consoleLog: ConsoleLogLine[];
  building: boolean;
  simulating: boolean;
  /** nonce increments on every finished run; App raises Console off it. */
  lastOutcome: { kind: 'compile' | 'simulate'; ok: boolean; nonce: number; runId: number } | null;
  /** KDB fileId -> src file name, set by App after KDB registration. */
  kdbFileMap: Map<number, string> | null;
  /** The project folder as it actually is (explorer grill, 2026-12-08):
   * the Files panel renders this tree; the manifest stays the
   * compile truth. */
  tree: ProjectTreeEntry[];
  /** Open text files that are not manifest members, by path. */
  explorerFiles: ExplorerFileState[];
}

export const TOOL_VERSION = 'icarus-what-1';

type Listener = () => void;
type ProjectEvent =
  | { type: 'kdbReady'; kdb: Uint8Array }
  | { type: 'kdbCleared' }
  | { type: 'waveReady'; fst: Uint8Array; fstName: string }
  | { type: 'beforeRunSave' };

const listeners = new Set<Listener>();
const eventListeners = new Set<(e: ProjectEvent) => void>();

let current: OpenProject | null = null;
interface ProjectLogSync {
  source: LogLine[];
  lines: LogLine[];
  runId: number;
}
let projectLogSync: {
  project: OpenProject | null;
  compile: ProjectLogSync | null;
  simulate: ProjectLogSync | null;
} = { project: null, compile: null, simulate: null };
let treeSig = '';
let version = 0;
let runNonce = 0;
let abort: AbortController | null = null;
let consoleRunNonce = 0;
/** Shell registers its make runner here; compile()/simulate()
 * delegate to it when the project carries a Makefile. */
let makeRunner: ((
  kind: 'compile' | 'simulate',
  onLine?: (l: { stream: 'stdout' | 'stderr'; text: string }) => void,
  signal?: AbortSignal,
) => Promise<{
  handled: boolean;
  ok: boolean;
  cancelled?: boolean;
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
  syncProjectLogsToConsole();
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
    JSON.stringify([m.top, m.generation, m.backend, m.verilator, m.defines, m.includeDirs, m.files, m.includeFiles])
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

export const VERILATOR_TOOL_VERSION = 'verilator-what-1';

function expectedToolVersion(proj: OpenProject): string {
  return proj.manifest.backend === 'verilator' &&
    !proj.tree.some((e) => e.path === 'Makefile' || e.path === 'makefile')
    ? VERILATOR_TOOL_VERSION
    : TOOL_VERSION;
}

export async function isStale(): Promise<boolean> {
  if (!current) return false;
  const lb = await readLastBuild(current.name);
  if (!lb) return true;
  if (lb.toolVersion !== expectedToolVersion(current)) return true;
  if (lb.manifestHash !== manifestHash(current.manifest)) return true;
  for (const f of current.files) {
    if (lb.fileHashes[f.name] !== hashText(f.content)) return true;
  }
  // Include files are compile inputs too (Verilator consumes them
  // directly; Icarus via `include), so their contents hash as well.
  for (const inc of current.manifest.includeFiles) {
    const text = await store.readProjectFile(
      current.name, store.includeRelPath(inc.dir, inc.name));
    if (lb.fileHashes[`include/${inc.dir}/${inc.name}`] !== hashText(text ?? '')) return true;
  }
  return Object.keys(lb.fileHashes).length !==
    current.files.length + current.manifest.includeFiles.length;
}

async function makeLastBuild(proj: OpenProject): Promise<LastBuild> {
  const fileHashes: Record<string, string> = Object.fromEntries(
    proj.files.map((f) => [f.name, hashText(f.content)]));
  for (const inc of proj.manifest.includeFiles) {
    const text = await store.readProjectFile(
      proj.name, store.includeRelPath(inc.dir, inc.name));
    fileHashes[`include/${inc.dir}/${inc.name}`] = hashText(text ?? '');
  }
  return {
    toolVersion: expectedToolVersion(proj),
    manifestHash: manifestHash(proj.manifest),
    fileHashes,
  };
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
  const compileLog = toLines(compileText);
  const simulateLog = toLines(simText);
  current = {
    name,
    manifest,
    readOnly: manifest.format > 1,
    files,
    compileLog,
    simulateLog,
    consoleLog: [],
    building: false,
    simulating: false,
    lastOutcome: null,
    kdbFileMap: null,
    tree: await store.listProjectTree(name),
    explorerFiles: [],
  };
  treeSig = '';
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

const CONSOLE_LOG_LINE_CAP = 20000;

function appendConsoleLine(proj: OpenProject, line: ConsoleLogLine): void {
  proj.consoleLog.push(line);
  if (proj.consoleLog.length > CONSOLE_LOG_LINE_CAP) {
    proj.consoleLog.splice(0, proj.consoleLog.length - CONSOLE_LOG_LINE_CAP);
  }
}

function syncProjectLogsToConsole(): void {
  if (!current) {
    projectLogSync = { project: null, compile: null, simulate: null };
    return;
  }
  if (projectLogSync.project !== current) {
    projectLogSync = { project: current, compile: null, simulate: null };
  }
  for (const kind of ['compile', 'simulate'] as const) {
    const lines = kind === 'compile' ? current.compileLog : current.simulateLog;
    let state = projectLogSync[kind];
    if (!state || state.source !== lines) {
      state = { source: lines, lines: [], runId: ++consoleRunNonce };
      projectLogSync[kind] = state;
    }
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      const seen = state.lines[i];
      if (seen === line) continue;
      state.lines[i] = line;
      const entry: ConsoleLogLine = { ...line, kind, runId: state.runId, sourceIndex: i };
      if (seen === undefined) {
        appendConsoleLine(current, entry);
      } else {
        const consoleIndex = current.consoleLog.findIndex(
          (item) => item.kind === kind && item.runId === state!.runId && item.sourceIndex === i,
        );
        if (consoleIndex >= 0) current.consoleLog[consoleIndex] = entry;
      }
    }
  }
}

function latestProjectRunId(proj: OpenProject, kind: 'compile' | 'simulate'): number {
  for (let i = proj.consoleLog.length - 1; i >= 0; i--) {
    if (proj.consoleLog[i].kind === kind) return proj.consoleLog[i].runId;
  }
  return 0;
}

function finishProjectRun(proj: OpenProject, kind: 'compile' | 'simulate', ok: boolean): void {
  proj.lastOutcome = {
    kind,
    ok,
    nonce: ++runNonce,
    runId: latestProjectRunId(proj, kind),
  };
}

/** Add output from toolbar flows that run a project Make target directly. */
export function beginToolbarConsole(name: string, label: string): number | null {
  if (!current || current.name !== name) return null;
  const runId = ++consoleRunNonce;
  appendConsoleLine(current, { stream: 'stdout', text: `— ${label} —`, kind: 'toolbar', runId });
  notify();
  return runId;
}

export function appendToolbarConsole(name: string, runId: number, line: LogLine): void {
  if (!current || current.name !== name) return;
  appendConsoleLine(current, { ...line, kind: 'toolbar', runId });
  notify();
}

/** Start a Debug-controlled software UART run in the shared Console. */
export function beginDebugConsole(name: string): number | null {
  if (!current || current.name !== name) return null;
  const runId = ++consoleRunNonce;
  appendConsoleLine(current, { stream: 'stdout', text: `— debug ${name} —`, kind: 'debug', runId });
  notify();
  return runId;
}

/** Append a line-buffered Debug UART line to the shared Console. */
export function appendDebugConsole(name: string, runId: number, line: LogLine): void {
  if (!current || current.name !== name) return;
  appendConsoleLine(current, { ...line, kind: 'debug', runId });
  notify();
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
  return !!current && (
    current.files.some((f) => f.content !== f.savedContent) ||
    current.explorerFiles.some((f) => f.content !== f.savedContent)
  );
}

export function dirtyExplorerPaths(): string[] {
  if (!current) return [];
  return current.explorerFiles
    .filter((f) => f.content !== f.savedContent)
    .map((f) => f.path);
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
  for (const f of [...current.explorerFiles]) {
    if (f.content !== f.savedContent) await saveExplorerFile(f.path);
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
  void refreshTree();
}

export async function removeFile(name: string): Promise<void> {
  if (!current || current.readOnly) return;
  await store.deleteProjectFile(current.name, store.srcRelPath(name));
  current.files = current.files.filter((f) => f.name !== name);
  current.manifest.files = current.manifest.files.filter((f) => f !== name);
  await store.saveManifest(current.name, current.manifest);
  notify();
  void refreshTree();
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
  void refreshTree();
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


// ---------- file explorer (folder is the view; the manifest stays
// the compile truth — explorer grill, 2026-12-08) ----------

/** Re-walk the project folder; notifies only when something changed. */
export async function refreshTree(): Promise<void> {
  if (!current) return;
  const tree = await store.listProjectTree(current.name);
  const sig = tree.map((e) => `${e.path}:${e.size}:${e.mtime}`).join('|');
  current.tree = tree;
  if (sig !== treeSig) {
    treeSig = sig;
    notify();
  }
}

function explorerFileOf(path: string): ExplorerFileState {
  const f = current?.explorerFiles.find((x) => x.path === path);
  if (!f) throw new Error(`no such explorer file: ${path}`);
  return f;
}

export async function openExplorerFile(path: string): Promise<ExplorerFileState> {
  const project = current;
  if (!project) throw new Error('no project open');
  const existing = project.explorerFiles.find((f) => f.path === path);
  if (existing) return existing;
  const text = await store.readProjectFile(project.name, path);
  if (text === null) throw new Error(`cannot read ${path}`);
  if (current !== project) throw new Error('project changed while opening a file');
  const openedDuringRead = project.explorerFiles.find((file) => file.path === path);
  if (openedDuringRead) return openedDuringRead;
  const f: ExplorerFileState = {
    path,
    content: text,
    savedContent: text,
    // what-project.json is the app's own live state: Settings is
    // its editor, so the explorer opens it read-only.
    readOnly: project.readOnly || path === 'what-project.json',
  };
  project.explorerFiles.push(f);
  notify();
  return f;
}

export function updateExplorerContent(path: string, content: string) {
  const f = explorerFileOf(path);
  if (f.content === content) return;
  f.content = content;
  notify();
}

export async function saveExplorerFile(path: string): Promise<void> {
  if (!current) return;
  const f = explorerFileOf(path);
  await store.writeProjectFile(current.name, path, f.content);
  f.savedContent = f.content;
  notify();
  void refreshTree();
}

export function closeExplorerFile(path: string) {
  if (!current) return;
  current.explorerFiles = current.explorerFiles.filter((f) => f.path !== path);
  notify();
}


/** 'src/<name>' (flat) -> name, when it is a manifest member shape. */
function srcMemberName(path: string): string | null {
  if (!path.startsWith('src/')) return null;
  const rest = path.slice(4);
  return rest.includes('/') ? null : rest;
}

/** 'include/<dir>/<name>' -> {dir, name} or null. */
function includeMember(path: string): { dir: string; name: string } | null {
  const parts = path.split('/');
  return parts.length === 3 && parts[0] === 'include'
    ? { dir: parts[1], name: parts[2] }
    : null;
}

export function isManifestMember(path: string): boolean {
  if (!current) return false;
  const n = srcMemberName(path);
  if (n !== null) return current.manifest.files.includes(n);
  const inc = includeMember(path);
  if (inc) {
    return current.manifest.includeFiles.some(
      (x) => x.dir === inc.dir && x.name === inc.name);
  }
  return false;
}

export async function createExplorerFile(path: string): Promise<void> {
  if (!current || current.readOnly) return;
  const member = srcMemberName(path);
  if (member !== null) {
    // Created as a project source (matches the old New File).
    await addFile(member, '');
  } else {
    await store.writeProjectFile(current.name, path, '');
  }
  await refreshTree();
}

export async function createExplorerDir(path: string): Promise<void> {
  if (!current || current.readOnly) return;
  await store.createProjectDirEntry(current.name, path);
  await refreshTree();
}

async function syncManifestAfterDelete(path: string): Promise<void> {
  if (!current) return;
  let changed = false;
  const member = srcMemberName(path);
  if (member !== null && current.manifest.files.includes(member)) {
    current.manifest.files = current.manifest.files.filter((x) => x !== member);
    current.files = current.files.filter((f) => f.name !== member);
    changed = true;
  }
  const inc = includeMember(path);
  if (inc && current.manifest.includeFiles.some(
    (x) => x.dir === inc.dir && x.name === inc.name)) {
    current.manifest.includeFiles = current.manifest.includeFiles.filter(
      (x) => !(x.dir === inc.dir && x.name === inc.name));
    changed = true;
  }
  if (changed) await store.saveManifest(current.name, current.manifest);
}

export async function deleteExplorerEntry(path: string): Promise<void> {
  if (!current || current.readOnly) return;
  if (path === 'what-project.json') {
    throw new Error('what-project.json is managed by the app');
  }
  await store.deleteProjectEntry(current.name, path);
  await syncManifestAfterDelete(path);
  current.explorerFiles = current.explorerFiles.filter(
    (f) => f.path !== path && !f.path.startsWith(path + '/'));
  notify();
  await refreshTree();
}

export async function renameExplorerEntry(
  oldPath: string,
  newPath: string
): Promise<void> {
  if (!current || current.readOnly) return;
  if (oldPath === 'what-project.json' || newPath === 'what-project.json') {
    throw new Error('what-project.json is managed by the app');
  }
  const oldMember = srcMemberName(oldPath);
  const wasMember = oldMember !== null &&
    current.manifest.files.includes(oldMember);
  const openState = wasMember
    ? current.files.find((f) => f.name === oldMember)
    : undefined;
  await store.renameProjectEntry(current.name, oldPath, newPath);
  let manifestChanged = false;
  const newMember = srcMemberName(newPath);
  if (wasMember && oldMember !== null) {
    if (newMember !== null) {
      current.manifest.files = current.manifest.files.map(
        (x) => (x === oldMember ? newMember : x));
      if (openState) openState.name = newMember;
      manifestChanged = true;
    } else {
      // Moved out of src/: membership ends, the open editor state
      // follows the file as an explorer file.
      current.manifest.files = current.manifest.files.filter(
        (x) => x !== oldMember);
      current.files = current.files.filter((f) => f.name !== oldMember);
      if (openState) {
        current.explorerFiles.push({
          path: newPath,
          content: openState.content,
          savedContent: openState.content,
          readOnly: false,
        });
      }
      manifestChanged = true;
    }
  }
  const inc = includeMember(oldPath);
  const newInc = includeMember(newPath);
  if (inc && current.manifest.includeFiles.some(
    (x) => x.dir === inc.dir && x.name === inc.name)) {
    current.manifest.includeFiles = current.manifest.includeFiles.filter(
      (x) => !(x.dir === inc.dir && x.name === inc.name));
    if (newInc) current.manifest.includeFiles.push(newInc);
    manifestChanged = true;
  }
  // Open explorer files follow the rename (files and children of a
  // renamed directory alike).
  for (const f of current.explorerFiles) {
    if (f.path === oldPath) f.path = newPath;
    else if (f.path.startsWith(oldPath + '/')) {
      f.path = newPath + f.path.slice(oldPath.length);
    }
  }
  if (manifestChanged) await store.saveManifest(current.name, current.manifest);
  notify();
  await refreshTree();
}

/** Join the manifest without touching the file on disk. */
export async function addToProject(path: string): Promise<void> {
  if (!current || current.readOnly) return;
  const member = srcMemberName(path);
  if (member !== null) {
    if (current.manifest.files.includes(member)) return;
    const content = (await store.readProjectFile(
      current.name, store.srcRelPath(member))) ?? '';
    current.manifest.files.push(member);
    current.files.push({ name: member, content, savedContent: content });
    current.explorerFiles = current.explorerFiles.filter((f) => f.path !== path);
    await store.saveManifest(current.name, current.manifest);
    notify();
    return;
  }
  const inc = includeMember(path);
  if (inc) {
    if (current.manifest.includeFiles.some(
      (x) => x.dir === inc.dir && x.name === inc.name)) return;
    current.manifest.includeFiles.push(inc);
    await store.saveManifest(current.name, current.manifest);
    notify();
  }
}

/** Leave the manifest; the file stays on disk (and stays open, as
 * an explorer file, when it was open as a source). */
export async function removeFromProject(path: string): Promise<void> {
  if (!current || current.readOnly) return;
  const member = srcMemberName(path);
  if (member !== null && current.manifest.files.includes(member)) {
    const openState = current.files.find((f) => f.name === member);
    current.manifest.files = current.manifest.files.filter((x) => x !== member);
    current.files = current.files.filter((f) => f.name !== member);
    if (openState) {
      current.explorerFiles.push({
        path,
        content: openState.content,
        savedContent: openState.savedContent,
        readOnly: false,
      });
    }
    await store.saveManifest(current.name, current.manifest);
    notify();
    return;
  }
  const inc = includeMember(path);
  if (inc && current.manifest.includeFiles.some(
    (x) => x.dir === inc.dir && x.name === inc.name)) {
    current.manifest.includeFiles = current.manifest.includeFiles.filter(
      (x) => !(x.dir === inc.dir && x.name === inc.name));
    await store.saveManifest(current.name, current.manifest);
    notify();
  }
}

export async function updateSettings(patch: Partial<{
  top: string;
  generation: string;
  defines: string[];
  includeDirs: string[];
  backend: string;
  verilator: ProjectManifest['verilator'];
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


/** G6: Makefile projects always follow the Makefile; the backend
 * selector only applies to projects without one. */
function hasMakefileFile(proj: OpenProject): boolean {
  // Root Makefile/makefile in the project tree (makeRunner reads those
  // two names); manifest src files never include it.
  return proj.tree.some((e) => e.path === 'Makefile' || e.path === 'makefile');
}

function useVerilatorBackend(proj: OpenProject): boolean {
  return proj.manifest.backend === 'verilator' && !hasMakefileFile(proj);
}

/** Ratchet is Makefile-based only (docs/ratchet-backend.md): a
 *  ratchet project without a Makefile refuses by name instead of
 *  falling through to the Icarus pipeline. With a Makefile the
 *  make delegation above has already handled (or refused) it. */
const RATCHET_NO_MAKEFILE =
  'ratchet backend needs a Makefile — see ratchet-picorv32 demo';
function ratchetWithoutMakefile(proj: OpenProject): boolean {
  return proj.manifest.backend === 'ratchet' && !hasMakefileFile(proj);
}

async function readIncludeFilesText(proj: OpenProject) {
  const out: Array<{ dir: string; name: string; content: string }> = [];
  for (const inc of proj.manifest.includeFiles) {
    const text = await store.readProjectFile(proj.name, store.includeRelPath(inc.dir, inc.name));
    if (text !== null) out.push({ dir: inc.dir, name: inc.name, content: text });
  }
  return out;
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
      let streamed = 0;
      let makeError: string | null = null;
      const viaMake = await makeRunner('compile', (l) => {
        streamed++;
        proj.compileLog.push(l);
        notify();
      }, abort.signal).catch((error) => {
        if ((error as Error)?.name === 'AbortError') throw error;
        makeError = String((error as Error)?.message ?? error);
        return null;
      });
      if (viaMake?.handled) {
        if (viaMake.cancelled || abort.signal.aborted) {
          proj.compileLog.push({ stream: 'stderr', text: '— compile stopped —' });
          finishProjectRun(proj, 'compile', false);
          await persistLogs();
          notify();
          return { ok: false, error: 'stopped' };
        }
        if (!streamed) for (const l of viaMake.lines) proj.compileLog.push(l);
        proj.compileLog.push({
          stream: viaMake.ok ? 'stdout' : 'stderr',
          text: viaMake.ok ? '— compile ok (make) —' : '— compile failed (make) —',
        });
        finishProjectRun(proj, 'compile', viaMake.ok);
        await persistLogs();
        notify();
        return { ok: viaMake.ok, error: viaMake.ok ? undefined : 'make failed' };
      }
      // G6: a Makefile project must never fall through to the
      // built-in Icarus pipeline when make delegation declines or
      // errors — that silently compiles SystemVerilog with ivlpp
      // using the manifest defines/includeDirs (cva6-hello live bug).
      await refreshTree();
      if (hasMakefileFile(proj)) {
        const reason = makeError ?? 'make delegation declined (no compile target, or shell busy)';
        proj.compileLog.push({
          stream: 'stderr',
          text: `— compile failed: project has a Makefile but make did not run: ${reason} —`,
        });
        finishProjectRun(proj, 'compile', false);
        await persistLogs();
        notify();
        return { ok: false, error: `make did not run: ${reason}` };
      }
    }
    if (ratchetWithoutMakefile(proj)) {
      proj.compileLog.push({
        stream: 'stderr',
        text: `— compile failed: ${RATCHET_NO_MAKEFILE} —`,
      });
      finishProjectRun(proj, 'compile', false);
      await persistLogs();
      notify();
      return { ok: false, error: RATCHET_NO_MAKEFILE };
    }
    if (useVerilatorBackend(proj)) {
      const { compileProjectVerilator } = await import('./verilatorProject');
      proj.compileLog.push({
        stream: 'stdout',
        text: '— verilator backend (cycle-based, no #delay timing, 2-state) —',
      });
      notify();
      const result = await compileProjectVerilator(
        proj.manifest,
        proj.files.map((f) => ({ name: f.name, content: f.content })),
        await readIncludeFilesText(proj),
        (stream, text) => {
          proj.compileLog.push({ stream, text });
          notify();
        },
        abort.signal
      );
      await store.writeArtifact(proj.name, 'sim.wasm', result.wasm);
      // KDB from the Verilator frontend (K1, G-K1 always, non-fatal):
      // design.kdb artifact + kdbReady registration (per-project id
      // local-<proj>.kdb downstream, G-K7). Only when generation
      // failed do we fall back to the best-effort Icarus KDB/vvp.
      let kdbReady: Uint8Array | null = null;
      if (result.kdb) {
        await store.writeArtifact(proj.name, 'design.kdb', result.kdb);
        kdbReady = result.kdb;
      } else if (proj.files.every((f) => !/\.sv$/i.test(f.name))) {
        try {
          const inc = await readIncludeFilesText(proj);
          const built = await runBuild(
            proj.files.map((f) => ({ name: f.name, content: new TextEncoder().encode(f.content) })),
            inc.map((x) => ({
              dir: x.dir,
              file: { name: x.name, content: new TextEncoder().encode(x.content) },
            })),
            {
              top: proj.manifest.top,
              generation: proj.manifest.generation,
              defines: proj.manifest.defines,
              includeDirs: proj.manifest.includeDirs,
            },
            undefined,
            abort.signal
          );
          await store.writeArtifact(proj.name, 'design.kdb', built.kdb);
          await store.writeArtifact(proj.name, 'sim.vvp', built.vvp);
          kdbReady = built.kdb;
        } catch (e: any) {
          if (e?.name === 'AbortError') throw e;
          proj.compileLog.push({
            stream: 'stderr',
            text: `— KDB unavailable (Icarus): ${e?.message ?? e} —`,
          });
        }
      } else {
        proj.compileLog.push({
          stream: 'stdout',
          text: '— KDB unavailable: Verilator generation failed, SystemVerilog sources —',
        });
      }
      await store.writeArtifact(proj.name, 'last-build.json',
        JSON.stringify(await makeLastBuild(proj), null, 2));
      proj.compileLog.push({ stream: 'stdout', text: '— compile ok (verilator) —' });
      finishProjectRun(proj, 'compile', true);
      await persistLogs();
      notify();
      if (kdbReady) emit({ type: 'kdbReady', kdb: kdbReady });
      return { ok: true };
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
    await store.writeArtifact(proj.name, 'last-build.json',
      JSON.stringify(await makeLastBuild(proj), null, 2));
    proj.compileLog.push({ stream: 'stdout', text: '— compile ok —' });
    finishProjectRun(proj, 'compile', true);
    await persistLogs();
    notify();
    emit({ type: 'kdbReady', kdb: result.kdb });
    return { ok: true };
  } catch (e: any) {
    if (e?.name === 'AbortError') {
      proj.compileLog.push({ stream: 'stderr', text: '— compile stopped —' });
      finishProjectRun(proj, 'compile', false);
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
    finishProjectRun(proj, 'compile', false);
    await persistLogs();
    notify();
    return { ok: false, error: String(e?.message ?? e) };
  } finally {
    proj.building = false;
    void refreshTree();
    abort = null;
    notify();
  }
}

export async function simulate(): Promise<RunResult> {
  if (!current || current.simulating || current.building) return { ok: false, error: 'busy' };
  const proj = current;
  proj.simulating = true;
  proj.simulateLog = [{ stream: 'stdout', text: `— simulate ${proj.name} —` }];
  notify();
  if (makeRunner) {
    const makeAbort = new AbortController();
    abort = makeAbort;
    // The recipes read the files from disk, so unsaved editor
    // changes must be flushed before delegating.
    let streamed = 0;
    let viaMake: Awaited<ReturnType<NonNullable<typeof makeRunner>>> | null = null;
    try {
      await persistState();
      await saveAllFiles();
      viaMake = await makeRunner('simulate', (l) => {
        if (!streamed) {
          proj.simulateLog[0] = { stream: 'stdout', text: `— simulate ${proj.name} (make) —` };
        }
        streamed++;
        proj.simulateLog.push(l);
        notify();
      }, makeAbort.signal);
    } catch (e: any) {
      if (e?.name === 'AbortError' || makeAbort.signal.aborted) {
        proj.simulateLog.push({ stream: 'stderr', text: '— simulate stopped —' });
        finishProjectRun(proj, 'simulate', false);
        await persistLogs();
        proj.simulating = false;
        notify();
        return { ok: false, error: 'stopped' };
      }
      proj.simulateLog.push({ stream: 'stderr', text: `— simulate failed: ${e?.message ?? e} —` });
      finishProjectRun(proj, 'simulate', false);
      await persistLogs();
      proj.simulating = false;
      notify();
      return { ok: false, error: String(e?.message ?? e) };
    } finally {
      if (abort === makeAbort) abort = null;
    }
    if (viaMake?.handled) {
      try {
        if (viaMake.cancelled || makeAbort.signal.aborted) {
          proj.simulateLog.push({ stream: 'stderr', text: '— simulate stopped —' });
          finishProjectRun(proj, 'simulate', false);
          await persistLogs();
          return { ok: false, error: 'stopped' };
        }
        if (!streamed) {
          proj.simulateLog[0] = { stream: 'stdout', text: `— simulate ${proj.name} (make) —` };
          for (const l of viaMake.lines) proj.simulateLog.push(l);
        }
        proj.simulateLog.push({
          stream: viaMake.ok ? 'stdout' : 'stderr',
          text: viaMake.ok ? '— simulate ok (make) —' : '— simulate failed (make) —',
        });
        finishProjectRun(proj, 'simulate', viaMake.ok);
        await persistLogs();
        notify();
        return { ok: viaMake.ok, error: viaMake.ok ? undefined : 'make failed' };
      } finally {
        proj.simulating = false;
        notify();
      }
    }
    if (makeAbort.signal.aborted) {
      proj.simulateLog.push({ stream: 'stderr', text: '— simulate stopped —' });
      finishProjectRun(proj, 'simulate', false);
      await persistLogs();
      proj.simulating = false;
      notify();
      return { ok: false, error: 'stopped' };
    }
    // G6, as in compile(): never fall through to Icarus for a
    // Makefile project when make delegation declines.
    await refreshTree();
    if (hasMakefileFile(proj)) {
      proj.simulateLog.push({
        stream: 'stderr',
        text: '— simulate failed: project has a Makefile but make did not run (no sim target, or shell busy) —',
      });
      finishProjectRun(proj, 'simulate', false);
      await persistLogs();
      proj.simulating = false;
      notify();
      return { ok: false, error: 'make did not run' };
    }
  }
  if (ratchetWithoutMakefile(proj)) {
    proj.simulateLog.push({
      stream: 'stderr',
      text: `— simulate failed: ${RATCHET_NO_MAKEFILE} —`,
    });
    finishProjectRun(proj, 'simulate', false);
    await persistLogs();
    proj.simulating = false;
    notify();
    return { ok: false, error: RATCHET_NO_MAKEFILE };
  }
  if (await isStale()) {
    const r = await compile();
    if (!r.ok) { proj.simulating = false; notify(); return r; }
  }
  notify();
  abort = new AbortController();
  try {
    await persistState();
    if (useVerilatorBackend(proj)) {
      const { runProjectVerilator } = await import('./verilatorProject');
      const wasm = await store.readArtifact(proj.name, 'sim.wasm');
      if (!wasm) throw new Error('no verilator model — compile first');
      // Firmware: explicit manifest path, else Tier A default
      // build/hello.elf with build/firmware.hex fallback (debug flow
      // conventions). Explicit-but-missing is an honest error below.
      let fwPath = proj.manifest.verilator.firmware;
      let firmwareBytes = fwPath
        ? await store.readProjectFileBytes(proj.name, fwPath)
        : null;
      if (!fwPath && proj.manifest.verilator.template) {
        fwPath = 'build/hello.elf';
        firmwareBytes = await store.readProjectFileBytes(proj.name, fwPath);
        if (!firmwareBytes) {
          fwPath = 'build/firmware.hex';
          firmwareBytes = await store.readProjectFileBytes(proj.name, fwPath);
        }
        if (!firmwareBytes) {
          throw new Error(
            'no firmware at build/hello.elf or build/firmware.hex — build it first');
        }
      }
      const result = await runProjectVerilator(
        proj.manifest,
        wasm,
        firmwareBytes,
        (stream, text) => {
          proj.simulateLog.push({ stream, text });
          notify();
        },
        abort.signal,
        fwPath || undefined
      );
      if (result.error) throw new Error(result.error);
      if (result.fst) {
        await store.writeArtifact(proj.name, 'dump.fst', result.fst);
      } else if (!proj.manifest.verilator.trace) {
        proj.simulateLog.push({
          stream: 'stdout',
          text: '— waveform trace off (verilator.trace=false) —',
        });
      }
      const ok = result.done && !result.timeout;
      proj.simulateLog.push({
        stream: ok ? 'stdout' : 'stderr',
        text: result.timeout
          ? `— simulate timeout after ${result.cycles} cycles (verilator) —`
          : ok
            ? `— simulate ok (verilator, ${result.cycles} cycles) —`
            : '— simulate ended without done (verilator) —',
      });
      finishProjectRun(proj, 'simulate', ok);
      await persistLogs();
      notify();
      if (result.fst) emit({ type: 'waveReady', fst: result.fst, fstName: 'dump.fst' });
      return { ok, error: ok ? undefined : result.timeout ? 'timeout' : 'no done' };
    }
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
    finishProjectRun(proj, 'simulate', true);
    await persistLogs();
    notify();
    emit({ type: 'waveReady', fst: result.fst, fstName: result.fstName });
    return { ok: true };
  } catch (e: any) {
    if (e?.name === 'AbortError') {
      proj.simulateLog.push({ stream: 'stderr', text: '— simulate stopped —' });
      finishProjectRun(proj, 'simulate', false);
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
    finishProjectRun(proj, 'simulate', false);
    await persistLogs();
    notify();
    return { ok: false, error: String(e?.message ?? e) };
  } finally {
    proj.simulating = false;
    void refreshTree();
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
  /** build/design.kdb was deleted by the build (stale-KDB
   * invalidation): clear the loaded KDB so hierarchy browsing
   * falls back to the waveform instead of pairing stale. */
  kdbCleared?: boolean;
  simVvpPresent: boolean;
  fst?: { name: string; bytes: Uint8Array };
}): Promise<void> {
  if (!current) return;
  if (input.kdbCleared && !input.kdb) {
    current.kdbFileMap = null;
    emit({ type: 'kdbCleared' });
    notify();
  }
  if (input.kdb) {
    await store.writeArtifact(current.name, 'design.kdb', input.kdb);
    if (input.simVvpPresent) {
      await store.writeArtifact(current.name, 'last-build.json',
        JSON.stringify(await makeLastBuild(current), null, 2));
    }
    emit({ type: 'kdbReady', kdb: input.kdb });
  }
  if (input.fst) {
    await store.writeArtifact(current.name, input.fst.name, input.fst.bytes);
    emit({ type: 'waveReady', fst: input.fst.bytes, fstName: input.fst.name });
  }
  void refreshTree();
}

export function stopCurrent() {
  abort?.abort();
}

export function setKdbFileMap(map: Map<number, string> | null) {
  if (!current) return;
  current.kdbFileMap = map;
  notify();
}
