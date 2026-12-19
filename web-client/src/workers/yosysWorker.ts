/// <reference lib="webworker" />
import { buildYosysGateScript, YOSYS_VERSION, type YosysGateSettings } from '../modules/sim/yosysGates';

const decoder = new TextDecoder();
const encoder = new TextEncoder();

interface SynthesizeMessage {
  id: number;
  type: 'synthesize';
  settings: YosysGateSettings;
  files: Record<string, ArrayBuffer>;
  toolchainBase?: string;
}

interface YosysRunMessage {
  id: number;
  type: 'run';
  argv: string[];
  files: Record<string, ArrayBuffer>;
  toolchainBase?: string;
}

type YosysRequest = SynthesizeMessage | YosysRunMessage;

type YosysFileTree = { [name: string]: Uint8Array | YosysFileTree };

function bytes(value: unknown): Uint8Array | null {
  if (typeof value === 'string') return encoder.encode(value);
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) {
    return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  }
  if (value && typeof value === 'object') {
    try {
      return Uint8Array.from(Object.values(value as Record<string, number>));
    } catch {
      return null;
    }
  }
  return null;
}

function insertPath(tree: YosysFileTree, path: string, data?: Uint8Array): void {
  const parts = path.split('/').filter(Boolean);
  if (!parts.length || parts.some((part) => part === '.' || part === '..')) {
    throw new Error(`invalid YoWASP file path: ${path}`);
  }
  let directory = tree;
  for (const part of parts.slice(0, -1)) {
    const existing = directory[part];
    if (existing instanceof Uint8Array) throw new Error(`file/directory path collision: ${path}`);
    if (!existing) directory[part] = {};
    directory = directory[part] as YosysFileTree;
  }
  const filename = parts[parts.length - 1];
  if (data) {
    if (directory[filename] && !(directory[filename] instanceof Uint8Array)) {
      throw new Error(`file/directory path collision: ${path}`);
    }
    directory[filename] = data;
  } else if (!directory[filename]) {
    directory[filename] = {};
  } else if (directory[filename] instanceof Uint8Array) {
    throw new Error(`file/directory path collision: ${path}`);
  }
}

function readPath(tree: Record<string, unknown>, path: string): unknown {
  let value: unknown = tree;
  for (const part of path.split('/').filter(Boolean)) {
    if (!value || typeof value !== 'object') return undefined;
    value = (value as Record<string, unknown>)[part];
  }
  return value;
}

function isFileValue(value: unknown): boolean {
  if (typeof value === 'string' || value instanceof Uint8Array || value instanceof ArrayBuffer ||
      ArrayBuffer.isView(value) || Array.isArray(value)) return true;
  if (value && typeof value === 'object') {
    const values = Object.values(value as Record<string, unknown>);
    return values.length > 0 && values.every(item => typeof item === 'number');
  }
  return false;
}

function collectFiles(
  tree: unknown,
  prefix = '',
  out: Array<{ path: string; data: Uint8Array }> = [],
): Array<{ path: string; data: Uint8Array }> {
  if (!tree || typeof tree !== 'object' || isFileValue(tree)) return out;
  for (const [name, value] of Object.entries(tree as Record<string, unknown>)) {
    const path = prefix ? `${prefix}/${name}` : name;
    if (isFileValue(value)) {
      const data = bytes(value);
      if (data) out.push({ path, data });
    } else if (value && typeof value === 'object') {
      collectFiles(value, path, out);
    }
  }
  return out;
}

function sameBytes(left: ArrayBuffer, right: Uint8Array): boolean {
  const bytesLeft = new Uint8Array(left);
  if (bytesLeft.byteLength !== right.byteLength) return false;
  for (let index = 0; index < bytesLeft.byteLength; index++) {
    if (bytesLeft[index] !== right[index]) return false;
  }
  return true;
}

function collectChangedFiles(
  tree: unknown,
  originalFiles: Record<string, ArrayBuffer>,
): Record<string, ArrayBuffer> {
  const changed: Record<string, ArrayBuffer> = {};
  for (const { path, data } of collectFiles(tree)) {
    if (path.startsWith('/') || path.split('/').some(part => !part || part === '.' || part === '..')) continue;
    if (path.startsWith('tmp/yosys-liberty-scl-cache/')) continue;
    const original = originalFiles[path];
    if (original && sameBytes(original, data)) continue;
    changed[path] = data.buffer.slice(
      data.byteOffset,
      data.byteOffset + data.byteLength,
    ) as ArrayBuffer;
  }
  return changed;
}

// Pinned CDN URL by default, overridable per-message via toolchainBase
// for local E2E/mirrors (verilatorWorker precedent): the mirror serves
// the same layout (@yowasp/yosys/gen/bundle.js).
function yosysUrl(toolchainBase?: string): string {
  return toolchainBase
    ? `${toolchainBase.replace(/\/?$/, '/')}@yowasp/yosys/gen/bundle.js`
    : `https://cdn.jsdelivr.net/npm/@yowasp/yosys@${YOSYS_VERSION}/gen/bundle.js`;
}

async function loadYosys(toolchainBase?: string): Promise<(
  argv: string[],
  files: YosysFileTree,
  options: Record<string, unknown>,
) => Promise<Record<string, unknown>>> {
  const moduleUrl = yosysUrl(toolchainBase);
  const module = await import(/* @vite-ignore */ moduleUrl) as {
    runYosys: (
      argv: string[],
      files: YosysFileTree,
      options: Record<string, unknown>,
    ) => Promise<Record<string, unknown>>;
  };
  return module.runYosys;
}

self.addEventListener('message', (event: MessageEvent<YosysRequest>) => {
  const request = event.data;
  if (!request || (request.type !== 'synthesize' && request.type !== 'run')) return;
  void (async () => {
    const post = (message: Record<string, unknown>, transfer?: Transferable[]) =>
      self.postMessage({ id: request.id, ...message }, transfer ?? []);
    try {
      const runYosys = await loadYosys(request.toolchainBase);
      const inputFiles: YosysFileTree = {};
      for (const [path, buffer] of Object.entries(request.files)) {
        insertPath(inputFiles, path, new Uint8Array(buffer));
      }
      const options: Record<string, unknown> = {
        stdout: (chunk: unknown) => {
          if (chunk === null || chunk === undefined) return;
          const data = bytes(chunk);
          post({ type: 'log', stream: 'stdout', text: data ? decoder.decode(data) : String(chunk) });
        },
        stderr: (chunk: unknown) => {
          if (chunk === null || chunk === undefined) return;
          const data = bytes(chunk);
          post({ type: 'log', stream: 'stderr', text: data ? decoder.decode(data) : String(chunk) });
        },
        fetchProgress: (progress: { totalLength?: number; doneLength?: number }) =>
          post({ type: 'progress', total: progress.totalLength ?? 0, done: progress.doneLength ?? 0 }),
      };
      if (request.type === 'run') {
        const output = await runYosys(request.argv, inputFiles, options);
        const outputs = collectChangedFiles(output, request.files);
        post({ type: 'done', outputs }, Object.values(outputs));
        return;
      }
      const outputDir = request.settings.output.split('/').slice(0, -1).join('/');
      if (outputDir) insertPath(inputFiles, outputDir);
      const script = buildYosysGateScript(request.settings);
      const output = await runYosys(['-p', script], inputFiles, options);
      const netlist = bytes(readPath(output, request.settings.output));
      if (!netlist) throw new Error(`Yosys did not create ${request.settings.output}`);
      const transferable = netlist.buffer.slice(
        netlist.byteOffset,
        netlist.byteOffset + netlist.byteLength,
      ) as ArrayBuffer;
      post({ type: 'done', output: transferable }, [transferable]);
    } catch (error) {
      post({ type: 'error', error: (error as Error)?.message || String(error) });
    }
  })();
});
