/**
 * FST-derived signal browsing fallback.
 *
 * When no KDB is loaded (e.g. C910 C1: KDB generation refuses the
 * 167 MiB AST JSON over the 64 MiB cap), the Hierarchy/Signals
 * panels used to be empty even though dump.fst loaded fine, so
 * Add Signal was impossible. The wave engine already lists every
 * FST signal (handle/name/type/width) via
 * GET /api/wave/<name>/signals; this module turns that flat list
 * into the scope tree + per-scope Signal[] the panels browse.
 *
 * Signals built here carry their exact FST path as both fullName
 * and waveSignalName with fstDerived set: adding one is an
 * identity prefix mapping ('' -> ''), no prefix discovery dialog.
 */
import { PortDirection, SignalType, type Signal } from '../../types/kdb';
import type { WaveformSignal } from '../../types';

export interface FstScopeNode {
  /** Full scope path, e.g. "TOP" or "soc.dut"; '' for root-level signals. */
  path: string;
  /** Leaf scope name shown in the tree. */
  name: string;
  children: FstScopeNode[];
  /** Signals directly in this scope. */
  signalCount: number;
}

export interface FstSignalIndex {
  roots: FstScopeNode[];
  /** scope path -> signals directly in that scope */
  signalsByScope: Map<string, Signal[]>;
  totalSignals: number;
}

/** Split an FST signal name into scope path + leaf (range stripped
 * from the leaf for display; fullName keeps the exact engine name). */
export function splitFstSignalName(fullName: string): { scope: string; leaf: string } {
  const base = fullName.replace(/\s*\[\d+(?::\d+)?\]$/, '');
  const dot = base.lastIndexOf('.');
  if (dot < 0) return { scope: '', leaf: base };
  return { scope: base.slice(0, dot), leaf: base.slice(dot + 1) };
}

function parseRange(fullName: string, width: number): { msb: number; lsb: number; arrayIndex?: string } {
  const m = fullName.match(/\[(\d+)(?::(\d+))?\]$/);
  if (m) {
    // A single-index suffix on a multi-bit var is an unpacked-array
    // element index, not a bit range: keep the index in the display
    // name and take the element width from the FST var.
    if (m[2] === undefined && width > 1) {
      return { msb: width - 1, lsb: 0, arrayIndex: m[1] };
    }
    const msb = parseInt(m[1], 10);
    const lsb = m[2] !== undefined ? parseInt(m[2], 10) : msb;
    return { msb, lsb };
  }
  return { msb: Math.max(0, width - 1), lsb: 0 };
}

export function fstSignalToSignal(ws: WaveformSignal, localIndex: number, globalId: number): Signal {
  const { leaf } = splitFstSignalName(ws.name);
  const { msb, lsb, arrayIndex } = parseRange(ws.name, ws.width);
  return {
    // A unique per-row id, not the FST handle: alias vars share a
    // handle, so handle-based ids make aliases collide in selection
    // and waveform-cache maps. parentModuleId 0 + fstDerived mark it
    // as having no KDB declaration.
    globalId,
    localIndex,
    name: arrayIndex !== undefined ? `${leaf}[${arrayIndex}]` : leaf,
    fullName: ws.name,
    signalType: SignalType.LOGIC,
    direction: PortDirection.UNKNOWN,
    msb,
    lsb,
    driverLocations: [],
    parentModuleId: 0,
    waveSignalName: ws.name,
    fstDerived: true,
  };
}

export function buildFstSignalIndex(waveSignals: WaveformSignal[]): FstSignalIndex {
  const signalsByScope = new Map<string, Signal[]>();
  const scopeNodes = new Map<string, FstScopeNode>();
  const roots: FstScopeNode[] = [];

  const ensureScope = (path: string): FstScopeNode => {
    let node = scopeNodes.get(path);
    if (node) return node;
    const dot = path.lastIndexOf('.');
    node = {
      path,
      name: dot < 0 ? path : path.slice(dot + 1),
      children: [],
      signalCount: 0,
    };
    scopeNodes.set(path, node);
    if (dot < 0) {
      roots.push(node);
    } else {
      ensureScope(path.slice(0, dot)).children.push(node);
    }
    return node;
  };

  let nextGlobalId = 1;
  for (const ws of waveSignals) {
    const { scope } = splitFstSignalName(ws.name);
    const list = signalsByScope.get(scope) ?? [];
    list.push(fstSignalToSignal(ws, list.length, nextGlobalId++));
    signalsByScope.set(scope, list);
    if (scope) ensureScope(scope).signalCount += 1;
  }
  // Root-level signals (no scope) get a synthetic root so they are
  // browsable/selectable like any other scope.
  if (signalsByScope.has('')) {
    roots.unshift({
      path: '',
      name: '(top)',
      children: [],
      signalCount: signalsByScope.get('')!.length,
    });
  }
  const sortTree = (nodes: FstScopeNode[]) => {
    nodes.sort((a, b) => a.name.localeCompare(b.name));
    nodes.forEach(n => sortTree(n.children));
  };
  sortTree(roots);
  return { roots, signalsByScope, totalSignals: waveSignals.length };
}
