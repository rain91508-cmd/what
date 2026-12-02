/**
 * Block diagram model: builds blocks from KDB modules, groups ports into
 * buses (Grill 1), classifies signal connections as inner / outer / local
 * (Grills 2-4), derives block rectangles under true nesting (Issue-2
 * ruling), and derives the wires between drawn blocks.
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
  DiagramBlock, DiagramPin, DiagramPinMember, DiagramEdge, DiagramState,
  PinSpot, pinDirections, pinSpot,
} from './diagramTypes';

export const BLOCK_W = 236;
export const HEADER_H = 42;
const PIN_TOP = HEADER_H + 8;
const PIN_BOTTOM_PAD = 8;
export const PIN_ROW_H = 19;
/** Padding a container keeps around its children when it auto-grows. */
const EXT_PAD = 16;
/** Where auto-placed children go inside a container: right of the
 *  container's own left-edge pin labels, below its header. */
export const CHILD_INSET_X = 118;
export const CHILD_INSET_Y = HEADER_H + 12;

export interface Rect { x: number; y: number; w: number; h: number }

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

export interface ExtensionTargets {
  modules: number[];
  /** For outer extension: modules reached directly (the containing
   *  parent side), as opposed to siblings reached through a net hop. */
  parentCandidates: number[];
}

/** Modules a pin knob's double-click would draw (Grills 3 + 4). */
export async function extensionTargets(
  block: DiagramBlock, pin: DiagramPin, knobDir: PortDirection,
  side: 'inner' | 'outer', cache: ConnCache,
): Promise<ExtensionTargets> {
  const targets = new Set<number>();
  const parentCandidates = new Set<number>();
  for (const m of pin.members) {
    if (m.direction !== knobDir) continue;
    const cl = await classify(block.moduleId, m.gid, m.direction, cache);
    const map = side === 'inner' ? cl.inner : cl.outer;
    for (const t of map.keys()) targets.add(t);
    if (side === 'outer') {
      for (const t of cl.outer.keys()) parentCandidates.add(t);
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
  parentCandidates.delete(block.moduleId);
  return { modules: [...targets], parentCandidates: [...parentCandidates] };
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
  moduleId: number, x: number, y: number, cache: ConnCache,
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
    return {
      id: nextPinId(),
      members: g.members.map(({ gid, name, direction, msb, lsb }) =>
        ({ gid, name, direction, msb, lsb })),
      autoName: g.prefix !== null ? busLabel(g.prefix) : first.name,
      spots: {},
    };
  });
  // Default arrangement (Issue-4 amendment): IO items — one per pin and
  // direction class — spread half-and-half over the left and right
  // edges in declaration order. No direction-to-side rule; the user can
  // drag any item anywhere afterwards.
  const items: Array<{ pin: DiagramPin; dir: PortDirection }> = [];
  for (const pin of pins) {
    for (const dir of pinDirections(pin)) items.push({ pin, dir });
  }
  const leftCount = Math.ceil(items.length / 2);
  const perEdge: Record<'left' | 'right', Array<{ pin: DiagramPin; dir: PortDirection }>> = {
    left: items.slice(0, leftCount),
    right: items.slice(leftCount),
  };
  for (const edge of ['left', 'right'] as const) {
    const list = perEdge[edge];
    list.forEach((it, i) => {
      it.pin.spots[it.dir] = { edge, pos: (i + 0.5) / Math.max(1, list.length) };
    });
  }
  return {
    moduleId, x, y, labelDx: 0, labelDy: 0, pins,
    hiddenPins: [], parentId: null, groupRoot: moduleId,
  };
}

// ---------- hierarchy over blocks ----------

export function childrenOf(blocks: DiagramBlock[], moduleId: number): DiagramBlock[] {
  return blocks.filter(b => b.parentId === moduleId);
}

/** The block itself plus every block nested inside it, transitively. */
export function subtreeIds(blocks: DiagramBlock[], moduleId: number): Set<number> {
  const out = new Set<number>([moduleId]);
  const queue = [moduleId];
  while (queue.length > 0) {
    const cur = queue.pop()!;
    for (const b of blocks) {
      if (b.parentId === cur && !out.has(b.moduleId)) {
        out.add(b.moduleId);
        queue.push(b.moduleId);
      }
    }
  }
  return out;
}

/** True when `anc` contains `desc` through the parent chain. */
export function isAncestor(blocks: DiagramBlock[], anc: number, desc: number): boolean {
  const byId = new Map(blocks.map(b => [b.moduleId, b]));
  let cur = byId.get(desc)?.parentId ?? null;
  const seen = new Set<number>();
  while (cur != null && !seen.has(cur)) {
    if (cur === anc) return true;
    seen.add(cur);
    cur = byId.get(cur)?.parentId ?? null;
  }
  return false;
}

/** Nesting depth of a block (0 = on the canvas). */
export function blockDepth(blocks: DiagramBlock[], moduleId: number): number {
  const byId = new Map(blocks.map(b => [b.moduleId, b]));
  let d = 0;
  let cur = byId.get(moduleId)?.parentId ?? null;
  const seen = new Set<number>();
  while (cur != null && !seen.has(cur)) {
    d++;
    seen.add(cur);
    cur = byId.get(cur)?.parentId ?? null;
  }
  return d;
}

// ---------- geometry ----------

/** Size a block needs for its own pins alone. */
export function contentSize(b: DiagramBlock): { w: number; h: number } {
  const counts: Record<DiagramEdge, number> = { left: 0, right: 0, top: 0, bottom: 0 };
  for (const p of b.pins) {
    for (const dir of pinDirections(p)) counts[pinSpot(p, dir).edge]++;
  }
  const rows = Math.max(counts.left, counts.right, 1);
  return {
    w: BLOCK_W,
    h: PIN_TOP + rows * PIN_ROW_H + PIN_BOTTOM_PAD
      + (counts.top + counts.bottom > 0 ? 6 : 0),
  };
}

/**
 * Effective rectangle of every block: its stored position, sized by its
 * resize override or its pin content, and always grown to enclose its
 * children (Issue-2 ruling: containers enclose their descendants).
 */
export function computeRects(blocks: DiagramBlock[]): Map<number, Rect> {
  const byId = new Map(blocks.map(b => [b.moduleId, b]));
  const kids = new Map<number, DiagramBlock[]>();
  for (const b of blocks) {
    if (b.parentId != null && byId.has(b.parentId)) {
      const arr = kids.get(b.parentId) ?? [];
      arr.push(b);
      kids.set(b.parentId, arr);
    }
  }
  const memo = new Map<number, Rect>();
  const visiting = new Set<number>();
  const rectOf = (b: DiagramBlock): Rect => {
    const hit = memo.get(b.moduleId);
    if (hit) return hit;
    if (visiting.has(b.moduleId)) {
      const c = contentSize(b);
      return { x: b.x, y: b.y, w: b.w ?? c.w, h: b.h ?? c.h };
    }
    visiting.add(b.moduleId);
    const c = contentSize(b);
    let w = b.w ?? c.w;
    let h = b.h ?? c.h;
    for (const child of kids.get(b.moduleId) ?? []) {
      const rc = rectOf(child);
      w = Math.max(w, rc.x + rc.w - b.x + EXT_PAD);
      h = Math.max(h, rc.y + rc.h - b.y + EXT_PAD);
    }
    visiting.delete(b.moduleId);
    const r = { x: b.x, y: b.y, w, h };
    memo.set(b.moduleId, r);
    return r;
  };
  for (const b of blocks) rectOf(b);
  return memo;
}

/** Anchor point of a spot on a block rectangle. */
export function spotAnchor(rect: Rect, spot: PinSpot): { x: number; y: number } {
  switch (spot.edge) {
    case 'left': return { x: rect.x, y: rect.y + PIN_TOP + spot.pos * (rect.h - PIN_TOP - PIN_BOTTOM_PAD) };
    case 'right': return { x: rect.x + rect.w, y: rect.y + PIN_TOP + spot.pos * (rect.h - PIN_TOP - PIN_BOTTOM_PAD) };
    case 'top': return { x: rect.x + 24 + spot.pos * (rect.w - 48), y: rect.y };
    case 'bottom': return { x: rect.x + 24 + spot.pos * (rect.w - 48), y: rect.y + rect.h };
  }
}

/** Anchor point of one direction's knob of a pin. */
export function pinPoint(
  rect: Rect, pin: DiagramPin, dir: PortDirection,
): { x: number; y: number } {
  return spotAnchor(rect, pinSpot(pin, dir));
}

/** Nearest perimeter position for a point (for pin dragging). */
export function nearestPinSpot(
  rect: Rect, px: number, py: number,
): PinSpot {
  const y0 = rect.y + PIN_TOP, y1 = rect.y + rect.h - PIN_BOTTOM_PAD;
  const x0 = rect.x + 24, x1 = rect.x + rect.w - 24;
  const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
  const cands: Array<PinSpot & { d: number }> = [
    { edge: 'left', pos: clamp01((py - y0) / (y1 - y0)), d: Math.abs(px - rect.x) },
    { edge: 'right', pos: clamp01((py - y0) / (y1 - y0)), d: Math.abs(px - (rect.x + rect.w)) },
    { edge: 'top', pos: clamp01((px - x0) / (x1 - x0)), d: Math.abs(py - rect.y) },
    { edge: 'bottom', pos: clamp01((px - x0) / (x1 - x0)), d: Math.abs(py - (rect.y + rect.h)) },
  ];
  cands.sort((a, b2) => a.d - b2.d);
  return { edge: cands[0].edge, pos: cands[0].pos };
}

// Perimeter arc-length over the pin area, clockwise from the top edge.
// Used to translate all of a bus's spots rigidly when any of them is
// dragged (Issue-4 amendment: a bus's knobs drag together).
function arcSegments(rect: Rect): { top: number; side: number; total: number } {
  const top = Math.max(1, rect.w - 48);
  const side = Math.max(1, rect.h - PIN_TOP - PIN_BOTTOM_PAD);
  return { top, side, total: 2 * (top + side) };
}

export function spotToArc(rect: Rect, spot: PinSpot): number {
  const { top, side } = arcSegments(rect);
  switch (spot.edge) {
    case 'top': return spot.pos * top;
    case 'right': return top + spot.pos * side;
    case 'bottom': return top + side + (1 - spot.pos) * top;
    case 'left': return top + side + top + (1 - spot.pos) * side;
  }
}

export function arcToSpot(rect: Rect, arc: number): PinSpot {
  const { top, side, total } = arcSegments(rect);
  let s = ((arc % total) + total) % total;
  const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
  if (s < top) return { edge: 'top', pos: clamp01(s / top) };
  s -= top;
  if (s < side) return { edge: 'right', pos: clamp01(s / side) };
  s -= side;
  if (s < top) return { edge: 'bottom', pos: clamp01(1 - s / top) };
  s -= top;
  return { edge: 'left', pos: clamp01(1 - s / side) };
}

/** First free spot inside a container for an auto-placed child. */
export function placeInside(
  blocks: DiagramBlock[], parent: DiagramBlock, childW: number, childH: number,
): { x: number; y: number } {
  const rects = computeRects(blocks);
  const pr = rects.get(parent.moduleId) ?? { x: parent.x, y: parent.y, w: BLOCK_W, h: 100 };
  const x = pr.x + CHILD_INSET_X;
  let y = pr.y + CHILD_INSET_Y;
  const siblings = blocks
    .filter(b => b.parentId === parent.moduleId)
    .map(b => rects.get(b.moduleId))
    .filter((r): r is Rect => !!r);
  for (let i = 0; i < 200; i++) {
    const hit = siblings.find(r =>
      x < r.x + r.w + 10 && x + childW + 10 > r.x && y < r.y + r.h + 10 && y + childH + 10 > r.y);
    if (!hit) break;
    y = hit.y + hit.h + 18;
  }
  return { x, y };
}

// ---------- session migration ----------

/** Migrate a state saved by an older build (pins carried a single
 *  edge/pos; blocks had no parentId/hiddenPins) to the current shape. */
export function normalizeDiagramState(s: DiagramState): DiagramState {
  let changed = false;
  const fixPin = (p: DiagramPin): DiagramPin => {
    if (p.spots && Object.keys(p.spots).length > 0) return p;
    changed = true;
    const old = p as unknown as { edge?: DiagramEdge; pos?: number };
    const spots: DiagramPin['spots'] = {};
    for (const d of pinDirections(p)) {
      spots[d] = { edge: old.edge ?? 'left', pos: old.pos ?? 0.5 };
    }
    const { edge: _e, pos: _p, ...rest } = p as unknown as Record<string, unknown>;
    return { ...(rest as unknown as DiagramPin), spots };
  };
  const blocks = s.blocks.map(b => {
    let nb = b;
    if (!Array.isArray(nb.hiddenPins)) { nb = { ...nb, hiddenPins: [] }; changed = true; }
    if (nb.parentId === undefined) { nb = { ...nb, parentId: null }; changed = true; }
    const pins = nb.pins.map(fixPin);
    const hiddenPins = nb.hiddenPins.map(fixPin);
    if (pins !== nb.pins || hiddenPins !== nb.hiddenPins) nb = { ...nb, pins, hiddenPins };
    return nb;
  });
  const hiddenWires = Array.isArray(s.hiddenWires) ? s.hiddenWires : [];
  const wireNames = s.wireNames && typeof s.wireNames === 'object' ? s.wireNames : {};
  if (hiddenWires !== s.hiddenWires || wireNames !== s.wireNames) changed = true;
  return changed ? { ...s, blocks, hiddenWires, wireNames } : s;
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
              toDir: target.pin.members.find(mm => mm.gid === c.signalGlobalId)?.direction ?? PortDirection.UNKNOWN,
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
