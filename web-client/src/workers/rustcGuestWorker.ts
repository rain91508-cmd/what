// Guest worker for the in-browser rustc (wasm32-wasip1-threads).
// One guest worker per rustc thread (main + spawned). WASI calls
// proxy to the host worker, which owns the filesystem; the guest
// blocks on Atomics.wait for the result. Clock/random/poll are
// served locally against the shared memory. Own code; the host
// side uses @bjorn3/browser_wasi_shim (MIT OR Apache-2.0).
interface GuestInit {
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
  control: Int32Array;
  tid: number;
  arg: number;
}

self.onmessage = (e: MessageEvent<GuestInit>) => {
  const { module, memory, control, tid, arg } = e.data;
  const view = () => new DataView(memory.buffer);
  const nowNs = (id: number) =>
    id === 0
      ? BigInt(Date.now()) * 1000000n
      : BigInt(Math.round((performance.timeOrigin + performance.now()) * 1e6));
  const proxy = (fn: string) => (...args: unknown[]) => {
    Atomics.store(control, 0, 0);
    (self as unknown as Worker).postMessage({ type: 'call', fn, args });
    Atomics.wait(control, 0, 0);
    return control[1];
  };
  const local: Record<string, (...args: never[]) => number> = {
    sched_yield: () => 0,
    clock_res_get: (_id: number, res: number) => {
      view().setBigUint64(res, 1000n, true);
      return 0;
    },
    clock_time_get: (id: number, _precision: bigint, time: number) => {
      view().setBigUint64(time, nowNs(id), true);
      return 0;
    },
    random_get: (buf: number, len: number) => {
      const tmp = new Uint8Array(len);
      for (let i = 0; i < len; i += 65536) {
        crypto.getRandomValues(tmp.subarray(i, i + 65536));
      }
      new Uint8Array(memory.buffer, buf, len).set(tmp);
      return 0;
    },
    poll_oneoff: (subs: number, events: number, count: number, nEvents: number) => {
      const v = view();
      const wait = new Int32Array(new SharedArrayBuffer(4));
      let minMs = Infinity;
      const items: { userdata: bigint; ms: number }[] = [];
      for (let i = 0; i < count; i++) {
        const s = subs + i * 48;
        if (v.getUint8(s + 8) !== 0) return proxy('poll_oneoff')(subs, events, count, nEvents);
        const clock = v.getUint32(s + 16, true);
        const timeout = v.getBigUint64(s + 24, true);
        const abstime = v.getUint16(s + 40, true) & 1;
        const ms = Math.max(0, Number(abstime ? timeout - nowNs(clock) : timeout) / 1e6);
        items.push({ userdata: v.getBigUint64(s, true), ms });
        minMs = Math.min(minMs, ms);
      }
      if (minMs > 0 && minMs !== Infinity) Atomics.wait(wait, 0, 0, minMs);
      let n = 0;
      for (const item of items) {
        if (item.ms > minMs) continue;
        const ev = events + n++ * 32;
        v.setBigUint64(ev, item.userdata, true);
        v.setUint16(ev + 8, 0, true);
        v.setUint8(ev + 10, 0);
      }
      v.setUint32(nEvents, n, true);
      return 0;
    },
  };
  const imports: Record<string, Record<string, unknown>> = {
    env: { memory },
    wasi: {},
    wasi_snapshot_preview1: {},
  };
  for (const imp of WebAssembly.Module.imports(module)) {
    if (imp.kind !== 'function') continue;
    if (imp.module === 'wasi' && imp.name === 'thread-spawn') {
      imports.wasi[imp.name] = (spawnArg: number) => {
        Atomics.store(control, 0, 0);
        (self as unknown as Worker).postMessage({ type: 'spawn', arg: spawnArg });
        Atomics.wait(control, 0, 0);
        return control[1];
      };
    } else if (imp.module === 'wasi_snapshot_preview1') {
      imports.wasi_snapshot_preview1[imp.name] =
        local[imp.name] ?? proxy(imp.name);
    }
  }
  try {
    const inst = new WebAssembly.Instance(module, imports as WebAssembly.Imports);
    if (tid === 0) {
      (inst.exports._start as () => void)();
    } else {
      (inst.exports.wasi_thread_start as (tid: number, arg: number) => void)(tid, arg);
    }
    (self as unknown as Worker).postMessage({ type: 'returned', tid });
  } catch (err) {
    (self as unknown as Worker).postMessage({
      type: 'trap',
      tid,
      message: `${tid === 0 ? 'main thread' : `thread ${tid}`}: ${(err as Error)?.message ?? err}`,
    });
  }
};
