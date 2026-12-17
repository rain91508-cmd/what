/** Progress callback for streamed downloads: bytes downloaded so
 * far and the total (expected size when known, else Content-Length,
 * 0 when neither is available). */
export type DownloadProgress = (downloaded: number, total: number) => void;

/**
 * Read a fetch response body with progress reporting: stream the
 * body and invoke onProgress as chunks arrive. Falls back to a
 * single arrayBuffer() read when the response has no readable
 * stream. `expectedTotal` (e.g. a static index entry's size) wins
 * over Content-Length, which may be the compressed size while the
 * reader yields decompressed bytes.
 */
export async function readBodyWithProgress(
  response: Response,
  onProgress?: DownloadProgress,
  expectedTotal?: number
): Promise<ArrayBuffer> {
  const total = expectedTotal && expectedTotal > 0
    ? expectedTotal
    : Number(response.headers.get('Content-Length') || 0);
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
