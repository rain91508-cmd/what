// ============================================
// API Service - Server Communication
// ============================================
//
// Responsibilities (per spec.md):
// - HTTP/1.1 Range request support
// - Knowledge base download
// - Waveform data fetching
// - Error handling and retry logic

import type {
  ApiResponse,
  ApiError,
  ServerConfig,
  WaveformSignal,
  KdbListResponse,
  WaveListResponse,
  ServerKdbFileInfo,
  ServerWaveFileInfo,
} from '../types';
import { serveLocalWaveFallback } from '../modules/wSignal/localWaveCore';
import { readBodyWithProgress, type DownloadProgress } from './downloadProgress';

// Static-server mode: a plain file host that cannot run the API.
// The client fetches <base>/kdb_fst/what-index.json (written by
// make_static_index.py) and synthesizes the list/info responses
// from it; KDB and FST files are then fetched by plain path, and
// all waveform data is served locally (see localWaveStore).
export interface StaticIndexEntry {
  name: string;
  path: string;
  size?: number;
  checksum?: string;
}

export interface StaticIndex {
  kdbs: StaticIndexEntry[];
  waves: StaticIndexEntry[];
  projects: StaticIndexEntry[];
}

/** Resolve with the first promise that fulfills; reject when all reject. */
function firstSuccess<T>(promises: Promise<T>[]): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    let pending = promises.length;
    if (pending === 0) {
      reject(new Error('no promises'));
      return;
    }
    for (const p of promises) {
      p.then(resolve, () => {
        if (--pending === 0) reject(new Error('all probes failed'));
      });
    }
  });
}

interface KdbInfoResponse {
  kdb_info: {
    design_name: string;
    version: string;
    signal_count: number;
    module_count: number;
    file_size: number;
    checksum: string;
  };
}

class ApiService {
  private baseUrl: string = '';
  private connected = false;
  private serverMode: 'unknown' | 'api' | 'static' = 'unknown';
  private staticIndex: StaticIndex | null = null;
  private detectPromise: Promise<'api' | 'static' | 'unknown'> | null = null;
  private probedWaveList: WaveListResponse | null = null;
  // Default timeout: 30s for normal requests, 5s for health check
  private requestTimeout = 30000;

  configure(config: ServerConfig): void {
    // Auto-use HTTPS for port 443, otherwise respect useHttps flag
    const protocol = (config.useHttps || config.port === 443) ? 'https' : 'http';
    this.baseUrl = `${protocol}://${config.host}:${config.port}`;
    this.serverMode = 'unknown';
    this.staticIndex = null;
    this.detectPromise = null;
    this.probedWaveList = null;
  }

  clearConfig(): void {
    this.baseUrl = '';
    this.connected = false;
    this.serverMode = 'unknown';
    this.staticIndex = null;
    this.detectPromise = null;
    this.probedWaveList = null;
  }

  isConnected(): boolean {
    return this.connected;
  }

  hasConfig(): boolean {
    return this.baseUrl !== '';
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  isStaticMode(): boolean {
    return this.serverMode === 'static';
  }

  getServerMode(): 'unknown' | 'api' | 'static' {
    return this.serverMode;
  }

  /**
   * Decide whether the configured server speaks the API or is a
   * static file host. Both probes run in parallel and the first
   * SUCCESS wins: a static host 404s the API quickly and an API
   * server 404s the manifest quickly, so an error must never beat
   * a slower success.
   */
  async detectServerMode(): Promise<'api' | 'static' | 'unknown'> {
    if (this.serverMode !== 'unknown') return this.serverMode;
    if (!this.baseUrl) return 'unknown';
    if (!this.detectPromise) {
      this.detectPromise = this.runModeDetection();
    }
    const mode = await this.detectPromise;
    if (mode === 'unknown') {
      // Allow a later retry (e.g. the next health-check tick).
      this.detectPromise = null;
    }
    return mode;
  }

  private async runModeDetection(): Promise<'api' | 'static' | 'unknown'> {
    const apiProbe = (async (): Promise<'api'> => {
      const response = await this.fetchWithTimeout(`${this.baseUrl}/api/wave/list`, 5000);
      if (!response.ok) throw new Error(`API probe: HTTP ${response.status}`);
      const body = await response.json();
      if (!Array.isArray(body?.data?.waves)) {
        throw new Error('API probe: malformed wave list');
      }
      this.probedWaveList = body.data as WaveListResponse;
      return 'api';
    })();
    const staticProbe = (async (): Promise<'static'> => {
      const response = await this.fetchWithTimeout(`${this.baseUrl}/kdb_fst/what-index.json`, 5000);
      if (!response.ok) throw new Error(`Static probe: HTTP ${response.status}`);
      const body = await response.json();
      if (!body || (!Array.isArray(body.kdbs) && !Array.isArray(body.waves))) {
        throw new Error('Static probe: malformed index');
      }
      this.staticIndex = {
        kdbs: Array.isArray(body.kdbs) ? body.kdbs : [],
        waves: Array.isArray(body.waves) ? body.waves : [],
        projects: Array.isArray(body.projects) ? body.projects : [],
      };
      return 'static';
    })();
    try {
      const mode = await firstSuccess([apiProbe, staticProbe]);
      this.serverMode = mode;
      if (mode === 'static') this.connected = true;
      console.log(`[API] Server mode detected: ${mode}`);
      return mode;
    } catch {
      return 'unknown';
    }
  }

  private async usesStaticIndex(): Promise<boolean> {
    if (this.serverMode === 'unknown') {
      await this.detectServerMode();
    }
    return this.serverMode === 'static';
  }

  private staticKdbList(): ApiResponse<KdbListResponse> {
    const kdbs = (this.staticIndex?.kdbs ?? []).map((e) => ({
      name: e.name,
      file_size: e.size ?? 0,
      is_valid: true,
      modified_time: 0,
      checksum: e.checksum ?? '',
    }));
    return {
      status: 'success',
      data: { kdbs, summary: { total: kdbs.length, valid: kdbs.length, invalid: 0 } },
      error: null,
    };
  }

  private staticWaveList(): ApiResponse<WaveListResponse> {
    const waves = (this.staticIndex?.waves ?? []).map((e) => ({
      name: e.name,
      file_size: e.size ?? 0,
      is_valid: true,
      modified_time: 0,
      checksum: e.checksum ?? '',
    }));
    return {
      status: 'success',
      data: { waves, summary: { total: waves.length, valid: waves.length, invalid: 0 } },
      error: null,
    };
  }

  /** URL the KDB download worker should fetch for this KDB. */
  getKdbFileUrl(kdbName: string): string {
    if (this.serverMode === 'static') {
      const entry = this.staticIndex?.kdbs.find((k) => k.name === kdbName);
      if (entry) return this.resolveStaticPath(entry.path);
    }
    return `${this.baseUrl}/api/kdb/${encodeURIComponent(kdbName)}/file`;
  }

  /** URL the local wave import should fetch for this waveform. */
  getWaveFileUrl(waveName: string): string {
    if (this.serverMode === 'static') {
      const entry = this.staticIndex?.waves.find((w) => w.name === waveName);
      if (entry) return this.resolveStaticPath(entry.path);
    }
    return `${this.baseUrl}/api/wave/${encodeURIComponent(waveName)}/file`;
  }

  /** Project zips a static server offers for download, from its
   * index (empty in API mode or when the index lists none). */
  getStaticProjects(): StaticIndexEntry[] {
    return this.staticIndex?.projects ?? [];
  }

  /** Fetch one file from a static server (an index entry's path,
   * resolved against <base>/kdb_fst/ like every static file). */
  async downloadStaticFile(
    path: string,
    onProgress?: DownloadProgress,
    expectedSize?: number
  ): Promise<Uint8Array> {
    const response = await this.fetchWithTimeout(this.resolveStaticPath(path), 120000);
    if (!response.ok) {
      throw new Error(`download failed: HTTP ${response.status} for ${path}`);
    }
    return new Uint8Array(await readBodyWithProgress(response, onProgress, expectedSize));
  }

  private resolveStaticPath(path: string): string {
    if (/^https?:\/\//i.test(path)) return path;
    // Manifest entries are relative paths resolved against the
    // manifest's own directory: <base>/kdb_fst/.
    return `${this.baseUrl}/kdb_fst/${path.replace(/^\//, '')}`;
  }

  /**
   * Create a fetch request with AbortController timeout.
   * Returns the Response on success, throws on timeout or network error.
   */
  private async fetchWithTimeout(
    url: string,
    timeoutMs: number,
    init?: RequestInit
  ): Promise<Response> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const response = await fetch(url, { ...init, signal: controller.signal });
      return response;
    } finally {
      clearTimeout(timer);
    }
  }

  /**
   * If `endpoint` is a wave-data endpoint (/api/wave/<name>/... —
   * never the list, never the file download), try answering it
   * from the in-page local wave core. Returns null when the wave
   * is not served locally or the core cannot answer, so the caller
   * keeps its original network result. Engages only after the
   * network request has failed: the service worker path stays
   * primary, this rescues environments where the worker is not
   * serving (blocked, broken install) and the remote server —
   * which has no such wave — would otherwise 404 every lookup.
   */
  private async tryLocalWave(
    endpoint: string,
    method: string,
    range: string | undefined,
    body?: Uint8Array
  ): Promise<Response | null> {
    const match = endpoint.match(/^\/api\/wave\/([^/]+)\/(.+)$/);
    if (!match) return null;
    const name = decodeURIComponent(match[1]);
    if (name === 'list' || match[2].split('?')[0] === 'file') return null;
    const local = await serveLocalWaveFallback(name, method, endpoint, range, body);
    if (local && !local.ok) {
      console.info(`[LocalWave] fallback core answered ${local.status} for ${endpoint}`);
    }
    return local;
  }

  // Generic API request
  private async request<T>(
    endpoint: string,
    options?: RequestInit,
    timeoutMs?: number
  ): Promise<ApiResponse<T>> {
    let bodyBytes: Uint8Array | undefined;
    if (options?.body instanceof ArrayBuffer) {
      bodyBytes = new Uint8Array(options.body);
    } else if (typeof options?.body === 'string') {
      bodyBytes = new TextEncoder().encode(options.body);
    }

    // Check if configured. A locally served wave's data lives
    // entirely in the browser, so wave-data endpoints try the
    // in-page fallback even with no server configured (a fresh
    // page load starts unconfigured; opening a local project
    // before connecting must still load its waveform).
    if (!this.baseUrl) {
      const local = await this.tryLocalWave(
        endpoint,
        options?.method ?? 'GET',
        undefined,
        bodyBytes
      );
      if (local && local.ok) {
        try {
          const data: any = await local.json();
          const responseData = data.data !== undefined ? data.data : data;
          return { status: 'success', data: responseData, error: null };
        } catch {
          /* fall through to NOT_CONFIGURED */
        }
      }
      const error: ApiError = {
        code: 'NOT_CONFIGURED',
        message: 'Server not configured. Please connect first.',
      };
      return { status: 'error', data: null, error };
    }

    try {
      let response = await this.fetchWithTimeout(
        `${this.baseUrl}${endpoint}`,
        timeoutMs ?? this.requestTimeout,
        {
          ...options,
          headers: {
            ...options?.headers,
          },
        }
      );

      if (!response.ok) {
        response =
          (await this.tryLocalWave(endpoint, options?.method ?? 'GET', undefined, bodyBytes)) ??
          response;
      }

      if (!response.ok) {
        // Try to get detailed error message from response body
        let errorMessage = response.statusText;
        let errorCode = `HTTP_${response.status}`;
        try {
          const errorData = await response.json();
          // Priority: error.message > message > error (string) > error (object)
          if (errorData && errorData.error) {
            if (errorData.error.message) {
              errorMessage = errorData.error.message;
              if (errorData.error.code) {
                errorCode = errorData.error.code;
              }
            } else if (typeof errorData.error === 'string') {
              errorMessage = errorData.error;
            } else {
              errorMessage = JSON.stringify(errorData.error);
            }
          } else if (errorData && errorData.message) {
            errorMessage = errorData.message;
          }
        } catch {
          // If JSON parsing fails, use statusText
        }
        
        const error: ApiError = {
          code: errorCode,
          message: errorMessage,
        };
        return { status: 'error', data: null, error };
      }

      // Wrap success-path JSON parse in its own try/catch so a non-JSON 200
      // is reported as PARSE_ERROR, not NETWORK_ERROR.
      let data: any;
      try {
        data = await response.json();
      } catch (parseError) {
        // A static host answers unknown /api/wave/* paths with its SPA
        // fallback HTML and HTTP 200, so a non-JSON 200 here usually means
        // the service worker is not serving the local wave (blocked or
        // broken install) and the request reached the server instead.
        // Give the in-page local-wave fallback its chance before
        // reporting PARSE_ERROR — without this, every signal lookup
        // fails and adding a signal ends in "Signal not found".
        const local = await this.tryLocalWave(
          endpoint,
          options?.method ?? 'GET',
          undefined,
          bodyBytes
        );
        if (local && local.ok) {
          try {
            const localData: any = await local.json();
            const localResponseData =
              localData.data !== undefined ? localData.data : localData;
            return { status: 'success', data: localResponseData, error: null };
          } catch {
            /* fall through to the original PARSE_ERROR */
          }
        }
        const apiError: ApiError = {
          code: 'PARSE_ERROR',
          message: `Server returned non-JSON response for ${response.status}`,
        };
        return { status: 'error', data: null, error: apiError };
      }
      // A locally serving layer that cannot actually serve may
      // answer 200 with the server's error envelope instead of
      // failing the request; treat that as a failure for wave-data
      // endpoints and give the in-page fallback its chance.
      if (data?.status === 'error') {
        const local = await this.tryLocalWave(
          endpoint,
          options?.method ?? 'GET',
          undefined,
          bodyBytes
        );
        if (local && local.ok) {
          try {
            const localData: any = await local.json();
            const localResponseData =
              localData.data !== undefined ? localData.data : localData;
            return { status: 'success', data: localResponseData, error: null };
          } catch {
            /* fall through to the original error envelope */
          }
        }
        const error: ApiError = {
          code: data.error?.code ?? 'SERVER_ERROR',
          message: data.error?.message ?? 'Server error',
        };
        return { status: 'error', data: null, error };
      }
      // Support both { data: ... } wrapper and direct response
      const responseData = data.data !== undefined ? data.data : data;
      return { status: 'success', data: responseData, error: null };
    } catch (error) {
      const local = await this.tryLocalWave(
        endpoint,
        options?.method ?? 'GET',
        undefined,
        bodyBytes
      );
      if (local && local.ok) {
        try {
          const data: any = await local.json();
          const responseData = data.data !== undefined ? data.data : data;
          return { status: 'success', data: responseData, error: null };
        } catch {
          /* fall through to the network error below */
        }
      }
      const apiError: ApiError = {
        code: (error instanceof DOMException && error.name === 'AbortError')
          ? 'TIMEOUT' : 'NETWORK_ERROR',
        message: error instanceof Error ? error.message : 'Unknown error',
      };
      return { status: 'error', data: null, error: apiError };
    }
  }

  // Binary request with Range support
  private async binaryRequest(
    endpoint: string,
    range?: { start: number; end: number }
  ): Promise<{ data: ArrayBuffer; totalSize?: number; contentRange?: string } | null> {
    try {
      const headers: HeadersInit = {};
      if (range) {
        headers['Range'] = `bytes=${range.start}-${range.end}`;
      }

      let response = await this.fetchWithTimeout(
        `${this.baseUrl}${endpoint}`,
        this.requestTimeout,
        { headers }
      );

      if (!response.ok && response.status !== 206) {
        const local = await this.tryLocalWave(
          endpoint,
          'GET',
          range ? `bytes=${range.start}-${range.end}` : undefined
        );
        if (!local) {
          return null;
        }
        response = local;
      }

      if (!response.ok && response.status !== 206) {
        return null;
      }

      // A static host answers unknown /api/wave/* paths with its SPA
      // fallback HTML and HTTP 200. Binary wave data is never HTML, so
      // an HTML content-type here means the service worker is not serving
      // the local wave and the request reached the server instead — hand
      // the in-page local-wave fallback the request rather than returning
      // the HTML bytes as wave data.
      const contentType = response.headers.get('Content-Type') || '';
      if (contentType.includes('text/html')) {
        const local = await this.tryLocalWave(
          endpoint,
          'GET',
          range ? `bytes=${range.start}-${range.end}` : undefined
        );
        if (local && (local.ok || local.status === 206)) {
          response = local;
        } else {
          return null;
        }
      }

      const data = await response.arrayBuffer();
      const contentRange = response.headers.get('Content-Range') || undefined;
      let totalSize: number | undefined;

      if (contentRange) {
        const match = contentRange.match(/\/(\d+)$/);
        if (match) {
          totalSize = parseInt(match[1], 10);
        }
      }

      return { data, totalSize, contentRange };
    } catch (error) {
      const local = await this.tryLocalWave(
        endpoint,
        'GET',
        range ? `bytes=${range.start}-${range.end}` : undefined
      );
      if (local && (local.ok || local.status === 206)) {
        const data = await local.arrayBuffer();
        const contentRange = local.headers.get('Content-Range') || undefined;
        let totalSize: number | undefined;
        if (contentRange) {
          const match = contentRange.match(/\/(\d+)$/);
          if (match) {
            totalSize = parseInt(match[1], 10);
          }
        }
        return { data, totalSize, contentRange };
      }
      console.error('Binary request failed:', error);
      return null;
    }
  }

  // Knowledge Base APIs
  async getKdbList(): Promise<ApiResponse<KdbListResponse>> {
    if (await this.usesStaticIndex()) return this.staticKdbList();
    return this.request('/api/kdb');
  }

  async getKdbInfo(kdbName: string): Promise<ApiResponse<KdbInfoResponse>> {
    if (await this.usesStaticIndex()) {
      const entry = this.staticIndex?.kdbs.find((k) => k.name === kdbName);
      if (!entry) {
        return {
          status: 'error',
          data: null,
          error: { code: 'NOT_FOUND', message: `KDB not in static index: ${kdbName}` },
        };
      }
      return {
        status: 'success',
        data: {
          kdb_info: {
            design_name: entry.name,
            version: '',
            signal_count: 0,
            module_count: 0,
            file_size: entry.size ?? 0,
            checksum: entry.checksum ?? '',
          },
        },
        error: null,
      };
    }
    return this.request(`/api/kdb/${encodeURIComponent(kdbName)}`);
  }

  // Note: downloadKdb removed - use kdbDownloadManager with Web Worker instead
  // for streaming download + zstd decompression + batch storage

  // Waveform APIs
  async getWaveformList(): Promise<ApiResponse<WaveListResponse>> {
    if (await this.usesStaticIndex()) return this.staticWaveList();
    if (this.probedWaveList) {
      // Reuse the detection probe's response for the first list call.
      const data = this.probedWaveList;
      this.probedWaveList = null;
      return { status: 'success', data, error: null };
    }
    return this.request('/api/wave/list');
  }

  // Check if KDB has changed by comparing checksum.
  // Returns a tri-state: 'changed', 'unchanged', or 'error'.
  async checkKdbChanged(kdbName: string, localChecksum?: string): Promise<{ status: 'changed' | 'unchanged' | 'error'; serverInfo?: ServerKdbFileInfo }> {
    const response = await this.getKdbList();
    if (response.status !== 'success' || !response.data) {
      return { status: 'error' };
    }

    const serverKdb = response.data.kdbs.find(k => k.name === kdbName);
    if (!serverKdb) {
      return { status: 'error' };
    }

    // If no local checksum, consider it as changed (needs download)
    if (!localChecksum) {
      return { status: 'changed', serverInfo: serverKdb };
    }

    // Compare checksums
    const changed = serverKdb.checksum !== localChecksum;
    return { status: changed ? 'changed' : 'unchanged', serverInfo: serverKdb };
  }

  // Check if Waveform has changed by comparing checksum.
  // Returns a tri-state: 'changed', 'unchanged', or 'error'.
  async checkWaveformChanged(waveName: string, localChecksum?: string): Promise<{ status: 'changed' | 'unchanged' | 'error'; serverInfo?: ServerWaveFileInfo }> {
    const response = await this.getWaveformList();
    if (response.status !== 'success' || !response.data) {
      return { status: 'error' };
    }

    const serverWave = response.data.waves.find(w => w.name === waveName);
    if (!serverWave) {
      return { status: 'error' };
    }

    // If no local checksum, consider it as changed (needs download)
    if (!localChecksum) {
      return { status: 'changed', serverInfo: serverWave };
    }

    // Compare checksums
    const changed = serverWave.checksum !== localChecksum;
    return { status: changed ? 'changed' : 'unchanged', serverInfo: serverWave };
  }

  async getWaveformSignals(
    waveformName: string,
    options?: {
      nameRegex?: string;
      handleFrom?: number;
      handleTo?: number;
      limit?: number;
      offset?: number;
    }
  ): Promise<ApiResponse<{ signals: WaveformSignal[]; count: number }>> {
    const params = new URLSearchParams();
    if (options?.nameRegex) params.set('name_regex', options.nameRegex);
    if (options?.handleFrom !== undefined) params.set('handle_from', options.handleFrom.toString());
    if (options?.handleTo !== undefined) params.set('handle_to', options.handleTo.toString());
    if (options?.limit !== undefined) params.set('limit', options.limit.toString());
    if (options?.offset !== undefined) params.set('offset', options.offset.toString());

    return this.request(`/api/wave/${encodeURIComponent(waveformName)}/signals?${params}`);
  }

  async getWaveformSignalInfo(
    waveformName: string,
    signalName: string
  ): Promise<ApiResponse<{
    timeRange: { start: number; end: number; unit: string };
    transitionCount: number;
    lodLevels: number[];
  }>> {
    return this.request(`/api/wave/${encodeURIComponent(waveformName)}/info/${encodeURIComponent(signalName)}`);
  }

  // Get waveform file metadata
  async getWaveformInfo(waveformName: string): Promise<ApiResponse<{
    wave_info: {
      name: string;
      file_size: number;
      signal_count: number;
      start_time: number;
      end_time: number;
      time_unit: string;
      time_precision: string;
      version: string;
      date: string;
    }
  }>> {
    // The server can replace an FST without changing this URL. Always
    // revalidate waveform timing metadata instead of reusing a prior response.
    return this.request(`/api/wave/${encodeURIComponent(waveformName)}/info`, {
      cache: 'no-store',
    });
  }

  async downloadWaveformChunk(
    waveformName: string,
    signalName: string,
    lod: number,
    timeRange: { start: number; end: number },
    range?: { start: number; end: number },
    compress?: 'none' | 'zstd' | 'lz4'
  ): Promise<ArrayBuffer | null> {
    const params = new URLSearchParams();
    params.set('lod', lod.toString());
    params.set('start', timeRange.start.toString());
    params.set('end', timeRange.end.toString());
    if (compress) params.set('compress', compress);

    const endpoint = `/api/wave/${encodeURIComponent(waveformName)}/signals/${encodeURIComponent(signalName)}/data?${params}`;
    const result = await this.binaryRequest(endpoint, range);
    return result?.data || null;
  }

  /**
   * Download waveform chunk with LoD0Unit time range
   * Server API now uses LoD0Unit directly
   * @param waveformName - Waveform name
   * @param signalName - Signal name
   * @param lod - Level of detail
   * @param lod0TimeRange - Time range in LoD0Units { start, end }
   * @param range - Optional byte range for partial download
   * @param compress - Compression type
   */
  async downloadWaveformChunkLod0(
    waveformName: string,
    signalName: string,
    lod: number,
    lod0TimeRange: { start: number; end: number },
    range?: { start: number; end: number },
    compress?: 'none' | 'zstd' | 'lz4'
  ): Promise<ArrayBuffer | null> {
    // Server API now uses LoD0Unit directly, no conversion needed
    return this.downloadWaveformChunk(
      waveformName,
      signalName,
      lod,
      lod0TimeRange,
      range,
      compress
    );
  }

  // Connection test (short timeout: 5s)
  async testConnection(): Promise<boolean> {
    if (this.serverMode === 'static') {
      // A static host has no /health; the fetched manifest is the
      // liveness proof, and the mode lasts for the session.
      this.connected = true;
      return true;
    }
    if (this.serverMode === 'unknown') {
      const mode = await this.detectServerMode();
      if (mode === 'static') {
        this.connected = true;
        return true;
      }
      if (mode === 'unknown') {
        this.connected = false;
        return false;
      }
      // 'api': fall through to the /health probe below.
    }
    try {
      const response = await this.fetchWithTimeout(`${this.baseUrl}/health`, 5000);
      // Validate content-type to avoid false positives from proxy error pages
      if (!response.ok) {
        this.connected = false;
        return false;
      }
      const ct = response.headers.get('Content-Type') || '';
      if (ct.includes('json') || ct.includes('text')) {
        this.connected = true;
        return true;
      }
      // Non-JSON/text response from health endpoint is suspicious
      console.warn(`[API] /health returned unexpected Content-Type: ${ct}, accepting anyway`);
      this.connected = true;
      return true;
    } catch (error) {
      this.connected = false;
      return false;
    }
  }

  // POST request
  async post<T>(endpoint: string, body: unknown): Promise<ApiResponse<T>> {
    return this.request<T>(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
  }
}

// Singleton instance
export const apiService = new ApiService();
