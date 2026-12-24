/// <reference lib="webworker" />
// z3 5.5.0 host worker (docs/z3.md). Owns the single z3 module
// instance (official z3-solver npm build, MIT; lazy split assets
// under /z3/, OPFS-cached by z3Command) and one persistent
// Z3_context per session id: SMT-LIB state (declarations,
// assertions, push/pop scopes) survives across eval messages on
// the same session, which is what the shell `z3` command (one
// session per invocation, files evaluated in order) and the
// env.smt_eval guest bridge (one session per wasirun guest) rely
// on. Evals are serialised: the upstream async_call bridge has a
// single in-flight capability, so concurrent evals would corrupt
// each other's completion.
//
// The upstream JS is not bundled: z3Command fetches z3-built.js +
// the low-level wrapper from /z3/ and posts the texts here.
// z3-built.js is an Emscripten pthread build: its worker threads
// spawn from mainScriptUrlOrBlob, so the same text is handed back
// as a Blob URL for them; the wasm bytes arrive assembled
// (wasmBinary), so no locateFile fetch happens anywhere.

interface Z3Api {
  mk_config(): number;
  del_config(cfg: number): void;
  mk_context(cfg: number): number;
  del_context(ctx: number): void;
  eval_smtlib2_string(ctx: number, text: string): Promise<string>;
  get_full_version(): string;
}

type Z3Request =
  | { type: 'init'; jsText: string; wrapperText: string; wasm: ArrayBuffer }
  | { id: number; type: 'eval'; session: string; text: string }
  | { type: 'close'; session: string };

const post = (msg: unknown) =>
  (self as unknown as Worker).postMessage(msg);

let api: Z3Api | null = null;
const sessions = new Map<string, number>();
let queue: Promise<void> = Promise.resolve();

function sessionContext(session: string): number {
  let ctx = sessions.get(session);
  if (ctx === undefined) {
    const cfg = api!.mk_config();
    ctx = api!.mk_context(cfg);
    api!.del_config(cfg);
    sessions.set(session, ctx);
  }
  return ctx;
}

async function init(req: Extract<Z3Request, { type: 'init' }>): Promise<void> {
  if (api) {
    post({ type: 'ready', version: api.get_full_version() });
    return;
  }
  // z3-built.js declares `var initZ3 = ...` at top level; indirect
  // eval runs it in worker-global scope, and the appended line
  // publishes it explicitly (module workers have no importScripts).
  const globalEval = eval as (code: string) => unknown;
  globalEval(`${req.jsText}\n;globalThis.initZ3 = initZ3;`);
  const initZ3 = (globalThis as { initZ3?: unknown }).initZ3 as (
    overrides: Record<string, unknown>,
  ) => Promise<unknown>;
  if (typeof initZ3 !== 'function') {
    throw new Error('z3-built.js did not define initZ3');
  }
  // The low-level wrapper is CommonJS (exports.init); give it the
  // module/exports pair it expects.
  const wrapperModule: { exports: Record<string, unknown> } = { exports: {} };
  const loadWrapper = new Function('module', 'exports', req.wrapperText) as (
    m: unknown,
    e: unknown,
  ) => void;
  loadWrapper(wrapperModule, wrapperModule.exports);
  const wrapperInit = wrapperModule.exports.init as (
    initModule: unknown,
    overrides: Record<string, unknown>,
  ) => Promise<{ Z3: Z3Api }>;
  if (typeof wrapperInit !== 'function') {
    throw new Error('z3 wrapper did not define exports.init');
  }
  const scriptBlob = URL.createObjectURL(
    new Blob([req.jsText], { type: 'text/javascript' }),
  );
  const { Z3 } = await wrapperInit(initZ3, {
    wasmBinary: new Uint8Array(req.wasm),
    mainScriptUrlOrBlob: scriptBlob,
    print: (text: string) => post({ type: 'log', stream: 'stdout', text: `${text}\n` }),
    printErr: (text: string) => post({ type: 'log', stream: 'stderr', text: `${text}\n` }),
  });
  api = Z3;
  post({ type: 'ready', version: api.get_full_version() });
}

self.onmessage = (e: MessageEvent<Z3Request>) => {
  const req = e.data;
  if (req.type === 'init') {
    init(req).catch((error: unknown) =>
      post({
        type: 'init-error',
        error: error instanceof Error ? error.message : String(error),
      }),
    );
    return;
  }
  if (req.type === 'close') {
    const ctx = sessions.get(req.session);
    if (ctx !== undefined && api) {
      sessions.delete(req.session);
      // Queued behind in-flight evals so a close never frees a
      // context mid-solve.
      queue = queue.then(() => api!.del_context(ctx));
    }
    return;
  }
  queue = queue.then(async () => {
    try {
      if (!api) throw new Error('z3 worker not initialised');
      const text = await api.eval_smtlib2_string(
        sessionContext(req.session),
        req.text,
      );
      post({ id: req.id, type: 'result', text });
    } catch (error) {
      post({
        id: req.id,
        type: 'error',
        error: error instanceof Error ? error.message : String(error),
      });
    }
  });
};
