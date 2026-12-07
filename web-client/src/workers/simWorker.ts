// ============================================
// Local Simulation Stage Worker
// ============================================
// Runs ONE stage of the Icarus WebAssembly toolchain (ivlpp | ivl | vvp)
// in a fresh worker instance, per phase2-spec §5.1: an Emscripten 6 module
// cannot be re-instantiated in the same JS realm, so every stage gets its
// own worker, which the main thread terminates when the stage completes.
//
// Protocol (main -> worker):
//   {
//     id: number,
//     baseUrl: string,                 // origin root, e.g. "http://host/"
//     module: 'ivlpp' | 'ivl' | 'vvp',
//     argv: string[],
//     filesIn: Array<{ path: string, bytes: ArrayBuffer }>,
//     filesOut: string[],              // exact MEMFS paths to read back
//     collectSuffix?: string,          // also read back root files with this suffix
//   }
// Protocol (worker -> main):
//   { id, ok: true, rc, stdout: string[], stderr: string[],
//     filesOut: Array<{ path: string, bytes: ArrayBuffer }> }
//   { id, ok: false, error: string, stdout: string[], stderr: string[] }

interface StageRequest {
  id: number;
  baseUrl: string;
  module: 'ivlpp' | 'ivl' | 'vvp';
  argv: string[];
  filesIn: Array<{ path: string; bytes: ArrayBuffer }>;
  filesOut: string[];
  collectSuffix?: string;
}

self.onmessage = async (ev: MessageEvent<StageRequest>) => {
  const req = ev.data;
  const stdout: string[] = [];
  const stderr: string[] = [];
  try {
    const url = `${req.baseUrl}icarus/${req.module}.js`;
    const init = (await import(/* @vite-ignore */ url)).default;
    const mod = await init({
      print: (s: string) => stdout.push(s),
      printErr: (s: string) => stderr.push(s),
      // The glue would otherwise resolve the .wasm next to this worker
      // chunk (dist/assets/), not next to the module JS in /icarus/.
      locateFile: (path: string) => `${req.baseUrl}icarus/${path}`,
    });
    for (const f of req.filesIn) {
      // MEMFS starts empty: writeFile does not create parent directories.
      const parts = f.path.split('/').filter(Boolean);
      let cur = '';
      for (let i = 0; i < parts.length - 1; i++) {
        cur += '/' + parts[i];
        try { mod.FS.mkdir(cur); } catch { /* already exists */ }
      }
      mod.FS.writeFile(f.path, new Uint8Array(f.bytes));
    }
    const rc = mod.callMain(req.argv);
    const out: Array<{ path: string; bytes: ArrayBuffer }> = [];
    const seen = new Set<string>();
    const take = (path: string) => {
      if (seen.has(path)) return;
      seen.add(path);
      const data: Uint8Array = mod.FS.readFile(path);
      out.push({ path, bytes: data.buffer as ArrayBuffer });
    };
    for (const p of req.filesOut) take(p);
    if (req.collectSuffix) {
      for (const name of mod.FS.readdir('/')) {
        if (name.endsWith(req.collectSuffix)) take('/' + name);
      }
    }
    (self as any).postMessage(
      { id: req.id, ok: true, rc, stdout, stderr, filesOut: out },
      out.map((o) => o.bytes)
    );
  } catch (e: any) {
    (self as any).postMessage({
      id: req.id,
      ok: false,
      error: String(e?.message ?? e),
      stdout,
      stderr,
    });
  }
};
