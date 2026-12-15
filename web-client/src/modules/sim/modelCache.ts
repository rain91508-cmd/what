// OPFS cache for Verilator-compiled simulation models (phase 1, grill G5).
//
// Layout (sibling of projects/, kdb/, wave_cache/ — cross-project, never
// exported in project zips):
//   model-cache/<sha256-key>/sim.wasm
//   model-cache/<sha256-key>/meta.json   {key, bytes, createdAt, lastUsed, ...}
//
// The cache is an optimization only: every failure (no OPFS, quota, corrupt
// entry) degrades to a miss / skipped store, never to a failed compile.
// Default-on with a hard byte cap; eviction is LRU by meta.lastUsed.

export const MODEL_CACHE_ROOT = 'model-cache';
export const MODEL_CACHE_CAP_BYTES = 256 * 1024 * 1024;
const WASM_FILE = 'sim.wasm';
const KDB_FILE = 'design.kdb';
/** Converter revision; a mismatch regenerates the KDB only (K1). */
export const KDB_CACHE_VERSION = 'verilator-json-1';
const META_FILE = 'meta.json';
const KEY_RE = /^[a-f0-9]{64}$/;

export interface ModelCacheMeta {
  key: string;
  /** sim.wasm size in bytes. */
  bytes: number;
  createdAt: number;
  lastUsed: number;
  /** Caller context (top, toolchain pins, ...) for debugging; not interpreted. */
  [extra: string]: unknown;
}

export interface ModelCacheStats {
  entries: number;
  bytes: number;
  capBytes: number;
}

async function cacheDir(create = false): Promise<FileSystemDirectoryHandle | null> {
  try {
    if (!navigator.storage?.getDirectory) return null;
    const root = await navigator.storage.getDirectory();
    return await root.getDirectoryHandle(MODEL_CACHE_ROOT, { create });
  } catch {
    return null;
  }
}

async function readMeta(dir: FileSystemDirectoryHandle): Promise<ModelCacheMeta | null> {
  try {
    const fh = await dir.getFileHandle(META_FILE);
    const parsed = JSON.parse(await (await fh.getFile()).text()) as ModelCacheMeta;
    if (typeof parsed?.bytes !== 'number' || typeof parsed?.lastUsed !== 'number') return null;
    return parsed;
  } catch {
    return null;
  }
}

/** Write via temp file + rename where OPFS supports it (projectStore idiom). */
async function writeFileAtomic(
  dir: FileSystemDirectoryHandle,
  name: string,
  data: Uint8Array | string,
): Promise<void> {
  const tmpName = `${name}.tmp-${Date.now()}-${Math.floor(Math.random() * 1e9)}`;
  const tmp = await dir.getFileHandle(tmpName, { create: true });
  const writable = await tmp.createWritable();
  await writable.write(data as any);
  await writable.close();
  try {
    await (tmp as any).move(name);
  } catch {
    const fh = await dir.getFileHandle(name, { create: true });
    const w2 = await fh.createWritable();
    await w2.write(await (await tmp.getFile()).arrayBuffer());
    await w2.close();
    await dir.removeEntry(tmpName).catch(() => undefined);
  }
}

async function listEntries(
  dir: FileSystemDirectoryHandle,
): Promise<Array<{ key: string; meta: ModelCacheMeta | null; bytes: number }>> {
  const entries: Array<{ key: string; meta: ModelCacheMeta | null; bytes: number }> = [];
  for await (const entry of (dir as any).values()) {
    if (entry.kind !== 'directory' || !KEY_RE.test(entry.name)) continue;
    const meta = await readMeta(entry as FileSystemDirectoryHandle);
    let bytes = (meta?.bytes ?? 0) + (typeof meta?.kdbBytes === 'number' ? meta.kdbBytes : 0);
    if (!meta) {
      // Corrupt/partial entry: size it from the wasm file so eviction can
      // still account for (and eventually reclaim) it.
      try {
        const fh = await (entry as FileSystemDirectoryHandle).getFileHandle(WASM_FILE);
        bytes = (await fh.getFile()).size;
      } catch {
        bytes = 0;
      }
    }
    entries.push({ key: entry.name, meta, bytes });
  }
  return entries;
}

/**
 * Look up a compiled model. Returns null on any miss/failure. A hit refreshes
 * lastUsed (best-effort) so LRU eviction tracks real use.
 */
export async function getCachedModel(key: string): Promise<Uint8Array | null> {
  if (!KEY_RE.test(key)) return null;
  try {
    const dir = await cacheDir(false);
    if (!dir) return null;
    const entryDir = await dir.getDirectoryHandle(key, { create: false });
    const fh = await entryDir.getFileHandle(WASM_FILE);
    const wasm = new Uint8Array(await (await fh.getFile()).arrayBuffer());
    if (!wasm.byteLength) return null;
    const meta = await readMeta(entryDir);
    if (meta && meta.bytes !== wasm.byteLength) return null; // torn entry
    if (meta) {
      meta.lastUsed = Date.now();
      await writeFileAtomic(entryDir, META_FILE, JSON.stringify(meta)).catch(() => undefined);
    }
    return wasm;
  } catch {
    return null;
  }
}

/**
 * Store a compiled model, then evict least-recently-used entries until the
 * cache is within cap. Returns false (non-fatally) if storage is unavailable
 * or the model alone exceeds the cap. A failed store never leaves a partial
 * entry behind: sim.wasm lands via temp+rename and meta.json is written last,
 * so an interrupted store reads as a miss (size mismatch / missing meta).
 */
export async function putCachedModel(
  key: string,
  wasm: Uint8Array,
  extra: Record<string, unknown> = {},
  capBytes: number = MODEL_CACHE_CAP_BYTES,
): Promise<boolean> {
  if (!KEY_RE.test(key) || !wasm.byteLength || wasm.byteLength > capBytes) return false;
  try {
    const dir = await cacheDir(true);
    if (!dir) return false;
    const entryDir = await dir.getDirectoryHandle(key, { create: true });
    const previous = await readMeta(entryDir);
    const now = Date.now();
    await writeFileAtomic(entryDir, WASM_FILE, wasm);
    const meta: ModelCacheMeta = {
      ...extra,
      key,
      bytes: wasm.byteLength,
      createdAt: previous?.createdAt ?? now,
      lastUsed: now,
    };
    await writeFileAtomic(entryDir, META_FILE, JSON.stringify(meta));
    await evict(dir, capBytes, key);
    return true;
  } catch {
    return false;
  }
}

async function evict(
  dir: FileSystemDirectoryHandle,
  capBytes: number,
  keepKey: string,
): Promise<void> {
  const entries = await listEntries(dir);
  let total = entries.reduce((sum, e) => sum + e.bytes, 0);
  if (total <= capBytes) return;
  // Oldest lastUsed first; entries without meta are evicted before all others.
  const sorted = entries
    .filter((e) => e.key !== keepKey)
    .sort((a, b) => (a.meta?.lastUsed ?? 0) - (b.meta?.lastUsed ?? 0));
  for (const entry of sorted) {
    if (total <= capBytes) break;
    await dir.removeEntry(entry.key, { recursive: true }).catch(() => undefined);
    total -= entry.bytes;
  }
}

/** Remove one entry (or, with no key, the whole cache). Non-fatal. */
export async function clearModelCache(key?: string): Promise<void> {
  try {
    if (!navigator.storage?.getDirectory) return;
    const root = await navigator.storage.getDirectory();
    if (key) {
      if (!KEY_RE.test(key)) return;
      const dir = await root.getDirectoryHandle(MODEL_CACHE_ROOT, { create: false });
      await dir.removeEntry(key, { recursive: true });
    } else {
      await root.removeEntry(MODEL_CACHE_ROOT, { recursive: true });
    }
  } catch {
    // Already gone / OPFS unavailable: clearing is best-effort.
  }
}

export async function modelCacheStats(
  capBytes: number = MODEL_CACHE_CAP_BYTES,
): Promise<ModelCacheStats> {
  try {
    const dir = await cacheDir(false);
    if (!dir) return { entries: 0, bytes: 0, capBytes };
    const entries = await listEntries(dir);
    return {
      entries: entries.length,
      bytes: entries.reduce((sum, e) => sum + e.bytes, 0),
      capBytes,
    };
  } catch {
    return { entries: 0, bytes: 0, capBytes };
  }
}

/** KDB generated alongside the model (K1), same cache entry/hash. */
export async function getCachedKdb(key: string): Promise<Uint8Array | null> {
  if (!KEY_RE.test(key)) return null;
  try {
    const dir = await cacheDir(false);
    if (!dir) return null;
    const entryDir = await dir.getDirectoryHandle(key, { create: false });
    const meta = await readMeta(entryDir);
    if (!meta || meta.kdbVersion !== KDB_CACHE_VERSION) return null;
    const fh = await entryDir.getFileHandle(KDB_FILE);
    const kdb = new Uint8Array(await (await fh.getFile()).arrayBuffer());
    if (!kdb.byteLength || meta.kdbBytes !== kdb.byteLength) return null;
    return kdb;
  } catch {
    return null;
  }
}

/** Store the KDB beside sim.wasm; meta updated last. Non-fatal. */
export async function putCachedKdb(key: string, kdb: Uint8Array): Promise<boolean> {
  if (!KEY_RE.test(key) || !kdb.byteLength) return false;
  try {
    const dir = await cacheDir(true);
    if (!dir) return false;
    const entryDir = await dir.getDirectoryHandle(key, { create: true });
    await writeFileAtomic(entryDir, KDB_FILE, kdb);
    const meta = (await readMeta(entryDir)) ?? {
      key, bytes: 0, createdAt: Date.now(), lastUsed: Date.now(),
    };
    meta.kdbBytes = kdb.byteLength;
    meta.kdbVersion = KDB_CACHE_VERSION;
    meta.lastUsed = Date.now();
    await writeFileAtomic(entryDir, META_FILE, JSON.stringify(meta));
    return true;
  } catch {
    return false;
  }
}
