// ============================================
// Large File Controller
// ============================================
// Manages large file viewing with windowed loading
// Coordinates between Monaco editor and OPFS Reader Worker
//
// Architecture:
// - LargeFileController (main thread)
//   ├─ OPFS Reader Worker (for chunk reading)
//   ├─ WindowManager (tracks visible window)
//   └─ MonacoAdapter (updates editor)

// ============================================
// Constants
// ============================================

const LARGE_FILE_THRESHOLD = 2 * 1024 * 1024; // 2MB threshold for large file mode
const WINDOW_SIZE = 2000; // Minimum number of lines in a window
const BUFFER_LINES = 1000; // Extra lines to load before/after visible area

// ============================================
// Types
// ============================================

export interface FileMetadata {
  id: number;
  path: string;
  name: string;
  fullName: string;
  size: number;
  totalLines: number;
  kdbId: string;
}

export interface WindowState {
  startLine: number;
  endLine: number;
  visibleStart: number;
  visibleEnd: number;
}

export interface LargeFileCallbacks {
  onContentChange: (content: string, startLine: number) => void;
  onLoadingChange: (loading: boolean) => void;
  onError: (error: string) => void;
}

interface WindowLoadRequest {
  startLine: number;
  endLine: number;
  promise: Promise<void>;
  resolve: () => void;
  reject: (error: unknown) => void;
}

// ============================================
// Large File Controller
// ============================================

export class LargeFileController {
  private worker: Worker | null = null;
  private metadata: FileMetadata | null = null;
  private windowState: WindowState = {
    startLine: 1,
    endLine: WINDOW_SIZE,
    visibleStart: 1,
    visibleEnd: 100,
  };
  private callbacks: LargeFileCallbacks;
  private isLoading = false;
  private activeLoad: WindowLoadRequest | null = null;
  private pendingLoads: WindowLoadRequest[] = [];
  private loadedWindow: { startLine: number; endLine: number } | null = null;
  private disposed = false;
  private initialized = false;
  private initializationPromise: Promise<boolean> | null = null;
  private disposedPromise: Promise<void>;
  private resolveDisposed!: () => void;

  constructor(callbacks: LargeFileCallbacks) {
    this.callbacks = callbacks;
    this.disposedPromise = new Promise(resolve => {
      this.resolveDisposed = resolve;
    });
  }

  /**
   * Check if file should use large file mode
   */
  static isLargeFile(metadata: FileMetadata): boolean {
    return metadata.size > LARGE_FILE_THRESHOLD;
  }

  /**
   * Initialize controller with file metadata
   */
  async init(metadata: FileMetadata): Promise<boolean> {
    this.metadata = metadata;
    if (this.initializationPromise) return this.initializationPromise;
    this.initializationPromise = this.initializeWorker(metadata);
    return this.initializationPromise;
  }

  private async initializeWorker(metadata: FileMetadata): Promise<boolean> {
    try {
      // Create worker
      this.worker = new Worker(
        new URL('../workers/opfsReader.worker.ts', import.meta.url),
        { type: 'module' }
      );

      // Set up message handler
      this.worker.onmessage = (event) => {
        this.handleWorkerMessage(event.data);
      };

      this.worker.onerror = (error) => {
        console.error('[LargeFileController] Worker error:', error);
        const message = 'Worker error: ' + error.message;
        this.failLoads(new Error(message));
        this.callbacks.onError(message);
      };

      // Initialize worker with file
      const result = await this.sendMessage({
        type: 'init',
        kdbId: metadata.kdbId,
        fileId: metadata.id,
      });

      if (result.type === 'initialized') {
        console.log('[LargeFileController] Initialized with', result.lineCount, 'lines');
        this.initialized = true;
        return true;
      } else if (result.type === 'error') {
        throw new Error(result.error || 'Failed to initialize');
      }

      return false;
    } catch (error) {
      console.error('[LargeFileController] Failed to init:', error);
      this.initialized = false;
      this.callbacks.onError(error instanceof Error ? error.message : 'Unknown error');
      return false;
    }
  }

  /**
   * Send message to worker and wait for response
   */
  private sendMessage(message: unknown): Promise<any> {
    return new Promise((resolve, reject) => {
      if (!this.worker) {
        reject(new Error('Worker not initialized'));
        return;
      }

      const handler = (event: MessageEvent) => {
        this.worker!.removeEventListener('message', handler);
        resolve(event.data);
      };

      this.worker.addEventListener('message', handler);
      this.worker.postMessage(message);
    });
  }

  /**
   * Handle messages from worker
   */
  private handleWorkerMessage(data: any): void {
    switch (data.type) {
      case 'lines':
        this.handleLinesLoaded(data.text);
        break;
      case 'error': {
        const message = data.error || 'Unknown error';
        this.failLoads(new Error(message));
        this.callbacks.onError(message);
        break;
      }
    }
  }

  /**
   * Handle loaded lines
   */
  private handleLinesLoaded(text: string): void {
    const completed = this.activeLoad;
    if (!completed) return;

    this.loadedWindow = {
      startLine: completed.startLine,
      endLine: completed.endLine,
    };

    // Update the model and its absolute-line offset before completing the load
    // promise. Callers of ensureWindow may now safely translate the target line.
    this.callbacks.onContentChange(text, completed.startLine);
    this.activeLoad = null;
    this.isLoading = false;
    completed.resolve();
    this.startNextLoad();
  }

  /**
   * Update visible range and ensure its buffered window is loaded before resolving.
   */
  async ensureWindow(visibleStart: number, visibleEnd: number): Promise<void> {
    if (this.disposed) return;
    if (!this.worker || !this.metadata) {
      throw new Error('Large file controller is not initialized');
    }
    if (!this.initialized) {
      const ready = this.initializationPromise
        ? await Promise.race([
            this.initializationPromise,
            this.disposedPromise.then(() => false),
          ])
        : false;
      if (this.disposed) return;
      if (!ready || !this.initialized || !this.worker || !this.metadata) {
        throw new Error('Large file controller is not initialized');
      }
    }

    const totalLines = Math.max(1, this.metadata.totalLines || visibleEnd + BUFFER_LINES);
    const firstVisible = Math.max(1, Math.min(totalLines, Math.floor(visibleStart)));
    const lastVisible = Math.max(firstVisible, Math.min(totalLines, Math.floor(visibleEnd)));
    const requiredStart = Math.max(1, firstVisible - BUFFER_LINES);
    const requiredEnd = Math.min(totalLines, lastVisible + BUFFER_LINES);

    this.windowState.visibleStart = firstVisible;
    this.windowState.visibleEnd = lastVisible;

    const covers = (window: { startLine: number; endLine: number } | null) =>
      !!window && window.startLine <= requiredStart && window.endLine >= requiredEnd;

    // A buffered range can be slightly larger than WINDOW_SIZE when the visible
    // viewport itself is wide; extend the window enough to cover the full request.
    const newStart = requiredStart;
    const newEnd = Math.min(
      totalLines,
      Math.max(requiredEnd, newStart + WINDOW_SIZE - 1)
    );

    while (!this.disposed) {
      if (this.activeLoad && covers(this.activeLoad)) {
        await this.activeLoad.promise;
        continue;
      }

      const pending = this.pendingLoads.find(request => covers(request));
      if (pending) {
        await pending.promise;
        continue;
      }

      if (!this.activeLoad && this.pendingLoads.length === 0 && covers(this.loadedWindow)) {
        return;
      }

      await this.loadWindow(newStart, newEnd);
    }
  }

  /**
   * Load a window, resolving only after the worker returns and onContentChange ran.
   */
  private loadWindow(startLine: number, endLine: number): Promise<void> {
    if (this.disposed) return Promise.resolve();

    let resolve!: () => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<void>((resolvePromise, rejectPromise) => {
      resolve = resolvePromise;
      reject = rejectPromise;
    });
    const request: WindowLoadRequest = { startLine, endLine, promise, resolve, reject };

    if (this.activeLoad) {
      this.pendingLoads.push(request);
    } else {
      this.startWindowLoad(request);
    }

    return promise;
  }

  private startWindowLoad(request: WindowLoadRequest): void {
    if (this.disposed) {
      request.resolve();
      return;
    }

    this.activeLoad = request;
    this.isLoading = true;
    this.windowState.startLine = request.startLine;
    this.windowState.endLine = request.endLine;
    this.callbacks.onLoadingChange(true);

    try {
      if (!this.worker) throw new Error('Worker not initialized');
      this.worker.postMessage({
        type: 'readLines',
        startLine: request.startLine,
        endLine: request.endLine,
      });
    } catch (error) {
      this.activeLoad = null;
      this.isLoading = false;
      request.reject(error);
      this.callbacks.onError(error instanceof Error ? error.message : 'Failed to load');
      this.startNextLoad();
    }
  }

  private startNextLoad(): void {
    if (this.disposed || this.activeLoad) return;

    while (this.pendingLoads.length > 0) {
      const request = this.pendingLoads.shift()!;
      if (
        this.loadedWindow &&
        this.loadedWindow.startLine <= request.startLine &&
        this.loadedWindow.endLine >= request.endLine
      ) {
        request.resolve();
        continue;
      }
      this.startWindowLoad(request);
      return;
    }

    this.callbacks.onLoadingChange(false);
  }

  private failLoads(error: Error): void {
    this.activeLoad?.reject(error);
    this.activeLoad = null;
    for (const request of this.pendingLoads) request.reject(error);
    this.pendingLoads = [];
    this.isLoading = false;
    this.callbacks.onLoadingChange(false);
  }

  /**
   * Get current window state
   */
  getWindowState(): WindowState {
    return { ...this.windowState };
  }

  /**
   * True only when the current controller window matches content installed in the editor.
   */
  isWindowReady(): boolean {
    return !this.disposed && this.initialized &&
      !this.activeLoad &&
      this.pendingLoads.length === 0 &&
      !!this.loadedWindow &&
      this.windowState.startLine === this.loadedWindow.startLine &&
      this.windowState.endLine === this.loadedWindow.endLine;
  }

  /**
   * Get file metadata
   */
  getMetadata(): FileMetadata | null {
    return this.metadata;
  }

  /**
   * Clean up resources
   */
  dispose(): void {
    this.disposed = true;
    this.initialized = false;
    this.resolveDisposed();
    this.activeLoad?.resolve();
    this.activeLoad = null;
    for (const request of this.pendingLoads) request.resolve();
    this.pendingLoads = [];
    this.isLoading = false;

    if (this.worker) {
      this.worker.postMessage({ type: 'close' });
      this.worker.terminate();
      this.worker = null;
    }
  }
}

// ============================================
// Small File Handler (for comparison)
// ============================================

export async function loadSmallFile(
  fileId: number,
  kdbId: string
): Promise<string | null> {
  // For small files, load entire content directly
  const { get_source_file_content } = await import('../core/storage/kdbStorage');
  return get_source_file_content(fileId, kdbId);
}
