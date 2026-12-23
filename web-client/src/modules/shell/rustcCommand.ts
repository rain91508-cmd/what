// Shell `rustc` command: stable rustc 1.98.1 compiled to
// wasm32-wasip1-threads, lazy-loaded on first use from split
// gzip parts under /rustc/ (lazy-tools prerelease; every part
// under Pages' 25 MiB limit), assembled bytes cached in OPFS.
// No cargo, no proc-macros, no external deps in v1 — refused by
// name in shellService before this runs. See docs/rustc-wasm.md.
export const RUSTC_VERSION = '1.98.1';

const PARTS: Record<string, { parts: string[]; size: number }> = {
  'rustc.wasm': {
    parts: ['rustc.wasm.gz.part00', 'rustc.wasm.gz.part01'],
    size: 114022746,
  },
  'sysroot.tar': {
    parts: [
      'sysroot.tar.gz.part00',
      'sysroot.tar.gz.part01',
      'sysroot.tar.gz.part02',
    ],
    size: 100413440,
  },
};

async function opfsCacheDir(): Promise<FileSystemDirectoryHandle | null> {
  try {
    const root = await navigator.storage.getDirectory();
    const cache = await root.getDirectoryHandle('rustc-cache', {
      create: true,
    });
    return await cache.getDirectoryHandle(RUSTC_VERSION, { create: true });
  } catch {
    return null;
  }
}

async function loadAsset(
  name: string,
  base: string,
  onProgress: (loaded: number, total: number) => void,
  signal?: AbortSignal,
): Promise<ArrayBuffer> {
  const spec = PARTS[name];
  const dir = await opfsCacheDir();
  if (dir) {
    try {
      const handle = await dir.getFileHandle(name);
      const file = await handle.getFile();
      if (file.size === spec.size) return await file.arrayBuffer();
    } catch {
      // cache miss: download below
    }
  }
  const chunks: Uint8Array[] = [];
  let loaded = 0;
  let total = 0;
  for (const part of spec.parts) {
    const res = await fetch(`${base}rustc/${part}`, { signal });
    if (!res.ok || !res.body) {
      throw new Error(`rustc asset ${part}: HTTP ${res.status}`);
    }
    total += Number(res.headers.get('content-length') ?? 0);
    const reader = res.body.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      chunks.push(value);
      loaded += value.byteLength;
      onProgress(loaded, total);
    }
  }
  const gz = new Blob(chunks as BlobPart[]);
  const stream = gz
    .stream()
    .pipeThrough(new DecompressionStream('gzip'));
  const buf = await new Response(stream).arrayBuffer();
  if (buf.byteLength !== spec.size) {
    throw new Error(
      `rustc asset ${name}: assembled ${buf.byteLength} bytes, expected ${spec.size}`,
    );
  }
  if (dir) {
    try {
      const handle = await dir.getFileHandle(name, { create: true });
      const writable = await handle.createWritable();
      await writable.write(buf);
      await writable.close();
    } catch {
      // OPFS cache is best-effort; HTTP cache still applies.
    }
  }
  return buf;
}

export interface RustcResult {
  exitCode: number;
  error?: string;
  files: Record<string, Uint8Array>;
}

export async function runRustc(
  args: string[],
  files: Record<string, Uint8Array>,
  opts: {
    base: string;
    onLog: (stream: 'stdout' | 'stderr', text: string) => void;
    onProgress: (loaded: number, total: number) => void;
    signal?: AbortSignal;
  },
): Promise<RustcResult> {
  if (!crossOriginIsolated) {
    throw new Error(
      'rustc needs cross-origin isolation (SharedArrayBuffer threads); ' +
        'this origin does not send COOP/COEP',
    );
  }
  let loaded = 0;
  let total = 0;
  const progress = (l: number, t: number) => {
    loaded = Math.max(loaded, l);
    total = Math.max(total, t);
    opts.onProgress(loaded, total);
  };
  const [rustcWasm, sysrootTar] = await Promise.all([
    loadAsset('rustc.wasm', opts.base, progress, opts.signal),
    loadAsset('sysroot.tar', opts.base, progress, opts.signal),
  ]);
  const worker = new Worker(
    new URL('../../workers/rustcHostWorker.ts', import.meta.url),
    { type: 'module' },
  );
  try {
    return await new Promise<RustcResult>((resolve, reject) => {
      const onAbort = () => {
        worker.terminate();
        reject(new DOMException('aborted', 'AbortError'));
      };
      opts.signal?.addEventListener('abort', onAbort, { once: true });
      worker.onmessage = (e: MessageEvent) => {
        const d = e.data;
        if (d.type === 'log') opts.onLog(d.stream, d.text);
        else if (d.type === 'done') {
          opts.signal?.removeEventListener('abort', onAbort);
          resolve({
            exitCode: d.exitCode,
            error: d.error,
            files: d.files ?? {},
          });
        }
      };
      worker.onerror = (err) => reject(new Error(err.message));
      worker.postMessage(
        { args, files, rustcWasm, sysrootTar },
        [rustcWasm, sysrootTar],
      );
    });
  } finally {
    worker.terminate();
  }
}
