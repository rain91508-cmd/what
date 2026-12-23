// ============================================
// Local Project Store (OPFS)
// ============================================
// Persistence for local simulation projects (phase2-spec §4):
//   projects/<name>/
//     what-project.json   manifest
//     what-state.json     auto-saved workspace state (§3.10)
//     src/                project sources (flat)
//     include/<dir>/      include files, grouped by include dir
//     build/              design.kdb, sim.vvp, dump.fst, logs, last-build.json
// Everything stays in the browser's origin-private file system; nothing
// here talks to the server.

export interface ProjectManifest {
  format: number;
  name: string;
  top: string;
  generation: string; // "2005" default
  /** Simulate backend: "icarus" (default), "verilator" (cycle-based
   *  WASM toolchain) or "ratchet" (cycle-level Rust model, compiled
   *  in-browser via rustc; Makefile-based, see docs/ratchet-backend.md).
   *  Makefile projects always follow the Makefile. */
  backend: string;
  /** Verilator backend options (additive; absent = defaults). */
  verilator: {
    trace: boolean; traceDepth: number; timeoutCycles: number; resetCycles: number;
    /** Tier A template name ('' = Tier B user wrapper top). */
    template: string;
    /** Firmware ELF/hex project-relative path seeded at run ('' = none). */
    firmware: string;
    /** Tier A RAM base/size for ELF->hex derivation. */
    ramBase: number; ramSize: number;
  };
  defines: string[];
  includeDirs: string[];
  /** Source files (src/), in compile order = panel order. */
  files: string[];
  /** Include files, grouped by their include dir name. */
  includeFiles: Array<{ dir: string; name: string }>;
  createdWith: string;
  /** The manifest as parsed, unknown fields preserved across saves. */
  raw: Record<string, unknown>;
}

export interface ProjectSummary {
  name: string;
  manifestOk: boolean;
  readOnly: boolean; // future format version
}

const MANIFEST_FILE = 'what-project.json';
const STATE_FILE = 'what-state.json';
const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9 _.-]*$/;

export function isValidProjectName(name: string): boolean {
  return name.length > 0 && name.length <= 64 && NAME_RE.test(name) && !name.includes('..');
}

async function rootDir(): Promise<FileSystemDirectoryHandle> {
  return navigator.storage.getDirectory();
}

async function projectsDir(create = false): Promise<FileSystemDirectoryHandle> {
  const root = await rootDir();
  return root.getDirectoryHandle('projects', { create });
}

async function projectDir(name: string, create = false): Promise<FileSystemDirectoryHandle> {
  const projects = await projectsDir(create);
  return projects.getDirectoryHandle(name, { create });
}

export async function getProjectDirHandle(name: string): Promise<FileSystemDirectoryHandle> {
  return projectDir(name, false);
}

export async function getShellScratchDirHandle(): Promise<FileSystemDirectoryHandle> {
  const root = await rootDir();
  return root.getDirectoryHandle('shell-scratch', { create: true });
}

async function subDir(
  dir: FileSystemDirectoryHandle,
  parts: string[],
  create = false
): Promise<FileSystemDirectoryHandle> {
  let cur = dir;
  for (const p of parts) cur = await cur.getDirectoryHandle(p, { create });
  return cur;
}

async function readTextFile(
  dir: FileSystemDirectoryHandle,
  name: string
): Promise<string | null> {
  try {
    const fh = await dir.getFileHandle(name);
    const f = await fh.getFile();
    return await f.text();
  } catch {
    return null;
  }
}

async function readBytesFile(
  dir: FileSystemDirectoryHandle,
  name: string
): Promise<Uint8Array | null> {
  try {
    const fh = await dir.getFileHandle(name);
    const f = await fh.getFile();
    return new Uint8Array(await f.arrayBuffer());
  } catch {
    return null;
  }
}

/** Write via a temp file then rename over the target (spec §4.5). */
async function writeFileAtomic(
  dir: FileSystemDirectoryHandle,
  name: string,
  data: string | Uint8Array | Blob
): Promise<void> {
  const tmpName = `${name}.tmp-${Date.now()}`;
  const tmp = await dir.getFileHandle(tmpName, { create: true });
  const w = await tmp.createWritable();
  await w.write(data as any);
  await w.close();
  try {
    // OPFS handles support move() in Chromium; fall back to a plain
    // overwrite when unavailable.
    await (tmp as any).move(name);
  } catch {
    const fh = await dir.getFileHandle(name, { create: true });
    const w2 = await fh.createWritable();
    const f = await tmp.getFile();
    await w2.write(await f.arrayBuffer());
    await w2.close();
    await dir.removeEntry(tmpName).catch(() => undefined);
  }
}

async function removeEntryQuiet(dir: FileSystemDirectoryHandle, name: string): Promise<void> {
  await dir.removeEntry(name, { recursive: true }).catch(() => undefined);
}

// ---------- manifest ----------

export function emptyManifest(name: string, createdWith: string): ProjectManifest {
  const raw: Record<string, unknown> = {
    format: 1,
    name,
    top: '',
    generation: '2005',
    backend: 'icarus',
    verilator: { trace: true, traceDepth: 1, timeoutCycles: 10000000, resetCycles: 10, template: '', firmware: '', ramBase: 0, ramSize: 131072 },
    defines: [],
    includeDirs: [],
    files: [],
    includeFiles: [],
    createdWith,
  };
  return manifestFromRaw(raw);
}

function manifestFromRaw(raw: Record<string, unknown>): ProjectManifest {
  const str = (v: unknown, d: string) => (typeof v === 'string' ? v : d);
  const strArr = (v: unknown) =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  const inc = Array.isArray(raw.includeFiles)
    ? raw.includeFiles.filter(
        (x): x is { dir: string; name: string } =>
          !!x && typeof x === 'object' && typeof (x as any).dir === 'string' && typeof (x as any).name === 'string'
      )
    : [];
  return {
    format: typeof raw.format === 'number' ? raw.format : 0,
    name: str(raw.name, ''),
    top: str(raw.top, ''),
    generation: str(raw.generation, '2005'),
    backend: raw.backend === 'verilator' ? 'verilator'
      : raw.backend === 'ratchet' ? 'ratchet' : 'icarus',
    verilator: (() => {
      const v = (raw.verilator && typeof raw.verilator === 'object' ? raw.verilator : {}) as Record<string, unknown>;
      const num = (x: unknown, d: number) => (typeof x === 'number' && Number.isFinite(x) && x > 0 ? Math.floor(x) : d);
      return {
        trace: v.trace !== false,
        traceDepth: num(v.traceDepth, 1),
        timeoutCycles: num(v.timeoutCycles, 10000000),
        resetCycles: num(v.resetCycles, 10),
        template: typeof v.template === 'string' ? v.template : '',
        firmware: typeof v.firmware === 'string' ? v.firmware : '',
        ramBase: typeof v.ramBase === 'number' && Number.isFinite(v.ramBase) && v.ramBase >= 0 ? Math.floor(v.ramBase) : 0,
        ramSize: num(v.ramSize, 131072),
      };
    })(),
    defines: strArr(raw.defines),
    includeDirs: strArr(raw.includeDirs),
    files: strArr(raw.files),
    includeFiles: inc,
    createdWith: str(raw.createdWith, ''),
    raw,
  };
}

export async function saveManifest(name: string, m: ProjectManifest): Promise<void> {
  const raw: Record<string, unknown> = {
    ...m.raw,
    format: m.format,
    name: m.name,
    top: m.top,
    generation: m.generation,
    backend: m.backend,
    verilator: m.verilator,
    defines: m.defines,
    includeDirs: m.includeDirs,
    files: m.files,
    includeFiles: m.includeFiles,
    createdWith: m.createdWith,
  };
  m.raw = raw;
  const dir = await projectDir(name);
  await writeFileAtomic(dir, MANIFEST_FILE, JSON.stringify(raw, null, 2));
}

// ---------- project CRUD ----------

export async function listProjects(): Promise<ProjectSummary[]> {
  let projects: FileSystemDirectoryHandle;
  try {
    projects = await projectsDir(false);
  } catch {
    return [];
  }
  const out: ProjectSummary[] = [];
  for await (const entry of (projects as any).values()) {
    if (entry.kind !== 'directory') continue;
    const dir = entry as FileSystemDirectoryHandle;
    const text = await readTextFile(dir, MANIFEST_FILE);
    if (text === null) {
      out.push({ name: entry.name, manifestOk: false, readOnly: false });
      continue;
    }
    try {
      const m = manifestFromRaw(JSON.parse(text));
      out.push({ name: entry.name, manifestOk: true, readOnly: m.format > 1 });
    } catch {
      out.push({ name: entry.name, manifestOk: false, readOnly: false });
    }
  }
  out.sort((a, b) => a.name.localeCompare(b.name));
  return out;
}

export async function createProject(
  name: string,
  createdWith: string
): Promise<ProjectManifest> {
  if (!isValidProjectName(name)) throw new Error(`invalid project name: ${name}`);
  const existing = await listProjects();
  if (existing.some((p) => p.name === name)) throw new Error(`project already exists: ${name}`);
  const dir = await projectDir(name, true);
  await subDir(dir, ['src'], true);
  await subDir(dir, ['build'], true);
  const m = emptyManifest(name, createdWith);
  await saveManifest(name, m);
  return m;
}

export async function loadManifest(name: string): Promise<ProjectManifest> {
  const dir = await projectDir(name);
  const text = await readTextFile(dir, MANIFEST_FILE);
  if (text === null) throw new Error(`project has no manifest: ${name}`);
  return manifestFromRaw(JSON.parse(text));
}

export async function deleteProject(name: string): Promise<void> {
  const projects = await projectsDir(false);
  await projects.removeEntry(name, { recursive: true });
}

// ---------- source files ----------

export async function readProjectFile(
  project: string,
  relPath: string // "src/<name>" or "include/<dir>/<name>"
): Promise<string | null> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(project), parts.slice(0, -1));
  return readTextFile(dir, parts[parts.length - 1]);
}

export async function readProjectFileBytes(
  project: string,
  relPath: string
): Promise<Uint8Array | null> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(project), parts.slice(0, -1));
  return readBytesFile(dir, parts[parts.length - 1]);
}

export async function writeProjectFile(
  project: string,
  relPath: string,
  content: string
): Promise<void> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(project), parts.slice(0, -1), true);
  await writeFileAtomic(dir, parts[parts.length - 1], content);
}

export async function deleteProjectFile(project: string, relPath: string): Promise<void> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(project), parts.slice(0, -1));
  await removeEntryQuiet(dir, parts[parts.length - 1]);
}

export function srcRelPath(name: string): string {
  return `src/${name}`;
}
export function includeRelPath(dir: string, name: string): string {
  const cleanDir = dir.replace(/^\/+|\/+$/g, '');
  return cleanDir && cleanDir !== '.'
    ? `include/${cleanDir}/${name}`
    : `include/${name}`;
}

// ---------- build artifacts ----------

async function buildDir(project: string, create = false): Promise<FileSystemDirectoryHandle> {
  return subDir(await projectDir(project), ['build'], create);
}

export async function writeArtifact(
  project: string,
  name: string,
  data: Uint8Array | string
): Promise<void> {
  const dir = await buildDir(project, true);
  await writeFileAtomic(dir, name, data);
}

export async function readArtifact(
  project: string,
  name: string
): Promise<Uint8Array | null> {
  const dir = await buildDir(project);
  return readBytesFile(dir, name);
}

export async function readArtifactText(
  project: string,
  name: string
): Promise<string | null> {
  const dir = await buildDir(project);
  return readTextFile(dir, name);
}

export async function artifactExists(project: string, name: string): Promise<boolean> {
  return (await readArtifact(project, name)) !== null;
}

// ---------- workspace state (§3.10) ----------

export async function readProjectState(project: string): Promise<unknown | null> {
  const dir = await projectDir(project);
  const text = await readTextFile(dir, STATE_FILE);
  if (text === null) return null;
  try {
    return JSON.parse(text);
  } catch {
    // Unparseable state: preserve it for inspection, never block open.
    try {
      const fh = await dir.getFileHandle(STATE_FILE);
      await (fh as any).move('what-state.bad.json');
    } catch { /* best effort */ }
    return null;
  }
}

export async function writeProjectState(project: string, state: unknown): Promise<void> {
  const dir = await projectDir(project);
  await writeFileAtomic(dir, STATE_FILE, JSON.stringify(state));
}

// ---------- quota ----------

export async function storageEstimate(): Promise<{ usage: number; quota: number }> {
  if (navigator.storage?.estimate) {
    const e = await navigator.storage.estimate();
    return { usage: e.usage ?? 0, quota: e.quota ?? 0 };
  }
  return { usage: 0, quota: 0 };
}

// ---------- zip import / export ----------
// Minimal ZIP: writer emits stored entries with correct CRC32; reader
// accepts stored and deflated entries (via DecompressionStream).

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(data: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < data.length; i++) c = CRC_TABLE[(c ^ data[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

export interface ZipEntry {
  name: string;
  data: Uint8Array;
}

export function makeZip(entries: ZipEntry[]): Uint8Array {
  const enc = new TextEncoder();
  const chunks: Uint8Array[] = [];
  const central: Uint8Array[] = [];
  let offset = 0;
  for (const e of entries) {
    const nameBytes = enc.encode(e.name);
    const crc = crc32(e.data);
    const local = new DataView(new ArrayBuffer(30));
    local.setUint32(0, 0x04034b50, true);
    local.setUint16(4, 20, true);
    local.setUint16(8, 0, true); // stored
    local.setUint32(14, crc, true);
    local.setUint32(18, e.data.length, true);
    local.setUint32(22, e.data.length, true);
    local.setUint16(26, nameBytes.length, true);
    chunks.push(new Uint8Array(local.buffer), nameBytes, e.data);
    const cen = new DataView(new ArrayBuffer(46));
    cen.setUint32(0, 0x02014b50, true);
    cen.setUint16(4, 20, true);
    cen.setUint16(6, 20, true);
    cen.setUint32(16, crc, true);
    cen.setUint32(20, e.data.length, true);
    cen.setUint32(24, e.data.length, true);
    cen.setUint16(28, nameBytes.length, true);
    cen.setUint32(42, offset, true);
    central.push(new Uint8Array(cen.buffer), nameBytes);
    offset += 30 + nameBytes.length + e.data.length;
  }
  let centralSize = 0;
  for (const c of central) centralSize += c.length;
  const end = new DataView(new ArrayBuffer(22));
  end.setUint32(0, 0x06054b50, true);
  end.setUint16(8, entries.length, true);
  end.setUint16(10, entries.length, true);
  end.setUint32(12, centralSize, true);
  end.setUint32(16, offset, true);
  const all = [...chunks, ...central, new Uint8Array(end.buffer)];
  const total = all.reduce((s, c) => s + c.length, 0);
  const out = new Uint8Array(total);
  let pos = 0;
  for (const c of all) {
    out.set(c, pos);
    pos += c.length;
  }
  return out;
}

async function inflateRaw(data: Uint8Array): Promise<Uint8Array> {
  const ds = new DecompressionStream('deflate-raw');
  const stream = new Blob([data as any]).stream().pipeThrough(ds);
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

export async function readZip(bytes: Uint8Array): Promise<ZipEntry[]> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const dec = new TextDecoder();
  // Find the end-of-central-directory record.
  let eocd = -1;
  for (let i = bytes.length - 22; i >= 0 && i >= bytes.length - 22 - 65536; i--) {
    if (view.getUint32(i, true) === 0x06054b50) { eocd = i; break; }
  }
  if (eocd < 0) throw new Error('not a zip file');
  const count = view.getUint16(eocd + 10, true);
  let p = view.getUint32(eocd + 16, true);
  const out: ZipEntry[] = [];
  for (let i = 0; i < count; i++) {
    if (view.getUint32(p, true) !== 0x02014b50) throw new Error('corrupt zip directory');
    const method = view.getUint16(p + 10, true);
    const compSize = view.getUint32(p + 20, true);
    const nameLen = view.getUint16(p + 28, true);
    const extraLen = view.getUint16(p + 30, true);
    const commentLen = view.getUint16(p + 32, true);
    const localOff = view.getUint32(p + 42, true);
    const name = dec.decode(bytes.subarray(p + 46, p + 46 + nameLen));
    const lNameLen = view.getUint16(localOff + 26, true);
    const lExtraLen = view.getUint16(localOff + 28, true);
    const dataStart = localOff + 30 + lNameLen + lExtraLen;
    const comp = bytes.subarray(dataStart, dataStart + compSize);
    let data: Uint8Array;
    if (method === 0) data = new Uint8Array(comp);
    else if (method === 8) data = await inflateRaw(comp);
    else throw new Error(`unsupported zip compression method ${method}`);
    if (!name.endsWith('/')) out.push({ name, data });
    p += 46 + nameLen + extraLen + commentLen;
  }
  return out;
}

/** Export all project files except root build/ artifacts (§4.5). */
export async function exportProjectZip(project: string): Promise<Uint8Array> {
  const m = await loadManifest(project);
  const entries: ZipEntry[] = [
    { name: MANIFEST_FILE, data: new TextEncoder().encode(JSON.stringify(m.raw, null, 2)) },
  ];
  for (const f of m.files) {
    const data = await readProjectBytes(project, srcRelPath(f));
    if (data !== null) entries.push({ name: srcRelPath(f), data });
  }
  for (const inc of m.includeFiles) {
    const data = await readProjectBytes(project, includeRelPath(inc.dir, inc.name));
    if (data !== null) {
      entries.push({ name: includeRelPath(inc.dir, inc.name), data });
    }
  }
  // A root Makefile travels with the project: the shell's make and
  // the Compile/Simulate delegation look for it at the root.
  for (const mkName of ['Makefile', 'makefile']) {
    const text = await readProjectFile(project, mkName);
    if (text !== null) {
      entries.push({ name: 'Makefile', data: new TextEncoder().encode(text) });
      break;
    }
  }
  const archivedPaths = new Set(entries.map((entry) => entry.name));
  // Preserve every other project file, including binary assets, workspace
  // state, and future file types. Only root build/ outputs are omitted.
  const walkFiles = async (dir: FileSystemDirectoryHandle, prefix: string): Promise<void> => {
    for await (const handle of (dir as any).values()) {
      const entry = handle as FileSystemHandle;
      const path = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.kind === 'directory') {
        if (!prefix && entry.name === 'build') continue;
        await walkFiles(entry as FileSystemDirectoryHandle, path);
      } else {
        if (archivedPaths.has(path)) continue;
        const data = await readProjectBytes(project, path);
        if (data !== null) {
          entries.push({ name: path, data });
          archivedPaths.add(path);
        }
      }
    }
  };
  await walkFiles(await projectDir(project), '');
  return makeZip(entries);
}


// ---------- project file explorer ----------

export interface ProjectTreeEntry {
  /** Project-relative path, '/'-separated. */
  path: string;
  kind: 'dir' | 'file';
  /** File size in bytes (0 for directories). */
  size: number;
  /** Last-modified time in ms (0 for directories). */
  mtime: number;
}

const TREE_MAX = 2000;

/**
 * Walk the whole project folder (the explorer's source of truth).
 * what-state.json is skipped: it is transient app UI state, not a
 * project file (explorer grill, 2026-12-08).
 */
export async function listProjectTree(name: string): Promise<ProjectTreeEntry[]> {
  const out: ProjectTreeEntry[] = [];
  const walk = async (
    dir: FileSystemDirectoryHandle,
    prefix: string
  ): Promise<void> => {
    const entries: Array<{ name: string; kind: string; handle: FileSystemHandle }> = [];
    for await (const handle of (dir as any).values()) {
      entries.push({ name: (handle as FileSystemHandle).name, kind: (handle as FileSystemHandle).kind, handle: handle as FileSystemHandle });
    }
    entries.sort((a, b) => a.name.localeCompare(b.name));
    entries.sort((a, b) =>
      a.kind === b.kind ? 0 : a.kind === 'directory' ? -1 : 1);
    for (const e of entries) {
      if (out.length >= TREE_MAX) return;
      if (!prefix && e.name === 'what-state.json') continue;
      const path = prefix ? `${prefix}/${e.name}` : e.name;
      if (e.kind === 'directory') {
        out.push({ path, kind: 'dir', size: 0, mtime: 0 });
        await walk(e.handle as FileSystemDirectoryHandle, path);
      } else {
        try {
          const f = await (e.handle as FileSystemFileHandle).getFile();
          out.push({ path, kind: 'file', size: f.size, mtime: f.lastModified });
        } catch {
          out.push({ path, kind: 'file', size: 0, mtime: 0 });
        }
      }
    }
  };
  try {
    await walk(await projectDir(name), '');
  } catch { /* project dir gone */ }
  return out;
}

export async function readProjectBytes(
  name: string,
  relPath: string
): Promise<Uint8Array | null> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(name), parts.slice(0, -1));
  return readBytesFile(dir, parts[parts.length - 1]);
}

export async function readProjectFilePrefix(
  name: string,
  relPath: string,
  maxBytes: number
): Promise<Uint8Array | null> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(name), parts.slice(0, -1));
  try {
    const handle = await dir.getFileHandle(parts[parts.length - 1]);
    const file = await handle.getFile();
    const limit = Number.isFinite(maxBytes) ? Math.max(0, Math.floor(maxBytes)) : 0;
    return new Uint8Array(await file.slice(0, limit).arrayBuffer());
  } catch {
    return null;
  }
}

export async function writeProjectBytes(
  name: string,
  relPath: string,
  data: Uint8Array
): Promise<void> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(name), parts.slice(0, -1), true);
  await writeFileAtomic(dir, parts[parts.length - 1], data);
}

export async function createProjectDirEntry(
  name: string,
  relPath: string
): Promise<void> {
  await subDir(await projectDir(name), relPath.split('/'), true);
}

export async function deleteProjectEntry(
  name: string,
  relPath: string
): Promise<void> {
  const parts = relPath.split('/');
  const dir = await subDir(await projectDir(name), parts.slice(0, -1));
  await dir.removeEntry(parts[parts.length - 1], { recursive: true });
}

/** Rename/move an entry (file or directory) within the project. */
export async function renameProjectEntry(
  name: string,
  oldRel: string,
  newRel: string
): Promise<void> {
  const root = await projectDir(name);
  const copyRec = async (from: string[], to: string[]): Promise<boolean> => {
    // File?
    try {
      const fromDir = await subDir(root, from.slice(0, -1));
      const fh = await fromDir.getFileHandle(from[from.length - 1]);
      const bytes = new Uint8Array(await (await fh.getFile()).arrayBuffer());
      await writeProjectBytes(name, to.join('/'), bytes);
      return true;
    } catch { /* not a file: fall through to directory copy */ }
    const fromDir = await subDir(root, from);
    await subDir(root, to, true);
    for await (const handle of (fromDir as any).values()) {
      const child = handle as FileSystemHandle;
      await copyRec([...from, child.name], [...to, child.name]);
    }
    return true;
  };
  await copyRec(oldRel.split('/'), newRel.split('/'));
  await deleteProjectEntry(name, oldRel);
}

export interface ImportResult {
  name: string;
  manifest: ProjectManifest;
  hasManifest: boolean;
}

/** Resolve current and older demo include member layouts. */
function findIncludeEntry(
  inc: { dir: string; name: string },
  byName: Map<string, ZipEntry>,
): { entry: ZipEntry; dir: string; legacy: boolean } | null {
  const rawDir = inc.dir.replace(/^\/+|\/+$/g, '');
  // The exact current-format path wins: "include" may itself be part of
  // a legitimate directory name, not necessarily a legacy prefix.
  const current = byName.get(includeRelPath(rawDir, inc.name));
  if (current) return { entry: current, dir: rawDir, legacy: false };
  const normalizedDir = rawDir.replace(/^include\//, '');
  const candidate = !rawDir || rawDir === '.' ? inc.name : `${rawDir}/${inc.name}`;
  const legacy = byName.get(candidate);
  if (legacy) return { entry: legacy, dir: normalizedDir || '.', legacy: true };
  return null;
}

/**
 * Import a zip as a new project. A zip carrying what-project.json at its
 * root restores manifest + files; other safe entries outside build/ are
 * preserved as project files. Manifest-less zips also adopt HDL files as sources.
 */
export async function importProjectZip(
  zipBytes: Uint8Array,
  fallbackName: string,
  createdWith: string
): Promise<ImportResult> {
  const entries = await readZip(zipBytes);
  const byName = new Map(entries.map((e) => [e.name.replace(/^\.\//, ''), e]));
  const handledEntries = new Set<string>();
  const dec = new TextDecoder();
  const manifestEntry = byName.get(MANIFEST_FILE);
  if (manifestEntry) handledEntries.add(manifestEntry.name);
  let name = fallbackName;
  let manifest: ProjectManifest | null = null;
  if (manifestEntry) {
    try {
      const parsed = manifestFromRaw(JSON.parse(dec.decode(manifestEntry.data)));
      if (parsed.name) name = parsed.name;
      manifest = parsed;
    } catch { manifest = null; }
  }
  if (!isValidProjectName(name)) {
    name = name.replace(/[^A-Za-z0-9 _.-]+/g, '-').replace(/^\.+/, '') || 'imported';
  }
  const existing = await listProjects();
  if (existing.some((p) => p.name === name)) {
    let n = 2;
    while (existing.some((p) => p.name === `${name}-${n}`)) n++;
    name = `${name}-${n}`;
  }
  const created = await createProject(name, createdWith);
  const m = manifest ?? created;
  m.name = name;
  if (manifest) {
    // Restore manifest-declared files that the zip actually carries.
    const kept: string[] = [];
    for (const f of m.files) {
      const e = byName.get(srcRelPath(f)) ?? byName.get(f);
      if (e) {
        await writeProjectBytes(name, srcRelPath(f), e.data);
        kept.push(f);
        handledEntries.add(e.name);
      }
    }
    m.files = kept;
    const keptInc: Array<{ dir: string; name: string }> = [];
    for (const inc of m.includeFiles) {
      const resolved = findIncludeEntry(inc, byName);
      if (resolved) {
        const canonicalInc = { dir: resolved.dir, name: inc.name };
        await writeProjectBytes(name, includeRelPath(canonicalInc.dir, canonicalInc.name), resolved.entry.data);
        keptInc.push(canonicalInc);
        // Keep legacy members at their original paths in the safe-entry pass.
        if (!resolved.legacy) handledEntries.add(resolved.entry.name);
      }
    }
    m.includeFiles = keptInc;
    // A root Makefile in the zip is restored to the project root,
    // where the shell's make and the button delegation look.
    const mkEntry = byName.get('Makefile') ?? byName.get('makefile');
    if (mkEntry) {
      await writeProjectFile(name, 'Makefile', dec.decode(mkEntry.data));
      handledEntries.add(mkEntry.name);
    }
  } else {
    // Manifest-less: adopt every source-looking file by basename.
    const seen = new Set<string>();
    for (const e of entries) {
      const sourcePath = e.name.replace(/\\/g, '/').replace(/^(?:\.\/)+/, '');
      if (sourcePath.startsWith('build/')) continue;
      const base = sourcePath.split('/').pop() ?? '';
      if (!/\.(v|sv|vh|svh)$/i.test(base) || seen.has(base)) continue;
      seen.add(base);
      await writeProjectFile(name, srcRelPath(base), dec.decode(e.data));
      m.files.push(base);
      handledEntries.add(e.name);
    }
  }
  // Preserve all remaining safe project files with their original paths.
  // This also keeps arbitrary binary assets and future file types intact.
  const restoredPaths = new Set<string>();
  for (const e of entries) {
    const path = e.name.replace(/\\/g, '/').replace(/^(?:\.\/)+/, '');
    const parts = path.split('/');
    if (!path || path.startsWith('/') || /^[A-Za-z]:/.test(parts[0]) ||
        parts.some((part) => !part || part === '.' || part === '..') ||
        path === MANIFEST_FILE || path.startsWith('build/') ||
        handledEntries.has(e.name) || restoredPaths.has(path)) continue;
    await writeProjectBytes(name, path, e.data);
    // Read back before declaring the import complete: a make run
    // started immediately after import must see every file (the
    // shell hydrates from OPFS), so a write that has not landed
    // yet is retried once and then named, not raced.
    let landed = await readProjectFileBytes(name, path);
    if (!landed || landed.byteLength !== e.data.byteLength) {
      await writeProjectBytes(name, path, e.data);
      landed = await readProjectFileBytes(name, path);
    }
    if (!landed || landed.byteLength !== e.data.byteLength) {
      throw new Error(
        `import did not land ${path} (${landed?.byteLength ?? 'missing'} of ${e.data.byteLength} bytes)`,
      );
    }
    restoredPaths.add(path);
  }
  await saveManifest(name, m);
  return { name, manifest: m, hasManifest: !!manifest };
}
