export const YOSYS_VERSION = '0.66.1164';

export interface YosysGateSettings {
  top: string;
  generation: string;
  defines: string[];
  includeDirs: string[];
  sources: string[];
  liberty: string;
  cellModels: string;
  output: string;
}

/** Build the ordered Yosys flow used by WHAT's `synth-gates` Make target. */
export function buildYosysGateScript(settings: YosysGateSettings): string {
  const quote = (value: string) => JSON.stringify(value);
  const readOptions = [
    ...(settings.generation === '2012' ? ['-sv'] : []),
    ...settings.defines.map((define) => `-D${define}`),
    ...settings.includeDirs.map((dir) => `-I${dir}`),
  ];
  const sourceArgs = settings.sources.map(quote);
  const topArgs = settings.top ? `-top ${settings.top}` : '-auto-top';
  const flow = [
    `read_verilog${readOptions.length ? ` ${readOptions.join(' ')}` : ''} ${sourceArgs.join(' ')}`,
    `read_verilog -lib ${quote(settings.cellModels)}`,
    `hierarchy -check ${topArgs}`,
    `synth ${topArgs}`,
    `dfflibmap -liberty ${quote(settings.liberty)}`,
    `abc -liberty ${quote(settings.liberty)}`,
    'opt_clean',
    'check -assert',
    `stat -liberty ${quote(settings.liberty)}`,
    `write_verilog -noattr ${quote(settings.output)}`,
  ];
  return flow.join(';\n');
}

export interface YosysGateRequest {
  files: Record<string, Uint8Array>;
  settings: YosysGateSettings;
  toolchainBase?: string;
}

export interface YosysGateResult {
  output: Uint8Array;
}

export type YosysLogSink = (stream: 'stdout' | 'stderr', text: string) => void;

let nextRequestId = 1;

/** Run YoWASP in its own worker so async WASM work never blocks the UI or shell worker. */
export function runYosysGateWorker(
  request: YosysGateRequest,
  onLog: YosysLogSink,
  signal?: AbortSignal,
  onCancelReady?: (cancel: () => void) => void,
): Promise<YosysGateResult> {
  const worker = new Worker(new URL('../../workers/yosysWorker.ts', import.meta.url), {
    type: 'module',
  });
  const id = nextRequestId++;
  return new Promise<YosysGateResult>((resolve, reject) => {
    let settled = false;
    const cleanup = () => {
      signal?.removeEventListener('abort', cancel);
      worker.terminate();
    };
    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      cleanup();
      fn();
    };
    const cancel = () => finish(() => reject(new DOMException('cancelled', 'AbortError')));
    onCancelReady?.(cancel);
    if (signal?.aborted) {
      cancel();
      return;
    }
    signal?.addEventListener('abort', cancel, { once: true });
    worker.addEventListener('message', (event: MessageEvent) => {
      const message = event.data as {
        id?: number;
        type?: string;
        stream?: 'stdout' | 'stderr';
        text?: string;
        total?: number;
        done?: number;
        output?: ArrayBuffer;
        error?: string;
      };
      if (message.id !== id) return;
      if (message.type === 'log') {
        if (message.text) onLog(message.stream ?? 'stdout', message.text);
        return;
      }
      if (message.type === 'progress') {
        const total = Number(message.total ?? 0);
        const done = Number(message.done ?? 0);
        const percent = total > 0 ? Math.floor((done * 100) / total) : 0;
        onLog('stdout', `[YoWASP] Downloading Yosys: ${percent}%\n`);
        return;
      }
      if (message.type === 'done') {
        if (message.output) {
          finish(() => resolve({ output: new Uint8Array(message.output!) }));
        } else {
          finish(() => reject(new Error('Yosys completed without a mapped netlist')));
        }
      } else if (message.type === 'error') {
        finish(() => reject(new Error(message.error || 'Yosys synthesis failed')));
      }
    });
    worker.addEventListener('error', (event: ErrorEvent) => {
      finish(() => reject(new Error(event.message || 'Yosys worker failed')));
    });
    const files: Record<string, ArrayBuffer> = {};
    for (const [path, bytes] of Object.entries(request.files)) {
      files[path] = bytes.buffer.slice(
        bytes.byteOffset,
        bytes.byteOffset + bytes.byteLength,
      ) as ArrayBuffer;
    }
    worker.postMessage({ id, type: 'synthesize', settings: request.settings, files, toolchainBase: request.toolchainBase },
      Object.values(files));
  });
}

export interface YosysCommandRequest {
  argv: string[];
  files: Record<string, Uint8Array>;
  toolchainBase?: string;
}

export interface YosysCommandResult {
  outputs: Record<string, Uint8Array>;
}

/** Run the standard Yosys CLI arguments against a project-backed virtual filesystem. */
export function runYosysCommandWorker(
  request: YosysCommandRequest,
  onLog: YosysLogSink,
  signal?: AbortSignal,
  onCancelReady?: (cancel: () => void) => void,
): Promise<YosysCommandResult> {
  const worker = new Worker(new URL('../../workers/yosysWorker.ts', import.meta.url), {
    type: 'module',
  });
  const id = nextRequestId++;
  return new Promise<YosysCommandResult>((resolve, reject) => {
    let settled = false;
    const cleanup = () => {
      signal?.removeEventListener('abort', cancel);
      worker.terminate();
    };
    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      cleanup();
      fn();
    };
    const cancel = () => finish(() => reject(new DOMException('cancelled', 'AbortError')));
    onCancelReady?.(cancel);
    if (signal?.aborted) {
      cancel();
      return;
    }
    signal?.addEventListener('abort', cancel, { once: true });
    worker.addEventListener('message', (event: MessageEvent) => {
      const message = event.data as {
        id?: number;
        type?: string;
        stream?: 'stdout' | 'stderr';
        text?: string;
        total?: number;
        done?: number;
        outputs?: Record<string, ArrayBuffer>;
        error?: string;
      };
      if (message.id !== id) return;
      if (message.type === 'log') {
        if (message.text) onLog(message.stream ?? 'stdout', message.text);
        return;
      }
      if (message.type === 'progress') {
        const total = Number(message.total ?? 0);
        const done = Number(message.done ?? 0);
        const percent = total > 0 ? Math.floor((done * 100) / total) : 0;
        onLog('stdout', `[YoWASP] Downloading Yosys: ${percent}%\n`);
        return;
      }
      if (message.type === 'done') {
        const outputs: Record<string, Uint8Array> = {};
        for (const [path, buffer] of Object.entries(message.outputs ?? {})) {
          outputs[path] = new Uint8Array(buffer);
        }
        finish(() => resolve({ outputs }));
      } else if (message.type === 'error') {
        finish(() => reject(new Error(message.error || 'Yosys command failed')));
      }
    });
    worker.addEventListener('error', (event: ErrorEvent) => {
      finish(() => reject(new Error(event.message || 'Yosys worker failed')));
    });
    const files: Record<string, ArrayBuffer> = {};
    for (const [path, bytes] of Object.entries(request.files)) {
      files[path] = bytes.buffer.slice(
        bytes.byteOffset,
        bytes.byteOffset + bytes.byteLength,
      ) as ArrayBuffer;
    }
    worker.postMessage({ id, type: 'run', argv: request.argv, files, toolchainBase: request.toolchainBase },
      Object.values(files));
  });
}
