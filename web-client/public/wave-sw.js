/* Local wave service worker.
 *
 * Intercepts /api/wave/<name>/* requests for waves the user marked
 * "Serve locally" in the wave selection dialog and answers them from
 * the in-browser wave core (the server's own fst-reader wave stack
 * compiled to WASM), reading the FST bytes from OPFS. Every other
 * request — including /api/wave/list and /api/wave/<name>/file —
 * passes through to the network untouched.
 *
 * OPFS layout (shared with src/modules/wSignal/localWaveStore.ts):
 *   localwaves/<name>.fst    downloaded FST bytes
 *   localwaves/<name>.local  marker: serve this wave locally
 */
importScripts('localwave/what_wave_core.js');

let coreReady = null;
const registered = new Set();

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

async function isMarkedLocal(name) {
  try {
    const dir = await localWaveDir();
    await dir.getFileHandle(name + '.local');
    return true;
  } catch {
    return false;
  }
}

async function ensureRegistered(name) {
  if (registered.has(name)) return;
  const dir = await localWaveDir();
  const handle = await dir.getFileHandle(name + '.fst');
  const file = await handle.getFile();
  const bytes = new Uint8Array(await file.arrayBuffer());
  wasm_bindgen.register_wave(name, bytes);
  registered.add(name);
}

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()));

self.addEventListener('fetch', (event) => {
  let url;
  try {
    url = new URL(event.request.url);
  } catch {
    return;
  }
  const match = url.pathname.match(/\/api\/wave\/([^/]+)\/(.+)$/);
  if (!match) return;
  const name = decodeURIComponent(match[1]);
  const rest = match[2];
  if (name === 'list' || rest === 'file') return; // always remote

  event.respondWith(
    (async () => {
      if (!(await isMarkedLocal(name))) {
        return fetch(event.request);
      }
      await ensureCore();
      await ensureRegistered(name);
      let body = new Uint8Array();
      if (event.request.method === 'POST') {
        body = new Uint8Array(await event.request.clone().arrayBuffer());
      }
      const range = event.request.headers.get('range');
      const resp = await wasm_bindgen.handle_request(
        event.request.method,
        url.pathname + url.search,
        range === null ? undefined : range,
        body
      );
      const headers = new Headers(resp.headers);
      headers.set('Access-Control-Allow-Origin', '*');
      return new Response(resp.body, { status: resp.status, headers });
    })()
  );
});
