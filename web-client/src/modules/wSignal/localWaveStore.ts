/**
 * Local wave store: OPFS-backed registry of waves the user chose to
 * serve locally (see the "Serve locally" checkbox in the wave
 * selection dialog).
 *
 * Layout in OPFS directory `localwaves/`:
 * - `<name>.fst`   — the downloaded FST bytes
 * - `<name>.local` — marker file: the wave service worker serves this
 *                    wave's /api/wave/<name>/* requests locally while
 *                    the marker exists, and passes them through to the
 *                    remote server when it does not.
 *
 * The service worker (public/wave-sw.js) reads the same layout.
 *
 * A wave can also be served from a local file the user picked
 * (registerLocalBlobWave): only a `<name>.blob` marker is written —
 * no bytes are copied anywhere. The page holds the File and posts
 * it to the service worker, which reads it demand-paged; after a
 * worker restart the worker asks via 'what-need-blob' and the page
 * re-posts it (session-scoped: closing the page ends the source).
 */
import { apiService } from '../../services/api';
import { notePickedWaveFile, forgetLocalWave } from './localWaveCore';
import { opfsDeleteWaveCache } from '../../core/cache/opfsAccess';

const LOCAL_WAVE_DIR = 'localwaves';

async function localWaveDir(): Promise<FileSystemDirectoryHandle> {
  const root = await navigator.storage.getDirectory();
  return root.getDirectoryHandle(LOCAL_WAVE_DIR, { create: true });
}

async function fileExists(dir: FileSystemDirectoryHandle, name: string): Promise<boolean> {
  try {
    await dir.getFileHandle(name);
    return true;
  } catch {
    return false;
  }
}

async function writeFile(dir: FileSystemDirectoryHandle, name: string, data: ArrayBuffer | string): Promise<void> {
  const handle = await dir.getFileHandle(name, { create: true });
  const writable = await (handle as any).createWritable();
  await writable.write(data);
  await writable.close();
}

/** Progress callback for FST downloads: bytes downloaded so far and
 * the total from Content-Length (0 when the server sends none). */
export type WaveDownloadProgress = (downloaded: number, total: number) => void;

/**
 * Read a fetch response body with progress reporting: stream the
 * body and invoke onProgress as chunks arrive. Falls back to a
 * single arrayBuffer() read when the response has no readable
 * stream.
 */
async function readBodyWithProgress(response: Response, onProgress?: WaveDownloadProgress): Promise<ArrayBuffer> {
  const total = Number(response.headers.get('Content-Length') || 0);
  const reader = response.body?.getReader();
  if (!reader) {
    const data = await response.arrayBuffer();
    onProgress?.(data.byteLength, total || data.byteLength);
    return data;
  }
  const parts: Uint8Array[] = [];
  let downloaded = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(value);
    downloaded += value.byteLength;
    onProgress?.(downloaded, total);
  }
  const data = new Uint8Array(downloaded);
  let offset = 0;
  for (const part of parts) {
    data.set(part, offset);
    offset += part.byteLength;
  }
  return data.buffer;
}

/** Whether the wave is currently marked for local serving. */
export async function isWaveServedLocally(waveName: string): Promise<boolean> {
  try {
    const dir = await localWaveDir();
    return await fileExists(dir, `${waveName}.local`);
  } catch {
    return false;
  }
}

/**
 * Set the wave's serving mode. Switching to local downloads the FST
 * from the server (GET /api/wave/<name>/file) into OPFS first if it
 * is not already there, then writes the marker the service worker
 * looks for. Switching to remote just removes the marker; the
 * downloaded bytes stay cached for a future switch back.
 */
export async function setWaveServedLocally(waveName: string, local: boolean, onProgress?: WaveDownloadProgress): Promise<void> {
  const dir = await localWaveDir();
  if (!local) {
    try {
      await dir.removeEntry(`${waveName}.local`);
    } catch {
      /* marker did not exist */
    }
    return;
  }

  if (!(await fileExists(dir, `${waveName}.fst`))) {
    const url = apiService.getWaveFileUrl(waveName);
    const response = await fetch(url);
    if (!response.ok) {
      throw new Error(`Failed to download waveform ${waveName}: HTTP ${response.status}`);
    }
    const data = await readBodyWithProgress(response, onProgress);
    await writeFile(dir, `${waveName}.fst`, data);
    console.log(`[LocalWave] Imported ${waveName}.fst (${data.byteLength} bytes) into OPFS`);
  }

  await writeFile(dir, `${waveName}.local`, '1');
  console.log(`[LocalWave] ${waveName} is now served locally`);
}

// ---- picked-file (Blob) waves ----

const pickedFiles = new Map<string, File>();
let blobBridgeInstalled = false;

function postBlobToWorker(name: string, file: File): void {
  try {
    // The bytes were replaced: the worker must drop its held
    // source and core registration first, or it keeps serving
    // byte windows cached from the previous file.
    navigator.serviceWorker?.controller?.postMessage({
      type: 'what-forget-wave',
      wave: name,
    });
    navigator.serviceWorker?.controller?.postMessage({
      type: 'what-register-blob',
      wave: name,
      blob: file,
    });
  } catch {
    /* the worker asks again via what-need-blob when it needs it */
  }
}

function installBlobBridge(): void {
  if (blobBridgeInstalled || !('serviceWorker' in navigator)) return;
  blobBridgeInstalled = true;
  navigator.serviceWorker.addEventListener('message', (event) => {
    const data = event.data || {};
    if (data.type === 'what-need-blob' && data.wave) {
      const file = pickedFiles.get(data.wave);
      if (file) postBlobToWorker(data.wave, file);
    }
  });
}

/**
 * Register a user-picked .fst file as a locally served wave and
 * return its wave name (the file's stem). No copy of the file is
 * made: the worker reads the posted Blob demand-paged.
 */
/**
 * Import a waveform from a direct URL (the File menu's "Open
 * Waveform URL...", mirroring Open KDB URL): the file is
 * downloaded into OPFS under the URL filename's stem and marked
 * for local serving, then opened by name. The service worker is
 * told to forget any previous source for the name first, since
 * the bytes may differ from an earlier import.
 */
export async function importWaveFromUrl(url: string, onProgress?: WaveDownloadProgress): Promise<string> {
  const segment = decodeURIComponent(
    new URL(url).pathname.split('/').filter(Boolean).pop() || ''
  );
  const stem = segment.replace(/\.fst$/i, '');
  if (!stem) {
    throw new Error(`Cannot derive a waveform name from URL: ${url}`);
  }
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(`Failed to download waveform from ${url}: HTTP ${response.status}`);
  }
  const data = await readBodyWithProgress(response, onProgress);
  void opfsDeleteWaveCache(stem);
  const dir = await localWaveDir();
  await writeFile(dir, `${stem}.fst`, data);
  await writeFile(dir, `${stem}.local`, '1');
  forgetLocalWave(stem);
  try {
    navigator.serviceWorker?.controller?.postMessage({
      type: 'what-forget-wave',
      wave: stem,
    });
  } catch {
    /* no controller yet; the worker has nothing to forget */
  }
  console.log(`[LocalWave] Imported ${stem}.fst from URL (${data.byteLength} bytes) into OPFS`);
  return stem;
}

export async function registerLocalBlobWave(file: File): Promise<string> {
  const stem = file.name.replace(/\.fst$/i, '');
  // The bytes behind this name were (re)produced: any tiles the
  // waveform provider persisted for the previous bytes are stale.
  void opfsDeleteWaveCache(stem);
  pickedFiles.set(stem, file);
  notePickedWaveFile(stem, file);
  installBlobBridge();
  const dir = await localWaveDir();
  await writeFile(dir, `${stem}.blob`, '1');
  postBlobToWorker(stem, file);
  console.log(`[LocalWave] ${stem} is served locally from the picked file (${file.size} bytes)`);
  return stem;
}
