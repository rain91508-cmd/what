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
  PinSpot, pinDirections, pinSpot, pinLabelSpot, pinDisplayName,
  type DiagramLinePattern,
} from './diagramTypes';
import { diagramSymbolForModule, resolveDiagramSymbols } from './diagramSymbols';
import { getCompatibleSignalConnections } from './diagramConnectionCompatibility';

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

let defsCacheToken: string | null = null;
const connectionCacheTokens = new WeakMap<ConnCache, string>();

function currentCacheToken(): string {
  return `${kdbManager.getCurrentKdbId() ?? ''}:${kdbManager.getModuleGeneration()}`;
}

function prepareDefsCache(): void {
  const token = currentCacheToken();
  if (token !== defsCacheToken) {
    defsCache.clear();
    defsCacheToken = token;
  }
}

function prepareConnCache(cache: ConnCache): void {
  const token = currentCacheToken();
  const previousToken = connectionCacheTokens.get(cache);
  if (previousToken === undefined) {
    connectionCacheTokens.set(cache, token);
  } else if (previousToken !== token) {
    cache.clear();
    connectionCacheTokens.set(cache, token);
  }
}

export async function getConnections(gid: number, cache: ConnCache): Promise<ConnSets> {
  prepareConnCache(cache);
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
  prepareDefsCache();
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
  prepareDefsCache();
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
  /** Pin-to-pin connection pairs per target module (Round-7 Thread
   *  A): [clicked member gid, far member gid]. Net-mediated targets
   *  contribute the pairs to the pins behind the net (the hop). */
  pairMap: Map<number, Array<[number, number]>>;
}

/** Modules a pin knob's double-click would draw (Grills 3 + 4). */
export async function extensionTargets(
  block: DiagramBlock, pin: DiagramPin, knobDir: PortDirection,
  side: 'inner' | 'outer', cache: ConnCache,
): Promise<ExtensionTargets> {
  prepareConnCache(cache);
  const targets = new Set<number>();
  const parentCandidates = new Set<number>();
  const pairMap = new Map<number, Array<[number, number]>>();
  const addPair = (t: number, from: number, to: number) => {
    const arr = pairMap.get(t) ?? [];
    if (!arr.some(([a, b2]) => a === from && b2 === to)) arr.push([from, to]);
    pairMap.set(t, arr);
  };
  for (const m of pin.members) {
    if (m.direction !== knobDir) continue;
    // Older browser-produced KDBs can omit indexed CMOS port bindings.
    // Recover them only on explicit expansion, keeping ordinary diagram
    // construction independent of source parsing for large designs.
    cache.set(m.gid, await getCompatibleSignalConnections(m.gid));
    const cl = await classify(block.moduleId, m.gid, m.direction, cache);
    const map = side === 'inner' ? cl.inner : cl.outer;
    for (const t of map.keys()) targets.add(t);
    for (const [t, gids] of map) {
      for (const f of gids) {
        // Net gids are not pin endpoints; their pin pairs come from
        // the hop scan below.
        if (!cl.outerNets.includes(f)) addPair(t, m.gid, f);
      }
    }
    if (side === 'outer') {
      for (const t of cl.outer.keys()) parentCandidates.add(t);
      // One transparent hop through a parent-side net to the sibling
      // ports behind it.
      for (const netGid of cl.outerNets) {
        const nc = await getCompatibleSignalConnections(netGid);
        cache.set(netGid, nc);
        for (const c2 of [...nc.drivers, ...nc.loads]) {
          if (c2.signalGlobalId === 0) continue;
          const o2 = c2.moduleId;
          if (o2 === block.moduleId || o2 === defModuleId(block.moduleId)) continue;
          if ((await portDirectionOf(o2, c2.signalGlobalId)) !== PortDirection.UNKNOWN) {
            targets.add(o2);
            addPair(o2, m.gid, c2.signalGlobalId);
          }
        }
      }
    }
  }
  targets.delete(block.moduleId);
  parentCandidates.delete(block.moduleId);
  pairMap.delete(block.moduleId);
  return {
    modules: [...targets],
    parentCandidates: [...parentCandidates],
    pairMap,
  };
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
  await resolveDiagramSymbols([moduleId]);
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
  // Default arrangement (Issue-4 amendment; round-11 issue 1): IO
  // items spread half-and-half over the left and right edges in
  // declaration order — one item per PIN, so every direction knob of
  // a bus sits consecutive on the same edge, next to the pin's label
  // (a pin's name is drawn only at its first direction's knob; the
  // old per-direction spread could strand a companion knob on the
  // opposite edge with no name). No direction-to-side rule; the user
  // can drag any pin anywhere afterwards.
  const rowsOf = (list: DiagramPin[]) =>
    list.reduce((n, p) => n + pinDirections(p).length, 0);
  const leftPins = Math.ceil(pins.length / 2);
  const perEdge: Record<'left' | 'right', DiagramPin[]> = {
    left: pins.slice(0, leftPins),
    right: pins.slice(leftPins),
  };
  const sideLen = Math.max(rowsOf(perEdge.left), rowsOf(perEdge.right), 1) * PIN_ROW_H;
  for (const edge of ['left', 'right'] as const) {
    const list = perEdge[edge];
    const rows = Math.max(1, rowsOf(list));
    let row = 0;
    for (const pin of list) {
      for (const dir of pinDirections(pin)) {
        pin.spots[dir] = { edge, pos: (row + 0.5) / rows * sideLen };
        row++;
      }
    }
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
  const symbol = diagramSymbolForModule(b.moduleId);
  if (symbol) return { w: symbol.width, h: symbol.height };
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
    const symbol = diagramSymbolForModule(b.moduleId);
    let w = symbol ? c.w : (b.w ?? c.w);
    let h = symbol ? c.h : (b.h ?? c.h);
    // Thread B ruling (a): children are inset 118 px from the left
    // edge for the left IO names; a block with right-edge IOs needs
    // the same room on the right, or a grown child covers them.
    const rightReserve = b.pins.some(pp =>
      pinDirections(pp).some(d => pinSpot(pp, d).edge === 'right'))
      ? CHILD_INSET_X : EXT_PAD;
    for (const child of kids.get(b.moduleId) ?? []) {
      const rc = rectOf(child);
      w = Math.max(w, rc.x + rc.w - b.x + rightReserve);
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

/** Length (px) of the pin segment along one edge of a rect. */
export function edgeSegLen(rect: Rect, edge: DiagramEdge): number {
  return edge === 'left' || edge === 'right'
    ? Math.max(1, rect.h - PIN_TOP - PIN_BOTTOM_PAD)
    : Math.max(1, rect.w - 48);
}

/** Margin (px) the moving edge must keep from a pin when resizing. */
export const PIN_EDGE_MARGIN = 14;

/** Anchor point of a spot on a block rectangle. */
export function spotAnchor(rect: Rect, spot: PinSpot): { x: number; y: number } {
  switch (spot.edge) {
    case 'left': return { x: rect.x, y: rect.y + PIN_TOP + spot.pos };
    case 'right': return { x: rect.x + rect.w, y: rect.y + PIN_TOP + spot.pos };
    case 'top': return { x: rect.x + 24 + spot.pos, y: rect.y };
    case 'bottom': return { x: rect.x + 24 + spot.pos, y: rect.y + rect.h };
  }
}

/** Anchor point of one direction's knob of a pin. */
export function pinPoint(
  rect: Rect, pin: DiagramPin, dir: PortDirection,
): { x: number; y: number } {
  return spotAnchor(rect, pinSpot(pin, dir));
}

/** Total length of the perimeter arc (spotToArc's modulus). */
export function arcTotal(rect: Rect): number {
  const { total } = arcSegments(rect);
  return total;
}

/** A multi-knob pin's knobs as a linear chain on the perimeter
 *  arc: the cyclic order of the direction knobs, cut at the
 *  largest gap (the seam — the empty stretch of perimeter, not a
 *  knob spacing). gaps[i] is the arc distance from dirs[i] to
 *  dirs[i + 1]; the seam (from dirs[last] back to dirs[0]) is not
 *  in gaps — it absorbs perimeter-length changes. Returns null
 *  for pins with fewer than two knobs. */
export function pinLinearChain(
  rect: Rect, pin: DiagramPin,
): { dirs: PortDirection[]; gaps: number[] } | null {
  const dirs0 = pinDirections(pin);
  if (dirs0.length < 2) return null;
  const total = arcTotal(rect);
  const arc0 = spotToArc(rect, pinSpot(pin, dirs0[0]));
  const off = new Map<PortDirection, number>();
  for (const d of dirs0) {
    off.set(d, ((spotToArc(rect, pinSpot(pin, d)) - arc0) % total + total) % total);
  }
  const cyc = [...dirs0].sort((a, b) => (off.get(a) ?? 0) - (off.get(b) ?? 0));
  const cgaps = cyc.map((d, i) => {
    const nxt = cyc[(i + 1) % cyc.length];
    return ((off.get(nxt) ?? 0) - (off.get(d) ?? 0) + total) % total;
  });
  let seam = 0;
  for (let i = 1; i < cgaps.length; i++) if (cgaps[i] > cgaps[seam]) seam = i;
  const start = (seam + 1) % cyc.length;
  const dirs = cyc.map((_, i) => cyc[(start + i) % cyc.length]);
  const gaps = dirs.slice(0, -1).map((_, i) => cgaps[(start + i) % cyc.length]);
  return { dirs, gaps };
}

/** Nearest perimeter position for a point (for pin dragging). */
export function nearestPinSpot(
  rect: Rect, px: number, py: number,
): PinSpot {
  const y0 = rect.y + PIN_TOP, y1 = rect.y + rect.h - PIN_BOTTOM_PAD;
  const x0 = rect.x + 24, x1 = rect.x + rect.w - 24;
  const clampSeg = (v: number, len: number) => Math.min(len, Math.max(0, v));
  const cands: Array<PinSpot & { d: number }> = [
    { edge: 'left', pos: clampSeg(py - y0, y1 - y0), d: Math.abs(px - rect.x) },
    { edge: 'right', pos: clampSeg(py - y0, y1 - y0), d: Math.abs(px - (rect.x + rect.w)) },
    { edge: 'top', pos: clampSeg(px - x0, x1 - x0), d: Math.abs(py - rect.y) },
    { edge: 'bottom', pos: clampSeg(px - x0, x1 - x0), d: Math.abs(py - (rect.y + rect.h)) },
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
    case 'top': return spot.pos;
    case 'right': return top + spot.pos;
    case 'bottom': return top + side + (top - spot.pos);
    case 'left': return top + side + top + (side - spot.pos);
  }
}

export function arcToSpot(rect: Rect, arc: number): PinSpot {
  const { top, side, total } = arcSegments(rect);
  let s = ((arc % total) + total) % total;
  const clampSeg = (v: number, len: number) => Math.min(len, Math.max(0, v));
  if (s < top) return { edge: 'top', pos: clampSeg(s, top) };
  s -= top;
  if (s < side) return { edge: 'right', pos: clampSeg(s, side) };
  s -= side;
  if (s < top) return { edge: 'bottom', pos: clampSeg(top - s, top) };
  s -= top;
  return { edge: 'left', pos: clampSeg(side - s, side) };
}

/** First free spot inside a container for an auto-placed child. */
export function placeInside(
  blocks: DiagramBlock[], parent: DiagramBlock, childW: number, childH: number,
  excludeId?: number,
): { x: number; y: number } {
  const rects = computeRects(blocks);
  const pr = rects.get(parent.moduleId) ?? { x: parent.x, y: parent.y, w: BLOCK_W, h: 100 };
  const x = pr.x + CHILD_INSET_X;
  let y = pr.y + CHILD_INSET_Y;
  const siblings = blocks
    .filter(b => b.parentId === parent.moduleId && b.moduleId !== excludeId)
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

/** Push-down re-check inside one container (round-11 issue 6): in
 *  top-to-bottom order, any child whose rect overlaps an
 *  already-placed sibling is moved below it (with its whole subtree),
 *  so a child that grew after placement — e.g. IO arrangement changed
 *  its height — cannot stay on top of the sibling beneath it. */
export function resolveChildOverlaps(
  blocks: DiagramBlock[], parentId: number,
): DiagramBlock[] {
  const kids = blocks.filter(b => b.parentId === parentId);
  if (kids.length < 2) return blocks;
  const rects = computeRects(blocks);
  const ordered = [...kids].sort((a, b) => (a.y - b.y) || (a.x - b.x));
  const placed: Rect[] = [];
  const shift = new Map<number, number>(); // subtree root -> dy
  for (const kid of ordered) {
    const r = rects.get(kid.moduleId);
    if (!r) continue;
    let y = kid.y;
    for (let i = 0; i < 200; i++) {
      const hit = placed.find(p =>
        kid.x < p.x + p.w + 10 && kid.x + r.w + 10 > p.x
        && y < p.y + p.h + 10 && y + r.h + 10 > p.y);
      if (!hit) break;
      y = hit.y + hit.h + 18;
    }
    if (y !== kid.y) shift.set(kid.moduleId, y - kid.y);
    placed.push({ x: kid.x, y, w: r.w, h: r.h });
  }
  if (shift.size === 0) return blocks;
  let out = blocks;
  for (const [root, dy] of shift) {
    const sub = subtreeIds(out, root);
    out = out.map(b => (sub.has(b.moduleId) ? { ...b, y: b.y + dy } : b));
  }
  return out;
}

/** Every container on the parent chain of any of `ids`, deepest
 *  first — the containers whose child layout a placement or growth
 *  of `ids` can invalidate (a child that grows can cover the
 *  container's other children, whose container then grows too). */
export function ancestorIdsOf(blocks: DiagramBlock[], ids: number[]): number[] {
  const byId = new Map(blocks.map(b => [b.moduleId, b]));
  const out = new Set<number>();
  for (const id of ids) {
    let cur = byId.get(id)?.parentId ?? null;
    const seen = new Set<number>();
    while (cur != null && !seen.has(cur)) {
      seen.add(cur);
      out.add(cur);
      cur = byId.get(cur)?.parentId ?? null;
    }
  }
  return [...out].sort((a, b) => blockDepth(blocks, b) - blockDepth(blocks, a));
}

/** When a top-level block's rect has grown over an unrelated canvas
 *  neighbour (round-11 issue 6), shift the neighbour — with its whole
 *  subtree — right until it clears the grown block, cascading past
 *  any further top-level block it would land on. The grown block
 *  itself never moves. */
export function shiftNeighboursAside(
  blocks: DiagramBlock[], rootId: number,
): DiagramBlock[] {
  let out = blocks;
  for (let pass = 0; pass < 10; pass++) {
    const rects = computeRects(out);
    const root = rects.get(rootId);
    if (!root) return out;
    const tops = out.filter(b => b.parentId == null && b.moduleId !== rootId)
      .map(b => ({ b, r: rects.get(b.moduleId) }))
      .filter((h): h is { b: DiagramBlock; r: Rect } => !!h.r);
    const overlaps = (a: Rect, c: Rect) =>
      a.x < c.x + c.w && a.x + a.w > c.x && a.y < c.y + c.h && a.y + a.h > c.y;
    const hits = tops.filter(h => overlaps(root, h.r))
      .sort((a, b) => a.r.x - b.r.x);
    if (hits.length === 0) return out;
    for (const h of hits) {
      let dx = root.x + root.w + 24 - h.r.x;
      // Cascade: don't land the shifted neighbour on a third block.
      for (let i = 0; i < 50; i++) {
        const moved: Rect = { ...h.r, x: h.r.x + dx };
        const hit2 = tops.find(t => t.b.moduleId !== h.b.moduleId && overlaps(moved, t.r));
        if (!hit2) break;
        dx = hit2.r.x + hit2.r.w + 24 - h.r.x;
      }
      if (dx <= 0) continue;
      const sub = subtreeIds(out, h.b.moduleId);
      out = out.map(b => (sub.has(b.moduleId) ? { ...b, x: b.x + dx } : b));
    }
  }
  return out;
}

// ---------- movement rules (2026-12-21 rulings Q1-Q8) ----------

const MOVE_EPS = 0.5;

/** Rule 1 (Q1/Q2): clamp a block drag's delta so the dragged block
 *  never overlaps a sibling — it stops at contact on the blocked
 *  axis and slides along the obstacle on the free one, live, so
 *  wherever the pointer is released is already valid. The block is
 *  judged on its derived rect (a container's rect encloses its
 *  children; the dragged subtree rides rigidly and is never its own
 *  obstacle). Siblings are the blocks sharing the dragged block's
 *  parent (the canvas scope for a top-level block). `blocks` is the
 *  drag-start state: siblings never move during a block drag (the
 *  only growth a drag can cause is in ancestors of the dragged
 *  block, whose push translates blocks OUTSIDE those ancestors —
 *  never the dragged block's own siblings), so the start geometry
 *  is exact for the whole gesture. */
export function clampBlockMove(
  blocks: DiagramBlock[], moduleId: number, dx: number, dy: number,
): { dx: number; dy: number } {
  const rects = computeRects(blocks);
  const me = blocks.find(b => b.moduleId === moduleId);
  const r0 = rects.get(moduleId);
  if (!me || !r0) return { dx, dy };
  const sub = subtreeIds(blocks, moduleId);
  const sibs: Rect[] = [];
  for (const b of blocks) {
    if (b.parentId !== me.parentId || sub.has(b.moduleId)) continue;
    const r = rects.get(b.moduleId);
    if (r) sibs.push(r);
  }
  const yOverlap = (y: number, s: Rect) => y < s.y + s.h && y + r0.h > s.y;
  const xOverlap = (x: number, s: Rect) => x < s.x + s.w && x + r0.w > s.x;
  // X axis first, at the block's current y; then Y at the resolved
  // x. The final position is overlap-free by construction, and a
  // diagonal drag slides along the contacted face.
  let nx = r0.x + dx;
  if (dx > 0) {
    for (const s of sibs) {
      if (yOverlap(r0.y, s) && s.x >= r0.x + r0.w - MOVE_EPS
        && nx + r0.w > s.x) {
        nx = Math.min(nx, s.x - r0.w);
      }
    }
  } else if (dx < 0) {
    for (const s of sibs) {
      if (yOverlap(r0.y, s) && s.x + s.w <= r0.x + MOVE_EPS
        && nx < s.x + s.w) {
        nx = Math.max(nx, s.x + s.w);
      }
    }
  }
  let ny = r0.y + dy;
  if (dy > 0) {
    for (const s of sibs) {
      if (xOverlap(nx, s) && s.y >= r0.y + r0.h - MOVE_EPS
        && ny + r0.h > s.y) {
        ny = Math.min(ny, s.y - r0.h);
      }
    }
  } else if (dy < 0) {
    for (const s of sibs) {
      if (xOverlap(nx, s) && s.y + s.h <= r0.y + MOVE_EPS
        && ny < s.y + s.h) {
        ny = Math.max(ny, s.y + s.h);
      }
    }
  }
  return { dx: nx - r0.x, dy: ny - r0.y };
}

/** Rule 2 (Q3-Q5): when an operation moves a block's edge outward —
 *  a manual resize, or automatic growth (placement inside a
 *  container, a child growing its container) — everything beyond
 *  that edge's whole line in the same scope translates by the same
 *  delta: sibling blocks (a block straddling the line moves whole),
 *  at any height along the line. A container grown by an inner push
 *  then pushes at its own scope, cascading up the ancestor chain.
 *  Shrinking moves nothing; pure translations are not growth and
 *  never push.
 *
 *  `before` is the state the operation started from, `after` the
 *  state it produced; the push is a pure function of the pair, so a
 *  drag recomputes it from its start state on every move. Growth is
 *  read off derived rects (computeRects); in every operation this
 *  product performs, at most one edge per axis of a block moves
 *  outward, the other edge fixed. `settled` accounts each edge as
 *  it is processed — deepest growers first — so cascades are
 *  detected pass by pass and translations are never misread as
 *  growth. This supersedes shift-on-overlap for growth: the old
 *  resolveChildOverlaps / shiftNeighboursAside post-passes moved
 *  only blocks a growth actually overlapped, and only within one
 *  container / only at the canvas. */
export function applyGrowthPush(
  before: DiagramBlock[], after: DiagramBlock[],
): DiagramBlock[] {
  if (before === after) return after;
  interface Edges { l: number; r: number; t: number; b: number }
  const edgesOf = (r: Rect): Edges =>
    ({ l: r.x, r: r.x + r.w, t: r.y, b: r.y + r.h });
  const settled = new Map<number, Edges>();
  for (const [id, r] of computeRects(before)) settled.set(id, edgesOf(r));
  let cur = after;
  {
    // Fresh blocks (drawn by the operation) start accounted: their
    // appearance is placement, not growth. The growth they cause
    // is detected through their containers' derived edges.
    const r0 = computeRects(cur);
    for (const [id, r] of r0) {
      if (!settled.has(id)) settled.set(id, edgesOf(r));
    }
  }
  const translateSubtree = (root: number, axis: 'x' | 'y', d: number) => {
    const sub = subtreeIds(cur, root);
    cur = cur.map(b => (sub.has(b.moduleId)
      ? (axis === 'x' ? { ...b, x: b.x + d } : { ...b, y: b.y + d })
      : b));
    for (const id of sub) {
      const s = settled.get(id);
      if (!s) continue;
      if (axis === 'x') { s.l += d; s.r += d; } else { s.t += d; s.b += d; }
    }
  };
  type Event = {
    id: number; parentId: number | null; depth: number;
    axis: 'x' | 'y'; dir: 1 | -1; line: number; delta: number;
  };
  for (let pass = 0; pass < 1000; pass++) {
    const rects = computeRects(cur);
    let best: Event | null = null;
    for (const b of cur) {
      const r = rects.get(b.moduleId);
      const s = settled.get(b.moduleId);
      if (!r || !s) continue;
      const e = edgesOf(r);
      const depth = blockDepth(cur, b.moduleId);
      const consider = (ev: Event) => {
        if (!best || ev.depth > best.depth) best = ev;
      };
      // Per axis: a translation or a shrink accounts silently;
      // an outward edge is a growth event. If both edges moved
      // outward, the right/bottom event goes first and the other
      // is detected on a later pass.
      if (e.r - e.l <= (s.r - s.l) + MOVE_EPS) { s.l = e.l; s.r = e.r; }
      else if (e.r > s.r + MOVE_EPS && e.l >= s.l - MOVE_EPS) {
        consider({
          id: b.moduleId, parentId: b.parentId, depth,
          axis: 'x', dir: 1, line: s.r, delta: e.r - s.r,
        });
      } else if (e.l < s.l - MOVE_EPS && e.r <= s.r + MOVE_EPS) {
        consider({
          id: b.moduleId, parentId: b.parentId, depth,
          axis: 'x', dir: -1, line: s.l, delta: s.l - e.l,
        });
      }
      if (e.b - e.t <= (s.b - s.t) + MOVE_EPS) { s.t = e.t; s.b = e.b; }
      else if (e.b > s.b + MOVE_EPS && e.t >= s.t - MOVE_EPS) {
        consider({
          id: b.moduleId, parentId: b.parentId, depth,
          axis: 'y', dir: 1, line: s.b, delta: e.b - s.b,
        });
      } else if (e.t < s.t - MOVE_EPS && e.b <= s.b + MOVE_EPS) {
        consider({
          id: b.moduleId, parentId: b.parentId, depth,
          axis: 'y', dir: -1, line: s.t, delta: s.t - e.t,
        });
      }
    }
    if (!best) break;
    const ev: Event = best;
    // Account the grower's pushed edge (the grower itself is not
    // translated by its own push).
    {
      const s = settled.get(ev.id);
      const r = rects.get(ev.id);
      if (s && r) {
        const e = edgesOf(r);
        if (ev.axis === 'x') {
          if (ev.dir > 0) s.r = e.r; else s.l = e.l;
        } else {
          if (ev.dir > 0) s.b = e.b; else s.t = e.t;
        }
      }
    }
    // Everything in the grower's scope with any part beyond the
    // edge's line translates whole by the delta.
    const roots: number[] = [];
    for (const b of cur) {
      if (b.moduleId === ev.id || b.parentId !== ev.parentId) continue;
      const sr = rects.get(b.moduleId);
      if (!sr) continue;
      const beyond = ev.axis === 'x'
        ? (ev.dir > 0 ? sr.x + sr.w > ev.line : sr.x < ev.line)
        : (ev.dir > 0 ? sr.y + sr.h > ev.line : sr.y < ev.line);
      if (beyond) roots.push(b.moduleId);
    }
    for (const root of roots) translateSubtree(root, ev.axis, ev.dir * ev.delta);
  }
  return cur;
}

/** Rule 3 (Q6-Q8): a wire CREATED by an extension gets a stub at
 *  each endpoint whose wire leaves its block — the route first runs
 *  perpendicular out of the pin to a clearance point one pin pitch
 *  (PIN_ROW_H) past the outermost
 *  pin/wire on that side of the block, then follows the normal
 *  orthogonal route between the stub ends. If both ends face
 *  each other across a gap smaller than the two stubs combined,
 *  each stub takes half the gap (Q8: they meet in the middle). The
 *  stub is stored as the wire's route waypoints at creation time
 *  only; later re-routes (block moves, pin arrangement, route
 *  reset) never add one (Q7).
 *
 *  Returns route entries for the wires that exist in the after
 *  state but not in the before state and carry no stored route
 *  yet. `baseRoutes` is the route record in effect after the
 *  operation (post route adaptation); it also measures the wires
 *  already occupying each side. New wires are processed in
 *  computeWires order, each stub entering the working set so the
 *  next new wire on the same side clears it. */
export function createdWireRoutes(
  beforeBlocks: DiagramBlock[], beforeShown: Set<string> | null,
  afterBlocks: DiagramBlock[], afterShown: Set<string> | null,
  cache: ConnCache,
  baseRoutes: Record<string, Pt[]>,
): Record<string, Pt[]> {
  const beforeIds = new Set(
    computeWires(beforeBlocks, cache, beforeShown).map(w => w.id));
  const afterWires = computeWires(afterBlocks, cache, afterShown);
  const fresh = afterWires.filter(w =>
    !beforeIds.has(w.id) && !(w.id in baseRoutes) && w.toPin != null);
  if (fresh.length === 0) return {};
  const rects = computeRects(afterBlocks);
  const byId = new Map(afterBlocks.map(b => [b.moduleId, b]));
  const working: Record<string, Pt[]> = { ...baseRoutes };
  const out: Record<string, Pt[]> = {};
  const renderedOf = (w: DiagramWire): Pt[] | null => {
    const ep = wireEndpointsFor(w, byId, rects);
    if (!ep) return null;
    return routedPoints(ep.a, ep.aEdge, ep.b, ep.bEdge, working[w.id],
      !!w.fromStub, !!w.toStub);
  };
  const normal = (edge: string): Pt =>
    edge === 'left' ? { x: -1, y: 0 } : edge === 'right' ? { x: 1, y: 0 }
      : edge === 'top' ? { x: 0, y: -1 } : { x: 0, y: 1 };
  // Clearance length for one end: how far beyond the block's edge
  // the outermost point of any OTHER wire on the same block and
  // edge reaches (within the block's span on the cross axis), plus
  // one pin pitch. With nothing else on the side, the edge itself
  // is the outermost feature: one pitch past it.
  const clearance = (blockId: number, edge: string, selfId: string): number => {
    const rect = rects.get(blockId);
    if (!rect) return PIN_ROW_H;
    const base = edge === 'left' ? rect.x
      : edge === 'right' ? rect.x + rect.w
        : edge === 'top' ? rect.y : rect.y + rect.h;
    let extreme = base;
    for (const ow of afterWires) {
      if (ow.id === selfId) continue;
      const ep = wireEndpointsFor(ow, byId, rects);
      if (!ep) continue;
      const touches = (ow.fromBlock === blockId && ep.aEdge === edge)
        || (ow.toBlock === blockId && ep.bEdge === edge);
      if (!touches) continue;
      const pts = renderedOf(ow);
      if (!pts) continue;
      for (const p of pts) {
        if (edge === 'left' && p.x < rect.x
          && p.y >= rect.y && p.y <= rect.y + rect.h) {
          extreme = Math.min(extreme, p.x);
        } else if (edge === 'right' && p.x > rect.x + rect.w
          && p.y >= rect.y && p.y <= rect.y + rect.h) {
          extreme = Math.max(extreme, p.x);
        } else if (edge === 'top' && p.y < rect.y
          && p.x >= rect.x && p.x <= rect.x + rect.w) {
          extreme = Math.min(extreme, p.y);
        } else if (edge === 'bottom' && p.y > rect.y + rect.h
          && p.x >= rect.x && p.x <= rect.x + rect.w) {
          extreme = Math.max(extreme, p.y);
        }
      }
    }
    return Math.abs(extreme - base) + PIN_ROW_H;
  };
  for (const w of fresh) {
    const ep = wireEndpointsFor(w, byId, rects);
    if (!ep) continue;
    let lenA = w.fromStub ? clearance(w.fromBlock, ep.aEdge, w.id) : 0;
    let lenB = w.toStub ? clearance(w.toBlock, ep.bEdge, w.id) : 0;
    const na = normal(ep.aEdge);
    const nb = normal(ep.bEdge);
    if (w.fromStub && w.toStub && na.x !== 0 && nb.x === -na.x) {
      const gap = Math.abs(ep.b.x - ep.a.x);
      if ((ep.b.x - ep.a.x) * na.x > 0 && lenA + lenB > gap) {
        lenA = gap / 2;
        lenB = gap / 2;
      }
    } else if (w.fromStub && w.toStub && na.y !== 0 && nb.y === -na.y) {
      const gap = Math.abs(ep.b.y - ep.a.y);
      if ((ep.b.y - ep.a.y) * na.y > 0 && lenA + lenB > gap) {
        lenA = gap / 2;
        lenB = gap / 2;
      }
    }
    const sa = { x: ep.a.x + na.x * lenA, y: ep.a.y + na.y * lenA };
    const sb = { x: ep.b.x + nb.x * lenB, y: ep.b.y + nb.y * lenB };
    const mid = orthogonalPoints(sa, ep.aEdge, sb, ep.bEdge);
    const wps: Pt[] = [];
    for (const p of [sa, ...mid.slice(1, -1), sb]) {
      const last = wps[wps.length - 1];
      if (!last || last.x !== p.x || last.y !== p.y) wps.push(p);
    }
    if (wps.length === 0) continue;
    out[w.id] = wps;
    working[w.id] = wps;
  }
  return out;
}

// ---------- session migration ----------

/** Migrate a state saved by an older build (pins carried a single
 *  edge/pos; blocks had no parentId/hiddenPins) to the current shape. */
/** Round 17 (ruling a): adapt a stored route to moved end anchors
 *  by sliding knobs — never adding, never merging. The knob nearest
 *  a moved end takes the anchor's new coordinate on its incoming
 *  leg's cross axis and keeps its channel coordinate; all other
 *  knobs stay. Both ends displaced equally translate the whole
 *  route (round 9). A leg that is diagonal in the stored sequence
 *  (a free-dragged knob) keeps its knob — the route is no worse
 *  than it was. */
export function slideRoutePoints(
  pts: Pt[], aOld: Pt, bOld: Pt, aNew: Pt, bNew: Pt,
): Pt[] {
  const dax = aNew.x - aOld.x, day = aNew.y - aOld.y;
  const dbx = bNew.x - bOld.x, dby = bNew.y - bOld.y;
  if (!dax && !day && !dbx && !dby) return pts.map(p => ({ ...p }));
  if (dax === dbx && day === dby) {
    return pts.map(p => ({ x: p.x + dax, y: p.y + day }));
  }
  let out = pts.map(p => ({ ...p }));
  let aCur = aOld;
  let bCur = bOld;
  if (dax || day) {
    out = slideFromEnd0(out, aCur, aNew, bCur, false);
    aCur = aNew;
  }
  if (dbx || dby) {
    out = slideFromEnd0(out, bCur, bNew, aCur, true);
  }
  return out;
}

function slideFromEnd0(
  pts: Pt[], endOld: Pt, endNew: Pt, far: Pt, fromB: boolean,
): Pt[] {
  const seq = fromB ? [...pts].reverse() : pts;
  const O: Pt[] = [endOld, ...seq, far];
  const N: Pt[] = [endNew];
  for (let i = 1; i <= seq.length; i++) {
    const o = O[i];
    const oPrev = O[i - 1];
    const prev = N[i - 1];
    let cand: Pt;
    if (o.x === oPrev.x && o.y === oPrev.y) {
      cand = { ...prev };
    } else if (o.y === oPrev.y) {
      cand = { x: o.x, y: prev.y };
    } else if (o.x === oPrev.x) {
      cand = { x: prev.x, y: o.y };
    } else {
      cand = { ...o };
    }
    N.push(cand);
  }
  const mid = N.slice(1);
  return fromB ? mid.reverse() : mid;
}

/** True when every leg of the sequence anchor-knobs-anchor is
 *  axis-aligned — i.e. the rendered path turns only at knobs. */
export function routeSequenceAligned(a: Pt, pts: Pt[], b: Pt): boolean {
  const seq = [a, ...pts, b];
  for (let i = 1; i < seq.length; i++) {
    if (seq[i].x !== seq[i - 1].x && seq[i].y !== seq[i - 1].y) {
      return false;
    }
  }
  return true;
}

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
  // Round-10 migration: fraction-era spots become absolute px
  // offsets. Rect sizes depend only on per-edge pin counts, never
  // on pos, so the pre-migration rects give exact segment lengths.
  if (s.spotVersion !== 2) {
    const rects = computeRects(blocks);
    for (let bi = 0; bi < blocks.length; bi++) {
      const b = blocks[bi];
      const r = rects.get(b.moduleId);
      if (!r) continue;
      const conv = (p: DiagramPin): DiagramPin => {
        const spots: DiagramPin['spots'] = {};
        for (const d of pinDirections(p)) {
          const sp = pinSpot(p, d);
          spots[d] = { edge: sp.edge, pos: sp.pos * edgeSegLen(r, sp.edge) };
        }
        return { ...p, spots };
      };
      blocks[bi] = { ...b, pins: b.pins.map(conv), hiddenPins: b.hiddenPins.map(conv) };
    }
    changed = true;
  }
  // Round 13: heal coincident knobs. Diagrams saved while the
  // round-11 split placement was live can carry two knobs at
  // (nearly) the same spot on one edge — the split-off IO landed
  // exactly on the next pin's knob, so one knob sits buried under
  // the other and reads as a companion node with no signal of its
  // own. Walk each edge in position order; any spot within half a
  // row of its predecessor moves a full row past it.
  for (let bi = 0; bi < blocks.length; bi++) {
    const b = blocks[bi];
    const byEdge = new Map<DiagramEdge,
      Array<{ p: DiagramPin; d: PortDirection; pos: number; edge: DiagramEdge }>>();
    for (const p of b.pins) {
      for (const d of pinDirections(p)) {
        const sp = p.spots[d];
        if (!sp) continue;
        const arr = byEdge.get(sp.edge) ?? [];
        arr.push({ p, d, pos: sp.pos, edge: sp.edge });
        byEdge.set(sp.edge, arr);
      }
    }
    const newPins = new Map<string, DiagramPin>();
    for (const arr of byEdge.values()) {
      arr.sort((x, y) => x.pos - y.pos);
      let cursor = -Infinity;
      for (const e of arr) {
        if (e.pos < cursor + PIN_ROW_H / 2) {
          const np = newPins.get(e.p.id)
            ?? { ...e.p, spots: { ...e.p.spots } };
          np.spots[e.d] = { edge: e.edge, pos: cursor + PIN_ROW_H };
          newPins.set(e.p.id, np);
          e.pos = cursor + PIN_ROW_H;
        }
        cursor = Math.max(cursor, e.pos);
      }
    }
    if (newPins.size > 0) {
      blocks[bi] = { ...b, pins: b.pins.map(p => newPins.get(p.id) ?? p) };
      changed = true;
    }
  }
  const hiddenWires = Array.isArray(s.hiddenWires) ? s.hiddenWires : [];
  const hiddenBlocks = Array.isArray(s.hiddenBlocks)
    ? (s.hiddenBlocks.every(id => blocks.some(b => b.moduleId === id))
      ? s.hiddenBlocks
      : s.hiddenBlocks.filter(id => blocks.some(b => b.moduleId === id)))
    : [];
  const wireNames = s.wireNames && typeof s.wireNames === 'object' ? s.wireNames : {};
  const blockStyles = s.blockStyles && typeof s.blockStyles === 'object' ? s.blockStyles : {};
  const wireStyles = s.wireStyles && typeof s.wireStyles === 'object' ? s.wireStyles : {};
  const wireRoutes = s.wireRoutes && typeof s.wireRoutes === 'object' ? s.wireRoutes : {};
  if (hiddenWires !== s.hiddenWires || hiddenBlocks !== s.hiddenBlocks
    || wireNames !== s.wireNames
    || blockStyles !== s.blockStyles || wireStyles !== s.wireStyles
    || wireRoutes !== s.wireRoutes) changed = true;
  return changed
    ? { ...s, blocks, hiddenWires, hiddenBlocks, wireNames, blockStyles, wireStyles, wireRoutes, spotVersion: 2 }
    : s;
}
// ---------- wires ----------

export interface DiagramWire {
  id: string;
  /** Endpoint signal ids (member gid, or the net gid at a dot end) —
   *  segments of one drawn net chain through shared endpoint ids. */
  fromGid: number;
  toGid: number;
  fromBlock: number;
  fromPin: string;
  fromDir: PortDirection;
  toBlock: number;
  toPin: string | null;
  toDir: PortDirection;
  /** Round 13: when > 1, this wire is a bus wire — the merged
   *  member signals of one bus-to-bus connection (see
   *  computeWires). Absent on ordinary single-signal wires. */
  memberCount?: number;
  /** Set when the far end is a net inside the target block (anchor dot). */
  netName: string | null;
  /** The anchor dot lies INSIDE the target block: a connection leaving a
   *  nested block without passing through a parent IO terminates within
   *  the parent (issue round 2, item 4a). Absent: dot on the block edge. */
  terminateInside?: boolean;
  /** Draw a short lead only when this endpoint's wire leaves its block. */
  fromStub?: boolean;
  toStub?: boolean;
}

export interface Pt { x: number; y: number }
export interface WireStubSides { from: boolean; to: boolean }
function stubSidesFor(
  fromBlockId: number, toBlockId: number, byId: Map<number, DiagramBlock>,
): WireStubSides {
  const isAncestor = (ancestorId: number, descendantId: number): boolean => {
    let current = byId.get(descendantId);
    while (current) {
      if (current.moduleId === ancestorId) return true;
      current = current.parentId == null ? undefined : byId.get(current.parentId);
    }
    return false;
  };
  return {
    from: !isAncestor(fromBlockId, toBlockId),
    to: !isAncestor(toBlockId, fromBlockId),
  };
}
export function wireStubSides(
  fromBlockId: number, toBlockId: number, blocks: DiagramBlock[],
): WireStubSides {
  return stubSidesFor(fromBlockId, toBlockId,
    new Map(blocks.map(block => [block.moduleId, block])));
}
const IO_STUB_LENGTH = 8;
function offsetFromPin(pt: Pt, edge: string, length: number): Pt {
  switch (edge) {
    case 'left': return { x: pt.x - length, y: pt.y };
    case 'right': return { x: pt.x + length, y: pt.y };
    case 'top': return { x: pt.x, y: pt.y - length };
    default: return { x: pt.x, y: pt.y + length };
  }
}

/** SVG stroke-dasharray for a user-chosen line pattern (Round-4 ruling). */
export function patternDashArray(pattern?: DiagramLinePattern): string | undefined {
  if (pattern === 'dashed') return '6 4';
  if (pattern === 'dotted') return '2 3';
  return undefined;
}

/** Polyline for a wire with user-placed turn points (Round-5 ruling
 *  (b)): the stored waypoints are joined by single corners — horizontal
 *  first, except the first leg out of a top/bottom pin and the last leg
 *  into a left/right pin, which leave/enter along the pin's normal.
 *  segLeg[i] is the sequence leg (sequence = [a, ...waypoints, b]) the
 *  rendered segment i belongs to; route editing maps a dragged segment
 *  back to the stored points it slides. With no waypoints this is the
 *  auto orthogonal route and segLeg is empty.
 *  seqIdx[j] is the sequence index of rendered point j: 0 for pin a,
 *  1..waypoints.length for the stored waypoints themselves,
 *  waypoints.length + 1 for pin b, and -1 for a joiner corner the
 *  builder inserted between diagonal sequence points (a turn with no
 *  user knob — round 15). */
export function routedPointsTagged(
  a: Pt, aEdge: string, b: Pt, bEdge: string, waypoints: Pt[] | undefined,
  fromStub = false, toStub = false,
): { pts: Pt[]; segLeg: number[]; seqIdx: number[] } {
  const start = fromStub ? offsetFromPin(a, aEdge, IO_STUB_LENGTH) : a;
  const end = toStub ? offsetFromPin(b, bEdge, IO_STUB_LENGTH) : b;
  let core: { pts: Pt[]; segLeg: number[]; seqIdx: number[] };
  if (!waypoints || waypoints.length === 0) {
    core = { pts: orthogonalPoints(start, aEdge, end, bEdge), segLeg: [], seqIdx: [] };
  } else {
    const seq = [start, ...waypoints, end];
    const pts: Pt[] = [start];
    const segLeg: number[] = [];
    const seqIdx: number[] = [0];
    const pushPt = (p: Pt, leg: number, sIdx: number) => {
      const last = pts[pts.length - 1];
      if (last.x === p.x && last.y === p.y) return;
      pts.push(p);
      segLeg.push(leg);
      seqIdx.push(sIdx);
    };
    for (let i = 0; i + 1 < seq.length; i++) {
      const p = seq[i], q = seq[i + 1];
      if (p.x !== q.x && p.y !== q.y) {
        const first = i === 0, lastLeg = i + 1 === seq.length - 1;
        let corner: Pt;
        if (first && (aEdge === 'top' || aEdge === 'bottom')) corner = { x: p.x, y: q.y };
        else if (lastLeg && (bEdge === 'left' || bEdge === 'right')) corner = { x: p.x, y: q.y };
        else corner = { x: q.x, y: p.y };
        pushPt(corner, i, -1);
      }
      pushPt(q, i, i + 1);
    }
    core = { pts, segLeg, seqIdx };
  }
  if (!fromStub && !toStub) return core;

  const pts: Pt[] = [a];
  const segLeg: number[] = [];
  const seqIdx: number[] = [0];
  const append = (pt: Pt, leg: number, sIdx: number) => {
    const last = pts[pts.length - 1];
    if (last.x === pt.x && last.y === pt.y) return;
    pts.push(pt);
    segLeg.push(leg);
    seqIdx.push(sIdx);
  };
  if (fromStub) append(start, 0, -1);
  for (let i = 1; i < core.pts.length; i++) {
    const isEnd = i === core.pts.length - 1;
    append(core.pts[i], core.segLeg[i - 1] ?? 0,
      toStub && isEnd ? -1 : (core.seqIdx[i] ?? -1));
  }
  if (toStub) append(b, waypoints?.length ?? 0, (waypoints?.length ?? 0) + 1);
  return { pts, segLeg, seqIdx };
}

export function routedPoints(
  a: Pt, aEdge: string, b: Pt, bEdge: string, waypoints: Pt[] | undefined,
  fromStub = false, toStub = false,
): Pt[] {
  return routedPointsTagged(a, aEdge, b, bEdge, waypoints, fromStub, toStub).pts;
}

/** Ids of every wire in the same drawn net as `id`: segments chain
 *  through shared endpoint signal ids (pin to pin across container
 *  boundaries; a dot end chains through its net gid). */
export function connectedWireIds(wires: DiagramWire[], id: string): string[] {
  const byId = new Map(wires.map(w => [w.id, w]));
  if (!byId.has(id)) return [id];
  const byEndpoint = new Map<number, string[]>();
  const pushE = (gid: number, wid: string) => {
    if (!gid) return;
    const arr = byEndpoint.get(gid);
    if (arr) arr.push(wid); else byEndpoint.set(gid, [wid]);
  };
  for (const w of wires) { pushE(w.fromGid, w.id); pushE(w.toGid, w.id); }
  const seen = new Set<string>([id]);
  const queue = [id];
  while (queue.length) {
    const cur = byId.get(queue.pop()!);
    if (!cur) continue;
    for (const gid of [cur.fromGid, cur.toGid]) {
      for (const wid of byEndpoint.get(gid) ?? []) {
        if (!seen.has(wid)) { seen.add(wid); queue.push(wid); }
      }
    }
  }
  return [...seen];
}

/** Point list of an orthogonal (Manhattan) wire: out of `a` along its
 *  edge normal, ±90° bends only, into `b` along its edge normal
 *  (issue round 2 #3). Round-11 issue 4: there is no stub — the wire
 *  starts and ends at the pin knobs themselves; the first/last
 *  segments still leave along the edge normal but turn at the
 *  routing channel instead of at a fixed offset point. */
export function orthogonalPoints(
  a: Pt, aEdge: string, b: Pt, bEdge: string,
): Pt[] {
  const n = (edge: string) => edge === 'left' ? { x: -1, y: 0 } : edge === 'right' ? { x: 1, y: 0 }
    : edge === 'top' ? { x: 0, y: -1 } : { x: 0, y: 1 };
  const na = n(aEdge), nb = n(bEdge);
  const a1 = a;
  const b1 = b;
  const pts: Pt[] = [a, a1];
  const aHoriz = na.y === 0, bHoriz = nb.y === 0;
  if (aHoriz && bHoriz) {
    const mx = (a1.x + b1.x) / 2;
    pts.push({ x: mx, y: a1.y }, { x: mx, y: b1.y });
  } else if (!aHoriz && !bHoriz) {
    const my = (a1.y + b1.y) / 2;
    pts.push({ x: a1.x, y: my }, { x: b1.x, y: my });
  } else if (aHoriz) {
    pts.push({ x: b1.x, y: a1.y });
  } else {
    pts.push({ x: a1.x, y: b1.y });
  }
  pts.push(b1, b);
  return pts.filter((pt, i) => i === 0 || pt.x !== pts[i - 1].x || pt.y !== pts[i - 1].y);
}

export function polylinePath(pts: Pt[]): string {
  return pts.map((pt, i) => `${i === 0 ? 'M' : 'L'} ${pt.x} ${pt.y}`).join(' ');
}

/** Orthogonal (Manhattan) wire path between two anchored endpoints. */
export function orthogonalPath(
  a: Pt, aEdge: string, b: Pt, bEdge: string,
): string {
  return polylinePath(orthogonalPoints(a, aEdge, b, bEdge));
}

/** Dot point for a terminate-inside wire: continue from the pin anchor
 *  `a` in the direction away from the source block's centre until just
 *  before the ray exits the container rect. */
export function terminateDotPoint(
  a: { x: number; y: number }, fromRect: Rect, toRect: Rect,
): { x: number; y: number } {
  let dx = a.x - (fromRect.x + fromRect.w / 2);
  let dy = a.y - (fromRect.y + fromRect.h / 2);
  const len = Math.hypot(dx, dy) || 1;
  dx /= len; dy /= len;
  let t = Infinity;
  if (dx > 1e-9) t = Math.min(t, (toRect.x + toRect.w - a.x) / dx);
  if (dx < -1e-9) t = Math.min(t, (toRect.x - a.x) / dx);
  if (dy > 1e-9) t = Math.min(t, (toRect.y + toRect.h - a.y) / dy);
  if (dy < -1e-9) t = Math.min(t, (toRect.y - a.y) / dy);
  if (!isFinite(t) || t <= 0) return { x: a.x + dx * 10, y: a.y + dy * 10 };
  const back = Math.min(18, t * 0.45);
  return { x: a.x + dx * (t - back), y: a.y + dy * (t - back) };
}

/** Key of a pin-to-pin connection pair (order-free). */
export function connPairKey(a: number, b: number): string {
  return [Math.min(a, b), Math.max(a, b)].join(':');
}

/** Every pin-to-pin connection pair between the drawn blocks, as
 *  computeWires would resolve them unfiltered. Used to snapshot a
 *  legacy diagram's derived wires into an explicit shown-set at its
 *  first extension (Round-7 Thread A). */
export function allDrawnPairs(blocks: DiagramBlock[], cache: ConnCache): string[] {
  const byModule = new Map(blocks.map(b => [b.moduleId, b]));
  const memberPin = new Map<number, { block: DiagramBlock; pin: DiagramPin }>();
  for (const b of blocks) {
    for (const p of b.pins) {
      for (const m of p.members) memberPin.set(m.gid, { block: b, pin: p });
    }
  }
  const out = new Set<string>();
  for (const b of blocks) {
    for (const p of b.pins) {
      for (const m of p.members) {
        const conns = cache.get(m.gid);
        if (!conns) continue;
        for (const c of [...conns.drivers, ...conns.loads]) {
          if (c.signalGlobalId === 0 || c.moduleId === b.moduleId) continue;
          const target = memberPin.get(c.signalGlobalId);
          if (target && target.block.moduleId !== b.moduleId) {
            out.add(connPairKey(m.gid, c.signalGlobalId));
            continue;
          }
          if (!byModule.has(c.moduleId)) continue;
          const netConns = cache.get(c.signalGlobalId);
          if (!netConns) continue;
          for (const c2 of [...netConns.drivers, ...netConns.loads]) {
            const t2 = memberPin.get(c2.signalGlobalId);
            if (t2 && t2.block.moduleId !== b.moduleId
              && t2.block.moduleId !== c.moduleId) {
              out.add(connPairKey(m.gid, c2.signalGlobalId));
            }
          }
        }
      }
    }
  }
  return [...out];
}

export function computeWires(
  blocks: DiagramBlock[], cache: ConnCache,
  shown?: Set<string> | null,
): DiagramWire[] {
  const byModule = new Map(blocks.map(b => [b.moduleId, b]));
  const memberPin = new Map<number, { block: DiagramBlock; pin: DiagramPin }>();
  for (const b of blocks) {
    for (const p of b.pins) {
      for (const m of p.members) memberPin.set(m.gid, { block: b, pin: p });
    }
  }
  const chainOf = (id: number): number[] => {
    const out: number[] = [];
    let cur: number | null = id;
    while (cur != null && byModule.has(cur)) {
      out.push(cur);
      cur = byModule.get(cur)?.parentId ?? null;
    }
    return out;
  };
  const lcaOf = (a: number, b: number): number | null => {
    const ca = new Set(chainOf(a));
    for (const x of chainOf(b)) if (ca.has(x)) return x;
    return null;
  };
  const connGids = (gid: number): Set<number> => {
    const s = new Set<number>();
    const c = cache.get(gid);
    if (c) for (const x of [...c.drivers, ...c.loads]) s.add(x.signalGlobalId);
    return s;
  };

  const wires: DiagramWire[] = [];
  const seen = new Set<string>();
  const push = (w: DiagramWire, key: string) => {
    if (seen.has(key)) return;
    seen.add(key);
    wires.push(w);
  };
  const dirOf = (pin: DiagramPin, gid: number): PortDirection =>
    pin.members.find(mm => mm.gid === gid)?.direction ?? PortDirection.UNKNOWN;
  const pushSegment = (
    fb: DiagramBlock, fp: DiagramPin, fGid: number,
    tb: DiagramBlock, tp: DiagramPin, tGid: number, netName: string | null,
  ) => {
    const key = [Math.min(fGid, tGid), Math.max(fGid, tGid)].join(':');
    const stubs = stubSidesFor(fb.moduleId, tb.moduleId, byModule);
    push({
      id: key, fromGid: fGid, toGid: tGid,
      fromBlock: fb.moduleId, fromPin: fp.id, fromDir: dirOf(fp, fGid),
      toBlock: tb.moduleId, toPin: tp.id, toDir: dirOf(tp, tGid), netName,
      fromStub: stubs.from, toStub: stubs.to,
    }, key);
  };

  /** One climb step: endpoint `curGid` (on some block inside x) enters
   *  parent block x. Returns x's pin carrying the signal — directly, or
   *  through a net owned by x — or null when no IO of x carries it. */
  const climbStep = (curGid: number, x: DiagramBlock)
    : { pin: DiagramPin; gid: number; netName: string | null } | null => {
    const direct = connGids(curGid);
    for (const p of x.pins) {
      for (const m of p.members) {
        if (direct.has(m.gid)) return { pin: p, gid: m.gid, netName: null };
      }
    }
    const conns = cache.get(curGid);
    if (conns) {
      for (const c of [...conns.drivers, ...conns.loads]) {
        if (c.moduleId !== x.moduleId) continue;
        const netSet = connGids(c.signalGlobalId);
        for (const p of x.pins) {
          for (const m of p.members) {
            if (netSet.has(m.gid)) {
              return { pin: p, gid: m.gid, netName: signalLeafName(c.moduleId, c.signalGlobalId) };
            }
          }
        }
      }
    }
    return null;
  };

  /** Draw a resolved connection (b,p,g) ↔ (fc,fp2,fGid) as boundary-
   *  respecting segments: every crossed container boundary stops at the
   *  container pin carrying the signal, or the wire terminates inside
   *  that container (item 4a). `firstNet` names the net the first hop
   *  out of b ran through, when it did. */
  const segmentToPin = (
    b: DiagramBlock, p: DiagramPin, g: number,
    fc: DiagramBlock, fp2: DiagramPin, fGid: number, firstNet: string | null,
  ) => {
    if (fc.moduleId === b.moduleId) {
      pushSegment(b, p, g, fc, fp2, fGid, firstNet);
      return;
    }
    const L = lcaOf(b.moduleId, fc.moduleId);
    let curB = b, curP = p, curG = g, curNet = firstNet;
    while (curB.moduleId !== L && curB.parentId != null && curB.parentId !== L) {
      const x = byModule.get(curB.parentId);
      if (!x) break;
      const step = climbStep(curG, x);
      if (!step) {
        // No IO of x carries the signal: the connection runs into
        // x's internal logic and is not drawn (Round-7 issue 2: only
        // IO-to-IO segments are drawn).
        return;
      }
      pushSegment(curB, curP, curG, x, step.pin, step.gid, step.netName ?? curNet);
      curB = x; curP = step.pin; curG = step.gid; curNet = null;
    }
    let curC = fc, curQ = fp2, curH = fGid;
    while (curC.moduleId !== L && curC.parentId != null && curC.parentId !== L) {
      const x = byModule.get(curC.parentId);
      if (!x) break;
      const step = climbStep(curH, x);
      if (!step) {
        return;
      }
      pushSegment(curC, curQ, curH, x, step.pin, step.gid, step.netName);
      curC = x; curQ = step.pin; curH = step.gid;
    }
    if (curB.moduleId === curC.moduleId && curP.id === curQ.id) return;
    pushSegment(curB, curP, curG, curC, curQ, curH, curNet);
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
            if (!shown || shown.has(connPairKey(m.gid, c.signalGlobalId))) {
              segmentToPin(b, p, m.gid, target.block, target.pin, c.signalGlobalId, null);
            }
            continue;
          }
          const ownerBlock = byModule.get(c.moduleId);
          if (!ownerBlock) continue;
          // Net inside a drawn block: follow it to drawn ports,
          // else anchor the wire on the owner block's edge.
          const netConns = cache.get(c.signalGlobalId);
          let followed = false;
          if (netConns) {
            for (const c2 of [...netConns.drivers, ...netConns.loads]) {
              const t2 = memberPin.get(c2.signalGlobalId);
              if (t2 && t2.block.moduleId !== b.moduleId && t2.block.moduleId !== c.moduleId) {
                if (shown && !shown.has(connPairKey(m.gid, c2.signalGlobalId))) {
                  continue;
                }
                segmentToPin(b, p, m.gid, t2.block, t2.pin, c2.signalGlobalId,
                  signalLeafName(c.moduleId, c.signalGlobalId));
                followed = true;
              }
            }
          }
          // Not followed to a drawn pin: the net stays inside its
          // owner block's logic — nothing is drawn (Round-7 issue 2).
          void followed;
        }
      }
    }
  }
  // Round 13 (user): a bus-to-bus connection is ONE wire. Wires
  // that share both endpoint pins AND both endpoint directions —
  // the member signals of one bus-to-bus connection — merge into
  // a single bus wire, so the bundle draws, selects, styles and
  // routes as one object. Connections to different IOs stay
  // separate wires. Single wires keep their gid-pair ids, so
  // existing routes/styles/names are untouched; a bus wire's id
  // is derived from its endpoint pins and directions.
  const groups = new Map<string, DiagramWire[]>();
  for (const w of wires) {
    const gk = [w.fromBlock, w.fromPin, w.fromDir,
                w.toBlock, w.toPin ?? '', w.toDir,
                diagramSymbolForModule(w.fromBlock) ? w.fromGid : '',
                diagramSymbolForModule(w.toBlock) ? w.toGid : ''].join('|');
    const arr = groups.get(gk) ?? [];
    arr.push(w);
    groups.set(gk, arr);
  }
  const out: DiagramWire[] = [];
  for (const arr of groups.values()) {
    if (arr.length === 1) { out.push(arr[0]); continue; }
    const w0 = arr[0];
    const fp = byModule.get(w0.fromBlock)?.pins.find(p => p.id === w0.fromPin);
    const tp = w0.toPin
      ? byModule.get(w0.toBlock)?.pins.find(p => p.id === w0.toPin)
      : undefined;
    const busName = (fp && fp.members.length > 1) ? pinDisplayName(fp)
      : (tp && tp.members.length > 1) ? pinDisplayName(tp)
      : w0.netName;
    out.push({
      ...w0,
      id: ['bus', w0.fromBlock, w0.fromPin, w0.fromDir,
           w0.toBlock, w0.toPin ?? '', w0.toDir].join(':'),
      netName: busName,
      memberCount: arr.length,
    });
  }
  return out;
}

// ---------- routed geometry: endpoints, crossings, hops ----------

/** Midpoint of a polyline by arc length. Round 14: a wire's
 *  label sits at the midpoint of its DRAWN path, so the text
 *  follows when the route is dragged — the endpoint midpoint
 *  stayed behind at the knobs and often was not on the wire at
 *  all. */
export function pathMidpoint(pts: Pt[]): Pt | null {
  if (pts.length === 0) return null;
  let total = 0;
  for (let i = 1; i < pts.length; i++) {
    total += Math.abs(pts[i].x - pts[i - 1].x)
           + Math.abs(pts[i].y - pts[i - 1].y);
  }
  let rest = total / 2;
  for (let i = 1; i < pts.length; i++) {
    const dx = pts[i].x - pts[i - 1].x;
    const dy = pts[i].y - pts[i - 1].y;
    const len = Math.abs(dx) + Math.abs(dy);
    if (rest <= len) {
      const t = len === 0 ? 0 : rest / len;
      return { x: pts[i - 1].x + dx * t, y: pts[i - 1].y + dy * t };
    }
    rest -= len;
  }
  return pts[pts.length - 1];
}

/** The two anchored endpoints of a wire (shared by the canvas, the
 *  exports, and the IO arranger so all three route identically). */
export function wireEndpointsFor(
  w: DiagramWire, byId: Map<number, DiagramBlock>, rects: Map<number, Rect>,
): { a: Pt; aEdge: string; b: Pt; bEdge: string } | null {
  const fb = byId.get(w.fromBlock);
  const tb = byId.get(w.toBlock);
  if (!fb || !tb) return null;
  const fr = rects.get(w.fromBlock);
  const tr = rects.get(w.toBlock);
  if (!fr || !tr) return null;
  const fp = fb.pins.find(p => p.id === w.fromPin);
  if (!fp) return null;
  const fromMember = fp.members.find(m => m.gid === w.fromGid);
  const fromPort = diagramSymbolForModule(fb.moduleId)?.ports[fromMember?.name ?? ''];
  const a = fromPort
    ? { x: fr.x + fromPort.x, y: fr.y + fromPort.y }
    : pinPoint(fr, fp, w.fromDir);
  const aEdge = fromPort?.edge ?? pinSpot(fp, w.fromDir).edge;
  let b: Pt;
  let bEdge: string;
  if (w.toPin) {
    const tp = tb.pins.find(p => p.id === w.toPin);
    if (!tp) return null;
    const toMember = tp.members.find(m => m.gid === w.toGid);
    const toPort = diagramSymbolForModule(tb.moduleId)?.ports[toMember?.name ?? ''];
    b = toPort
      ? { x: tr.x + toPort.x, y: tr.y + toPort.y }
      : pinPoint(tr, tp, w.toDir);
    bEdge = toPort?.edge ?? pinSpot(tp, w.toDir).edge;
  } else if (w.terminateInside) {
    b = terminateDotPoint(a, fr, tr);
    const dx = (b.x - (tr.x + tr.w / 2)) / (tr.w / 2);
    const dy = (b.y - (tr.y + tr.h / 2)) / (tr.h / 2);
    bEdge = Math.abs(dx) > Math.abs(dy) ? (dx < 0 ? 'left' : 'right') : (dy < 0 ? 'top' : 'bottom');
  } else {
    bEdge = a.x < tr.x + tr.w / 2 ? 'left' : 'right';
    const y = Math.min(tr.y + tr.h - 10, Math.max(tr.y + 10, a.y));
    b = { x: bEdge === 'left' ? tr.x : tr.x + tr.w, y };
  }
  return { a, b, aEdge, bEdge };
}

/** Proper crossing point of two axis-aligned segments (strict interior
 *  on both; parallel/collinear pairs never cross). */
function segCrossPoint(p1: Pt, p2: Pt, p3: Pt, p4: Pt): Pt | null {
  const v1 = p1.x === p2.x, v2 = p3.x === p4.x;
  if (v1 === v2) return null;
  const v = v1 ? [p1, p2] : [p3, p4];
  const h = v1 ? [p3, p4] : [p1, p2];
  const vx = v[0].x, hy = h[0].y;
  if (vx <= Math.min(h[0].x, h[1].x) || vx >= Math.max(h[0].x, h[1].x)) return null;
  if (hy <= Math.min(v[0].y, v[1].y) || hy >= Math.max(v[0].y, v[1].y)) return null;
  return { x: vx, y: hy };
}

export function countCrossingsBetween(a: Pt[], b: Pt[]): number {
  let n = 0;
  for (let i = 0; i + 1 < a.length; i++) {
    for (let j = 0; j + 1 < b.length; j++) {
      if (segCrossPoint(a[i], a[i + 1], b[j], b[j + 1])) n++;
    }
  }
  return n;
}

/** Does an axis-aligned polyline pass through a rect's interior? */
export function polylineCrossesRect(pts: Pt[], r: Rect): boolean {
  for (let i = 0; i + 1 < pts.length; i++) {
    const p = pts[i], q = pts[i + 1];
    if (p.x === q.x) {
      if (p.x > r.x + 0.5 && p.x < r.x + r.w - 0.5) {
        const lo = Math.max(Math.min(p.y, q.y), r.y);
        const hi = Math.min(Math.max(p.y, q.y), r.y + r.h);
        if (hi - lo > 1) return true;
      }
    } else if (p.y === q.y) {
      if (p.y > r.y + 0.5 && p.y < r.y + r.h - 0.5) {
        const lo = Math.max(Math.min(p.x, q.x), r.x);
        const hi = Math.min(Math.max(p.x, q.x), r.x + r.w);
        if (hi - lo > 1) return true;
      }
    }
  }
  return false;
}

/** Render polylines to SVG paths, hopping every vertical segment over
 *  the horizontal wires it crosses with a small semicircular arc
 *  (round 3: the vertical line arcs at crossings; endpoints touching a
 *  line are not crossings). */
export function pathsWithCrossingHops(polylines: Pt[][]): string[] {
  const R = 5;
  type Hop = { seg: number; at: number };
  const hops: Hop[][] = polylines.map(() => []);
  for (let i = 0; i < polylines.length; i++) {
    for (let j = i + 1; j < polylines.length; j++) {
      const A = polylines[i], B = polylines[j];
      for (let si = 0; si + 1 < A.length; si++) {
        for (let sj = 0; sj + 1 < B.length; sj++) {
          const c = segCrossPoint(A[si], A[si + 1], B[sj], B[sj + 1]);
          if (!c) continue;
          if (A[si].x === A[si + 1].x) hops[i].push({ seg: si, at: c.y });
          else hops[j].push({ seg: sj, at: c.y });
        }
      }
    }
  }
  return polylines.map((pts, idx) => {
    if (pts.length < 2) return polylinePath(pts);
    const bySeg = new Map<number, number[]>();
    for (const h of hops[idx]) {
      const arr = bySeg.get(h.seg) ?? [];
      arr.push(h.at);
      bySeg.set(h.seg, arr);
    }
    let d = `M ${pts[0].x} ${pts[0].y}`;
    for (let si = 0; si + 1 < pts.length; si++) {
      const P = pts[si], Q = pts[si + 1];
      const segHops = bySeg.get(si);
      if (!segHops || P.x !== Q.x) { d += ` L ${Q.x} ${Q.y}`; continue; }
      const dir = Math.sign(Q.y - P.y);
      const sorted = [...segHops].sort((x, y) => (x - y) * dir);
      let lastHop: number | null = null;
      for (const at of sorted) {
        if (Math.abs(at - P.y) < R + 1 || Math.abs(at - Q.y) < R + 1) continue;
        if (lastHop != null && Math.abs(at - lastHop) < 2 * R + 2) continue;
        d += ` L ${P.x} ${at - dir * R}`;
        d += ` A ${R} ${R} 0 0 ${dir > 0 ? 1 : 0} ${P.x} ${at + dir * R}`;
        lastHop = at;
      }
      d += ` L ${Q.x} ${Q.y}`;
    }
    return d;
  });
}

// ---------- IO arrangement (round 3, ruled (b)) ----------

const ARRANGE_EDGES: DiagramEdge[] = ['left', 'right', 'top', 'bottom'];
const THROUGH_BLOCK_COST = 5;

/**
 * Arrange one block's IO spots to minimize wire crossings: a barycenter
 * seed (each pin to the left or right edge its wires' far endpoints
 * lean toward — default placement never uses the top/bottom edges),
 * ordered along the edge by the targets' positions, then a
 * local-search polish (adjacent swaps and cross-edge moves) scored on
 * the actual orthogonal routes — crossings against every other wire
 * plus through-block passes at a heavier weight. A bus's direction
 * knobs stay adjacent as one unit; pins without wires keep their edge.
 * Only the target block's spots change.
 */
export function arrangeBlockPins(
  blocks: DiagramBlock[], targetId: number, cache: ConnCache,
  shown?: Set<string> | null,
): DiagramBlock[] {
  const target = blocks.find(b => b.moduleId === targetId);
  if (!target) return blocks;
  if (diagramSymbolForModule(targetId)) return blocks;
  const wires = computeWires(blocks, cache, shown);
  const touching = wires.filter(w => w.fromBlock === targetId || w.toBlock === targetId);
  if (touching.length === 0) return blocks;

  const byId0 = new Map(blocks.map(b => [b.moduleId, b]));
  const rects0 = computeRects(blocks);
  const tRect0 = rects0.get(targetId);
  if (!tRect0) return blocks;

  interface Unit {
    pin: DiagramPin;
    movable: boolean;
    tx: number;
    ty: number;
    homeEdge: DiagramEdge;
  }
  const units: Unit[] = [];
  for (const pin of target.pins) {
    const mine = touching.filter(w =>
      (w.fromBlock === targetId && w.fromPin === pin.id)
      || (w.toBlock === targetId && w.toPin === pin.id));
    const homeSpot = pinLabelSpot(pin);
    const homeAnchor = spotAnchor(tRect0, homeSpot);
    let sx = 0, sy = 0, n = 0;
    for (const w of mine) {
      const ep = wireEndpointsFor(w, byId0, rects0);
      if (!ep) continue;
      const fp = w.fromBlock === targetId ? ep.b : ep.a;
      sx += fp.x; sy += fp.y; n++;
    }
    if (n === 0) {
      units.push({ pin, movable: false, tx: homeAnchor.x, ty: homeAnchor.y, homeEdge: homeSpot.edge });
      continue;
    }
    const tx = sx / n, ty = sy / n;
    const dx = tx - (tRect0.x + tRect0.w / 2);
    // Default placement is left/right only (user ruling): a pin whose
    // wires leave mostly vertically still takes the side its targets
    // lean toward horizontally. Top/bottom spots arise only from
    // manual drags or saved states, never from arrangement.
    const edge: DiagramEdge = dx < 0 ? 'left'
      : dx > 0 ? 'right'
      : (homeSpot.edge === 'right' ? 'right' : 'left');
    units.push({ pin, movable: true, tx, ty, homeEdge: edge });
  }
  const movable = units.filter(u => u.movable);
  if (movable.length === 0) return blocks;

  const keyFor = (u: Unit, edge: DiagramEdge) =>
    (edge === 'left' || edge === 'right') ? u.ty : u.tx;
  type Layout = Map<DiagramEdge, Unit[]>;
  const cloneLayout = (lay: Layout): Layout =>
    new Map(ARRANGE_EDGES.map(e => [e, [...lay.get(e)!]]));
  const seedLayout: Layout = new Map(ARRANGE_EDGES.map(e => [e, [] as Unit[]]));
  for (const u of movable) seedLayout.get(u.homeEdge)!.push(u);
  for (const e of ARRANGE_EDGES) seedLayout.get(e)!.sort((a, b) => keyFor(a, e) - keyFor(b, e));

  const applyLayout = (lay: Layout): DiagramBlock => {
    const spotsByPin = new Map<string, Partial<Record<PortDirection, PinSpot>>>();
    const mergedByEdge = new Map<DiagramEdge, Unit[]>();
    for (const e of ARRANGE_EDGES) {
      const merged: Unit[] = [...lay.get(e)!];
      for (const f of units.filter(u => !u.movable && u.homeEdge === e)) {
        const fk = keyFor(f, e);
        let idx = merged.findIndex(u => keyFor(u, e) > fk);
        if (idx < 0) idx = merged.length;
        merged.splice(idx, 0, f);
      }
      mergedByEdge.set(e, merged);
    }
    const knobCount = (list: Unit[]) =>
      list.reduce((n, u) => n + pinDirections(u.pin).length, 0);
    // Side positions are laid out over the segment the FINAL rect
    // will have — max(left, right) knob rows at PIN_ROW_H, the same
    // convention buildBlock's default arrangement and contentSize
    // use — not over the pre-arrangement rect. Scaling to the old
    // rect left knobs past the bottom edge whenever arrangement
    // moved knobs off a side and the block shrank to its new counts.
    const sideLen = Math.max(
      knobCount(mergedByEdge.get('left')!),
      knobCount(mergedByEdge.get('right')!), 1) * PIN_ROW_H;
    for (const e of ARRANGE_EDGES) {
      const merged = mergedByEdge.get(e)!;
      const items: Array<{ pin: DiagramPin; dir: PortDirection }> = [];
      for (const u of merged) {
        for (const dir of pinDirections(u.pin)) items.push({ pin: u.pin, dir });
      }
      const segLen = (e === 'left' || e === 'right')
        ? sideLen : edgeSegLen(tRect0, e);
      items.forEach((it, i) => {
        const rec = spotsByPin.get(it.pin.id) ?? {};
        rec[it.dir] = {
          edge: e,
          pos: (i + 0.5) / Math.max(1, items.length) * segLen,
        };
        spotsByPin.set(it.pin.id, rec);
      });
    }
    return {
      ...target,
      pins: target.pins.map(p => ({
        ...p,
        spots: (spotsByPin.get(p.id) ?? {}) as DiagramPin['spots'],
      })),
    };
  };

  // Wires whose geometry can change when the target's spots (and hence
  // its rect, and its ancestors' rects) change: the target's own wires
  // plus any wire touching an ancestor. Everything else is scored once.
  const ancestorIds = new Set<number>();
  {
    let cur = target.parentId;
    while (cur != null && byId0.has(cur)) {
      ancestorIds.add(cur);
      cur = byId0.get(cur)?.parentId ?? null;
    }
  }
  const isMoving = (w: DiagramWire) =>
    w.fromBlock === targetId || w.toBlock === targetId
    || ancestorIds.has(w.fromBlock) || ancestorIds.has(w.toBlock);
  const movingWires = wires.filter(isMoving);
  const mineWires = wires.filter(w => w.fromBlock === targetId || w.toBlock === targetId);
  const stillLines: Pt[][] = [];
  for (const w of wires) {
    if (isMoving(w)) continue;
    const ep = wireEndpointsFor(w, byId0, rects0);
    stillLines.push(ep ? orthogonalPoints(ep.a, ep.aEdge, ep.b, ep.bEdge) : []);
  }

  const evalCost = (trial: DiagramBlock): number => {
    const trialBlocks = blocks.map(b => (b.moduleId === targetId ? trial : b));
    const byId = new Map(trialBlocks.map(b => [b.moduleId, b]));
    const rects = computeRects(trialBlocks);
    const lineOf = new Map<DiagramWire, Pt[]>();
    for (const w of movingWires) {
      const ep = wireEndpointsFor(w, byId, rects);
      lineOf.set(w, ep ? orthogonalPoints(ep.a, ep.aEdge, ep.b, ep.bEdge) : []);
    }
    let cost = 0;
    mineWires.forEach((w, mi) => {
      const lw = lineOf.get(w)!;
      if (lw.length < 2) return;
      for (const l2 of stillLines) {
        if (l2.length >= 2) cost += countCrossingsBetween(lw, l2);
      }
      for (const w2 of movingWires) {
        if (w2 === w) continue;
        const l2 = lineOf.get(w2)!;
        if (l2.length < 2) continue;
        // mine×mine pairs count once; mine×other-moving count here.
        if (mineWires.indexOf(w2) >= 0 && mineWires.indexOf(w2) < mi) continue;
        cost += countCrossingsBetween(lw, l2);
      }
      for (const rb of trialBlocks) {
        if (rb.moduleId === w.fromBlock || rb.moduleId === w.toBlock) continue;
        const rr = rects.get(rb.moduleId);
        if (rr && polylineCrossesRect(lw, rr)) cost += THROUGH_BLOCK_COST;
      }
    });
    return cost;
  };

  let bestLayout = seedLayout;
  let bestTrial = applyLayout(seedLayout);
  let best = evalCost(bestTrial);
  let evals = 1;
  const EVAL_CAP = 1200;
  let stop = false;
  for (let pass = 0; pass < 8 && !stop; pass++) {
    let improved = false;
    for (const e of ARRANGE_EDGES) {
      const list = bestLayout.get(e)!;
      for (let i = 0; i + 1 < list.length && !stop; i++) {
        const trial = cloneLayout(bestLayout);
        const l = trial.get(e)!;
        const tmp = l[i]; l[i] = l[i + 1]; l[i + 1] = tmp;
        const t = applyLayout(trial);
        const c = evalCost(t);
        evals++;
        if (c < best - 1e-9) { best = c; bestLayout = trial; bestTrial = t; improved = true; }
        if (evals >= EVAL_CAP) stop = true;
      }
    }
    for (const u of movable) {
      if (stop) break;
      const fromE = ARRANGE_EDGES.find(e => bestLayout.get(e)!.includes(u))!;
      for (const e2 of ARRANGE_EDGES) {
        if (e2 === fromE || e2 === 'top' || e2 === 'bottom' || stop) continue;
        const targetLen = bestLayout.get(e2)!.length;
        for (let idx = 0; idx <= targetLen; idx++) {
          const trial = cloneLayout(bestLayout);
          trial.set(fromE, trial.get(fromE)!.filter(x => x !== u));
          trial.get(e2)!.splice(idx, 0, u);
          const t = applyLayout(trial);
          const c = evalCost(t);
          evals++;
          if (c < best - 1e-9) { best = c; bestLayout = trial; bestTrial = t; improved = true; }
          if (evals >= EVAL_CAP) { stop = true; break; }
        }
      }
    }
    if (!improved) break;
  }
  return blocks.map(b => (b.moduleId === targetId ? bestTrial : b));
}
