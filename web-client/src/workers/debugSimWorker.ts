/// <reference lib="webworker" />
// Debug simulation worker (Phase 5 item 5.1 + phase 4 Verilator).
//
// Icarus ('run'): runs the one main-module vvp with the dbg_vpi side
// module loaded via -m. The side module bytes arrive from the main
// thread (fetched only when a debug session starts; batch Simulate
// never loads debug code) and are written to MEMFS, where vvp
// dlopens them synchronously inside callMain — the mechanism proven
// by the dynamic-loading spike. The ring SAB is exposed as
// globalThis.__dbg_sab for the module's EM_JS glue; the module
// stalls this worker in Atomics.wait at each pause.
//
// Ring v2 ('run-verilator', phase 4; Verilator and ratchet):
// instantiates sim-debug.wasm (a WASI command module whose debug
// harness plays the dbg_vpi role) with
// env.ring_*/bp_*/options_*/fst_snapshot imports over ring v2
// (192 Int32) + BP SAB (96 Int32) + options SAB, plus a compact
// WASI preview1 shim (duplicated from verilatorWorker's runSim
// shim, which is not importable — it owns its worker's
// onmessage). Firmware hex is seeded in the preopen as
// firmware.hex / firmware64.hex (Verilator) and build/firmware.hex
// (ratchet contract path); UART stdout streams to the main thread
// chunk by chunk; the final FST is read back at done.
import type { SimWorkerEvent, SimWorkerRequest } from '../modules/debug/protocol';

const post = (e: SimWorkerEvent, transfer?: Transferable[]) =>
  (self as any).postMessage(e, transfer ?? []);

/** Phase 4 sim request (protocol.ts piece B shape; declared here so
 *  this worker compiles against the fixed shape regardless of
 *  landing order). */
interface RunVerilatorRequest {
  type: 'run-verilator';
  baseUrl?: string;
  verilator?: { xlen: 32 | 64; ramBase: number; ramSize: number; entryPc: number };
  ringSab: SharedArrayBuffer;
  bpSab: SharedArrayBuffer;
  optionsSab: SharedArrayBuffer;
  designBytes: ArrayBuffer;
  firmwareHexBytes: ArrayBuffer;
  timeoutCycles: number;
}

self.onmessage = async (ev: MessageEvent<SimWorkerRequest | RunVerilatorRequest>) => {
  const req = ev.data;
  if (req.type === 'run-verilator') {
    await runVerilator(req);
    return;
  }
  if (req.type !== 'run') return;
  try {
    (globalThis as any).__dbg_sab = req.ringSab;
    // Waveform snapshot on halt: live options SAB shared with
    // the host (Int32[0] = checkbox state, written by the host
    // on toggle even while this worker is blocked). The module
    // reads it (and __dbg_fs below) and posts 'fst-snapshot' /
    // 'fst-snapshot-note' events itself from EM_JS at each
    // qualifying pause, before blocking in Atomics.wait.
    (globalThis as any).__dbg_options = req.optionsSab;
    // BP-table SAB: 32 breakpoint PC slots + generation, read by
    // the dbg_vpi module at start and on every resume.
    (globalThis as any).__dbg_bp = req.bpSab;
    const init = (await import(/* @vite-ignore */ `${req.baseUrl}icarus/vvp.js`)).default;
    const mod = await init({
      print: (s: string) => post({ type: 'stdout', text: s + '\n' }),
      printErr: (s: string) => post({ type: 'stderr', text: s + '\n' }),
      locateFile: (path: string) => `${req.baseUrl}icarus/${path}`,
    });
    (globalThis as any).__dbg_fs = mod.FS;
    mod.FS.writeFile('/sim.vvp', new Uint8Array(req.designBytes));
    try { mod.FS.mkdir('/build'); } catch { /* exists */ }
    mod.FS.writeFile('/build/firmware.hex', new Uint8Array(req.firmwareHexBytes));
    mod.FS.writeFile('/dbg_vpi.wasm', new Uint8Array(req.dbgVpiBytes));
    const rc = mod.callMain([
      '-m', '/dbg_vpi.wasm',
      '/sim.vvp',
      '-fst',
      '+firmware=build/firmware.hex',
      // Exact token the module checks (strcmp "+dbg_romdep").
      '+dbg_romdep',
      `+timeout_cycles=${req.timeoutCycles}`,
    ]);
    let fst: ArrayBuffer | null = null;
    try {
      const data: Uint8Array = mod.FS.readFile('/dump.fst');
      fst = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) as ArrayBuffer;
    } catch { /* no waveform produced */ }
    post({ type: 'done', rc, fst }, fst ? [fst] : []);
  } catch (e: any) {
    post({ type: 'error', message: String(e?.stack ?? e?.message ?? e) });
  }
};

// ---------------------------------------------------------------------------
// Verilator debug run (phase 4)
// ---------------------------------------------------------------------------

const ERRNO = {
  SUCCESS: 0, BADF: 8, EXIST: 20, INVAL: 28, IO: 29, ISDIR: 31,
  NOENT: 44, NOMEM: 48, NOSYS: 52, NOTDIR: 54, NOTEMPTY: 55,
  NOTSUP: 58, PERM: 63, SPIPE: 69,
} as const;
const FILETYPE = { UNKNOWN: 0, CHAR: 2, DIRECTORY: 3, REGULAR: 4 } as const;
/** Snapshot post cap: a depth-99 FST prefix beyond this is reported
 *  as a too-large note instead of a multi-hundred-MB transfer. */
const FST_SNAPSHOT_CAP = 256 * 1024 * 1024;

interface MemFile { data: Uint8Array; size: number; dirty: boolean }
interface OpenFd {
  kind: 'stdin' | 'stdout' | 'stderr' | 'preopen' | 'file' | 'dir';
  path: string; offset: number; append: boolean;
}
class WasiExit extends Error {
  constructor(readonly code: number) { super(`proc_exit(${code})`); }
}

function normalizePath(base: string, path: string): string | null {
  const parts = (path.startsWith('/') ? path : `${base}/${path}`).split('/');
  const out: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (!out.length) return null;
      out.pop();
    } else out.push(part);
  }
  return out.join('/');
}

async function runVerilator(req: RunVerilatorRequest): Promise<void> {
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  try {
    const ring = new Int32Array(req.ringSab);
    const bp = new Int32Array(req.bpSab);
    const options = new Int32Array(req.optionsSab);

    const files = new Map<string, MemFile>();
    const dirs = new Set<string>(['']);
    const seed = (path: string, bytes: Uint8Array) => {
      files.set(path, { data: bytes.slice(), size: bytes.byteLength, dirty: false });
    };
    const firmware = new Uint8Array(req.firmwareHexBytes);
    seed('firmware64.hex', firmware);
    seed('firmware.hex', firmware);
    // Ratchet contract path (docs/debug-contract.md): the model
    // loads build/firmware.hex, as under Simulate. Seeding it for
    // Verilator too is inert (that harness reads firmware64.hex).
    dirs.add('build');
    seed('build/firmware.hex', firmware);

    const fds = new Map<number, OpenFd>([
      [0, { kind: 'stdin', path: '', offset: 0, append: false }],
      [1, { kind: 'stdout', path: '', offset: 0, append: false }],
      [2, { kind: 'stderr', path: '', offset: 0, append: false }],
      [3, { kind: 'preopen', path: '', offset: 0, append: false }],
    ]);
    let nextFd = 4;
    const argv = ['sim-debug', `timeout_cycles=${req.timeoutCycles}`];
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
      v.setBigUint64(buf + 0, 1n, true);
      v.setBigUint64(buf + 8, 1n, true);
      v.setUint8(buf + 16, filetype);
      v.setBigUint64(buf + 24, 1n, true);
      v.setBigUint64(buf + 32, BigInt(size), true);
      const now = BigInt(Date.now()) * 1_000_000n;
      v.setBigUint64(buf + 40, now, true);
      v.setBigUint64(buf + 48, now, true);
      v.setBigUint64(buf + 56, now, true);
    };

    const wasi: Record<string, (...args: any[]) => number> = {
      args_sizes_get(argcPtr, argvBufSizePtr) {
        view().setUint32(argcPtr, argv.length, true);
        view().setUint32(argvBufSizePtr,
          argv.reduce((sum, a) => sum + encoder.encode(a).byteLength + 1, 0), true);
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
      environ_get() { return ERRNO.SUCCESS; },
      clock_res_get(_id, resultPtr) {
        view().setBigUint64(resultPtr, 1000n, true);
        return ERRNO.SUCCESS;
      },
      clock_time_get(id, _precision, resultPtr) {
        const ns = id === 0
          ? BigInt(Date.now()) * 1_000_000n
          : BigInt(Math.round(performance.now() * 1e6));
        view().setBigUint64(resultPtr, ns, true);
        return ERRNO.SUCCESS;
      },
      random_get(buf, len) {
        crypto.getRandomValues(memBytes(buf, len));
        return ERRNO.SUCCESS;
      },
      sched_yield() { return ERRNO.SUCCESS; },
      proc_exit(code) { throw new WasiExit(code); },
      proc_raise() { return ERRNO.NOSYS; },
      poll_oneoff(inPtr, outPtr, nsubscriptions, neventsPtr) {
        for (let i = 0; i < nsubscriptions; i++) {
          const sub = inPtr + i * 48;
          const event = outPtr + i * 32;
          memBytes(event, 32).fill(0);
          view().setBigUint64(event, view().getBigUint64(sub, true), true);
          view().setUint16(event + 8, ERRNO.SUCCESS, true);
          view().setUint8(event + 10, view().getUint8(sub + 8));
        }
        view().setUint32(neventsPtr, nsubscriptions, true);
        return ERRNO.SUCCESS;
      },
      fd_prestat_get(fd, buf) {
        if (fd !== 3) return ERRNO.BADF;
        view().setUint8(buf, 0);
        view().setUint32(buf + 4, 1, true);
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
        view().setUint8(buf, entry.kind === 'file' ? FILETYPE.REGULAR
          : entry.kind === 'dir' || entry.kind === 'preopen' ? FILETYPE.DIRECTORY
          : FILETYPE.CHAR);
        view().setUint16(buf + 2, entry.append ? 1 : 0, true);
        view().setBigUint64(buf + 8, 0xffffffffffffffffn, true);
        view().setBigUint64(buf + 16, 0xffffffffffffffffn, true);
        return ERRNO.SUCCESS;
      },
      fd_fdstat_set_flags() { return ERRNO.SUCCESS; },
      fd_filestat_get(fd, buf) {
        const entry = fds.get(fd);
        if (!entry) return ERRNO.BADF;
        if (entry.kind === 'file') {
          writeFilestat(buf, FILETYPE.REGULAR, files.get(entry.path)?.size ?? 0);
        } else if (entry.kind === 'dir' || entry.kind === 'preopen') {
          writeFilestat(buf, FILETYPE.DIRECTORY, 0);
        } else writeFilestat(buf, FILETYPE.CHAR, 0);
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
      fd_filestat_set_times() { return ERRNO.SUCCESS; },
      fd_advise() { return ERRNO.SUCCESS; },
      fd_allocate() { return ERRNO.SUCCESS; },
      fd_datasync() { return ERRNO.SUCCESS; },
      fd_sync() { return ERRNO.SUCCESS; },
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
          view().setUint32(nreadPtr, 0, true);
          return ERRNO.SUCCESS;
        }
        const file = files.get(entry.path);
        if (!file) return ERRNO.BADF;
        let total = 0;
        for (let i = 0; i < iovsLen; i++) {
          const ptr = view().getUint32(iovs + i * 8, true);
          const len = view().getUint32(iovs + i * 8 + 4, true);
          const count = Math.min(len, Math.max(0, file.size - entry.offset));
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
            // UART streams live to the Simulate console, chunk by
            // chunk — never accumulated until done.
            const text = (entry.kind === 'stdout' ? stdoutDecoder : stderrDecoder)
              .decode(chunk, { stream: true });
            if (text) post({ type: entry.kind, text });
          } else if (entry.kind === 'file') {
            const file = files.get(entry.path);
            if (!file) return ERRNO.BADF;
            if (entry.append) entry.offset = file.size;
            ensureCapacity(file, entry.offset + len);
            file.data.set(chunk, entry.offset);
            entry.offset += len;
            file.size = Math.max(file.size, entry.offset);
            file.dirty = true;
          } else return ERRNO.BADF;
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
              ? FILETYPE.DIRECTORY : FILETYPE.REGULAR,
          });
        }
        const cookie = Number(cookieBig);
        let used = 0;
        for (let i = cookie; i < names.length; i++) {
          const nameBytes = encoder.encode(names[i].name);
          const recordLen = 24 + nameBytes.byteLength;
          if (used + recordLen > bufLen) {
            const room = bufLen - used;
            if (room > 0) {
              const header = new Uint8Array(24);
              const hv = new DataView(header.buffer);
              hv.setBigUint64(0, BigInt(i + 1), true);
              hv.setBigUint64(8, BigInt(i + 1), true);
              hv.setUint32(16, nameBytes.byteLength, true);
              hv.setUint8(20, names[i].type);
              memBytes(buf + used, Math.min(room, 24))
                .set(header.subarray(0, Math.min(room, 24)));
              if (room > 24) {
                memBytes(buf + used + 24, room - 24).set(nameBytes.subarray(0, room - 24));
              }
              used = bufLen;
            }
            break;
          }
          const at = buf + used;
          memBytes(at, 24).fill(0);
          view().setBigUint64(at, BigInt(i + 1), true);
          view().setBigUint64(at + 8, BigInt(i + 1), true);
          view().setUint32(at + 16, nameBytes.byteLength, true);
          view().setUint8(at + 20, names[i].type);
          memBytes(at + 24, nameBytes.byteLength).set(nameBytes);
          used += recordLen;
        }
        view().setUint32(bufUsedPtr, used, true);
        return ERRNO.SUCCESS;
      },
      path_open(dirFd, _dirFlags, pathPtr, pathLen, oflags, _rightsBase, _rightsInh,
        fdFlags, resultFdPtr) {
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
          const parts = path.split('/');
          for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
          file = { data: new Uint8Array(0), size: 0, dirty: true };
          files.set(path, file);
        }
        if (trunc) { file.size = 0; file.dirty = true; }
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
      path_filestat_set_times() { return ERRNO.SUCCESS; },
      path_create_directory(dirFd, pathPtr, pathLen) {
        const dir = fds.get(dirFd);
        if (!dir) return ERRNO.BADF;
        const path = normalizePath(dir.path, readString(pathPtr, pathLen));
        if (path === null || !path) return ERRNO.PERM;
        if (dirs.has(path) || files.has(path)) return ERRNO.EXIST;
        const parts = path.split('/');
        for (let i = 1; i <= parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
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
        files.delete(from);
        file.dirty = true;
        files.set(to, file);
        return ERRNO.SUCCESS;
      },
      path_readlink() { return ERRNO.INVAL; },
      path_link() { return ERRNO.NOSYS; },
      path_symlink() { return ERRNO.NOSYS; },
      sock_recv() { return ERRNO.NOTSUP; },
      sock_send() { return ERRNO.NOTSUP; },
      sock_shutdown() { return ERRNO.NOTSUP; },
      sock_accept() { return ERRNO.NOTSUP; },
    };

    // Ring v2 transport, same conventions as the DM worker's imports
    // (ring_wait: 0 ok / 1 not-equal / 2 timed-out; notify count
    // INT32_MAX means Infinity).
    const env: Record<string, (...args: any[]) => any> = {
      ring_load: (idx: number) => Atomics.load(ring, idx),
      ring_store: (idx: number, val: number) => { Atomics.store(ring, idx, val); },
      // harness_debug.cpp calls ring_wait(idx, val) /
      // ring_notify(idx); the DM convention passes a timeout /
      // count. Default both explicitly: Atomics.notify with an
      // undefined count wakes nobody.
      ring_wait: (idx: number, expected: number, timeoutMs?: number) => {
        const res = Atomics.wait(ring, idx, expected, timeoutMs ?? Infinity);
        return res === 'ok' ? 0 : res === 'not-equal' ? 1 : 2;
      },
      ring_notify: (idx: number, count?: number) =>
        Atomics.notify(ring, idx,
          count === undefined || count === 2147483647 ? Infinity : count),
      bp_load: (idx: number) => Atomics.load(bp, idx),
      bp_store: (idx: number, val: number) => { Atomics.store(bp, idx, val); },
      options_load: (idx: number) => Atomics.load(options, idx),
      host_now_ms: () => BigInt(Date.now()),
      // Snapshot v1: the harness hands over a complete, finalized
      // FST (flush+close semantics in the harness); post it as an
      // fst-snapshot with an empty sidecar, which the session
      // registers directly instead of synthesizing.
      fst_snapshot: (ptr: number, len: number, cause: number, seq: number,
        timeLo: number, timeHi: number) => {
        const timePs = (timeLo >>> 0) + (timeHi >>> 0) * 4294967296;
        if (len < 0 || len > FST_SNAPSHOT_CAP) {
          post({
            type: 'fst-snapshot-note', kind: 'too-large',
            detail: 'waveform snapshot too large to transfer', size: len,
          });
          return;
        }
        const dump = memBytes(ptr, len).slice().buffer as ArrayBuffer;
        const sidecar = new ArrayBuffer(0);
        post({
          type: 'fst-snapshot', cause, seq,
          haltTimePs: timePs, endTimePs: timePs, dump, sidecar,
        }, [dump]);
      },
    };
    const envProxy = new Proxy(env, {
      get: (target, prop) =>
        (target as Record<string, unknown>)[prop as string] ??
        (() => { throw new Error(`sim-debug.wasm: unsupported env import ${String(prop)}`); }),
    });
    const wasiProxy = new Proxy(wasi, {
      get: (target, prop) =>
        (target as Record<string, unknown>)[prop as string] ?? (() => ERRNO.NOSYS),
    });

    const module = await WebAssembly.compile(req.designBytes);
    const instance = await WebAssembly.instantiate(module, {
      wasi_snapshot_preview1: wasiProxy,
      env: envProxy,
    });
    memory = instance.exports.memory as WebAssembly.Memory;
    let rc = 0;
    try {
      (instance.exports._start as () => void)();
    } catch (e) {
      if (e instanceof WasiExit) rc = e.code;
      else throw e;
    }
    const tailOut = stdoutDecoder.decode();
    if (tailOut) post({ type: 'stdout', text: tailOut });
    const tailErr = stderrDecoder.decode();
    if (tailErr) post({ type: 'stderr', text: tailErr });
    // Final FST: Verilator harness writes wave.fst; ratchet
    // models write build/dump.fst (as under Simulate).
    const wave = files.get('wave.fst') ?? files.get('dump.fst') ??
      files.get('build/dump.fst') ?? files.get('build/wave.fst');
    const fst = wave && wave.size > 0
      ? (wave.data.slice(0, wave.size).buffer as ArrayBuffer)
      : null;
    post({ type: 'done', rc, fst }, fst ? [fst] : []);
  } catch (e: any) {
    post({ type: 'error', message: String(e?.stack ?? e?.message ?? e) });
  }
}
