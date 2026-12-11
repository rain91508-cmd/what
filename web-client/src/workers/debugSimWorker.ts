/// <reference lib="webworker" />
// Debug simulation worker (Phase 5 item 5.1): runs the one
// main-module vvp with the dbg_vpi side module loaded via -m.
// The side module bytes arrive from the main thread (fetched only
// when a debug session starts; batch Simulate never loads debug
// code) and are written to MEMFS, where vvp dlopens them
// synchronously inside callMain — the mechanism proven by the
// dynamic-loading spike. The ring SAB is exposed as
// globalThis.__dbg_sab for the module's EM_JS glue; the module
// stalls this worker in Atomics.wait at each pause.
import type { SimWorkerEvent, SimWorkerRequest } from '../modules/debug/protocol';

const post = (e: SimWorkerEvent, transfer?: Transferable[]) =>
  (self as any).postMessage(e, transfer ?? []);

self.onmessage = async (ev: MessageEvent<SimWorkerRequest>) => {
  const req = ev.data;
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
