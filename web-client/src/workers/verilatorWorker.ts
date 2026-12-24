/// <reference lib="webworker" />
// Verilator toolchain worker: one task at a time (verilate / clang / runSim).
// Toolchain packages are lazy dynamic imports from the pinned CDN URLs
// (yosysWorker precedent), overridable per-message via toolchainBase for
// local E2E/mirrors. Cancel = terminate() from the wrapper; there is no
// cancel message. Protocol types live in modules/sim/verilatorToolchain.ts.
import {
  CLANG_VERSION,
  TOOLCHAIN_CDN_BASE,
  VERILATOR_WASM_VERSION,
  type VerilatorWorkerEvent,
  type VerilatorWorkerRequest,
  type VerilatorWorkerResult,
} from '../modules/sim/verilatorToolchain';
import { convertVerilatorJsonToKdb } from '../modules/sim/verilatorKdb';
import {
  SMT_BRIDGE_MAX_PAYLOAD,
  SMT_STATE_CLOSED,
  SMT_STATE_ERROR,
  SMT_STATE_REQUEST,
  SMT_STATE_RESPONSE,
  smtBridgeControl,
  smtBridgePayload,
} from '../modules/sim/smtBridgeProtocol';

const decoder = new TextDecoder();
const encoder = new TextEncoder();

// ---------------------------------------------------------------------------
// Toolchain loading (memoised per worker realm; pool workers stay warm)
// ---------------------------------------------------------------------------

interface VerilatorModule {
  run(options: {
    args: string[];
    files: Record<string, Uint8Array>;
    onStdout?: (chunk: string) => void;
    onStderr?: (chunk: string) => void;
  }): Promise<{
    exitCode: number;
    stdout: string;
    stderr: string;
    filesBytes: Record<string, Uint8Array>;
  }>;
}

type FileTree = { [name: string]: Uint8Array | FileTree };
type RunClang = (
  args: string[],
  files: FileTree,
  options: {
    stdout?: (bytes: Uint8Array | null) => void;
    stderr?: (bytes: Uint8Array | null) => void;
    fetchProgress?: (progress: { totalLength: number; doneLength: number }) => void;
  },
) => Promise<FileTree>;

function verilatorUrl(toolchainBase?: string): string {
  return toolchainBase
    ? `${toolchainBase.replace(/\/?$/, '/')}verilator-wasm/dist/index.mjs`
    : `${TOOLCHAIN_CDN_BASE}verilator-wasm@${VERILATOR_WASM_VERSION}/dist/index.mjs`;
}

function clangUrl(toolchainBase?: string): string {
  return toolchainBase
    ? `${toolchainBase.replace(/\/?$/, '/')}@yowasp/clang/gen/bundle.js`
    : `${TOOLCHAIN_CDN_BASE}@yowasp/clang@${CLANG_VERSION}/gen/bundle.js`;
}

const verilatorCache = new Map<string, Promise<VerilatorModule>>();
const clangCache = new Map<string, Promise<RunClang>>();
const riscvClangCache = new Map<string, Promise<RunClang>>();

/**
 * Firmware-only RISC-V clang (rain91508-cmd/yowasp-clang, served
 * from /riscv-clang/ via the tools-lazy-vN prerelease, not git). The two large artifacts ship gzipped
 * (.gzdata) so every file stays under Cloudflare Pages' 25 MiB
 * limit (llvm.core.wasm is 89 MB raw, 24.2 MiB gzipped); the
 * bundle fetches ./llvm.core.wasm and ./llvm-resources.tar
 * relative to itself through globalThis.fetch (captured at import
 * time), so install a fetch shim before importing it that serves
 * those two URLs from the .gzdata siblings, decompressed.
 * Lazy: nothing here runs until the first riscvClang task; the
 * .gzdata responses carry immutable cache headers (_headers), so
 * later firmware compiles reuse the browser HTTP cache.
 */
const RISCV_GZDATA: Record<string, { gz: string; size: number; type: string }> = {
  'llvm.core.wasm': {
    gz: 'llvm.core.wasm.gzdata', size: 89142508, type: 'application/wasm',
  },
  'llvm-resources.tar': {
    gz: 'llvm-resources.tar.gzdata', size: 28467200,
    type: 'application/octet-stream',
  },
};

function installRiscvFetchShim(): void {
  const scope = globalThis as typeof globalThis & {
    __whatRiscvFetchShim?: boolean;
  };
  if (scope.__whatRiscvFetchShim) return;
  scope.__whatRiscvFetchShim = true;
  const nativeFetch = globalThis.fetch.bind(globalThis);
  globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(
      typeof input === 'string' || input instanceof URL ? String(input) : input.url,
      self.location.href,
    );
    const name = url.pathname.split('/').pop() ?? '';
    const gz = RISCV_GZDATA[name];
    if (gz && url.pathname.includes('/riscv-clang/gen/')) {
      const response = await nativeFetch(new URL(gz.gz, url), init);
      if (!response.ok || !response.body) {
        throw new Error(
          `riscv-clang toolchain fetch failed: ${response.status} ${gz.gz}`);
      }
      const body = response.body.pipeThrough(new DecompressionStream('gzip'));
      return new Response(body, {
        headers: {
          'content-type': gz.type,
          'content-length': String(gz.size),
        },
      });
    }
    return nativeFetch(input, init);
  };
}

function loadRiscvClang(): Promise<RunClang> {
  // Same-origin: the toolchainBase mirror override applies
  // to the CDN packages only, never to /riscv-clang/.
  const url = new URL('/riscv-clang/gen/bundle.js', self.location.origin).href;
  let cached = riscvClangCache.get(url);
  if (!cached) {
    cached = (async () => {
      installRiscvFetchShim();
      const module = (await import(/* @vite-ignore */ url)) as { runClang: RunClang };
      return module.runClang;
    })();
    riscvClangCache.set(url, cached);
  }
  return cached;
}

function loadVerilator(toolchainBase?: string): Promise<VerilatorModule> {
  const url = verilatorUrl(toolchainBase);
  let cached = verilatorCache.get(url);
  if (!cached) {
    cached = (async () => {
      const module = (await import(/* @vite-ignore */ url)) as {
        createVerilator: () => Promise<VerilatorModule>;
      };
      return module.createVerilator();
    })();
    verilatorCache.set(url, cached);
  }
  return cached;
}

function loadClang(toolchainBase?: string): Promise<RunClang> {
  const url = clangUrl(toolchainBase);
  let cached = clangCache.get(url);
  if (!cached) {
    cached = (async () => {
      const module = (await import(/* @vite-ignore */ url)) as { runClang: RunClang };
      return module.runClang;
    })();
    clangCache.set(url, cached);
  }
  return cached;
}

// ---------------------------------------------------------------------------
// VFS helpers (flat Record<path, bytes> <-> YoWASP nested tree)
// ---------------------------------------------------------------------------

function nest(flat: Record<string, Uint8Array>): FileTree {
  const tree: FileTree = {};
  for (const [path, data] of Object.entries(flat)) {
    const parts = path.split('/').filter(Boolean);
    if (!parts.length || parts.some((p) => p === '.' || p === '..')) {
      throw new Error(`invalid toolchain file path: ${path}`);
    }
    let node = tree;
    for (const part of parts.slice(0, -1)) {
      const existing = node[part];
      if (existing instanceof Uint8Array) throw new Error(`file/directory collision: ${path}`);
      if (!existing) node[part] = {};
      node = node[part] as FileTree;
    }
    node[parts[parts.length - 1]] = data;
  }
  return tree;
}

function flatten(tree: FileTree, prefix = '', out: Record<string, Uint8Array> = {}) {
  for (const [name, value] of Object.entries(tree)) {
    const path = prefix ? `${prefix}/${name}` : name;
    if (value instanceof Uint8Array) out[path] = value;
    else if (typeof value === 'string') out[path] = encoder.encode(value);
    else if (value && typeof value === 'object') flatten(value as FileTree, path, out);
  }
  return out;
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) if (a[i] !== b[i]) return false;
  return true;
}

function toTransferable(
  files: Record<string, Uint8Array>,
): { files: Record<string, ArrayBuffer>; transfer: ArrayBuffer[] } {
  const out: Record<string, ArrayBuffer> = {};
  for (const [path, bytes] of Object.entries(files)) {
    out[path] = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    ) as ArrayBuffer;
  }
  return { files: out, transfer: Object.values(out) };
}

// ---------------------------------------------------------------------------
// WASI preview1 shim for runSim: stdout/stderr capture + in-memory preopen
// ---------------------------------------------------------------------------

const ERRNO = {
  SUCCESS: 0,
  BADF: 8,
  EXIST: 20,
  INVAL: 28,
  IO: 29,
  ISDIR: 31,
  NOENT: 44,
  NOMEM: 48,
  NOSYS: 52,
  NOTDIR: 54,
  NOTEMPTY: 55,
  NOTSUP: 58,
  PERM: 63,
  SPIPE: 69,
} as const;

const FILETYPE = { UNKNOWN: 0, CHAR: 2, DIRECTORY: 3, REGULAR: 4 } as const;

interface MemFile {
  /** Backing store; may be larger than `size` (capacity). */
  data: Uint8Array;
  size: number;
  dirty: boolean;
}

interface OpenFd {
  kind: 'stdin' | 'stdout' | 'stderr' | 'preopen' | 'file' | 'dir';
  path: string;
  offset: number;
  append: boolean;
}

class WasiExit extends Error {
  constructor(readonly code: number) {
    super(`proc_exit(${code})`);
  }
}

function normalizePath(base: string, path: string): string | null {
  const parts = (path.startsWith('/') ? path : `${base}/${path}`).split('/');
  const out: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (!out.length) return null; // escapes the preopen
      out.pop();
    } else {
      out.push(part);
    }
  }
  return out.join('/');
}

async function runSim(
  request: VerilatorWorkerRequest,
  post: (event: VerilatorWorkerEvent, transfer?: Transferable[]) => void,
): Promise<VerilatorWorkerResult> {
  const argv = ['sim', ...(request.args ?? [])];
  const files = new Map<string, MemFile>();
  const dirs = new Set<string>(['']);
  const addDirParents = (path: string) => {
    const parts = path.split('/');
    for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
  };
  for (const [path, buffer] of Object.entries(request.files ?? {})) {
    const normalized = normalizePath('', path);
    if (normalized === null || !normalized) continue;
    addDirParents(normalized);
    files.set(normalized, { data: new Uint8Array(buffer), size: buffer.byteLength, dirty: false });
  }
  const fds = new Map<number, OpenFd>([
    [0, { kind: 'stdin', path: '', offset: 0, append: false }],
    [1, { kind: 'stdout', path: '', offset: 0, append: false }],
    [2, { kind: 'stderr', path: '', offset: 0, append: false }],
    [3, { kind: 'preopen', path: '', offset: 0, append: false }],
  ]);
  let nextFd = 4;

  let output = '';
  let stderrText = '';
  const stdoutDecoder = new TextDecoder();
  const stderrDecoder = new TextDecoder();
  let memory: WebAssembly.Memory;
  const view = () => new DataView(memory.buffer);
  const memBytes = (ptr: number, len: number) => new Uint8Array(memory.buffer, ptr, len);
  const readString = (ptr: number, len: number) => decoder.decode(memBytes(ptr, len));

  const ensureCapacity = (file: MemFile, end: number) => {
    if (end <= file.data.byteLength) return;
    const grown = new Uint8Array(Math.max(end, file.data.byteLength * 2, 65536));
    grown.set(file.data);
    file.data = grown;
  };

  const writeFilestat = (buf: number, filetype: number, size: number) => {
    const v = view();
    memBytes(buf, 64).fill(0);
    v.setBigUint64(buf + 0, 1n, true); // dev
    v.setBigUint64(buf + 8, 1n, true); // ino
    v.setUint8(buf + 16, filetype);
    v.setBigUint64(buf + 24, 1n, true); // nlink
    v.setBigUint64(buf + 32, BigInt(size), true);
    const now = BigInt(Date.now()) * 1_000_000n;
    v.setBigUint64(buf + 40, now, true);
    v.setBigUint64(buf + 48, now, true);
    v.setBigUint64(buf + 56, now, true);
  };

  const wasi: Record<string, (...args: any[]) => number> = {
    args_sizes_get(argcPtr, argvBufSizePtr) {
      view().setUint32(argcPtr, argv.length, true);
      view().setUint32(
        argvBufSizePtr,
        argv.reduce((sum, a) => sum + encoder.encode(a).byteLength + 1, 0),
        true,
      );
      return ERRNO.SUCCESS;
    },
    args_get(argvPtr, bufPtr) {
      let cursor = bufPtr;
      argv.forEach((arg, i) => {
        view().setUint32(argvPtr + i * 4, cursor, true);
        const bytes = encoder.encode(arg);
        memBytes(cursor, bytes.byteLength + 1).set([...bytes, 0]);
        cursor += bytes.byteLength + 1;
      });
      return ERRNO.SUCCESS;
    },
    environ_sizes_get(countPtr, sizePtr) {
      view().setUint32(countPtr, 0, true);
      view().setUint32(sizePtr, 0, true);
      return ERRNO.SUCCESS;
    },
    environ_get() {
      return ERRNO.SUCCESS;
    },
    clock_res_get(_id, resultPtr) {
      view().setBigUint64(resultPtr, 1000n, true);
      return ERRNO.SUCCESS;
    },
    clock_time_get(id, _precision, resultPtr) {
      const ns =
        id === 0
          ? BigInt(Date.now()) * 1_000_000n
          : BigInt(Math.round(performance.now() * 1e6));
      view().setBigUint64(resultPtr, ns, true);
      return ERRNO.SUCCESS;
    },
    random_get(buf, len) {
      crypto.getRandomValues(memBytes(buf, len));
      return ERRNO.SUCCESS;
    },
    sched_yield() {
      return ERRNO.SUCCESS;
    },
    proc_exit(code) {
      throw new WasiExit(code);
    },
    proc_raise() {
      return ERRNO.NOSYS;
    },
    poll_oneoff(inPtr, outPtr, nsubscriptions, neventsPtr) {
      // No blocking sources in the sim: report every subscription ready.
      for (let i = 0; i < nsubscriptions; i++) {
        const sub = inPtr + i * 48;
        const event = outPtr + i * 32;
        memBytes(event, 32).fill(0);
        view().setBigUint64(event, view().getBigUint64(sub, true), true); // userdata
        view().setUint16(event + 8, ERRNO.SUCCESS, true);
        view().setUint8(event + 10, view().getUint8(sub + 8)); // type
      }
      view().setUint32(neventsPtr, nsubscriptions, true);
      return ERRNO.SUCCESS;
    },

    fd_prestat_get(fd, buf) {
      if (fd !== 3) return ERRNO.BADF;
      view().setUint8(buf, 0); // prestat type: dir
      view().setUint32(buf + 4, 1, true); // name "." length
      return ERRNO.SUCCESS;
    },
    fd_prestat_dir_name(fd, pathPtr, len) {
      if (fd !== 3) return ERRNO.BADF;
      memBytes(pathPtr, Math.min(len, 1)).set(encoder.encode('.'));
      return ERRNO.SUCCESS;
    },
    fd_fdstat_get(fd, buf) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      memBytes(buf, 24).fill(0);
      const filetype =
        entry.kind === 'file'
          ? FILETYPE.REGULAR
          : entry.kind === 'dir' || entry.kind === 'preopen'
            ? FILETYPE.DIRECTORY
            : FILETYPE.CHAR;
      view().setUint8(buf, filetype);
      view().setUint16(buf + 2, entry.append ? 1 : 0, true);
      view().setBigUint64(buf + 8, 0xffffffffffffffffn, true); // rights base
      view().setBigUint64(buf + 16, 0xffffffffffffffffn, true); // rights inheriting
      return ERRNO.SUCCESS;
    },
    fd_fdstat_set_flags() {
      return ERRNO.SUCCESS;
    },
    fd_filestat_get(fd, buf) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      if (entry.kind === 'file') {
        writeFilestat(buf, FILETYPE.REGULAR, files.get(entry.path)?.size ?? 0);
      } else if (entry.kind === 'dir' || entry.kind === 'preopen') {
        writeFilestat(buf, FILETYPE.DIRECTORY, 0);
      } else {
        writeFilestat(buf, FILETYPE.CHAR, 0);
      }
      return ERRNO.SUCCESS;
    },
    fd_filestat_set_size(fd, sizeBig) {
      const entry = fds.get(fd);
      if (!entry || entry.kind !== 'file') return ERRNO.BADF;
      const file = files.get(entry.path);
      if (!file) return ERRNO.BADF;
      const size = Number(sizeBig);
      ensureCapacity(file, size);
      if (size > file.size) file.data.fill(0, file.size, size);
      file.size = size;
      file.dirty = true;
      return ERRNO.SUCCESS;
    },
    fd_filestat_set_times() {
      return ERRNO.SUCCESS;
    },
    fd_advise() {
      return ERRNO.SUCCESS;
    },
    fd_allocate() {
      return ERRNO.SUCCESS;
    },
    fd_datasync() {
      return ERRNO.SUCCESS;
    },
    fd_sync() {
      return ERRNO.SUCCESS;
    },
    fd_close(fd) {
      if (!fds.has(fd)) return ERRNO.BADF;
      if (fd > 3) fds.delete(fd);
      return ERRNO.SUCCESS;
    },
    fd_renumber(from, to) {
      const entry = fds.get(from);
      if (!entry) return ERRNO.BADF;
      fds.set(to, entry);
      if (from !== to) fds.delete(from);
      return ERRNO.SUCCESS;
    },
    fd_seek(fd, offsetBig, whence, newOffsetPtr) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      if (entry.kind !== 'file') return ERRNO.SPIPE;
      const offset = Number(BigInt.asIntN(64, offsetBig));
      const size = files.get(entry.path)?.size ?? 0;
      const base = whence === 0 ? 0 : whence === 1 ? entry.offset : size;
      entry.offset = Math.max(0, base + offset);
      view().setBigUint64(newOffsetPtr, BigInt(entry.offset), true);
      return ERRNO.SUCCESS;
    },
    fd_tell(fd, resultPtr) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      view().setBigUint64(resultPtr, BigInt(entry.offset), true);
      return ERRNO.SUCCESS;
    },
    fd_read(fd, iovs, iovsLen, nreadPtr) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      if (entry.kind !== 'file') {
        view().setUint32(nreadPtr, 0, true); // stdin/stdout/stderr: EOF
        return ERRNO.SUCCESS;
      }
      const file = files.get(entry.path);
      if (!file) return ERRNO.BADF;
      let total = 0;
      for (let i = 0; i < iovsLen; i++) {
        const ptr = view().getUint32(iovs + i * 8, true);
        const len = view().getUint32(iovs + i * 8 + 4, true);
        const available = Math.max(0, file.size - entry.offset);
        const count = Math.min(len, available);
        if (count > 0) {
          memBytes(ptr, count).set(file.data.subarray(entry.offset, entry.offset + count));
          entry.offset += count;
          total += count;
        }
        if (count < len) break;
      }
      view().setUint32(nreadPtr, total, true);
      return ERRNO.SUCCESS;
    },
    fd_pread(fd, iovs, iovsLen, offsetBig, nreadPtr) {
      const entry = fds.get(fd);
      if (!entry || entry.kind !== 'file') return ERRNO.BADF;
      const saved = entry.offset;
      entry.offset = Number(offsetBig);
      const rc = wasi.fd_read(fd, iovs, iovsLen, nreadPtr);
      entry.offset = saved;
      return rc;
    },
    fd_write(fd, iovs, iovsLen, nwrittenPtr) {
      const entry = fds.get(fd);
      if (!entry) return ERRNO.BADF;
      let total = 0;
      for (let i = 0; i < iovsLen; i++) {
        const ptr = view().getUint32(iovs + i * 8, true);
        const len = view().getUint32(iovs + i * 8 + 4, true);
        const chunk = memBytes(ptr, len).slice();
        total += len;
        if (entry.kind === 'stdout' || entry.kind === 'stderr') {
          const text = (entry.kind === 'stdout' ? stdoutDecoder : stderrDecoder).decode(chunk, {
            stream: true,
          });
          if (entry.kind === 'stdout') output += text;
          else stderrText += text;
          if (text) post({ id: request.id, type: 'log', stream: entry.kind, text });
        } else if (entry.kind === 'file') {
          const file = files.get(entry.path);
          if (!file) return ERRNO.BADF;
          if (entry.append) entry.offset = file.size;
          ensureCapacity(file, entry.offset + len);
          file.data.set(chunk, entry.offset);
          entry.offset += len;
          file.size = Math.max(file.size, entry.offset);
          file.dirty = true;
        } else {
          return ERRNO.BADF;
        }
      }
      view().setUint32(nwrittenPtr, total, true);
      return ERRNO.SUCCESS;
    },
    fd_pwrite(fd, iovs, iovsLen, offsetBig, nwrittenPtr) {
      const entry = fds.get(fd);
      if (!entry || entry.kind !== 'file') return ERRNO.BADF;
      const saved = entry.offset;
      const append = entry.append;
      entry.append = false;
      entry.offset = Number(offsetBig);
      const rc = wasi.fd_write(fd, iovs, iovsLen, nwrittenPtr);
      entry.offset = saved;
      entry.append = append;
      return rc;
    },
    fd_readdir(fd, buf, bufLen, cookieBig, bufUsedPtr) {
      const entry = fds.get(fd);
      if (!entry || (entry.kind !== 'dir' && entry.kind !== 'preopen')) return ERRNO.BADF;
      const prefix = entry.path ? `${entry.path}/` : '';
      const names: Array<{ name: string; type: number }> = [
        { name: '.', type: FILETYPE.DIRECTORY },
        { name: '..', type: FILETYPE.DIRECTORY },
      ];
      const seen = new Set<string>();
      for (const path of [...dirs, ...files.keys()]) {
        if (!path.startsWith(prefix) || path === entry.path) continue;
        const rest = path.slice(prefix.length);
        if (!rest) continue;
        const name = rest.split('/')[0];
        if (seen.has(name)) continue;
        seen.add(name);
        names.push({
          name,
          type: rest.includes('/') || dirs.has(prefix + name)
            ? FILETYPE.DIRECTORY
            : FILETYPE.REGULAR,
        });
      }
      const cookie = Number(cookieBig);
      let used = 0;
      for (let i = cookie; i < names.length; i++) {
        const nameBytes = encoder.encode(names[i].name);
        const recordLen = 24 + nameBytes.byteLength;
        if (used + recordLen > bufLen) {
          // Partial record: wasi-libc retries with a bigger buffer/cookie.
          const room = bufLen - used;
          if (room > 0) {
            const header = new Uint8Array(24);
            const hv = new DataView(header.buffer);
            hv.setBigUint64(0, BigInt(i + 1), true);
            hv.setBigUint64(8, BigInt(i + 1), true);
            hv.setUint32(16, nameBytes.byteLength, true);
            hv.setUint8(20, names[i].type);
            memBytes(buf + used, Math.min(room, 24)).set(header.subarray(0, Math.min(room, 24)));
            if (room > 24) {
              memBytes(buf + used + 24, room - 24).set(nameBytes.subarray(0, room - 24));
            }
            used = bufLen;
          }
          break;
        }
        const at = buf + used;
        memBytes(at, 24).fill(0);
        view().setBigUint64(at, BigInt(i + 1), true); // d_next
        view().setBigUint64(at + 8, BigInt(i + 1), true); // d_ino
        view().setUint32(at + 16, nameBytes.byteLength, true);
        view().setUint8(at + 20, names[i].type);
        memBytes(at + 24, nameBytes.byteLength).set(nameBytes);
        used += recordLen;
      }
      view().setUint32(bufUsedPtr, used, true);
      return ERRNO.SUCCESS;
    },

    // fs_rights_base/inheriting are i64 (BigInt in the JS ABI): 9 args total.
    path_open(
      dirFd, _dirFlags, pathPtr, pathLen, oflags, _rightsBase, _rightsInh,
      fdFlags, resultFdPtr,
    ) {
      const dir = fds.get(dirFd);
      if (!dir || (dir.kind !== 'dir' && dir.kind !== 'preopen')) return ERRNO.NOTDIR;
      const path = normalizePath(dir.path, readString(pathPtr, pathLen));
      if (path === null) return ERRNO.PERM;
      const wantDir = (oflags & 2) !== 0;
      const create = (oflags & 1) !== 0;
      const excl = (oflags & 4) !== 0;
      const trunc = (oflags & 8) !== 0;
      if (wantDir || dirs.has(path)) {
        if (!dirs.has(path)) return ERRNO.NOENT;
        const fd = nextFd++;
        fds.set(fd, { kind: 'dir', path, offset: 0, append: false });
        view().setUint32(resultFdPtr, fd, true);
        return ERRNO.SUCCESS;
      }
      let file = files.get(path);
      if (file && create && excl) return ERRNO.EXIST;
      if (!file) {
        if (!create) return ERRNO.NOENT;
        addDirParents(path);
        file = { data: new Uint8Array(0), size: 0, dirty: true };
        files.set(path, file);
      }
      if (trunc) {
        file.size = 0;
        file.dirty = true;
      }
      const fd = nextFd++;
      fds.set(fd, { kind: 'file', path, offset: 0, append: (fdFlags & 1) !== 0 });
      view().setUint32(resultFdPtr, fd, true);
      return ERRNO.SUCCESS;
    },
    path_filestat_get(dirFd, _flags, pathPtr, pathLen, buf) {
      const dir = fds.get(dirFd);
      if (!dir || (dir.kind !== 'dir' && dir.kind !== 'preopen')) return ERRNO.NOTDIR;
      const path = normalizePath(dir.path, readString(pathPtr, pathLen));
      if (path === null) return ERRNO.PERM;
      const file = files.get(path);
      if (file) {
        writeFilestat(buf, FILETYPE.REGULAR, file.size);
        return ERRNO.SUCCESS;
      }
      if (dirs.has(path)) {
        writeFilestat(buf, FILETYPE.DIRECTORY, 0);
        return ERRNO.SUCCESS;
      }
      return ERRNO.NOENT;
    },
    path_filestat_set_times() {
      return ERRNO.SUCCESS;
    },
    path_create_directory(dirFd, pathPtr, pathLen) {
      const dir = fds.get(dirFd);
      if (!dir) return ERRNO.BADF;
      const path = normalizePath(dir.path, readString(pathPtr, pathLen));
      if (path === null || !path) return ERRNO.PERM;
      if (dirs.has(path) || files.has(path)) return ERRNO.EXIST;
      addDirParents(path);
      dirs.add(path);
      return ERRNO.SUCCESS;
    },
    path_remove_directory(dirFd, pathPtr, pathLen) {
      const dir = fds.get(dirFd);
      if (!dir) return ERRNO.BADF;
      const path = normalizePath(dir.path, readString(pathPtr, pathLen));
      if (path === null || !dirs.has(path) || path === '') return ERRNO.NOENT;
      for (const p of [...dirs, ...files.keys()]) {
        if (p.startsWith(`${path}/`)) return ERRNO.NOTEMPTY;
      }
      dirs.delete(path);
      return ERRNO.SUCCESS;
    },
    path_unlink_file(dirFd, pathPtr, pathLen) {
      const dir = fds.get(dirFd);
      if (!dir) return ERRNO.BADF;
      const path = normalizePath(dir.path, readString(pathPtr, pathLen));
      if (path === null || !files.delete(path)) return ERRNO.NOENT;
      return ERRNO.SUCCESS;
    },
    path_rename(oldFd, oldPtr, oldLen, newFd, newPtr, newLen) {
      const oldDir = fds.get(oldFd);
      const newDir = fds.get(newFd);
      if (!oldDir || !newDir) return ERRNO.BADF;
      const from = normalizePath(oldDir.path, readString(oldPtr, oldLen));
      const to = normalizePath(newDir.path, readString(newPtr, newLen));
      if (from === null || to === null) return ERRNO.PERM;
      const file = files.get(from);
      if (!file) return ERRNO.NOENT;
      addDirParents(to);
      files.delete(from);
      file.dirty = true;
      files.set(to, file);
      return ERRNO.SUCCESS;
    },
    path_readlink() {
      return ERRNO.INVAL;
    },
    path_link() {
      return ERRNO.NOSYS;
    },
    path_symlink() {
      return ERRNO.NOSYS;
    },
    sock_recv() {
      return ERRNO.NOTSUP;
    },
    sock_send() {
      return ERRNO.NOTSUP;
    },
    sock_shutdown() {
      return ERRNO.NOTSUP;
    },
    sock_accept() {
      return ERRNO.NOTSUP;
    },
  };

  const module = await WebAssembly.compile(request.wasm as ArrayBuffer);
  const wasiProxy = new Proxy(wasi, {
    get: (target, prop) =>
      (target as Record<string, unknown>)[prop as string] ?? (() => ERRNO.NOSYS),
  });
  // Generic SMT host bridge (docs/z3.md): a guest importing
  // env.smt_eval gets exactly that one env import, backed by the
  // page-side z3 session over the request's SAB. Synchronous from
  // the guest's perspective (this worker blocks in Atomics.wait),
  // asynchronous JS on the other side. Guests without the import
  // are unaffected; other env imports still fail instantiation
  // (the shell refuses them by name before this runs).
  const imports: WebAssembly.Imports = { wasi_snapshot_preview1: wasiProxy };
  const wantsSmt = WebAssembly.Module.imports(module).some(
    (i) => i.module === 'env' && i.name === 'smt_eval',
  );
  if (wantsSmt) {
    if (!request.smtSab) {
      throw new Error(
        'guest imports env.smt_eval but no SMT bridge was provided ' +
          '(run it with wasirun in a cross-origin-isolated origin)',
      );
    }
    const control = smtBridgeControl(request.smtSab);
    const payload = smtBridgePayload(request.smtSab);
    // Full response held for the drain call when outCap was too
    // small (return value > outCap): smt_eval(0, 0, outPtr, cap)
    // copies it without re-evaluating (evaluation has side
    // effects: push/pop/assert must not run twice).
    let pending: Uint8Array | null = null;
    let pendingError = false;
    const deliver = (outPtr: number, outCap: number): number => {
      const bytes = pending!;
      const n = Math.min(bytes.byteLength, Math.max(outCap, 0));
      if (n > 0) memBytes(outPtr, n).set(bytes.subarray(0, n));
      if (bytes.byteLength <= outCap) pending = null;
      // Negative on host error: magnitude is the message length.
      return pendingError ? -bytes.byteLength : bytes.byteLength;
    };
    imports.env = {
      smt_eval(ptr: number, len: number, outPtr: number, outCap: number): number {
        if (len === 0 && pending) return deliver(outPtr, outCap);
        pending = null;
        pendingError = false;
        if (len < 0 || len > SMT_BRIDGE_MAX_PAYLOAD) {
          pending = encoder.encode(
            `smt_eval request of ${len} bytes exceeds the ` +
              `${SMT_BRIDGE_MAX_PAYLOAD}-byte bridge buffer`,
          );
          pendingError = true;
          return deliver(outPtr, outCap);
        }
        payload.set(memBytes(ptr, len));
        Atomics.store(control, 1, len);
        Atomics.store(control, 0, SMT_STATE_REQUEST);
        Atomics.notify(control, 0);
        for (;;) {
          const state = Atomics.load(control, 0);
          if (state === SMT_STATE_RESPONSE || state === SMT_STATE_ERROR) {
            const respLen = Atomics.load(control, 1);
            pending = payload.slice(0, respLen);
            pendingError = state === SMT_STATE_ERROR;
            Atomics.store(control, 0, 0);
            Atomics.notify(control, 0);
            return deliver(outPtr, outCap);
          }
          if (state === SMT_STATE_CLOSED) {
            pending = encoder.encode('smt_eval bridge closed by host');
            pendingError = true;
            return deliver(outPtr, outCap);
          }
          Atomics.wait(control, 0, state);
        }
      },
    };
  }
  const instance = await WebAssembly.instantiate(module, imports);
  memory = instance.exports.memory as WebAssembly.Memory;
  let code = 0;
  let error: string | undefined;
  try {
    (instance.exports._start as () => void)();
  } catch (e) {
    if (e instanceof WasiExit) code = e.code;
    else {
      code = -1;
      error = e instanceof Error ? e.message : String(e);
    }
  }
  output += stdoutDecoder.decode();
  stderrText += stderrDecoder.decode();
  const outputs: Record<string, Uint8Array> = {};
  for (const [path, file] of files) {
    if (file.dirty) outputs[path] = file.data.slice(0, file.size);
  }
  const packed = toTransferable(outputs);
  const result: VerilatorWorkerResult = {
    output,
    stderr: stderrText,
    code,
    error,
    files: packed.files,
  };
  post({ id: request.id, type: 'done', result }, packed.transfer);
  return result;
}


// ---------------------------------------------------------------------------
// KDB generation (K1): --json-only second run + streaming conversion.
// Isolated in its own worker instance by the caller; failure is reported
// as a worker error and treated non-fatally upstream (grill G-K1).
// ---------------------------------------------------------------------------

let zstdPromise: Promise<import('zstd-codec').ZstdApi> | null = null;
function loadZstd(): Promise<import('zstd-codec').ZstdApi> {
  if (!zstdPromise) {
    zstdPromise = (async () => {
      const mod = (await import('zstd-codec')) as any;
      const ZstdCodec = mod.ZstdCodec ?? mod.default?.ZstdCodec;
      return new Promise<import('zstd-codec').ZstdApi>((resolve) => ZstdCodec.run(resolve));
    })();
  }
  return zstdPromise;
}

async function runKdb(
  request: VerilatorWorkerRequest,
  post: (event: VerilatorWorkerEvent, transfer?: Transferable[]) => void,
): Promise<void> {
  const verilator = await loadVerilator(request.toolchainBase);
  const inputs: Record<string, Uint8Array> = {};
  for (const [path, buffer] of Object.entries(request.files ?? {})) {
    inputs[path] = new Uint8Array(buffer);
  }
  let stderr = '';
  const result = await verilator.run({
    args: request.args ?? [],
    files: inputs,
    onStdout: () => undefined,
    onStderr: (text) => { stderr += text; },
  });
  if (result.exitCode !== 0) {
    throw new Error(`verilator --json-only failed (exit ${result.exitCode}): ${stderr.slice(-500)}`);
  }
  const top = request.top ?? '';
  const tree = result.filesBytes[`obj/V${top}.tree.json`];
  const meta = result.filesBytes[`obj/V${top}.tree.meta.json`];
  if (!tree || !meta) {
    throw new Error(
      `verilator --json-only produced no AST JSON for top ${top} ` +
        `(got: ${Object.keys(result.filesBytes).join(', ')})`,
    );
  }
  await convertAndPost(request, post, tree, meta, top, inputs);
}

async function convertAndPost(
  request: VerilatorWorkerRequest,
  post: (event: VerilatorWorkerEvent, transfer?: Transferable[]) => void,
  tree: Uint8Array,
  meta: Uint8Array,
  top: string,
  inputs: Record<string, Uint8Array>,
): Promise<void> {
  const zstd = await loadZstd();
  const sources = Object.entries(inputs).map(([path, content]) => ({ path, content }));
  const { kdb, stats } = await convertVerilatorJsonToKdb(
    tree,
    meta,
    top,
    sources,
    async (chunks) => {
      // Level 3: level 19 OOMs the zstd-codec wasm heap on CVA6-scale.
      const compressed = new zstd.Streaming().compressChunks(chunks, 1 << 20, 3);
      if (!compressed) throw new Error('zstd compression failed');
      return compressed;
    },
    // Viewer live-jump maps /src/<name> to project files.
    (path) => (path.startsWith('/') ? path : `/${path}`),
  );
  const packed = toTransferable({ 'design.kdb': kdb });
  post(
    { id: request.id, type: 'done', result: { files: packed.files, kdbStats: stats } },
    packed.transfer,
  );
}

/**
 * Shell `what-kdb`: convert an existing --json-only AST (tree/meta
 * passed as __what_tree.json/__what_meta.json, remaining files are
 * sources to embed) without re-running verilator.
 */
async function runKdbConvert(
  request: VerilatorWorkerRequest,
  post: (event: VerilatorWorkerEvent, transfer?: Transferable[]) => void,
): Promise<void> {
  const inputs: Record<string, Uint8Array> = {};
  for (const [path, buffer] of Object.entries(request.files ?? {})) {
    inputs[path] = new Uint8Array(buffer);
  }
  const tree = inputs['__what_tree.json'];
  const meta = inputs['__what_meta.json'];
  if (!tree || !meta) throw new Error('kdbConvert: missing tree/meta JSON');
  delete inputs['__what_tree.json'];
  delete inputs['__what_meta.json'];
  await convertAndPost(request, post, tree, meta, request.top ?? '', inputs);
}

// ---------------------------------------------------------------------------
// Task dispatch
// ---------------------------------------------------------------------------

self.addEventListener('message', (event: MessageEvent<VerilatorWorkerRequest>) => {
  const request = event.data;
  if (!request || !['verilate', 'clang', 'riscvClang', 'runSim', 'kdb', 'kdbConvert'].includes(request.type)) return;
  const post = (message: VerilatorWorkerEvent, transfer?: Transferable[]) =>
    self.postMessage(message, transfer ?? []);
  void (async () => {
    try {
      if (request.type === 'verilate') {
        const verilator = await loadVerilator(request.toolchainBase);
        const inputs: Record<string, Uint8Array> = {};
        for (const [path, buffer] of Object.entries(request.files ?? {})) {
          inputs[path] = new Uint8Array(buffer);
        }
        // --lint-only writes /dev/null; the package VFS has none, so
        // seed it (filtered back out of the outputs below).
        inputs['dev/null'] ??= new Uint8Array();
        const result = await verilator.run({
          args: request.args ?? [],
          files: inputs,
          onStdout: (text) => post({ id: request.id, type: 'log', stream: 'stdout', text }),
          onStderr: (text) => post({ id: request.id, type: 'log', stream: 'stderr', text }),
        });
        delete result.filesBytes['dev/null'];
        const packed = toTransferable(result.filesBytes);
        post(
          {
            id: request.id,
            type: 'done',
            result: {
              exitCode: result.exitCode,
              stdout: result.stdout,
              stderr: result.stderr,
              files: packed.files,
            },
          },
          packed.transfer,
        );
        return;
      }
      if (request.type === 'clang' || request.type === 'riscvClang') {
        const runClang = request.type === 'riscvClang'
          ? await loadRiscvClang()
          : await loadClang(request.toolchainBase);
        const inputs: Record<string, Uint8Array> = {};
        for (const [path, buffer] of Object.entries(request.files ?? {})) {
          inputs[path] = new Uint8Array(buffer);
        }
        let stderr = '';
        let tree: FileTree;
        try {
          tree = await runClang(request.args ?? [], nest(inputs), {
            stdout: (bytes) => {
              if (bytes?.byteLength) {
                post({
                  id: request.id,
                  type: 'log',
                  stream: 'stdout',
                  text: decoder.decode(bytes),
                });
              }
            },
            stderr: (bytes) => {
              if (bytes?.byteLength) {
                const text = decoder.decode(bytes);
                stderr += text;
                post({ id: request.id, type: 'log', stream: 'stderr', text });
              }
            },
            fetchProgress: (progress) =>
              post({
                id: request.id,
                type: 'progress',
                total: progress.totalLength,
                done: progress.doneLength,
              }),
          });
        } catch (e) {
          const exitCode = (e as { code?: number })?.code;
          post({
            id: request.id,
            type: 'error',
            error: e instanceof Error ? e.message : String(e),
            exitCode: typeof exitCode === 'number' ? exitCode : undefined,
            stderr,
          });
          return;
        }
        // Return only new/changed files; the seeded runtime/headers stay here.
        const outputs: Record<string, Uint8Array> = {};
        for (const [path, bytes] of Object.entries(flatten(tree))) {
          const input = inputs[path];
          if (!input || !sameBytes(input, bytes)) outputs[path] = bytes;
        }
        const packed = toTransferable(outputs);
        post(
          { id: request.id, type: 'done', result: { stderr, files: packed.files } },
          packed.transfer,
        );
        return;
      }
      if (request.type === 'kdb') { await runKdb(request, post); return; }
      if (request.type === 'kdbConvert') { await runKdbConvert(request, post); return; }
      await runSim(request, post);
    } catch (error) {
      post({
        id: request.id,
        type: 'error',
        error: error instanceof Error ? error.message : String(error),
      });
    }
  })();
});
