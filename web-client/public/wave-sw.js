/* Local wave service worker.
 *
 * Intercepts /api/wave/<name>/* requests for waves served locally
 * and answers them from the in-browser wave core (the server's own
 * fst-reader wave stack compiled to WASM). Every other request —
 * including /api/wave/list and /api/wave/<name>/file — passes
 * through to the network untouched.
 *
 * The core is demand-paged (grill-ruled 2026-11-30): it registers
 * waves by length only and reports page misses; this worker
 * fetches a 4 MiB window from the wave's byte source, supplies it
 * to the core's page cache, and re-runs the request. A byte source
 * is a Blob, from either of:
 *
 *   OPFS layout (shared with src/modules/wSignal/localWaveStore.ts):
 *     localwaves/<name>.fst    downloaded FST bytes
 *     localwaves/<name>.local  marker: serve locally, source = OPFS
 *     localwaves/<name>.blob   marker: serve locally, source = a
 *                              local file the page picked; the page
 *                              posts the Blob to this worker and
 *                              re-posts it on request after a worker
 *                              restart (session-scoped, no copy).
 */
importScripts('localwave/what_wave_core.js');

const WINDOW = 4 * 1024 * 1024; // prefetch window per miss (Q2)
const MAX_ROUNDS = 4096;
const BLOB_WAIT_MS = 15000;

let coreReady = null;
const registered = new Set(); // names whose length is registered
const sources = new Map(); // name -> Blob
const blobWaiters = new Map(); // name -> { promise, resolve }

function ensureCore() {
  if (!coreReady) {
    coreReady = wasm_bindgen('localwave/what_wave_core_bg.wasm');
  }
  return coreReady;
}

async function localWaveDir() {
  const root = await navigator.storage.getDirectory();
  return root.getDirectoryHandle('localwaves');
}

async function markerExists(name, ext) {
  try {
    const dir = await localWaveDir();
    await dir.getFileHandle(name + ext);
    return true;
  } catch {
    return false;
  }
}

// Resolve the byte source for a locally served wave, or null when
// the wave is not served locally (or its Blob is unavailable).
async function getSource(name) {
  if (sources.has(name)) return sources.get(name);
  if (await markerExists(name, '.local')) {
    const dir = await localWaveDir();
    const handle = await dir.getFileHandle(name + '.fst');
    const file = await handle.getFile();
    sources.set(name, file);
    return file;
  }
  if (await markerExists(name, '.blob')) {
    return waitForBlob(name);
  }
  return null;
}

// Ask the open pages to (re-)post the picked file for this wave
// and wait for it. The page that picked the file holds it and
// answers; if none does within the timeout, the wave is
// unavailable (session-scoped source) and the request falls
// through to the network.
async function waitForBlob(name) {
  if (sources.has(name)) return sources.get(name);
  if (!blobWaiters.has(name)) {
    let resolve;
    const promise = new Promise((r) => (resolve = r));
    blobWaiters.set(name, { promise, resolve });
    const clients = await self.clients.matchAll({
      type: 'window',
      includeUncontrolled: true,
    });
    for (const client of clients) {
      client.postMessage({ type: 'what-need-blob', wave: name });
    }
  }
  const waiter = blobWaiters.get(name);
  const blob = await Promise.race([
    waiter.promise,
    new Promise((r) => setTimeout(() => r(null), BLOB_WAIT_MS)),
  ]);
  return blob || null;
}

self.addEventListener('message', (event) => {
  const data = event.data || {};
  if (data.type === 'what-forget-wave' && data.wave) {
    // The wave's bytes were replaced (URL re-import): drop the
    // held source and the core registration so the next request
    // re-resolves and re-registers from OPFS.
    sources.delete(data.wave);
    registered.delete(data.wave);
  }
  if (data.type === 'what-register-blob' && data.wave && data.blob) {
    sources.set(data.wave, data.blob);
    const waiter = blobWaiters.get(data.wave);
    if (waiter) {
      blobWaiters.delete(data.wave);
      waiter.resolve(data.blob);
    }
  }
});

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

// Cross-origin isolation fallback (coi-serviceworker pattern):
// the deployed _headers already send COOP/COEP, but a stale cached
// document or a host/proxy stripping them leaves the page
// non-isolated and SharedArrayBuffer (debug ring) unavailable.
// Re-assert the headers on same-origin document/worker responses;
// main.tsx reloads once when this worker takes control of a
// non-isolated page. This cannot help platforms that deny
// isolation outright (e.g. Android WebView without site
// isolation) — debug then refuses by name.
function withIsolationHeaders(response) {
  if (!response || response.status === 0 || response.type === 'opaque') {
    return response;
  }
  const headers = new Headers(response.headers);
  headers.set('Cross-Origin-Opener-Policy', 'same-origin');
  headers.set('Cross-Origin-Embedder-Policy', 'require-corp');
  headers.set('Cross-Origin-Resource-Policy', 'same-origin');
  const nullBody = [101, 204, 205, 304].includes(response.status);
  return new Response(nullBody ? null : response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

self.addEventListener('fetch', (event) => {
  let url;
  try {
    url = new URL(event.request.url);
  } catch {
    return;
  }
  if (
    url.origin === self.location.origin &&
    (event.request.mode === 'navigate' ||
      ['document', 'worker', 'sharedworker'].includes(event.request.destination))
  ) {
    event.respondWith(
      fetch(event.request).then(withIsolationHeaders, () =>
        fetch(event.request)
      )
    );
    return;
  }
  const match = url.pathname.match(/\/api\/wave\/([^/]+)\/(.+)$/);
  if (!match) return;
  const name = decodeURIComponent(match[1]);
  const rest = match[2];
  if (name === 'list' || rest === 'file') return; // always remote

  event.respondWith(
    (async () => {
      const source = await getSource(name);
      if (!source) {
        return fetch(event.request);
      }
      await ensureCore();
      if (!registered.has(name)) {
        wasm_bindgen.register_wave(name, source.size);
        registered.add(name);
      }
      let body = new Uint8Array();
      if (event.request.method === 'POST') {
        body = new Uint8Array(await event.request.clone().arrayBuffer());
      }
      const range = event.request.headers.get('range');
      const args = [
        event.request.method,
        url.pathname + url.search,
        range === null ? undefined : range,
        body,
      ];
      let resp = await wasm_bindgen.handle_request(...args);
      let rounds = 0;
      while (resp.need) {
        if (++rounds > MAX_ROUNDS) {
          return new Response('local wave core: page-miss loop', { status: 500 });
        }
        const start = resp.need.offset;
        const end = Math.min(source.size, start + WINDOW);
        const bytes = new Uint8Array(await source.slice(start, end).arrayBuffer());
        wasm_bindgen.supply_range(resp.need.wave, start, bytes);
        resp = await wasm_bindgen.handle_request(...args);
      }
      const headers = new Headers(resp.headers);
      headers.set('Access-Control-Allow-Origin', '*');
      return new Response(resp.body, { status: resp.status, headers });
    })()
  );
});
