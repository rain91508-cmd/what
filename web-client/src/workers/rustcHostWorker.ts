// Host worker for the in-browser rustc 1.98.1 (wasm32-wasip1-
// threads, lazy-loaded split assets; see docs/rustc-wasm.md).
// Owns the WASI filesystem (@bjorn3/browser_wasi_shim, MIT OR
// Apache-2.0, pinned CDN) and services guest-thread WASI calls;
// guest threads run in nested workers (rustcGuestWorker.ts) and
// block on Atomics. This replaces the upstream runner.js, whose
// own-code license is unverified.
// Vendored @bjorn3/browser_wasi_shim 0.4.2 (MIT OR Apache-2.0,
// licenses alongside) — CDN import is blocked by COEP require-corp.
// @ts-expect-error vendored JS, no types
import * as shim from './browser-wasi-shim/index.js';

interface RunRequest {
  args: string[];
  files: Record<string, Uint8Array>;
  rustcWasm: ArrayBuffer;
  sysrootTar: ArrayBuffer;
}

function untar(buf: Uint8Array): Record<string, Uint8Array> {
  const files: Record<string, Uint8Array> = {};
  const dec = new TextDecoder();
  let off = 0;
  while (off + 512 <= buf.length) {
    const h = buf.subarray(off, off + 512);
    if (h.every((b) => b === 0)) break;
    const name = dec.decode(h.subarray(0, 100)).replace(/\0.*$/, '');
    const prefix = dec.decode(h.subarray(345, 500)).replace(/\0.*$/, '');
    const size = parseInt(
      dec.decode(h.subarray(124, 136)).replace(/[^0-7]/g, '') || '0',
      8,
    );
    const type = String.fromCharCode(h[156]);
    if (type === '0' || type === '\0') {
      files[(prefix ? `${prefix}/` : '') + name] = buf.slice(
        off + 512,
        off + 512 + size,
      );
    }
    off += 512 + Math.ceil(size / 512) * 512;
  }
  return files;
}

self.onmessage = async (e: MessageEvent<RunRequest>) => {
  const post = (msg: unknown) =>
    (self as unknown as Worker).postMessage(msg);
  try {
    const { args, files, rustcWasm, sysrootTar } = e.data;
    const tree = (flat: Record<string, Uint8Array>) => {
      const root = new Map<string, unknown>();
      for (const [path, data] of Object.entries(flat)) {
        const parts = path.split('/').filter(Boolean);
        let cur = root;
        for (let i = 0; i < parts.length - 1; i++) {
          if (!cur.has(parts[i])) cur.set(parts[i], new Map());
          cur = cur.get(parts[i]) as Map<string, unknown>;
        }
        cur.set(parts[parts.length - 1], data);
      }
      const conv = (m: Map<string, unknown>): unknown[] =>
        [...m.entries()].map(([k, v]) => [
          k,
          v instanceof Map ? new shim.Directory(conv(v)) : new shim.File(v),
        ]);
      return conv(root);
    };
    const collect = (
      dir: { contents: Map<string, unknown> },
      prefix: string,
      out: Record<string, Uint8Array>,
    ) => {
      for (const [name, node] of dir.contents) {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        const n = node as any;
        if (n.contents instanceof Map) collect(n, `${prefix}${name}/`, out);
        else if (n.data) out[`${prefix}${name}`] = new Uint8Array(n.data);
      }
    };

    const workPreopen = new shim.PreopenDirectory('/work', tree(files));
    const fds = [
      new shim.OpenFile(new shim.File([])),
      shim.ConsoleStdout.lineBuffered((m: string) =>
        post({ type: 'log', stream: 'stdout', text: `${m}\n` }),
      ),
      shim.ConsoleStdout.lineBuffered((m: string) =>
        post({ type: 'log', stream: 'stderr', text: `${m}\n` }),
      ),
      workPreopen,
      new shim.PreopenDirectory(
        '/sysroot',
        tree(untar(new Uint8Array(sysrootTar))),
      ),
      new shim.PreopenDirectory('/tmp', []),
    ];
    const wasi = new shim.WASI(
      args,
      [
        'RUSTC_BOOTSTRAP=1',
        'RUSTC_SYSROOT=/sysroot',
        'TMPDIR=/tmp',
        'PWD=/work',
        'RUST_MIN_STACK=16777216',
        // Cargo normally sets this; there is no cargo in the
        // browser, and Ratchet's sim.rs reads
        // env!("CARGO_PKG_VERSION") for the FST header — without
        // it the crate fails to compile. Placeholder version.
        'CARGO_PKG_VERSION=0.1.0',
      ],
      fds,
    );
    const module = await WebAssembly.compile(rustcWasm);
    const memory = new WebAssembly.Memory({
      initial: 256,
      maximum: 16384,
      shared: true,
    });
    wasi.inst = { exports: { memory } };

    let nextTid = 1;
    let exitCode: number | null = null;
    let trap: string | null = null;
    const guests = new Set<Worker>();
    const finish = () => {
      if (exitCode === null && !trap) return;
      for (const g of guests) g.terminate();
      const out: Record<string, Uint8Array> = {};
      collect(workPreopen.dir, '', out);
      post({
        type: 'done',
        exitCode: trap ? 1 : exitCode,
        error: trap ?? undefined,
        files: out,
      });
    };
    const spawnGuest = (tid: number, arg: number) => {
      const control = new Int32Array(new SharedArrayBuffer(8));
      const guest = new Worker(
        new URL('./rustcGuestWorker.ts', import.meta.url),
        { type: 'module' },
      );
      guests.add(guest);
      guest.onmessage = (ge: MessageEvent) => {
        const d = ge.data;
        if (d.type === 'call') {
          let result = 0;
          try {
            result = wasi.wasiImport[d.fn](...d.args) ?? 0;
          } catch (err) {
            if (err instanceof shim.WASIProcExit) {
              exitCode = (err as { code: number }).code;
              result = 0;
            } else {
              trap = String((err as Error)?.message ?? err);
              result = 0;
            }
          }
          control[1] = result;
          Atomics.store(control, 0, 1);
          Atomics.notify(control, 0);
          if (exitCode !== null || trap) finish();
        } else if (d.type === 'spawn') {
          const newTid = nextTid++;
          spawnGuest(newTid, d.arg);
          control[1] = newTid;
          Atomics.store(control, 0, 1);
          Atomics.notify(control, 0);
        } else if (d.type === 'returned') {
          guests.delete(guest);
          guest.terminate();
          if (d.tid === 0 && exitCode === null) {
            exitCode = 0;
            finish();
          }
        } else if (d.type === 'trap') {
          if (!trap && exitCode === null) trap = d.message;
          guests.delete(guest);
          guest.terminate();
          finish();
        }
      };
      guest.onerror = (err: ErrorEvent) => {
        if (!trap && exitCode === null) trap = err.message;
        finish();
      };
      guest.postMessage({ module, memory, control, tid, arg });
    };
    spawnGuest(0, 0);
  } catch (err) {
    post({
      type: 'done',
      exitCode: 1,
      error: String((err as Error)?.message ?? err),
      files: {},
    });
  }
};
