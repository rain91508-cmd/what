/// <reference lib="webworker" />
// Shell worker: one wasi-sh guest per command line. The store is a
// persistentFs (hydrate-and-flush) over a WebAccessFS rooted at the
// OPFS directory handle the page posts in: the open project's folder,
// or a scratch folder when no project is open.
//
// Two lessons from the Phase 0 spike are baked in:
//  - A wasi-sh worker hosts exactly one guest, so this worker is
//    created fresh per line and terminated after the flush.
//  - The write-back queue holds the buffer it was handed, and the
//    shim hands it a view into the guest's live WASM memory — so
//    writeSync copies the buffer at this boundary (copyWrites),
//    or small writes land on OPFS as garbage.
import { serve } from 'wasi-sh/worker';
import { persistentFs } from 'wasi-sh/fs';
import { WebAccess } from '@zenfs/dom';

let dirResolve: (h: FileSystemDirectoryHandle) => void = () => {};
const dirPromise = new Promise<FileSystemDirectoryHandle>((r) => { dirResolve = r; });
let currentStore: { flush(): Promise<void> } | null = null;

self.addEventListener('message', (e: MessageEvent) => {
  const d = e.data as { type?: string; handle?: FileSystemDirectoryHandle } | null;
  if (d?.type === 'shell-dir' && d.handle) dirResolve(d.handle);
  if (d?.type === 'shell-flush') {
    void (async () => {
      try {
        if (currentStore) await currentStore.flush();
        self.postMessage({ type: 'shell-flushed', ok: true });
      } catch (err) {
        self.postMessage({
          type: 'shell-flushed',
          ok: false,
          error: String((err as Error)?.message || err),
        });
      }
    })();
  }
});

function copyWrites<T extends object>(store: T): T {
  return new Proxy(store, {
    get(target, key) {
      if (key === 'writeSync') {
        return (path: string, buffer: Uint8Array, offset: number) =>
          (target as { writeSync(p: string, b: Uint8Array, o: number): void })
            .writeSync(path, buffer.slice(), offset);
      }
      const value = (target as Record<string | symbol, unknown>)[key];
      return typeof value === 'function' ? value.bind(target) : value;
    },
  });
}

serve({
  async fs() {
    const handle = await dirPromise;
    const backing = await WebAccess.create({ handle });
    const store = await persistentFs(backing, {
      onError: (err: Error) =>
        self.postMessage({ type: 'shell-fs-error', error: String(err?.message || err) }),
    });
    currentStore = store;
    return copyWrites(store);
  },
  async builtins() {
    return {
      // Reports the guest's live cwd/env to the page after each line,
      // so the REPL can persist them across one-shot guests.
      __sync(ctx: { cwd: string; env: Record<string, string> }) {
        self.postMessage({ type: 'shell-state', cwd: ctx.cwd, env: { ...ctx.env } });
        return 0;
      },
    };
  },
});
