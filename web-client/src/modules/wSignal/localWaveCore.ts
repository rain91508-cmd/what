/**
 * In-page fallback for locally served waves.
 *
 * The wave service worker (public/wave-sw.js) is the primary local
 * data plane: it intercepts /api/wave/<name>/* requests for waves
 * marked served-locally and answers them from the WASM wave core.
 * When the worker is not serving — blocked by browser policy, a
 * broken worker install in the profile, an environment without
 * service workers — those requests fall through to the remote
 * server, which answers 404 for waves that only exist locally
 * (picked files, local-sim output), and the waveform stays empty.
 *
 * apiService retries such failed wave-data requests here: the same
 * wave core running in the page, fed from the same byte sources
 * (the picked File held by localWaveStore, or the OPFS-downloaded
 * .fst). The worker path stays untouched and preferred — this only
 * engages after the network request has already failed.
 */

// The wasm-bindgen "no-modules" glue (public/localwave/
// what_wave_core.js) installs a global `wasm_bindgen` with the
// entry points the service worker uses.
interface WaveCoreResponse {
  status: number;
  headers: Record<string, string> | [string, string][];
  body: Uint8Array<ArrayBuffer>;
  need?: { wave: string; offset: number };
}
interface WaveCoreGlue {
  (wasmUrl: string): Promise<unknown>;
  register_wave: (name: string, size: number) => void;
  supply_range: (wave: string, offset: number, bytes: Uint8Array) => void;
  handle_request: (
    method: string,
    url: string,
    range: string | undefined,
    body: Uint8Array
  ) => Promise<WaveCoreResponse>;
}

const WINDOW = 4 * 1024 * 1024; // prefetch window per miss (as the worker)
const MAX_ROUNDS = 4096;
const CORE_LOAD_TIMEOUT_MS = 15000;

let coreReady: Promise<WaveCoreGlue> | null = null;
const registeredSizes = new Map<string, number>();
const pickedFiles = new Map<string, File>();

let fallbackListener: ((wave: string) => void) | null = null;
const fallbackNotified = new Set<string>();

/**
 * Register the app's message sink for fallback engagements. The
 * fallback is otherwise silent; one Messages line per wave tells
 * the user (and support) that the service worker is not serving
 * local wave data in this browser.
 */
export function setWaveFallbackListener(fn: ((wave: string) => void) | null): void {
  fallbackListener = fn;
}

/** Note the File behind a picked-file (Blob) wave so the in-page
 * core can serve it. Called by localWaveStore.registerLocalBlobWave
 * alongside the service-worker registration. */
export function notePickedWaveFile(name: string, file: File): void {
  pickedFiles.set(name, file);
  // The wave's bytes were replaced (e.g. a new simulation run):
  // bump the generation and drop the core registration - the
  // registered reader caches byte windows from the previous
  // file, and the size key alone cannot tell two runs apart.
  waveGenerations.set(name, (waveGenerations.get(name) ?? 0) + 1);
  registeredSizes.delete(name);
}

const waveGenerations = new Map<string, number>();

/** Monotonic per-wave registration generation (0 = never
 * registered as a picked file). Used as the provider's cache
 * key so a re-registered wave gets a fresh provider instead of
 * serving tiles cached from the previous run's bytes. */
export function getWaveGeneration(name: string): number {
  return waveGenerations.get(name) ?? 0;
}

/** Drop the in-page registration (and picked File) for a wave whose
 * bytes were replaced or removed, mirroring the worker's
 * 'what-forget-wave' handling. */
export function forgetLocalWave(name: string): void {
  registeredSizes.delete(name);
  pickedFiles.delete(name);
  fallbackNotified.delete(name);
}

function loadScript(src: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const el = document.createElement('script');
    el.src = src;
    el.onload = () => resolve();
    el.onerror = () => reject(new Error(`failed to load ${src}`));
    document.head.appendChild(el);
  });
}

// The glue installs `wasm_bindgen` as a top-level `let` in a
// classic script: a global lexical binding, NOT a window
// property (the service worker reaches it the same way, through
// importScripts' shared scope). Declare it ambient so module
// code can reference the bare identifier.
declare const wasm_bindgen: WaveCoreGlue;

function ensureCore(): Promise<WaveCoreGlue> {
  if (!coreReady) {
    coreReady = (async () => {
      const base = import.meta.env.BASE_URL;
      await loadScript(`${base}localwave/what_wave_core.js`);
      const glue = wasm_bindgen;
      if (!glue) throw new Error('wave core glue did not install');
      await glue(`${base}localwave/what_wave_core_bg.wasm`);
      return glue;
    })();
    // A failed load (e.g. transient network) must not poison the
    // session: drop the cached promise so a later request retries.
    coreReady.catch(() => {
      coreReady = null;
    });
  }
  return coreReady;
}

async function localWaveDir(): Promise<FileSystemDirectoryHandle> {
  const root = await navigator.storage.getDirectory();
  return root.getDirectoryHandle('localwaves');
}

async function markerExists(dir: FileSystemDirectoryHandle, file: string): Promise<boolean> {
  try {
    await dir.getFileHandle(file);
    return true;
  } catch {
    return false;
  }
}

/** Resolve the byte source for a locally served wave, mirroring the
 * service worker's getSource (minus the cross-page blob wait: a
 * picked File only exists in the page that picked it). */
async function resolveSource(name: string): Promise<Blob | null> {
  const picked = pickedFiles.get(name);
  if (picked) return picked;
  try {
    const dir = await localWaveDir();
    if (await markerExists(dir, `${name}.local`)) {
      const handle = await dir.getFileHandle(`${name}.fst`);
      return await handle.getFile();
    }
  } catch {
    /* OPFS unavailable */
  }
  return null;
}

/**
 * Answer one /api/wave/<name>/* request from the in-page core, or
 * return null when the wave is not served locally (or the core
 * cannot be loaded), leaving the caller's original result in place.
 * `pathWithQuery` is the request path exactly as the server would
 * see it (e.g. "/api/wave/dump/signals?name_regex=clk").
 */
export async function serveLocalWaveFallback(
  name: string,
  method: string,
  pathWithQuery: string,
  range: string | undefined,
  body: Uint8Array | undefined
): Promise<Response | null> {
  try {
    const source = await resolveSource(name);
    if (!source) {
      console.info(`[LocalWave] fallback: no local source for "${name}" (${pathWithQuery})`);
      return null;
    }
    const glue = await Promise.race([
      ensureCore(),
      new Promise<never>((_, reject) =>
        setTimeout(() => reject(new Error('wave core load timed out')), CORE_LOAD_TIMEOUT_MS)
      ),
    ]);
    if (registeredSizes.get(name) !== source.size) {
      glue.register_wave(name, source.size);
      registeredSizes.set(name, source.size);
    }
    const args: [string, string, string | undefined, Uint8Array] = [
      method,
      pathWithQuery,
      range,
      body ?? new Uint8Array(),
    ];
    let resp = await glue.handle_request(...args);
    let rounds = 0;
    while (resp.need) {
      if (++rounds > MAX_ROUNDS) {
        console.warn(`[LocalWave] fallback: page-miss loop exhausted for "${name}" (${pathWithQuery})`);
        return null;
      }
      const start = resp.need.offset;
      const end = Math.min(source.size, start + WINDOW);
      const bytes = new Uint8Array(await source.slice(start, end).arrayBuffer());
      glue.supply_range(resp.need.wave, start, bytes);
      resp = await glue.handle_request(...args);
    }
    const headers = new Headers(resp.headers as HeadersInit);
    headers.set('Access-Control-Allow-Origin', '*');
    if (!fallbackNotified.has(name)) {
      fallbackNotified.add(name);
      console.warn(
        `[LocalWave] service worker not serving "${name}"; in-page fallback engaged`
      );
      try {
        fallbackListener?.(name);
      } catch {
        /* listener errors must not break serving */
      }
    }
    return new Response(resp.body, { status: resp.status, headers });
  } catch (error) {
    console.warn('[LocalWave] in-page fallback failed:', error);
    return null;
  }
}

/**
 * Answer a wave-data fetch forwarded from the waveform worker.
 * The WASM provider in the worker fetches /api/wave/<name>/*
 * itself; those requests normally depend on the page's service
 * worker to serve locally held waves — the path that proved
 * unreliable. The worker now forwards them here: serve from the
 * in-page core when the wave is local, and perform the real
 * request from the page (and relay the response) otherwise.
 */
export async function serveWorkerWaveFetch(req: {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: ArrayBuffer | null;
}): Promise<{ status: number; headers: [string, string][]; body: ArrayBuffer }> {
  try {
    const u = new URL(req.url, location.origin);
    const m = u.pathname.match(/^\/api\/wave\/([^/]+)\/(.+)$/);
    if (m) {
      const name = decodeURIComponent(m[1]);
      if (name !== 'list' && m[2] !== 'file') {
        const range = req.headers['range'] ?? req.headers['Range'];
        const local = await serveLocalWaveFallback(
          name,
          req.method,
          u.pathname + u.search,
          range,
          req.body ? new Uint8Array(req.body) : undefined
        );
        if (local) {
          return {
            status: local.status,
            headers: [...local.headers.entries()] as [string, string][],
            body: await local.arrayBuffer(),
          };
        }
      }
    }
  } catch (error) {
    console.warn('[LocalWave] worker fetch via page failed:', error);
  }
  const resp = await fetch(req.url, {
    method: req.method,
    headers: req.headers,
    body: req.body ?? undefined,
  });
  return {
    status: resp.status,
    headers: [...resp.headers.entries()] as [string, string][],
    body: await resp.arrayBuffer(),
  };
}
