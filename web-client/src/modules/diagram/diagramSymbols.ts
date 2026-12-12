import { PortDirection, type Module } from '../../types/kdb';
import { kdbManager } from '../knowledge/kdbManager';
import {
  diagramSymbolForDefinitionName,
  diagramSymbolPortsMatch,
  type DiagramSymbolDescriptor,
} from './diagramSymbolDescriptors';
import cmosCellsSource from '../../../../examples/synth-gates/cmos_cells.v?raw';

// KDBs can be rebuilt under the same id. Definition object identity changes
// on reload, so a WeakMap cannot accidentally reuse an earlier design's match.
const resolved = new WeakMap<Module, DiagramSymbolDescriptor | null>();
const resolving = new WeakMap<Module, Promise<DiagramSymbolDescriptor | null>>();

function normalizeVerilog(source: string): string {
  return source.replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/\/\/.*$/gm, '')
    .replace(/\s+/g, '');
}

// KDB source content can include additional compilation-unit text after the
// library file. Verify the complete named module, not the entire source blob.
function normalizedModule(source: string, name: string): string | null {
  const uncommented = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '');
  const definitions = [...uncommented.matchAll(/\bmodule\s+([A-Za-z_$][\w$]*)\s*\([\s\S]*?\bendmodule\b/g)]
    .filter(match => match[1] === name);
  return definitions.length === 1 ? normalizeVerilog(definitions[0][0]) : null;
}

/** Match only the checked-in CMOS definition and its exact port contract. */
export function verifiedDiagramSymbolForDefinition(
  name: string,
  ports: readonly { name: string; direction: number }[],
  source: string,
): DiagramSymbolDescriptor | null {
  const symbol = diagramSymbolForDefinitionName(name);
  if (!symbol) return null;
  const localName = name.startsWith('work@') ? name.slice(5) : name;
  const expected = normalizedModule(cmosCellsSource, localName);
  if (!expected || normalizedModule(source, localName) !== expected) return null;
  if (!diagramSymbolPortsMatch(
    symbol, ports, PortDirection.INPUT, PortDirection.OUTPUT,
  )) return null;
  return symbol;
}

function definitionId(moduleId: number): number {
  const module = kdbManager.getModuleById(moduleId);
  return module?.isInstance && module.defModuleId > 0 ? module.defModuleId : moduleId;
}

async function resolveDefinition(definitionModuleId: number): Promise<DiagramSymbolDescriptor | null> {
  const definition = kdbManager.getModuleById(definitionModuleId);
  if (!definition || definition.isInstance) return null;
  if (resolved.has(definition)) return resolved.get(definition) ?? null;
  const pending = resolving.get(definition);
  if (pending) return pending;

  const task = (async () => {
    const symbol = diagramSymbolForDefinitionName(definition.name);
    if (!symbol || !definition.definition?.fileId) return null;
    const [ports, source, sourceText] = await Promise.all([
      kdbManager.getSignalDefs(definitionModuleId),
      kdbManager.getFileInfo(definition.definition.fileId),
      kdbManager.getSourceFileContent(definition.definition.fileId),
    ]);
    // A KDB may have been replaced while its file metadata was loading.
    if (kdbManager.getModuleById(definitionModuleId) !== definition) return null;
    if (!source || source.path.split(/[\\/]/).pop()?.toLowerCase() !== 'cmos_cells.v' || !sourceText) return null;
    const actualPorts = ports.filter(port => port.direction !== PortDirection.UNKNOWN);
    return verifiedDiagramSymbolForDefinition(definition.name, actualPorts, sourceText);
  })();

  resolving.set(definition, task);
  try {
    const value = await task;
    resolved.set(definition, value);
    return value;
  } finally {
    resolving.delete(definition);
  }
}

/** Resolve symbols for drawn blocks, memoized per loaded definition object. */
export async function resolveDiagramSymbols(moduleIds: readonly number[]): Promise<boolean> {
  if (!kdbManager.getCurrentKdbId()) return false;
  const ids = [...new Set(moduleIds.map(definitionId))].filter(id => id > 0);
  const definitions = ids.map(id => kdbManager.getModuleById(id)).filter((m): m is Module => !!m);
  const hadAll = definitions.every(definition => resolved.has(definition));
  await Promise.all(ids.map(resolveDefinition));
  return !hadAll;
}

/** Synchronous lookup for geometry/rendering after resolveDiagramSymbols has warmed the KDB cache. */
export function diagramSymbolForModule(moduleId: number): DiagramSymbolDescriptor | null {
  if (!kdbManager.getCurrentKdbId()) return null;
  const definition = kdbManager.getModuleById(definitionId(moduleId));
  return definition ? resolved.get(definition) ?? null : null;
}
