/**
 * Block diagram model: builds blocks from KDB modules, groups ports into
 * buses (Grill 1), classifies signal connections as inner / outer / local
 * (Grills 2-4), and derives the wires between drawn blocks.
 *
 * Connection classification (the direction rule): for a port g of module
 * M and a connected signal h owned by module O -
 *   O == M or O == def(M), or h == 0 (constant)  -> local
 *   h is not a port of O (a net inside O)        -> outer (O is the
 *                                                   containing parent side)
 *   h is a port of O: h drives g -> inner iff g is an OUTPUT;
 *                     h loads g  -> inner iff g is an INPUT.
 * (INOUT ports: drivers classify outer, loads inner.)
 * Outer extension additionally follows one transparent hop through a
 * parent-side net to reach the sibling ports behind it.
 */
import { kdbManager, type SignalConnection } from '../knowledge/kdbManager';
import { PortDirection, type SignalDef } from '../../types/kdb';
import {
  DiagramBlock, DiagramPin, DiagramPinMember, DiagramEdge,
} from './diagramTypes';

export const BLOCK_W = 236;
export const HEADER_H = 42;
const PIN_TOP = HEADER_H + 8;
const PIN_BOTTOM_PAD = 8;
export const PIN_ROW_H = 19;

export interface ConnSets {
  drivers: SignalConnection[];
  loads: SignalConnection[];
}

export type ConnCache = Map<number, ConnSets>;

export async function getConnections(gid: number, cache: ConnCache): Promise<ConnSets> {
  let c = cache.get(gid);
  if (!c) {
    c = await kdbManager.getSignalConnections(gid);
    cache.set(gid, c);
  }
  return c;
}

// ---------- module / def helpers ----------

const defsCache = new Map<number, SignalDef[]>();

export async function defsOf(moduleId: number): Promise<SignalDef[]> {
  let d = defsCache.get(moduleId);
  if (!d) {
    d = await kdbManager.getSignalDefs(moduleId);
    defsCache.set(moduleId, d);
  }
  return d;
}

export function defModuleId(moduleId: number): number {
  const m = kdbManager.getModuleById(moduleId);
  if (!m) return moduleId;
  return m.isInstance && m.defModuleId > 0 ? m.defModuleId : moduleId;
}

/** Direction of the signal `gid` as a port of its owner module, or
 *  UNKNOWN when the signal is not a port (internal net / out of range). */
export async function portDirectionOf(ownerModuleId: number, gid: number): Promise<PortDirection> {
  const m = kdbManager.getModuleById(ownerModuleId);
  if (!m) return PortDirection.UNKNOWN;
  const li = gid - m.signalInstsStartId;
  const defs = await defsOf(ownerModuleId);
  if (li < 0 || li >= defs.length) return PortDirection.UNKNOWN;
  return defs[li].direction;
}

export function signalLeafName(ownerModuleId: number, gid: number): string {
  const m = kdbManager.getModuleById(ownerModuleId);
  if (!m) return '';
  const li = gid - m.signalInstsStartId;
  const defs = defsCache.get(ownerModuleId);
  return defs && li >= 0 && li < defs.length ? defs[li].name : '';
}

// ---------- classification ----------

export interface Classified {
  inner: Map<number, number[]>;
  outer: Map<number, number[]>;
  /** Outer-classified connected gids that are nets of their owner. */
  outerNets: number[];
  local: boolean;
}

export async function classify(
  moduleId: number, gid: number, gDir: PortDirection, cache: ConnCache,
): Promise<Classified> {
  const out: Classified = { inner: new Map(), outer: new Map(), outerNets: [], local: false };
  const defId = defModuleId(moduleId);
  const conns = await getConnections(gid, cache);
  const all: Array<{ c: SignalConnection; rel: 'drv' | 'lod' }> = [
    ...conns.drivers.map(c => ({ c, rel: 'drv' as const })),
    ...conns.loads.map(c => ({ c, rel: 'lod' as const })),
  ];
  for (const { c, rel } of all) {
    const o = c.moduleId;
    if (c.signalGlobalId === 0 || o === moduleId || o === defId || o === 0) {
      out.local = true;
      continue;
    }
    const hd = await portDirectionOf(o, c.signalGlobalId);
    let side: 'inner' | 'outer';
    if (hd === PortDirection.UNKNOWN) {
      side = 'outer';
      out.outerNets.push(c.signalGlobalId);
    } else if (rel === 'drv') {
      side = gDir === PortDirection.OUTPUT ? 'inner' : 'outer';
    } else {
      side = gDir === PortDirection.INPUT ? 'inner' : 'outer';
    }
    const map = side === 'inner' ? out.inner : out.outer;
    const arr = map.get(o) ?? [];
    if (!arr.includes(c.signalGlobalId)) arr.push(c.signalGlobalId);
    map.set(o, arr);
  }
  return out;
}

/** Modules a pin knob's double-click would draw (Grills 3 + 4). */
export async function extensionTargets(
  block: DiagramBlock, pin: DiagramPin, knobDir: PortDirection,
  side: 'inner' | 'outer', cache: ConnCache,
): Promise<number[]> {
  const targets = new Set<number>();
  for (const m of pin.members) {
    if (m.direction !== knobDir) continue;
    const cl = await classify(block.moduleId, m.gid, m.direction, cache);
    const map = side === 'inner' ? cl.inner : cl.outer;
    for (const t of map.keys()) targets.add(t);
    if (side === 'outer') {
      // One transparent hop through a parent-side net to the sibling
      // ports behind it.
      for (const netGid of cl.outerNets) {
        const nc = await getConnections(netGid, cache);
        for (const c2 of [...nc.drivers, ...nc.loads]) {
          if (c2.signalGlobalId === 0) continue;
          const o2 = c2.moduleId;
          if (o2 === block.moduleId || o2 === defModuleId(block.moduleId)) continue;
          if ((await portDirectionOf(o2, c2.signalGlobalId)) !== PortDirection.UNKNOWN) {
            targets.add(o2);
          }
        }
      }
    }
  }
  targets.delete(block.moduleId);
  return [...targets];
}

// ---------- grouping (Grill 1) ----------

function lcp(a: string, b: string): string {
  let n = 0;
  while (n < a.length && n < b.length && a[n] === b[n]) n++;
  return a.slice(0, n);
}

export function busLabel(prefix: string): string {
  const i = prefix.lastIndexOf('_');
  return i >= 0 ? prefix.slice(0, i + 1) : prefix;
}

interface PortInfo extends DiagramPinMember {
  li: number;
  file: number;
  line: number;
}

async function groupPorts(
  moduleId: number, ports: PortInfo[], cache: ConnCache,
): Promise<Array<{ members: PortInfo[]; prefix: string | null }>> {
  const ordered = [...ports].sort((a, b) =>
    (a.file - b.file) || (a.line - b.line) || (a.li - b.li));
  const groups: Array<{ members: PortInfo[]; prefix: string | null }> = [];
  let cur: PortInfo[] = [ordered[0]];
  let curLcp = ordered[0].name;
  const flush = () => {
    groups.push(cur.length >= 2
      ? { members: cur, prefix: curLcp }
      : { members: cur, prefix: null });
  };
  for (let i = 1; i < ordered.length; i++) {
    const p = ordered[i];
    const prev = cur[cur.length - 1];
    const adjacent = p.file === prev.file && p.line > 0 && p.line === prev.line + 1;
    const newLcp = adjacent ? lcp(curLcp, p.name) : '';
    if (adjacent && newLcp.length >= 2) {
      cur.push(p);
      curLcp = newLcp;
    } else {
      flush();
      cur = [p];
      curLcp = p.name;
    }
  }
  flush();

  // Join pass: a single joins a bus when it shares the bus prefix and
  // connects inner or outer to the same module as some bus member.
  const targetSet = async (p: PortInfo): Promise<Set<number>> => {
    const cl = await classify(moduleId, p.gid, p.direction, cache);
    return new Set([...cl.inner.keys(), ...cl.outer.keys()]);
  };
  const buses = groups.filter(g => g.prefix !== null);
  const singles = groups.filter(g => g.prefix === null);
  const busTargets = new Map<object, Set<number>>();
  for (const b of buses) {
    const s = new Set<number>();
    for (const m of b.members) for (const t of await targetSet(m)) s.add(t);
    busTargets.set(b, s);
  }
  for (const s of [...singles]) {
    const p = s.members[0];
    for (const b of buses) {
      if (!p.name.startsWith(b.prefix!)) continue;
      const st = await targetSet(p);
      const bt = busTargets.get(b)!;
      if ([...st].some(t => bt.has(t))) {
        b.members.push(p);
        for (const t of st) bt.add(t);
        singles.splice(singles.indexOf(s), 1);
        break;
      }
    }
  }
  const result = [...buses, ...singles];
  for (const g of result) g.members.sort((a, b) => a.li - b.li);
  return result;
}

// ---------- block construction ----------

let pinSeq = 1;
export function nextPinId(): string {
  return `pin-${pinSeq++}`;
}
export function pinSeqValue(): number {
  return pinSeq;
}
export function syncPinSeq(next: number): void {
  pinSeq = Math.max(pinSeq, next);
}

export async function buildBlock(
  moduleId: number, x: number, y: number, groupRoot: number, cache: ConnCache,
): Promise<DiagramBlock> {
  const module = kdbManager.getModuleById(moduleId);
  if (!module) throw new Error(`module ${moduleId} not found`);
  const defs = await defsOf(moduleId);
  const ports: PortInfo[] = [];
  defs.forEach((d, li) => {
    if (d.direction === PortDirection.UNKNOWN) return;
    ports.push({
      li,
      gid: module.signalInstsStartId + li,
      name: d.name,
      direction: d.direction,
      msb: d.msb ?? 0,
      lsb: d.lsb ?? 0,
      file: d.declaration?.fileId ?? -1,
      line: d.declaration?.line ?? -1,
    });
  });
  const groups = ports.length > 0
    ? await groupPorts(moduleId, ports, cache)
    : [];
  const pins: DiagramPin[] = groups.map(g => {
    const first = g.members[0];
    const edge: DiagramEdge = first.direction === PortDirection.INPUT ? 'left' : 'right';
    return {
      id: nextPinId(),
      members: g.members.map(({ gid, name, direction, msb, lsb }) =>
        ({ gid, name, direction, msb, lsb })),
      autoName: g.prefix !== null ? busLabel(g.prefix) : first.name,
      edge,
      pos: 0,
    };
  });
  for (const edge of ['left', 'right'] as const) {
    const onEdge = pins.filter(p => p.edge === edge);
    onEdge.forEach((p, i) => { p.pos = (i + 0.5) / Math.max(1, onEdge.length); });
  }
  return { moduleId, x, y, labelDx: 0, labelDy: 0, pins, groupRoot };
}

// ---------- geometry ----------

export function blockHeight(b: DiagramBlock): number {
  const left = b.pins.filter(p => p.edge === 'left').length;
  const right = b.pins.filter(p => p.edge === 'right').length;
  const top = b.pins.filter(p => p.edge === 'top').length;
  const bottom = b.pins.filter(p => p.edge === 'bottom').length;
  const rows = Math.max(left, right, 1);
  return PIN_TOP + rows * PIN_ROW_H + PIN_BOTTOM_PAD + (top + bottom > 0 ? 6 : 0);
}

/** Anchor point (center of the knob stack) of a pin on the block edge. */
export function pinPoint(b: DiagramBlock, pin: DiagramPin): { x: number; y: number } {
  const h = blockHeight(b);
  switch (pin.edge) {
    case 'left': return { x: b.x, y: b.y + PIN_TOP + pin.pos * (h - PIN_TOP - PIN_BOTTOM_PAD) };
    case 'right': return { x: b.x + BLOCK_W, y: b.y + PIN_TOP + pin.pos * (h - PIN_TOP - PIN_BOTTOM_PAD) };
    case 'top': return { x: b.x + 24 + pin.pos * (BLOCK_W - 48), y: b.y };
    case 'bottom': return { x: b.x + 24 + pin.pos * (BLOCK_W - 48), y: b.y + h };
  }
}

/** Nearest perimeter position for a point (for pin dragging). */
export function nearestPinSpot(
  b: DiagramBlock, px: number, py: number,
): { edge: DiagramEdge; pos: number } {
  const h = blockHeight(b);
  const y0 = b.y + PIN_TOP, y1 = b.y + h - PIN_BOTTOM_PAD;
  const x0 = b.x + 24, x1 = b.x + BLOCK_W - 24;
  const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
  const cands: Array<{ edge: DiagramEdge; pos: number; d: number }> = [
    { edge: 'left', pos: clamp01((py - y0) / (y1 - y0)), d: Math.abs(px - b.x) },
    { edge: 'right', pos: clamp01((py - y0) / (y1 - y0)), d: Math.abs(px - (b.x + BLOCK_W)) },
    { edge: 'top', pos: clamp01((px - x0) / (x1 - x0)), d: Math.abs(py - b.y) },
    { edge: 'bottom', pos: clamp01((px - x0) / (x1 - x0)), d: Math.abs(py - (b.y + h)) },
  ];
  cands.sort((a, b2) => a.d - b2.d);
  return { edge: cands[0].edge, pos: cands[0].pos };
}

/** Place a new block beside `from`, on `side`, avoiding overlaps. */
export function placeBeside(
  from: DiagramBlock, side: 'left' | 'right', existing: DiagramBlock[],
): { x: number; y: number } {
  const gap = 96;
  const x = side === 'left' ? from.x - BLOCK_W - gap : from.x + BLOCK_W + gap;
  let y = from.y;
  const overlaps = (yy: number) => existing.some(b =>
    Math.abs(b.x - x) < BLOCK_W + 12 && yy < b.y + blockHeight(b) + 12 && yy + 120 > b.y);
  for (let i = 0; i < 60 && overlaps(y); i++) y += 36;
  return { x, y };
}

// ---------- wires ----------

export interface DiagramWire {
  id: string;
  fromBlock: number;
  fromPin: string;
  fromDir: PortDirection;
  toBlock: number;
  toPin: string | null;
  toDir: PortDirection;
  /** Set when the far end is a net inside the target block (anchor dot). */
  netName: string | null;
}

export function computeWires(blocks: DiagramBlock[], cache: ConnCache): DiagramWire[] {
  const byModule = new Map(blocks.map(b => [b.moduleId, b]));
  const memberPin = new Map<number, { block: DiagramBlock; pin: DiagramPin }>();
  for (const b of blocks) {
    for (const p of b.pins) {
      for (const m of p.members) memberPin.set(m.gid, { block: b, pin: p });
    }
  }
  const wires: DiagramWire[] = [];
  const seen = new Set<string>();
  const push = (w: DiagramWire, key: string) => {
    if (seen.has(key)) return;
    seen.add(key);
    wires.push(w);
  };
  for (const b of blocks) {
    for (const p of b.pins) {
      for (const m of p.members) {
        const conns = cache.get(m.gid);
        if (!conns) continue;
        for (const c of [...conns.drivers, ...conns.loads]) {
          if (c.signalGlobalId === 0 || c.moduleId === b.moduleId) continue;
          const target = memberPin.get(c.signalGlobalId);
          if (target && target.block.moduleId !== b.moduleId) {
            const key = [Math.min(m.gid, c.signalGlobalId), Math.max(m.gid, c.signalGlobalId)].join(':');
            push({
              id: key, fromBlock: b.moduleId, fromPin: p.id, fromDir: m.direction,
              toBlock: target.block.moduleId, toPin: target.pin.id,
              toDir: c.signalGlobalId === 0 ? PortDirection.UNKNOWN
                : (target.pin.members.find(mm => mm.gid === c.signalGlobalId)?.direction ?? PortDirection.UNKNOWN),
              netName: null,
            }, key);
            continue;
          }
          const ownerBlock = byModule.get(c.moduleId);
          if (!ownerBlock) continue;
          // Net inside a drawn block: follow it to drawn sibling ports,
          // else anchor the wire on the owner block's edge.
          const netConns = cache.get(c.signalGlobalId);
          let followed = false;
          if (netConns) {
            for (const c2 of [...netConns.drivers, ...netConns.loads]) {
              const t2 = memberPin.get(c2.signalGlobalId);
              if (t2 && t2.block.moduleId !== b.moduleId && t2.block.moduleId !== c.moduleId) {
                const key = `net:${c.signalGlobalId}:${Math.min(m.gid, c2.signalGlobalId)}:${Math.max(m.gid, c2.signalGlobalId)}`;
                push({
                  id: key, fromBlock: b.moduleId, fromPin: p.id, fromDir: m.direction,
                  toBlock: t2.block.moduleId, toPin: t2.pin.id,
                  toDir: t2.pin.members.find(mm => mm.gid === c2.signalGlobalId)?.direction ?? PortDirection.UNKNOWN,
                  netName: signalLeafName(c.moduleId, c.signalGlobalId),
                }, key);
                followed = true;
              }
            }
          }
          if (!followed) {
            const key = `anchor:${m.gid}:${c.signalGlobalId}`;
            push({
              id: key, fromBlock: b.moduleId, fromPin: p.id, fromDir: m.direction,
              toBlock: ownerBlock.moduleId, toPin: null, toDir: PortDirection.UNKNOWN,
              netName: signalLeafName(c.moduleId, c.signalGlobalId),
            }, key);
          }
        }
      }
    }
  }
  return wires;
}
