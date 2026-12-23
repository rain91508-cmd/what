// OPFS cache for browser-rustc rlib outputs (phase 2).
//
// Layout (sibling of model-cache/ — cross-project, never exported
// in project zips):
//   rlib-cache/<sha256-key>/output.rlib
//   rlib-cache/<sha256-key>/meta.json  {key, bytes, createdAt, lastUsed, ...}
//
// Clones the modelCache pattern: the cache is an optimization only —
// every failure (no OPFS, quota, corrupt/torn entry) degrades to a
// miss / skipped store, never to a failed compile. meta.json is
// written last, so an interrupted store (missing meta, or a size
// mismatch against it) reads as a miss. Default-on with a hard byte
// cap; eviction is LRU by meta.lastUsed.

export const RLIB_CACHE_ROOT = 'rlib-cache';
export const RLIB_CACHE_CAP_BYTES = 256 * 1024 * 1024;
const RLIB_FILE = 'output.rlib';
const META_FILE = 'meta.json';
const KEY_RE = /^[a-f0-9]{64}$/;

export interface RlibCacheMeta {
  key: string;
  /** output.rlib size in bytes. */
  bytes: number;
  createdAt: number;
  lastUsed: number;
  /** Caller context (crate, rustc version, ...) for debugging; not interpreted. */
  [extra: string]: unknown;
}

export interface RlibCacheStats {
  entries: number;
  bytes: number;
  capBytes: number;
}

/**
 * SHA-256 cache key over length-prefixed fields, so no field
 * boundary can alias another field's content. `args` is the
 * normalized rustc argv (caller strips the -o value); `files` are
 * the input bytes the output depends on (crate-root + sibling .rs
 * sources, extern/-L rlibs), sorted by path here so caller order
 * does not matter.
 */
export async function rlibCacheKey(input: {
  rustcVersion: string;
  args: string[];
  files: Array<[string, Uint8Array]>;
}): Promise<string> {
  const enc = new TextEncoder();
  const chunks: Uint8Array[] = [];
  const push = (data: Uint8Array) => {
    const len = new Uint8Array(8);
    new DataView(len.buffer).setBigUint64(0, BigInt(data.byteLength), true);
    chunks.push(len, data);
  };
  push(enc.encode('what-rlib-cache-1'));
  push(enc.encode(input.rustcVersion));
  for (const arg of input.args) push(enc.encode(arg));
  push(enc.encode('--files--'));
  const sorted = [...input.files].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  for (const [path, data] of sorted) {
    push(enc.encode(path));
    push(data);
  }
  const total = chunks.reduce((sum, c) => sum + c.byteLength, 0);
  const buf = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    buf.set(c, off);
    off += c.byteLength;
  }
  const digest = await crypto.subtle.digest('SHA-256', buf as BufferSource);
  return [...new Uint8Array(digest)]
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('');
}

async function cacheDir(create = false): Promise<FileSystemDirectoryHandle | null> {
  try {
    if (!navigator.storage?.getDirectory) return null;
    const root = await navigator.storage.getDirectory();
    return await root.getDirectoryHandle(RLIB_CACHE_ROOT, { create });
  } catch {
    return null;
  }
}

async function readMeta(dir: FileSystemDirectoryHandle): Promise<RlibCacheMeta | null> {
  try {
    const fh = await dir.getFileHandle(META_FILE);
    const parsed = JSON.parse(await (await fh.getFile()).text()) as RlibCacheMeta;
    if (typeof parsed?.bytes !== 'number' || typeof parsed?.lastUsed !== 'number') return null;
    return parsed;
  } catch {
    return null;
  }
}

/** Write via temp file + rename where OPFS supports it (modelCache idiom). */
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
): Promise<Array<{ key: string; meta: RlibCacheMeta | null; bytes: number }>> {
  const entries: Array<{ key: string; meta: RlibCacheMeta | null; bytes: number }> = [];
  for await (const entry of (dir as any).values()) {
    if (entry.kind !== 'directory' || !KEY_RE.test(entry.name)) continue;
    const meta = await readMeta(entry as FileSystemDirectoryHandle);
    let bytes = meta?.bytes ?? 0;
    if (!meta) {
      // Corrupt/partial entry: size it from the rlib file so eviction
      // can still account for (and eventually reclaim) it.
      try {
        const fh = await (entry as FileSystemDirectoryHandle).getFileHandle(RLIB_FILE);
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
 * Look up a cached rlib. Returns null on any miss/failure — including
 * a torn entry (meta.json missing, since it is written last, or its
 * recorded size disagreeing with the stored bytes). A hit refreshes
 * lastUsed (best-effort) so LRU eviction tracks real use.
 */
export async function getCachedRlib(key: string): Promise<Uint8Array | null> {
  if (!KEY_RE.test(key)) return null;
  try {
    const dir = await cacheDir(false);
    if (!dir) return null;
    const entryDir = await dir.getDirectoryHandle(key, { create: false });
    const meta = await readMeta(entryDir);
    if (!meta) return null; // torn entry: meta lands last
    const fh = await entryDir.getFileHandle(RLIB_FILE);
    const rlib = new Uint8Array(await (await fh.getFile()).arrayBuffer());
    if (!rlib.byteLength || meta.bytes !== rlib.byteLength) return null;
    meta.lastUsed = Date.now();
    await writeFileAtomic(entryDir, META_FILE, JSON.stringify(meta)).catch(() => undefined);
    return rlib;
  } catch {
    return null;
  }
}

/**
 * Store an rlib, then evict least-recently-used entries until the
 * cache is within cap. Returns false (non-fatally) if storage is
 * unavailable or the rlib alone exceeds the cap. A failed store
 * never leaves a usable partial entry behind: output.rlib lands via
 * temp+rename and meta.json is written last, so an interrupted store
 * reads as a miss.
 */
export async function putCachedRlib(
  key: string,
  rlib: Uint8Array,
  extra: Record<string, unknown> = {},
  capBytes: number = RLIB_CACHE_CAP_BYTES,
): Promise<boolean> {
  if (!KEY_RE.test(key) || !rlib.byteLength || rlib.byteLength > capBytes) return false;
  try {
    const dir = await cacheDir(true);
    if (!dir) return false;
    const entryDir = await dir.getDirectoryHandle(key, { create: true });
    const previous = await readMeta(entryDir);
    const now = Date.now();
    await writeFileAtomic(entryDir, RLIB_FILE, rlib);
    const meta: RlibCacheMeta = {
      ...extra,
      key,
      bytes: rlib.byteLength,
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
export async function clearRlibCache(key?: string): Promise<void> {
  try {
    if (!navigator.storage?.getDirectory) return;
    const root = await navigator.storage.getDirectory();
    if (key) {
      if (!KEY_RE.test(key)) return;
      const dir = await root.getDirectoryHandle(RLIB_CACHE_ROOT, { create: false });
      await dir.removeEntry(key, { recursive: true });
    } else {
      await root.removeEntry(RLIB_CACHE_ROOT, { recursive: true });
    }
  } catch {
    // Already gone / OPFS unavailable: clearing is best-effort.
  }
}

export async function rlibCacheStats(
  capBytes: number = RLIB_CACHE_CAP_BYTES,
): Promise<RlibCacheStats> {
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
