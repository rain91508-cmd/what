// Shell `z3` command + generic SMT host bridge for wasirun guests
// (docs/z3.md). z3 5.5.0 (official z3-solver npm build, MIT) is
// lazy-loaded on first use from split gzip parts under /z3/
// (lazy-tools prerelease; every part under Pages' 25 MiB limit),
// assembled bytes cached in OPFS, and run in a dedicated worker
// (src/workers/z3Worker.ts) that owns one persistent Z3_context
// per session. Requires cross-origin isolation (Emscripten
// pthreads / SharedArrayBuffer); refused by name without it,
// like rustc/debug.
import {
  SMT_BRIDGE_BYTES,
  SMT_BRIDGE_MAX_PAYLOAD,
  SMT_STATE_CLOSED,
  SMT_STATE_ERROR,
  SMT_STATE_REQUEST,
  SMT_STATE_RESPONSE,
  smtBridgeControl,
  smtBridgePayload,
} from '../sim/smtBridgeProtocol';

export const Z3_VERSION = '5.5.0';

const WASM_PARTS = ['z3-built.wasm.gz.part00'];
const WASM_SIZE = 40531380;
const JS_ASSETS: Record<string, number> = {
  'z3-built.js': 359365,
  'wrapper.__GENERATED__.js': 108533,
};

export interface Z3HostOptions {
  base: string;
  onLog?: (stream: 'stdout' | 'stderr', text: string) => void;
  onProgress?: (loaded: number, total: number) => void;
  signal?: AbortSignal;
}

function requireCrossOriginIsolation(): void {
  if (!crossOriginIsolated || typeof SharedArrayBuffer === 'undefined') {
    throw new Error(
      'z3 needs cross-origin isolation (SharedArrayBuffer threads); ' +
        'this origin does not send COOP/COEP',
    );
  }
}

async function opfsCacheDir(): Promise<FileSystemDirectoryHandle | null> {
  try {
    const root = await navigator.storage.getDirectory();
    const cache = await root.getDirectoryHandle('z3-cache', { create: true });
    return await cache.getDirectoryHandle(Z3_VERSION, { create: true });
  } catch {
    return null;
  }
}

async function loadCached(
  dir: FileSystemDirectoryHandle | null,
  name: string,
  size: number,
): Promise<ArrayBuffer | null> {
  if (!dir) return null;
  try {
    const file = await (await dir.getFileHandle(name)).getFile();
    if (file.size === size) return await file.arrayBuffer();
  } catch {
    // cache miss: download below
  }
  return null;
}

async function storeCached(
  dir: FileSystemDirectoryHandle | null,
  name: string,
  buf: ArrayBuffer,
): Promise<void> {
  if (!dir) return;
  try {
    const writable = await (await dir.getFileHandle(name, { create: true }))
      .createWritable();
    await writable.write(buf);
    await writable.close();
  } catch {
    // OPFS cache is best-effort; HTTP cache still applies.
  }
}

async function fetchAsset(
  url: string,
  onProgress: (loaded: number) => void,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const res = await fetch(url, { signal });
  if (!res.ok || !res.body) {
    throw new Error(`z3 asset ${url.split('/').pop()}: HTTP ${res.status}`);
  }
  const chunks: Uint8Array[] = [];
  let loaded = 0;
  const reader = res.body.getReader();
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    loaded += value.byteLength;
    onProgress(loaded);
  }
  const out = new Uint8Array(loaded);
  let off = 0;
  for (const chunk of chunks) {
    out.set(chunk, off);
    off += chunk.byteLength;
  }
  return out;
}

interface Z3WorkerHandle {
  worker: Worker;
  version: string;
  nextId: number;
  pending: Map<
    number,
    { resolve: (text: string) => void; reject: (e: Error) => void }
  >;
}

let workerPromise: Promise<Z3WorkerHandle> | null = null;
let sessionCounter = 0;

async function startWorker(opts: Z3HostOptions): Promise<Z3WorkerHandle> {
  requireCrossOriginIsolation();
  const dir = await opfsCacheDir();
  let loaded = 0;
  const progress = (n: number) => {
    loaded = Math.max(loaded, n);
    opts.onProgress?.(loaded, 0);
  };

  let wasm = await loadCached(dir, 'z3-built.wasm', WASM_SIZE);
  if (!wasm) {
    const chunks: Uint8Array[] = [];
    let partLoaded = 0;
    for (const part of WASM_PARTS) {
      const bytes = await fetchAsset(
        `${opts.base}z3/${part}`,
        (n) => progress(partLoaded + n),
        opts.signal,
      );
      chunks.push(bytes);
      partLoaded += bytes.byteLength;
    }
    const gz = new Blob(chunks as BlobPart[]);
    wasm = await new Response(
      gz.stream().pipeThrough(new DecompressionStream('gzip')),
    ).arrayBuffer();
    if (wasm.byteLength !== WASM_SIZE) {
      throw new Error(
        `z3 asset z3-built.wasm: assembled ${wasm.byteLength} bytes, expected ${WASM_SIZE}`,
      );
    }
    await storeCached(dir, 'z3-built.wasm', wasm);
  }

  const texts: Record<string, string> = {};
  for (const [name, size] of Object.entries(JS_ASSETS)) {
    const cached = await loadCached(dir, name, size);
    if (cached) {
      texts[name] = new TextDecoder().decode(cached);
      continue;
    }
    const bytes = await fetchAsset(
      `${opts.base}z3/${name}`,
      () => undefined,
      opts.signal,
    );
    if (bytes.byteLength !== size) {
      throw new Error(
        `z3 asset ${name}: ${bytes.byteLength} bytes, expected ${size}`,
      );
    }
    await storeCached(dir, name, bytes.buffer as ArrayBuffer);
    texts[name] = new TextDecoder().decode(bytes);
  }

  const worker = new Worker(
    new URL('../../workers/z3Worker.ts', import.meta.url),
    { type: 'module' },
  );
  const handle: Z3WorkerHandle = {
    worker,
    version: Z3_VERSION,
    nextId: 1,
    pending: new Map(),
  };
  try {
    await new Promise<void>((resolve, reject) => {
      const onAbort = () =>
        reject(new DOMException('aborted', 'AbortError'));
      opts.signal?.addEventListener('abort', onAbort, { once: true });
      worker.onmessage = (e: MessageEvent) => {
        const d = e.data as {
          type?: string;
          id?: number;
          text?: string;
          error?: string;
          version?: string;
          stream?: 'stdout' | 'stderr';
        };
        if (d.type === 'ready') {
          handle.version = d.version ?? Z3_VERSION;
          opts.signal?.removeEventListener('abort', onAbort);
          resolve();
        } else if (d.type === 'init-error') {
          opts.signal?.removeEventListener('abort', onAbort);
          reject(new Error(`z3 init failed: ${d.error}`));
        } else if (d.type === 'log' && d.text) {
          opts.onLog?.(d.stream ?? 'stdout', d.text);
        } else if (d.type === 'result' && d.id !== undefined) {
          handle.pending.get(d.id)?.resolve(d.text ?? '');
          handle.pending.delete(d.id);
        } else if (d.type === 'error' && d.id !== undefined) {
          handle.pending.get(d.id)?.reject(new Error(d.error ?? 'z3 error'));
          handle.pending.delete(d.id);
        }
      };
      worker.onerror = (err) => reject(new Error(err.message));
      worker.postMessage(
        {
          type: 'init',
          jsText: texts['z3-built.js'],
          wrapperText: texts['wrapper.__GENERATED__.js'],
          wasm,
        },
        [wasm],
      );
    });
  } catch (error) {
    worker.terminate();
    throw error;
  }
  return handle;
}

/** The shared z3 worker, started (and assets fetched) on first use. */
function ensureWorker(opts: Z3HostOptions): Promise<Z3WorkerHandle> {
  if (!workerPromise) {
    workerPromise = startWorker(opts).catch((error) => {
      workerPromise = null;
      throw error;
    });
  }
  return workerPromise;
}

/**
 * Evaluate SMT-LIB text on a named session's persistent context.
 * State (declarations, assertions, push/pop) carries across calls
 * with the same session id; different sessions are isolated
 * contexts. Returns z3's output text verbatim (including
 * `(error ...)` lines, which do not kill the context).
 */
export async function evalSmt(
  session: string,
  text: string,
  opts: Z3HostOptions,
): Promise<string> {
  const handle = await ensureWorker(opts);
  const id = handle.nextId++;
  return new Promise<string>((resolve, reject) => {
    const onAbort = () => {
      // No interrupt is wired into a running solve; terminating
      // the worker is the cancel, and the next use restarts it
      // (all sessions are lost, like killing a native z3).
      handle.pending.delete(id);
      handle.worker.terminate();
      if (workerPromise) workerPromise = null;
      reject(new DOMException('aborted', 'AbortError'));
    };
    if (opts.signal?.aborted) {
      onAbort();
      return;
    }
    opts.signal?.addEventListener('abort', onAbort, { once: true });
    handle.pending.set(id, {
      resolve: (t) => {
        opts.signal?.removeEventListener('abort', onAbort);
        resolve(t);
      },
      reject: (e) => {
        opts.signal?.removeEventListener('abort', onAbort);
        reject(e);
      },
    });
    handle.worker.postMessage({ id, type: 'eval', session, text });
  });
}

export function closeSmtSession(session: string): void {
  if (!workerPromise) return;
  void workerPromise
    .then((handle) => handle.worker.postMessage({ type: 'close', session }))
    .catch(() => undefined);
}

export async function z3FullVersion(opts: Z3HostOptions): Promise<string> {
  return (await ensureWorker(opts)).version;
}

// ------------------------------------------------------------------
// Shell command
// ------------------------------------------------------------------

export interface Z3CommandResult {
  exitCode: number;
  files: Record<string, Uint8Array>;
}

/**
 * `z3 [options] <file.smt2>...`, `z3 - < file.smt2` / `z3 < file`
 * for stdin (the line shell has no interactive stdin or pipe into
 * intercepted commands, so stdin is a redirection target file).
 * Files evaluate in order on one fresh context, output verbatim.
 * Exit 0 unless z3 printed an `(error ...)` line or the command
 * itself was refused/misused. `--version`/`-version` prints the
 * full version (starting z3, like native); `--help` is handled by
 * the caller without a download.
 */
export async function runZ3Command(
  argv: string[],
  files: Record<string, Uint8Array>,
  opts: Z3HostOptions & {
    resolveArg: (arg: string) => string;
    report: (text: string) => void;
  },
): Promise<Z3CommandResult> {
  const inputs: Array<{ label: string; text: string }> = [];
  let stdinFile: string | null = null;
  let wantStdin = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--version' || arg === '-version') {
      opts.report(`Z3 version ${await z3FullVersion(opts)}\n`);
      return { exitCode: 0, files: {} };
    }
    if (arg === '-') {
      wantStdin = true;
      continue;
    }
    if (arg === '<' || arg === '0<') {
      stdinFile = argv[++i] ?? null;
      if (!stdinFile) throw new Error('z3: missing file after <');
      wantStdin = true;
      continue;
    }
    if (arg.startsWith('<') || arg.startsWith('0<')) {
      stdinFile = arg.replace(/^0?</, '');
      wantStdin = true;
      continue;
    }
    if (arg.startsWith('-')) {
      throw new Error(
        `z3: unsupported option ${arg} (supported: --version, --help, <file.smt2>..., - < file)`,
      );
    }
    const path = opts.resolveArg(arg.replace(/^\//, ''));
    const data = files[path];
    if (!data) throw new Error(`z3: no such file: ${arg}`);
    inputs.push({ label: arg, text: new TextDecoder().decode(data) });
  }
  if (wantStdin) {
    if (!stdinFile) {
      throw new Error(
        'z3: stdin needs a redirection in this shell (z3 - < file.smt2); ' +
          'there is no interactive stdin',
      );
    }
    const path = opts.resolveArg(stdinFile.replace(/^\//, ''));
    const data = files[path];
    if (!data) throw new Error(`z3: no such file: ${stdinFile}`);
    inputs.push({ label: stdinFile, text: new TextDecoder().decode(data) });
  }
  if (!inputs.length) {
    throw new Error(
      'z3: no input (z3 <file.smt2>, or z3 - < file.smt2 for stdin)',
    );
  }
  const session = `shell-${++sessionCounter}`;
  let exitCode = 0;
  try {
    for (const input of inputs) {
      const output = await evalSmt(session, input.text, opts);
      if (output) opts.report(output.endsWith('\n') ? output : `${output}\n`);
      if (/^\(error /m.test(output)) exitCode = 1;
    }
  } finally {
    closeSmtSession(session);
  }
  return { exitCode, files: {} };
}

// ------------------------------------------------------------------
// Generic SMT host bridge for wasirun guests (env.smt_eval)
// ------------------------------------------------------------------

export interface SmtBridge {
  /** Hand to the guest worker (VerilatorWorkerRequest.smtSab). */
  sab: SharedArrayBuffer;
  /** Stop mediating and close the guest's z3 session. */
  close: () => void;
}

/**
 * Start the page-side mediator for one guest. The guest blocks
 * synchronously in env.smt_eval (Atomics.wait in its worker);
 * this loop wakes on each request, evaluates it on a fresh
 * persistent z3 session (push/pop/check-sat/get-value across
 * calls), and writes the response back. Guests that never import
 * env.smt_eval never start a bridge and never download z3.
 */
export function createSmtBridge(opts: Z3HostOptions): SmtBridge {
  requireCrossOriginIsolation();
  const sab = new SharedArrayBuffer(SMT_BRIDGE_BYTES);
  const control = smtBridgeControl(sab);
  const payload = smtBridgePayload(sab);
  const session = `guest-${++sessionCounter}`;
  let closed = false;

  const writeResponse = (state: number, text: string) => {
    let bytes = new TextEncoder().encode(text);
    if (bytes.byteLength > SMT_BRIDGE_MAX_PAYLOAD) {
      bytes = new TextEncoder().encode(
        `z3 response of ${bytes.byteLength} bytes exceeds the ` +
          `${SMT_BRIDGE_MAX_PAYLOAD}-byte bridge buffer`,
      );
      state = SMT_STATE_ERROR;
    }
    payload.set(bytes);
    Atomics.store(control, 1, bytes.byteLength);
    Atomics.store(control, 0, state);
    Atomics.notify(control, 0);
  };

  const serve = async () => {
    while (!closed) {
      const state = Atomics.load(control, 0);
      if (state !== SMT_STATE_REQUEST) {
        // Main thread cannot Atomics.wait; waitAsync where
        // available, short poll otherwise.
        const waitAsync = (
          Atomics as unknown as {
            waitAsync?: (
              a: Int32Array,
              i: number,
              v: number,
              t?: number,
            ) => { async: boolean; value: Promise<string> | string };
          }
        ).waitAsync;
        if (waitAsync) {
          const result = waitAsync(control, 0, state, 1000);
          if (result.async) await result.value;
        } else {
          await new Promise((r) => setTimeout(r, 5));
        }
        continue;
      }
      const len = Atomics.load(control, 1);
      const text = new TextDecoder().decode(payload.slice(0, len));
      try {
        writeResponse(SMT_STATE_RESPONSE, await evalSmt(session, text, opts));
      } catch (error) {
        if ((error as Error)?.name === 'AbortError') return;
        writeResponse(
          SMT_STATE_ERROR,
          error instanceof Error ? error.message : String(error),
        );
      }
    }
  };
  void serve();

  return {
    sab,
    close: () => {
      closed = true;
      Atomics.store(control, 0, SMT_STATE_CLOSED);
      Atomics.notify(control, 0);
      closeSmtSession(session);
    },
  };
}

