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
 */
import { apiService } from '../../services/api';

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
export async function setWaveServedLocally(waveName: string, local: boolean): Promise<void> {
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
    const url = `${apiService.getBaseUrl()}/api/wave/${encodeURIComponent(waveName)}/file`;
    const response = await fetch(url);
    if (!response.ok) {
      throw new Error(`Failed to download waveform ${waveName}: HTTP ${response.status}`);
    }
    const data = await response.arrayBuffer();
    await writeFile(dir, `${waveName}.fst`, data);
    console.log(`[LocalWave] Imported ${waveName}.fst (${data.byteLength} bytes) into OPFS`);
  }

  await writeFile(dir, `${waveName}.local`, '1');
  console.log(`[LocalWave] ${waveName} is now served locally`);
}
