import { PortDirection, type SignalDef } from '../../types/kdb';
import { kdbManager, type SignalConnection } from '../knowledge/kdbManager';
import { verifiedDiagramSymbolForDefinition } from './diagramSymbols';
import { diagramSymbolForDefinitionName } from './diagramSymbolDescriptors';

export interface CompatibleConnections {
  drivers: SignalConnection[];
  loads: SignalConnection[];
}

interface Binding {
  port: string;
  signal: string;
  msb?: number;
  lsb?: number;
}

interface RecoveredEdge {
  a: { gid: number; moduleId: number };
  b: { gid: number; moduleId: number };
  /** True when a is the child port and b is the parent expression. */
  childDrivesParent: boolean;
  line: number;
}

type Snapshot = { kdbId: string; generation: number };

const instanceCache = new Map<string, Promise<RecoveredEdge[]>>();
const sourceCache = new Map<string, Promise<string | null>>();
const indexedSourceCache = new Map<string, Promise<{ text: string; lines: number[] } | null>>();
const definitionCache = new Map<string, Promise<SignalDef[] | null>>();
let cacheToken: string | null = null;

function esc(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** Replace comments and quoted strings while preserving newlines and positions. */
export function maskVerilog(source: string): string {
  let out = '';
  let mode: 'code' | 'line' | 'block' | 'string' = 'code';
  for (let i = 0; i < source.length; i++) {
    const c = source[i];
    const n = source[i + 1];
    if (mode === 'line') out += c === '\n' ? (mode = 'code', '\n') : ' ';
    else if (mode === 'block') {
      if (c === '*' && n === '/') { out += '  '; i++; mode = 'code'; }
      else out += c === '\n' ? '\n' : ' ';
    } else if (mode === 'string') {
      if (c === '\\' && n !== undefined) { out += n === '\n' ? ' \n' : '  '; i++; }
      else if (c === '"') { out += ' '; mode = 'code'; }
      else out += c === '\n' ? '\n' : ' ';
    } else if (c === '/' && n === '/') { out += '  '; i++; mode = 'line'; }
    else if (c === '/' && n === '*') { out += '  '; i++; mode = 'block'; }
    else if (c === '"') { out += ' '; mode = 'string'; }
    else out += c;
  }
  return out;
}

function matchingParen(source: string, open: number): number {
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === '(') depth++;
    else if (source[i] === ')' && --depth === 0) return i;
  }
  return -1;
}

/** Parse only safe named bindings. Constants are ignored; complex expressions reject the instance. */
export function parseSimpleNamedBindings(body: string): Binding[] | null {
  const parts: string[] = [];
  let start = 0;
  let depth = 0;
  for (let i = 0; i < body.length; i++) {
    if (body[i] === '[') depth++;
    else if (body[i] === ']') { if (--depth < 0) return null; }
    else if (body[i] === ',' && depth === 0) { parts.push(body.slice(start, i)); start = i + 1; }
  }
  if (depth !== 0) return null;
  parts.push(body.slice(start));
  const result: Binding[] = [];
  const ports = new Set<string>();
  for (const raw of parts) {
    const part = raw.trim();
    if (!part) return null;
    const named = /^\.([A-Za-z_$][\w$]*)\s*\((.*)\)$/.exec(part);
    if (!named || ports.has(named[1])) return null;
    ports.add(named[1]);
    const expression = named[2].trim();
    if (/^(?:\d+'[sS]?[bodhBODH][0-9a-fA-F_xXzZ?]+|\d+)$/.test(expression)) continue;
    const match = /^([A-Za-z_$][\w$]*)(?:\[\s*(\d+)(?:\s*:\s*(\d+))?\s*\])?$/.exec(expression);
    if (!match) return null;
    const [, signal, first, second] = match;
    result.push(second === undefined
      ? { port: named[1], signal, ...(first === undefined ? {} : { msb: Number(first), lsb: Number(first) }) }
      : { port: named[1], signal, msb: Number(first), lsb: Number(second) });
  }
  return result;
}

function within(value: number, a: number, b: number): boolean {
  return Number.isInteger(value) && value >= Math.min(a, b) && value <= Math.max(a, b);
}
function width(msb: number, lsb: number): number { return Math.abs(msb - lsb) + 1; }
function validRange(msb: number, lsb: number): boolean {
  return Number.isInteger(msb) && Number.isInteger(lsb) && msb >= 0 && lsb >= 0;
}
function signalBounds(def: SignalDef, actual: { msb: number; lsb: number }): { msb: number; lsb: number } {
  return { msb: actual.msb ?? def.msb ?? 0, lsb: actual.lsb ?? def.lsb ?? 0 };
}
function currentSnapshot(): Snapshot | null {
  const kdbId = kdbManager.getCurrentKdbId();
  return kdbId ? { kdbId, generation: kdbManager.getModuleGeneration() } : null;
}
function sameSnapshot(snapshot: Snapshot): boolean {
  return kdbManager.getCurrentKdbId() === snapshot.kdbId
    && kdbManager.getModuleGeneration() === snapshot.generation;
}
function prepareCache(snapshot: Snapshot): void {
  const token = `${snapshot.kdbId}:${snapshot.generation}`;
  if (cacheToken !== token) {
    instanceCache.clear();
    sourceCache.clear();
    indexedSourceCache.clear();
    definitionCache.clear();
    cacheToken = token;
  }
}

async function getSource(fileId: number, snapshot: Snapshot): Promise<string | null> {
  const key = `${snapshot.kdbId}:${snapshot.generation}:${fileId}`;
  let pending = sourceCache.get(key);
  if (!pending) {
    pending = kdbManager.getSourceFileContent(fileId);
    sourceCache.set(key, pending);
  }
  return pending;
}

async function getIndexedSource(fileId: number, snapshot: Snapshot): Promise<{ text: string; lines: number[] } | null> {
  const key = `${snapshot.kdbId}:${snapshot.generation}:${fileId}`;
  let pending = indexedSourceCache.get(key);
  if (!pending) {
    pending = getSource(fileId, snapshot).then(source => {
      if (!source) return null;
      const text = maskVerilog(source);
      const lines = [0];
      for (let i = 0; i < text.length; i++) if (text[i] === '\n') lines.push(i + 1);
      return { text, lines };
    });
    indexedSourceCache.set(key, pending);
  }
  return pending;
}

async function verifiedDefinitionPorts(definitionId: number, name: string, fileId: number, snapshot: Snapshot): Promise<SignalDef[] | null> {
  const key = `${snapshot.kdbId}:${snapshot.generation}:${definitionId}`;
  let pending = definitionCache.get(key);
  if (!pending) {
    pending = (async () => {
      const [defs, info, source] = await Promise.all([
        kdbManager.getSignalDefs(definitionId),
        kdbManager.getFileInfo(fileId),
        getSource(fileId, snapshot),
      ]);
      if (!sameSnapshot(snapshot) || !source || !info
          || info.path.split(/[\\/]/).pop()?.toLowerCase() !== 'cmos_cells.v') return null;
      const symbol = verifiedDiagramSymbolForDefinition(name,
        defs.filter(d => d.direction !== PortDirection.UNKNOWN).map(d => ({ name: d.name, direction: d.direction })), source);
      return symbol ? defs : null;
    })();
    definitionCache.set(key, pending);
  }
  return pending;
}

async function recoverInstance(instanceId: number, snapshot: Snapshot): Promise<RecoveredEdge[]> {
  const child = kdbManager.getModuleById(instanceId);
  if (!child || !child.isInstance || child.defModuleId <= 0) return [];
  const parent = kdbManager.getModuleById(child.parentModuleId);
  const definition = kdbManager.getModuleById(child.defModuleId);
  if (!parent || !definition || !parent.childModuleIds.includes(instanceId)) return [];
  if (!diagramSymbolForDefinitionName(definition.name)) return [];
  const parentDefinition = parent.isInstance && parent.defModuleId > 0
    ? kdbManager.getModuleById(parent.defModuleId) : parent;
  const site = child.definition;
  const parentRange = parentDefinition?.definition;
  const childRange = definition.definition;
  if (!parentDefinition || !parentRange || !childRange || !site
      || site.fileId <= 0 || site.startLine <= 0 || site.endLine < site.startLine
      || site.fileId !== parentRange.fileId
      || site.startLine < parentRange.startLine || site.endLine > parentRange.endLine) return [];
  const parentSource = await getIndexedSource(parentRange.fileId, snapshot);
  if (!sameSnapshot(snapshot) || !parentSource) return [];
  const { text: parentMasked, lines } = parentSource;
  const siteStart = lines[site.startLine - 1];
  const siteEnd = lines[site.endLine] ?? parentMasked.length;
  const parentEnd = lines[parentRange.endLine] ?? parentMasked.length;
  if (siteStart === undefined || siteEnd < siteStart || siteEnd > parentEnd) return [];
  const childName = definition.name.replace(/^work@/, '').split('.').pop()!;
  const instanceName = child.name.split('.').pop()!;
  if (!childName || !instanceName) return [];
  const pattern = new RegExp(`\\b${esc(childName)}\\s+${esc(instanceName)}\\s*\\(`, 'g');
  const defs = await verifiedDefinitionPorts(child.defModuleId, definition.name, childRange.fileId, snapshot);
  if (!sameSnapshot(snapshot) || !defs) return [];
  const parentDefinitionId = parent.isInstance && parent.defModuleId > 0
    ? parent.defModuleId : child.parentModuleId;
  const parentDefs = await kdbManager.getSignalDefs(parentDefinitionId);
  if (!sameSnapshot(snapshot) || !parentDefs.length) return [];
  if (new Set(defs.map(d => d.name)).size !== defs.length || new Set(parentDefs.map(d => d.name)).size !== parentDefs.length) return [];
  const edges: RecoveredEdge[] = [];
  let siteMatches = 0;
  let match: RegExpExecArray | null;
  const siteText = parentMasked.slice(siteStart, siteEnd);
  while ((match = pattern.exec(siteText))) {
    const line = site.startLine + siteText.slice(0, match.index).split('\n').length - 1;
    siteMatches++;
    const open = siteStart + pattern.lastIndex - 1;
    const close = matchingParen(parentMasked, open);
    if (close < 0 || close >= parentEnd || !/^\s*;/.test(parentMasked.slice(close + 1, parentEnd))) continue;
    const bindings = parseSimpleNamedBindings(parentMasked.slice(open + 1, close));
    if (!bindings) continue;
    for (const binding of bindings) {
      const portIndex = defs.findIndex(d => d.name === binding.port);
      const parentIndex = parentDefs.findIndex(d => d.name === binding.signal);
      if (portIndex < 0 || parentIndex < 0) continue;
      const port = defs[portIndex];
      const parentDef = parentDefs[parentIndex];
      const childGid = child.signalInstsStartId + portIndex;
      const parentGid = parent.signalInstsStartId + parentIndex;
      if (!Number.isSafeInteger(childGid) || !Number.isSafeInteger(parentGid)
        || childGid < 0 || parentGid < 0 || portIndex >= defs.length || parentIndex >= parentDefs.length) continue;
      const parentInst = kdbManager.getSignalInstByGlobalId(parentGid);
      const childInst = kdbManager.getSignalInstByGlobalId(childGid);
      if (!parentInst || !childInst || parentInst.parentModuleId !== child.parentModuleId
          || childInst.parentModuleId !== instanceId) continue;
      const pb = signalBounds(parentDef, parentInst);
      const cb = signalBounds(port, childInst);
      if (!validRange(pb.msb, pb.lsb) || !validRange(cb.msb, cb.lsb)) continue;
      if (binding.msb === undefined) {
        if (width(pb.msb, pb.lsb) !== width(cb.msb, cb.lsb)) continue;
      } else if (!within(binding.msb, pb.msb, pb.lsb) || !within(binding.lsb!, pb.msb, pb.lsb)
        || width(binding.msb, binding.lsb!) !== width(cb.msb, cb.lsb)) continue;
      edges.push({ a: { gid: childGid, moduleId: instanceId }, b: { gid: parentGid, moduleId: child.parentModuleId },
        childDrivesParent: port.direction === PortDirection.OUTPUT, line });
    }
  }
  return siteMatches === 1 ? edges : [];
}

function pairKey(gid: number, moduleId: number): string { return `${moduleId}:${gid}`; }
function addUnique(list: SignalConnection[], item: SignalConnection, blocked: Set<string>): void {
  const key = pairKey(item.signalGlobalId, item.moduleId);
  if (!blocked.has(key)) { list.push(item); blocked.add(key); }
}

export async function getCompatibleSignalConnections(signalGlobalId: number): Promise<CompatibleConnections> {
  const snapshot = currentSnapshot();
  const base = await kdbManager.getSignalConnections(signalGlobalId);
  if (snapshot && !sameSnapshot(snapshot)) return { drivers: [], loads: [] };
  const result: CompatibleConnections = { drivers: [...base.drivers], loads: [...base.loads] };
  if (!snapshot) return result;
  prepareCache(snapshot);
  const targetModuleId = kdbManager.getSignalParentModuleId(signalGlobalId);
  const target = targetModuleId ? kdbManager.getModuleById(targetModuleId) : null;
  if (!target) return result;
  const instanceIds = [...new Set(target.isInstance ? [targetModuleId!, ...target.childModuleIds] : target.childModuleIds)];
  const edges: RecoveredEdge[] = [];
  for (const instanceId of instanceIds) {
    const key = `${snapshot.kdbId}:${snapshot.generation}:${instanceId}`;
    let pending = instanceCache.get(key);
    if (!pending) { pending = recoverInstance(instanceId, snapshot); instanceCache.set(key, pending); }
    edges.push(...await pending);
    if (!sameSnapshot(snapshot)) return { drivers: [], loads: [] };
  }
  const existingPairs = new Set([
    ...result.drivers.map(c => pairKey(c.signalGlobalId, c.moduleId)),
    ...result.loads.map(c => pairKey(c.signalGlobalId, c.moduleId)),
  ]);
  const recovered = new Set<string>();
  for (const edge of edges) {
    const isChild = edge.a.gid === signalGlobalId && edge.a.moduleId === targetModuleId;
    const isParent = edge.b.gid === signalGlobalId && edge.b.moduleId === targetModuleId;
    if (!isChild && !isParent) continue;
    const other = isChild ? edge.b : edge.a;
    const currentIsDriver = isChild ? !edge.childDrivesParent : edge.childDrivesParent;
    const key = pairKey(other.gid, other.moduleId);
    if (recovered.has(key)) continue;
    recovered.add(key);
    addUnique(currentIsDriver ? result.drivers : result.loads,
      { signalGlobalId: other.gid, moduleId: other.moduleId, line: edge.line, kind: 4, edgeTriggered: false, origin: 'def' },
      existingPairs);
  }
  return result;
}

export function clearCompatibleConnectionCache(): void {
  instanceCache.clear();
  sourceCache.clear();
  indexedSourceCache.clear();
  definitionCache.clear();
  cacheToken = null;
}
