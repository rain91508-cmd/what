// Shell `ratchet-expand` command + Ratchet seed sources (phase 2).
//
// The expander is a WASI preview1 program shipped as a public asset
// (ratchet/ratchet-expand.wasm, HTTP-cached; built from the Ratchet
// repo's ratchet-derive expansion, no proc-macro host needed) and
// run under the same WASI shim as `wasirun` (runVerilatorToolTask
// 'runSim': project tree as the "." preopen, argv[0] supplied by the
// shim, dirty files returned). Arguments pass through untouched —
// the CLI contract is the expander's own.
//
// The seed is the vendored Ratchet runtime sources listed in
// ratchet/seed-files.json, fetched on first reference and keyed
// under RATCHET_SEED_PREFIX in the tool VFS (the what-verilator/
// pattern), so a Makefile can compile a model against e.g.
// what-ratchet/ratchet/src/lib.rs with the shell rustc. Seeded
// files are inputs only; shellService never writes them back.
import { runVerilatorToolTask } from '../sim/verilatorToolchain';

/**
 * VFS prefix under which the vendored Ratchet sources are seeded
 * for shell rustc/ratchet-expand commands that reference it.
 */
export const RATCHET_SEED_PREFIX = 'what-ratchet/';

function normalizeBase(base: string): string {
  return base.endsWith('/') ? base : `${base}/`;
}

/**
 * Fetch one ratchet asset, refusing HTML. A missing file under
 * public/ratchet/ is answered by the SPA fallback with index.html
 * and HTTP 200; seeding that as a .rs source (or running it as
 * wasm) turns a packaging bug into baffling tool errors. Name it
 * at fetch time instead (fetchRuntimeFile pattern).
 */
async function fetchRatchetFile(
  base: string,
  path: string,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const url = `${normalizeBase(base)}ratchet/${path}`;
  const response = await fetch(url, { signal });
  if (!response.ok) {
    throw new Error(`Ratchet asset fetch failed: ${response.status} ${url}`);
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  const contentType = response.headers.get('content-type') ?? '';
  const head = new TextDecoder().decode(bytes.subarray(0, 64)).trimStart().toLowerCase();
  if (
    contentType.includes('text/html') ||
    head.startsWith('<!doctype html') ||
    head.startsWith('<html')
  ) {
    throw new Error(
      `Ratchet asset ${path} returned HTML (SPA fallback?) instead of the vendored file at ${url}; refusing to use it`,
    );
  }
  return bytes;
}

/**
 * Fetch the vendored Ratchet seed sources (ratchet/seed-files.json
 * manifest, .rs files) keyed by RATCHET_SEED_PREFIX paths.
 */
export async function fetchRatchetSeed(
  base: string,
  signal?: AbortSignal,
): Promise<Record<string, Uint8Array>> {
  const manifestBytes = await fetchRatchetFile(base, 'seed-files.json', signal);
  let manifest: string[] | { files?: string[] };
  try {
    manifest = JSON.parse(new TextDecoder().decode(manifestBytes)) as
      | string[]
      | { files?: string[] };
  } catch {
    throw new Error(
      `Ratchet seed manifest is not valid JSON: ${normalizeBase(base)}ratchet/seed-files.json`,
    );
  }
  const listed = Array.isArray(manifest) ? manifest : (manifest.files ?? []);
  const paths = listed.filter(
    (path) =>
      typeof path === 'string' &&
      !path.startsWith('/') &&
      !path.split('/').includes('..') &&
      // .md/.txt: include_str! targets (twox-hash README.md).
      /\.(?:rs|md|txt)$/.test(path),
  );
  if (!paths.length) {
    throw new Error('Ratchet seed manifest lists no .rs files (packaging skew?)');
  }
  const out: Record<string, Uint8Array> = {};
  const queue = [...paths];
  const fetchOne = async (): Promise<void> => {
    for (;;) {
      const path = queue.shift();
      if (!path) return;
      out[`${RATCHET_SEED_PREFIX}${path}`] = await fetchRatchetFile(base, path, signal);
    }
  };
  await Promise.all(Array.from({ length: Math.min(8, paths.length) }, fetchOne));
  return out;
}

export interface RatchetExpandResult {
  exitCode: number;
  /** New/changed files in the preopen (runSim dirty files). */
  files: Record<string, Uint8Array>;
  /** Trap message, when the guest trapped instead of exiting. */
  error?: string;
}

/**
 * Run ratchet-expand.wasm as a WASI program over the project tree.
 * Args pass through as the guest argv (the runSim shim supplies
 * argv[0]); files it writes come back in result.files.
 */
export async function runRatchetExpand(
  args: string[],
  files: Record<string, Uint8Array>,
  opts: {
    base: string;
    onLog: (stream: 'stdout' | 'stderr', text: string) => void;
    signal?: AbortSignal;
  },
): Promise<RatchetExpandResult> {
  const wasm = await fetchRatchetFile(opts.base, 'ratchet-expand.wasm', opts.signal);
  // HTML refusal above is necessary but not sufficient for a binary
  // asset (an SPA fallback could serve other text); check the magic.
  if (
    wasm.byteLength < 4 ||
    wasm[0] !== 0x00 || wasm[1] !== 0x61 || wasm[2] !== 0x73 || wasm[3] !== 0x6d
  ) {
    throw new Error(
      `Ratchet asset ratchet-expand.wasm is not a wasm module (${wasm.byteLength} bytes); refusing to run it`,
    );
  }
  return runVerilatorToolTask(
    'runSim',
    { args, files, wasm, onLog: opts.onLog },
    opts.signal,
  );
}
