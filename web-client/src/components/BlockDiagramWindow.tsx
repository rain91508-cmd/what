/**
 * Block diagram tab: a nested SVG canvas of module blocks.
 *
 * Blocks show their ports as draggable IO pins (buses grouped by the
 * Grill-1 rule, one knob spot per direction class). Right-clicking a
 * knob opens an inside/outside menu listing the connected modules
 * (pick one, or Draw all) — inside modules are drawn nested in this
 * block's rectangle (Issue-2 ruling: true nesting). Dragging an IO moves
 * it (a bus's knobs move together); holding it over another IO for two
 * seconds merges them (Issue-1 ruling: dwell merge). Blocks resize by
 * their edges (Issue-3 ruling). IOs and wires can be hidden and are
 * restorable from the selected block's hidden list; wire names are
 * editable in place (Issue-5 ruling). The diagram state is owned by
 * App and saved with the session (Grill 12).
 */
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { PortDirection } from '../types/kdb';
import { kdbManager } from '../modules/knowledge/kdbManager';
import {
  DiagramState, DiagramBlock, DiagramPin, pinDisplayName, pinDirections,
  pinSpot, pinLabelSpot, DIAGRAM_STYLE_COLORS,
  type PinSpot, type DiagramObjectStyle,
} from '../modules/diagram/diagramTypes';
import {
  HEADER_H, computeRects, contentSize, pinPoint, spotAnchor, nearestPinSpot,
  edgeSegLen, spotToArc, arcToSpot, arcTotal, pinLinearChain,
  buildBlock, extensionTargets, computeWires,
  getConnections, busLabel, nextPinId, pinSeqValue, normalizeDiagramState,
  slideRoutePoints, routeSequenceAligned,
  subtreeIds, isAncestor, blockDepth, placeInside,
  clampBlockMove, applyGrowthPush, createdWireRoutes,
  shiftNeighboursAside, CHILD_INSET_X, CHILD_INSET_Y,
  pathsWithCrossingHops, wireEndpointsFor,
  arrangeBlockPins, patternDashArray, connectedWireIds,
  connPairKey, allDrawnPairs,
  routedPoints, routedPointsTagged, polylinePath, PIN_EDGE_MARGIN, PIN_ROW_H,
  pathMidpoint,
  type ConnCache, type Rect, type Pt, type DiagramWire,
} from '../modules/diagram/diagramModel';
import { exportDiagramDrawio, exportDiagramSvg } from '../modules/diagram/diagramExport';
import {
  diagramSymbolForModule, resolveDiagramSymbols,
} from '../modules/diagram/diagramSymbols';
import { getCompatibleSignalConnections } from '../modules/diagram/diagramConnectionCompatibility';

const KNOB_COLORS: Record<number, string> = {
  [PortDirection.INPUT]: '#58a6ff',
  [PortDirection.OUTPUT]: '#f0a35e',
  [PortDirection.INOUT]: '#b083f0',
};
const DIR_NAMES: Record<number, string> = {
  [PortDirection.INPUT]: 'input',
  [PortDirection.OUTPUT]: 'output',
  [PortDirection.INOUT]: 'inout',
};
const MERGE_RADIUS = 16;
const DWELL_MS = 2000;

interface Props {
  storeKey: string;
  state: DiagramState;
  onChange: (s: DiagramState) => void;
  selectedModuleId: number | null;
  onReseed: () => void;
  onMessage: (msg: string) => void;
  onBlockDoubleClick: (moduleId: number) => void;
}

type AdaptSnap = Map<string, {
  w: DiagramWire;
  pts: { x: number; y: number }[];
  aPt: { x: number; y: number };
  bPt: { x: number; y: number };
}>;

type Drag =
  | { kind: 'pan'; sx: number; sy: number; tx: number; ty: number }
  | {
      kind: 'block'; moduleId: number; dx: number; dy: number; moved: boolean;
      startPos: Map<number, { x: number; y: number }>;
      startBlocks: DiagramBlock[];
      startAdapt: AdaptSnap;
      startInternal: Map<string, { x: number; y: number }[]>;
      parentRect: Rect | null; selfRect: Rect;
    }
  | { kind: 'label'; moduleId: number; dx: number; dy: number }
  | {
      kind: 'pin'; moduleId: number; pinId: string; grabbedDir: PortDirection;
      sx: number; sy: number; startPt: { x: number; y: number };
      startRect: Rect;
      startAnchors: Map<PortDirection, { x: number; y: number }>;
      startSpots: Map<PortDirection, PinSpot>;
      startAdapt: AdaptSnap;
      committed: boolean; moved: boolean;
      dwellTarget: string | null; dwellSince: number;
    }
  | {
      kind: 'routePoint'; wireId: string; index: number;
      startPts: { x: number; y: number }[]; sx: number; sy: number;
      committed: boolean;
    }
  | {
      kind: 'routeSeg'; wireId: string; leg: number; horizontal: boolean;
      startPts: { x: number; y: number }[]; sx: number; sy: number;
      committed: boolean;
    }
  | {
      kind: 'resize'; moduleId: number; handle: string;
      sx: number; sy: number; origX: number; origY: number;
      origRect: Rect; startBlocks: DiagramBlock[];
      childBox: { minX: number; minY: number; maxX: number; maxY: number } | null;
      parentRect: Rect | null;
      origSpots: Map<string, PinSpot>;
      startAdapt: AdaptSnap;
      pinAbs: {
        minTBX: number | null; maxTBX: number | null;
        minLRY: number | null; maxLRY: number | null;
      };
    }
  | null;

// Issue 4 (2026-12-03): the tab panel unmounts this component when
// the user switches tabs, which used to reset the zoom/pan view and
// wipe the revert history. Both live in module-level stores so they
// survive the unmount; the diagram state itself is unaffected (it
// lives in App). The undo stack still clears when the diagram is
// replaced from outside (reseed / session restore) via the
// lastSelfRef effect inside the component.
// Round 16: the stores are keyed by diagram tab id, so multiple
// diagram tabs keep independent views and revert histories.
const viewStores = new Map<string, { view: { k: number; tx: number; ty: number } }>();
const undoStores = new Map<string, { stack: DiagramState[] }>();
const viewStoreFor = (key: string) => {
  let s = viewStores.get(key);
  if (!s) { s = { view: { k: 1, tx: 30, ty: 20 } }; viewStores.set(key, s); }
  return s;
};
const undoStoreFor = (key: string) => {
  let s = undoStores.get(key);
  if (!s) { s = { stack: [] }; undoStores.set(key, s); }
  return s;
};

// Round 17 (issue 2): the connection cache is shared by every
// diagram tab and keyed by the loaded KDB. It used to be a
// per-instance ref, so every tab switch remounted the diagram with
// an empty cache and the wires only reappeared once it re-warmed —
// seconds on c910, which read as the old tab's wires disappearing.
let sharedConnCache: { kdbId: string | null; generation: number; map: ConnCache } | null = null;
const sharedConnCacheRef = {
  get current(): ConnCache {
    const id = kdbManager.getCurrentKdbId();
    const generation = kdbManager.getModuleGeneration();
    if (!sharedConnCache || sharedConnCache.kdbId !== id || sharedConnCache.generation !== generation) {
      sharedConnCache = { kdbId: id, generation, map: new Map() };
    }
    return sharedConnCache.map;
  },
};

// Round 17 (issue 3): states this component produced itself (every
// commit, and reverts). The normalize pass — including the
// coincident-knob healing — must never run on them: during a knob
// drag it re-fired after every step and pushed the neighbouring
// knob a full row ahead of the dragged one. Only states arriving
// from outside (session restore, reseed) are normalized.
const ownDiagramStates = new WeakSet<DiagramState>();

// Round 19, ruled (a): the AND allow-check for route drags.
// A drag's motion is decomposed into x and y components; a
// component applies only if every segment in the chain allows
// it. routeTransfer propagates a displacement outward: across
// a segment perpendicular to a component the component
// transfers unchanged (the segment slides); along the axis it
// is absorbed (extend/shrink); a diagonal or zero-length
// segment transfers nothing. routeBadComponents then marks
// the components that would deform a stored segment — a
// diagonal segment whose endpoints' displacements differ in
// that component, or a zero-length segment whose exit would
// be diagonal (its minor component is marked, so the exit is
// a pure single-axis one). Marked components are dropped from
// the whole drag and the field is recomputed. Pin legs are
// not stored segments and allow everything (their derived
// corner follows, round 18 (a)). Round 20: the pin legs DO
// vote — the IO node cannot move, so a pin leg is a segment
// with a fixed far end and allows only the components its
// existing parts can absorb by extending or shrinking (see
// routeBadComponents).
type RouteDisp = { x: number; y: number };
const routeTransfer = (a: RouteDisp, b: RouteDisp, m: RouteDisp): RouteDisp => {
  const sx = b.x - a.x, sy = b.y - a.y;
  if (sy === 0 && sx !== 0) return { x: 0, y: m.y };
  if (sx === 0 && sy !== 0) return { x: m.x, y: 0 };
  return { x: 0, y: 0 };
};
const routeField = (pts: RouteDisp[], seeds: Map<number, RouteDisp>): RouteDisp[] => {
  const disp = pts.map(() => ({ x: 0, y: 0 }));
  if (seeds.size === 0) return disp;
  const idx = [...seeds.keys()];
  const lo = Math.min(...idx), hi = Math.max(...idx);
  for (const [i, d] of seeds) disp[i] = { ...d };
  for (let j = lo; j >= 1; j--) disp[j - 1] = routeTransfer(pts[j], pts[j - 1], disp[j]);
  for (let j = hi; j + 1 < pts.length; j++) disp[j + 1] = routeTransfer(pts[j], pts[j + 1], disp[j]);
  return disp;
};
const routeBadComponents = (
  pts: RouteDisp[], disp: RouteDisp[],
  pins?: { a: RouteDisp; b: RouteDisp } | null,
): { x: boolean; y: boolean } => {
  const bad = { x: false, y: false };
  for (let i = 0; i + 1 < pts.length; i++) {
    const a = pts[i], b = pts[i + 1];
    const da = disp[i], db = disp[i + 1];
    if (a.x !== b.x && a.y !== b.y) {
      if (da.x !== db.x) bad.x = true;
      if (da.y !== db.y) bad.y = true;
    }
    // Round 25 (user's rule): a zero-length segment has no
    // direction, so it does not restrict direction — it never
    // votes. (Round 19 dropped the minor component of a
    // diagonal exit from a stack; that vote is removed.)
  }
  if (pins && pts.length > 0) {
    // Round 20: a pin leg's far end (the IO node) cannot move,
    // so the leg allows only what its existing parts absorb.
    // A straight leg declines the perpendicular component —
    // taking it would bend the leg, a turn without a knob. A
    // true L leg allows both components: each extends or
    // shrinks one part while the other part rides the derived
    // corner. A zero-length leg (knob on the pin) allows only
    // a pure single-axis exit, like a stored zero-length
    // segment.
    const legBad = (pin: RouteDisp, end: RouteDisp, dEnd: RouteDisp) => {
      if (dEnd.x === 0 && dEnd.y === 0) return;
      // Round 25: a zero-length leg (knob on the pin) has no
      // direction and does not restrict direction — no vote;
      // the leg re-attaches through its derived corner.
      if (end.x === pin.x && end.y === pin.y) return;
      if (end.y === pin.y) {
        if (dEnd.y !== 0) bad.y = true;
      } else if (end.x === pin.x) {
        if (dEnd.x !== 0) bad.x = true;
      }
    };
    legBad(pins.a, pts[0], disp[0]);
    legBad(pins.b, pts[pts.length - 1], disp[pts.length - 1]);
  }
  return bad;
};
const routeRestrictedField = (
  pts: RouteDisp[], seedIdx: number[], d0: RouteDisp,
  pins?: { a: RouteDisp; b: RouteDisp } | null,
): { d: RouteDisp; disp: RouteDisp[] } => {
  let d = { ...d0 };
  let disp = routeField(pts, new Map(seedIdx.map(i => [i, d])));
  for (let it = 0; it < 3; it++) {
    const bad = routeBadComponents(pts, disp, pins);
    let changed = false;
    if (bad.x && d.x !== 0) { d = { ...d, x: 0 }; changed = true; }
    if (bad.y && d.y !== 0) { d = { ...d, y: 0 }; changed = true; }
    if (!changed) break;
    disp = routeField(pts, new Map(seedIdx.map(i => [i, d])));
  }
  return { d, disp };
};

export const BlockDiagramWindow: React.FC<Props> = ({
  storeKey, state, onChange, selectedModuleId, onReseed, onMessage, onBlockDoubleClick,
}) => {
  const viewStore = viewStoreFor(storeKey);
  const undoStore = undoStoreFor(storeKey);
  const [view, setView] = useState(() => viewStore.view);
  useEffect(() => { viewStore.view = view; }, [view]);
  const [selBlock, setSelBlock] = useState<number | null>(null);
  const [selPin, setSelPin] = useState<{ moduleId: number; pinId: string } | null>(null);
  const [selWire, setSelWire] = useState<string | null>(null);
  const [editingBlock, setEditingBlock] = useState<number | null>(null);
  const [editingWire, setEditingWire] = useState<{ id: string; x: number; y: number } | null>(null);
  const [styleMenu, setStyleMenu] = useState<{
    kind: 'block' | 'wire'; id: number | string; x: number; y: number;
    scope: 'segment' | 'net';
  } | null>(null);
  const [extendMenu, setExtendMenu] = useState<{
    x: number; y: number; block: DiagramBlock; pin: DiagramPin;
    dir: PortDirection; inner: number[]; outer: number[];
  } | null>(null);
  const [routeSel, setRouteSel] = useState<{ wireId: string; index: number } | null>(null);
  const [canUndo, setCanUndo] = useState(() => undoStore.stack.length > 0);
  const [exportOpen, setExportOpen] = useState(false);
  const [connVersion, setConnVersion] = useState(0);
  const [symbolVersion, setSymbolVersion] = useState(0);
  const [, setDwellTick] = useState(0);
  const svgRef = useRef<SVGSVGElement>(null);
  const dragRef = useRef<Drag>(null);
  // Round 25, ruled (a): successive presses on a stack of
  // coincident knobs cycle which knob is grabbed (a press
  // physically lands on the top rect). Keyed by wire + the
  // stack's point; a stack that moves or dissolves starts over.
  const stackCycleRef = useRef(new Map<string, number>());
  const stackIndex = (
    wireId: string, pts: Array<{ x: number; y: number }>, pressed: number,
  ): number => {
    const p = pts[pressed];
    if (!p) return pressed;
    const group = pts
      .map((q, j) => (q.x === p.x && q.y === p.y ? j : -1))
      .filter(j => j >= 0);
    if (group.length < 2) return pressed;
    const key = `${wireId}@${p.x},${p.y}`;
    const last = stackCycleRef.current.get(key);
    const at = last == null ? -1 : group.indexOf(last);
    const idx = at < 0 ? pressed : group[(at + 1) % group.length];
    stackCycleRef.current.set(key, idx);
    return idx;
  };
  const dwellTimerRef = useRef<number | null>(null);
  const dwellArcRef = useRef<SVGCircleElement | null>(null);
  const suppressPinClickRef = useRef(0);
  const stateRef = useRef(state);
  stateRef.current = state;
  const connCacheRef = sharedConnCacheRef;
  const viewRef = useRef(view);
  viewRef.current = view;

  // Migrate states saved by older builds (single edge/pos pins, no
  // parentId/hidden fields) the first time one is handed to us.
  const normalizedRef = useRef<DiagramState | null>(null);
  useEffect(() => {
    if (normalizedRef.current === state) return;
    if (ownDiagramStates.has(state)) {
      normalizedRef.current = state;
      return;
    }
    const n = normalizeDiagramState(state);
    normalizedRef.current = n;
    if (n !== state) onChange(n);
  }, [state, onChange]);

  const symbolModuleIdsKey = state.blocks.map(b => b.moduleId).sort((a, b) => a - b).join(',');
  const kdbId = kdbManager.getCurrentKdbId();
  const kdbGeneration = kdbManager.getModuleGeneration();
  useEffect(() => {
    let cancelled = false;
    const ids = symbolModuleIdsKey ? symbolModuleIdsKey.split(',').map(Number) : [];
    void resolveDiagramSymbols(ids).then(changed => {
      if (!cancelled && changed) setSymbolVersion(v => v + 1);
    });
    return () => { cancelled = true; };
  }, [symbolModuleIdsKey, kdbId, kdbGeneration]);

  const blocksById = useMemo(
    () => new Map(state.blocks.map(b => [b.moduleId, b])), [state.blocks]);
  const rects = useMemo(() => computeRects(state.blocks), [state.blocks, symbolVersion]);
  // Round 23, Thread B: hidden sub-blocks. Rects above are computed
  // from the FULL block set, so hiding a child never shrinks its
  // parent (ruled (a)); rendering and wires use effective
  // visibility (a block is hidden when it or any ancestor is).
  const hiddenBlockSet = useMemo(
    () => new Set(state.hiddenBlocks ?? []), [state.hiddenBlocks]);
  const parentById = useMemo(
    () => new Map(state.blocks.map(b => [b.moduleId, b.parentId ?? null])),
    [state.blocks]);
  const isBlockHidden = useCallback((moduleId: number): boolean => {
    let cur: number | null | undefined = moduleId;
    const guard = new Set<number>();
    while (cur != null && !guard.has(cur)) {
      if (hiddenBlockSet.has(cur)) return true;
      guard.add(cur);
      cur = parentById.get(cur);
    }
    return false;
  }, [hiddenBlockSet, parentById]);
  const sortedBlocks = useMemo(
    () => [...state.blocks].sort((a, b) =>
      blockDepth(state.blocks, a.moduleId) - blockDepth(state.blocks, b.moduleId)),
    [state.blocks]);
  const renderBlocks = useMemo(
    () => sortedBlocks.filter(b => !isBlockHidden(b.moduleId)),
    [sortedBlocks, isBlockHidden]);

  // Keep the connection cache warm for every drawn member (and the nets
  // they touch, one level) so wires can be derived synchronously.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      const cache = connCacheRef.current;
      const gids = new Set<number>();
      for (const b of state.blocks) for (const p of b.pins) {
        for (const m of p.members) gids.add(m.gid);
      }
      let grew = false;
      for (const gid of gids) {
        if (!cache.has(gid)) {
          cache.set(gid, await getCompatibleSignalConnections(gid));
          grew = true;
        }
      }
      const nets = new Set<number>();
      for (const gid of gids) {
        const c = cache.get(gid);
        if (!c) continue;
        for (const cc of [...c.drivers, ...c.loads]) {
          if (cc.signalGlobalId > 0 && !gids.has(cc.signalGlobalId)) nets.add(cc.signalGlobalId);
        }
      }
      for (const gid of nets) {
        if (!cache.has(gid)) {
          cache.set(gid, await getCompatibleSignalConnections(gid));
          grew = true;
        }
      }
      if (!cancelled && grew) setConnVersion(v => v + 1);
    })();
    return () => { cancelled = true; };
  }, [state.blocks]);

  const wires = useMemo(
    () => computeWires(state.blocks, connCacheRef.current,
      state.shownConns ? new Set(state.shownConns) : null),
    [state.blocks, connVersion, state.shownConns, symbolVersion]); // eslint-disable-line react-hooks/exhaustive-deps
  const hiddenWireSet = useMemo(() => new Set(state.hiddenWires), [state.hiddenWires]);
  const visibleWires = useMemo(
    () => wires.filter(w => !hiddenWireSet.has(w.id)
      && !isBlockHidden(w.fromBlock) && !isBlockHidden(w.toBlock)),
    [wires, hiddenWireSet, isBlockHidden]);
  const blockStyles = state.blockStyles ?? {};
  const wireStyles = state.wireStyles ?? {};
  const wireRoutes = state.wireRoutes ?? {};
  /** Net group key per visible wire: the smallest wire id of its drawn
   *  net (segments chained through shared endpoint signal ids). */
  const netGroupByWireId = useMemo(() => {
    const m = new Map<string, string>();
    const assigned = new Set<string>();
    for (const w of visibleWires) {
      if (assigned.has(w.id)) continue;
      const ids = connectedWireIds(visibleWires, w.id);
      const key = ids.slice().sort()[0];
      for (const id of ids) { m.set(id, key); assigned.add(id); }
    }
    return m;
  }, [visibleWires]);

  // Prune stored routes whose wire was live in this session and has
  // since disappeared. Routes are never pruned before their wire has
  // been seen (the connection cache warms asynchronously at load).
  const seenWiresRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    const live = new Set(wires.map(w => w.id));
    const seen = seenWiresRef.current;
    const routes = stateRef.current.wireRoutes ?? {};
    const stale = Object.keys(routes).filter(id => seen.has(id) && !live.has(id));
    for (const id of live) seen.add(id);
    if (stale.length) {
      const next = { ...routes };
      for (const id of stale) delete next[id];
      suppressUndoRef.current = true;
      commitState({ wireRoutes: next });
    }
  }, [wires]); // eslint-disable-line react-hooks/exhaustive-deps

  // Round 23, Thread B: prune hidden-block ids whose block is
  // gone (deleted), like the stale-route pruning above.
  useEffect(() => {
    const hb = stateRef.current.hiddenBlocks ?? [];
    if (!hb.length) return;
    const live = new Set(stateRef.current.blocks.map(b => b.moduleId));
    if (hb.every(id => live.has(id))) return;
    suppressUndoRef.current = true;
    commitState({ hiddenBlocks: hb.filter(id => live.has(id)) });
  }, [state.blocks]); // eslint-disable-line react-hooks/exhaustive-deps

  const toCanvas = useCallback((clientX: number, clientY: number) => {
    const rect = svgRef.current!.getBoundingClientRect();
    const v = viewRef.current;
    return {
      x: (clientX - rect.left - v.tx) / v.k,
      y: (clientY - rect.top - v.ty) / v.k,
    };
  }, []);

  // Revert stack (round 6): commitState pushes the pre-change state;
  // a drag gesture pushes the snapshot taken at its pointerdown, once.
  // The stack is in-memory only and clears when the diagram is
  // replaced from outside (reseed / session restore).
  const undoStackRef = { current: undoStore.stack };
  const pendingUndoRef = useRef<DiagramState | null>(null);
  const dragSnapRef = useRef<DiagramState | null>(null);
  const suppressUndoRef = useRef(false);
  const lastSelfRef = useRef<DiagramState>(state);
  const pushUndo = (snap: DiagramState) => {
    const st = undoStackRef.current;
    if (st[st.length - 1] === snap) return;
    st.push(snap);
    if (st.length > 50) st.shift();
    setCanUndo(true);
  };
  useEffect(() => {
    if (lastSelfRef.current !== state) {
      undoStackRef.current.length = 0;
      pendingUndoRef.current = null;
      dragSnapRef.current = null;
      lastSelfRef.current = state;
      setCanUndo(false);
    }
  }, [state]);

  const moduleLeafName = (moduleId: number): string => {
    const name = kdbManager.getModuleById(moduleId)?.name ?? `#${moduleId}`;
    const i = name.lastIndexOf('.');
    return i >= 0 ? name.slice(i + 1) : name;
  };

  const revertLast = useCallback(() => {
    const prev = undoStackRef.current.pop();
    if (!prev) return;
    setCanUndo(undoStackRef.current.length > 0);
    pendingUndoRef.current = null;
    dragSnapRef.current = null;
    lastSelfRef.current = prev;
    ownDiagramStates.add(prev);
    if (selBlock != null && !prev.blocks.some(b => b.moduleId === selBlock)) {
      setSelBlock(null);
    }
    setSelPin(null);
    setSelWire(null);
    setRouteSel(null);
    onChange(prev);
  }, [onChange, selBlock]);

  const commitState = useCallback((partial: Partial<DiagramState>) => {
    const cur = stateRef.current;
    if (suppressUndoRef.current) {
      suppressUndoRef.current = false;
    } else {
      // The pre-change snapshot: the gesture's pointerdown snapshot,
      // else the snapshot already pushed for this drag, else now.
      const snap = pendingUndoRef.current ?? dragSnapRef.current ?? cur;
      pushUndo(snap);
      if (dragRef.current) dragSnapRef.current = snap;
      pendingUndoRef.current = null;
    }
    const nextState: DiagramState = {
      blocks: partial.blocks ?? cur.blocks,
      seedModuleId: partial.seedModuleId !== undefined ? partial.seedModuleId : cur.seedModuleId,
      nextPinSeq: Math.max(cur.nextPinSeq, pinSeqValue()),
      hiddenWires: partial.hiddenWires ?? cur.hiddenWires,
      hiddenBlocks: partial.hiddenBlocks ?? cur.hiddenBlocks,
      wireNames: partial.wireNames ?? cur.wireNames,
      blockStyles: partial.blockStyles ?? cur.blockStyles ?? {},
      wireStyles: partial.wireStyles ?? cur.wireStyles ?? {},
      wireRoutes: partial.wireRoutes ?? cur.wireRoutes ?? {},
      shownConns: partial.shownConns !== undefined
        ? partial.shownConns : cur.shownConns,
      spotVersion: partial.spotVersion ?? cur.spotVersion,
    };
    lastSelfRef.current = nextState;
    ownDiagramStates.add(nextState);
    onChange(nextState);
  }, [onChange]);

  const commit = useCallback((blocks: DiagramBlock[]) => {
    commitState({ blocks });
  }, [commitState]);

  /** Apply a style patch (null = reset to default) to the style menu's
   *  target: one block, one wire segment, or the wire's whole drawn net
   *  (Round-4 ruling). */
  const applyStyle = (patch: Partial<DiagramObjectStyle> | null) => {
    if (!styleMenu) return;
    if (styleMenu.kind === 'block') {
      const styles = { ...(stateRef.current.blockStyles ?? {}) };
      const id = styleMenu.id as number;
      if (patch === null) delete styles[id];
      else styles[id] = { ...(styles[id] ?? {}), ...patch };
      commitState({ blockStyles: styles });
    } else {
      const ids = styleMenu.scope === 'net'
        ? connectedWireIds(visibleWires, styleMenu.id as string)
        : [styleMenu.id as string];
      const styles = { ...(stateRef.current.wireStyles ?? {}) };
      for (const id of ids) {
        if (patch === null) delete styles[id];
        else styles[id] = { ...(styles[id] ?? {}), ...patch };
      }
      commitState({ wireStyles: styles });
    }
    setStyleMenu(null);
  };

  // ---------- manual wire routing (Round-5 ruling (b)) ----------

  const setWireRoute = (wireId: string, pts: { x: number; y: number }[]) => {
    const routes = { ...(stateRef.current.wireRoutes ?? {}) };
    if (pts.length === 0) delete routes[wireId];
    else routes[wireId] = pts;
    commitState({ wireRoutes: routes });
  };

  /** A wire's editing geometry: its stored turn points, or the auto
   *  route's interior corners materialized as turn points. */
  const wireGeometry = (w: DiagramWire) => {
    const ep = wireEndpointsFor(w, blocksById, rects);
    if (!ep) return null;
    const stored = (stateRef.current.wireRoutes ?? {})[w.id];
    const fromStub = !!w.fromStub, toStub = !!w.toStub;
    const autoPath = routedPoints(ep.a, ep.aEdge, ep.b, ep.bEdge,
      undefined, fromStub, toStub);
    const base = stored
      ?? autoPath.slice(fromStub ? 2 : 1, toStub ? -2 : -1);
    return { ep, base, tagged: routedPointsTagged(
      ep.a, ep.aEdge, ep.b, ep.bEdge, base, fromStub, toStub,
    ) };
  };

  const nearestSeg = (pts: Pt[], pt: Pt) => {
    let best = -1, bestD = Infinity, proj = pt;
    for (let i = 0; i + 1 < pts.length; i++) {
      const p = pts[i], q = pts[i + 1];
      const cx = Math.max(Math.min(pt.x, Math.max(p.x, q.x)), Math.min(p.x, q.x));
      const cy = Math.max(Math.min(pt.y, Math.max(p.y, q.y)), Math.min(p.y, q.y));
      const d = Math.hypot(pt.x - cx, pt.y - cy);
      if (d < bestD) { bestD = d; best = i; proj = { x: cx, y: cy }; }
    }
    return { index: best, dist: bestD, proj };
  };

  const addRoutePoint = (w: DiagramWire, clientX: number, clientY: number) => {
    const g = wireGeometry(w);
    if (!g) return;
    const pt = toCanvas(clientX, clientY);
    const hit = nearestSeg(g.tagged.pts, pt);
    if (hit.index < 0) return;
    // Round 27 (directive): a double-click adds TWO knobs —
    // one knob bounded nothing. Round 28 (directive): the two
    // knobs are OVERLAPPED, coincident at the click point (the
    // projection of the click on the segment), not spread at
    // its thirds: the user drags one of the pair out (stack
    // cycling, round 25) to stretch the knob-bounded segment
    // to the size and place they want, then slides it (round
    // 15: only knob-bounded segments slide).
    const next = [...g.base];
    next.splice(g.tagged.segLeg[hit.index] ?? 0, 0,
      { ...hit.proj }, { ...hit.proj });
    setWireRoute(w.id, next);
  };

  const deleteRoutePoint = (wireId: string, index: number) => {
    const cur = stateRef.current.wireRoutes?.[wireId] ?? [];
    const target = cur[index];
    if (!target) return;
    const w = wires.find(x => x.id === wireId);
    const ep = w ? wireEndpoints(w) : null;
    if (!ep) return;
    const prev = index === 0 ? ep.a : cur[index - 1];
    const next = index === cur.length - 1 ? ep.b : cur[index + 1];
    // Round 26, ruled (a): a knob is deletable only when it is
    // redundant — coincident with a neighbour (a zero-length
    // segment), or its two segments run on the same axis line
    // (the pin legs count as the end knobs' other segment).
    // Removing a redundant knob never changes the drawn path,
    // and a delete never removes more than the clicked knob.
    // A genuine corner knob refuses: the route is never wiped
    // by a knob delete (the round-17 parity cascade is gone);
    // clearing a route is Reset route's job, and a corner can
    // be made deletable by dragging it onto its neighbour or
    // onto the straight line first.
    const coincident = (p: { x: number; y: number }, q: { x: number; y: number }) =>
      p.x === q.x && p.y === q.y;
    const straight =
      (prev.y === target.y && target.y === next.y) ||
      (prev.x === target.x && target.x === next.x);
    if (!coincident(prev, target) && !coincident(target, next) && !straight) return;
    setWireRoute(wireId, cur.filter((_, i) => i !== index));
    setRouteSel(null);
  };

  const updateBlock = useCallback((moduleId: number, fn: (b: DiagramBlock) => DiagramBlock) => {
    commit(stateRef.current.blocks.map(b => (b.moduleId === moduleId ? fn(b) : b)));
  }, [commit]);

  // ---------- extension (Grills 3 + 4, nesting per Issue-2) ----------

  const doExtend = useCallback(async (
    block: DiagramBlock, pin: DiagramPin, dir: PortDirection, side: 'inner' | 'outer',
    onlyModule?: number,
  ) => {
    const cache = connCacheRef.current;
    // State at extension start: the growth-push settle (Rule 2)
    // and the created-wire detection (Rule 3) are both computed
    // against it.
    const startBlocks = stateRef.current.blocks;
    const startShown = stateRef.current.shownConns
      ? new Set(stateRef.current.shownConns) : null;
    // Round 21 (ruling a): blocks this extension moves (overlap
    // resolution, neighbour shifts, re-placement) carry their
    // routed wires with them — snapshot the endpoints now, adapt
    // before the final commit.
    const extendSnap: AdaptSnap = new Map();
    {
      const bs = stateRef.current.blocks;
      const rs = computeRects(bs);
      const byId = new Map(bs.map(b => [b.moduleId, b]));
      const shown0 = stateRef.current.shownConns
        ? new Set(stateRef.current.shownConns) : null;
      for (const w of computeWires(bs, cache, shown0)) {
        const pts = stateRef.current.wireRoutes?.[w.id];
        if (!pts || !pts.length) continue;
        const ep = wireEndpointsFor(w, byId, rs);
        if (ep) {
          extendSnap.set(w.id, {
            w, pts: pts.map(q => ({ ...q })), aPt: ep.a, bPt: ep.b,
          });
        }
      }
    }
    // Legacy snapshot (Thread A): a diagram without a shown-set
    // derives all its wires; its first extension freezes that derived
    // set so later extensions curate from the same starting point.
    const legacyShown = stateRef.current.shownConns == null
      ? allDrawnPairs(stateRef.current.blocks, cache) : null;
    const { modules, parentCandidates, pairMap } =
      await extensionTargets(block, pin, dir, side, cache);
    if (modules.length === 0) {
      onMessage(side === 'inner'
        ? `No module inside connects to ${pinDisplayName(pin)}`
        : `No module outside connects to ${pinDisplayName(pin)}`);
      return;
    }
    // Round 6, ruling (a): the picker can restrict the extension to
    // one chosen module instead of the whole fan-out.
    const drawModules = onlyModule != null
      ? modules.filter(m => m === onlyModule) : modules;
    let blocks = [...stateRef.current.blocks];
    const byId = () => new Map(blocks.map(b => [b.moduleId, b]));
    let changed = 0;
    const fresh: number[] = [];
    // Children placed provisionally now and re-placed at their final
    // (post-arrangement) size below — round-11 issue 6.
    const deferred: Array<{ moduleId: number; parentId: number }> = [];

    const placeNewInside = async (parent: DiagramBlock, moduleId: number) => {
      const nb = await buildBlock(moduleId, 0, 0, cache);
      const cs = contentSize(nb);
      const pos = placeInside(blocks, parent, cs.w, cs.h);
      nb.x = pos.x;
      nb.y = pos.y;
      nb.parentId = parent.moduleId;
      blocks.push(nb);
      changed++;
      fresh.push(moduleId);
      deferred.push({ moduleId, parentId: parent.moduleId });
      return nb;
    };
    const rehomeInto = (target: DiagramBlock, parent: DiagramBlock) => {
      const rs = computeRects(blocks);
      const tr = rs.get(target.moduleId);
      if (!tr) return;
      const pos = placeInside(blocks, parent, tr.w, tr.h);
      const dx = pos.x - tr.x;
      const dy = pos.y - tr.y;
      const sub = subtreeIds(blocks, target.moduleId);
      blocks = blocks.map(b => (sub.has(b.moduleId)
        ? {
            ...b, x: b.x + dx, y: b.y + dy,
            ...(b.moduleId === target.moduleId ? { parentId: parent.moduleId } : {}),
          }
        : b));
      changed++;
    };

    if (side === 'inner') {
      for (const t of drawModules) {
        if (t === block.moduleId) continue;
        if (isAncestor(blocks, t, block.moduleId)) continue;
        const ex = byId().get(t);
        if (ex) {
          if (ex.parentId === block.moduleId) continue;
          rehomeInto(ex, block);
        } else {
          await placeNewInside(block, t);
        }
      }
    } else {
      const parentCand = parentCandidates.find(t => modules.includes(t));
      let siblings = modules.filter(t => t !== parentCand);
      if (onlyModule != null) {
        // Picking a sibling still wraps it in its parent; picking the
        // parent itself draws no siblings.
        siblings = onlyModule === parentCand
          ? [] : siblings.filter(t => t === onlyModule);
      }
      let parentBlock: DiagramBlock | null = null;
      if (parentCand != null) {
        const cur = block.parentId != null ? byId().get(block.parentId) : undefined;
        if (cur && cur.moduleId === parentCand) {
          parentBlock = cur;
        } else {
          const exP = byId().get(parentCand);
          if (exP && !isAncestor(blocks, block.moduleId, parentCand)) {
            parentBlock = exP;
            rehomeInto(block, exP);
          } else if (!exP) {
            // Wrap: the new parent takes the extending block's place in
            // the tree and is positioned so the block sits inside it.
            const nb = await buildBlock(parentCand, 0, 0, cache);
            const br = computeRects(blocks).get(block.moduleId);
            nb.x = (br?.x ?? block.x) - CHILD_INSET_X;
            nb.y = (br?.y ?? block.y) - CHILD_INSET_Y;
            nb.parentId = block.parentId;
            blocks.push(nb);
            fresh.push(parentCand);
            blocks = blocks.map(b =>
              (b.moduleId === block.moduleId ? { ...b, parentId: parentCand } : b));
            parentBlock = nb;
            changed++;
          }
        }
      }
      for (const t of siblings) {
        const ex = byId().get(t);
        if (parentBlock) {
          if (ex) {
            if (ex.parentId === parentBlock.moduleId) continue;
            if (isAncestor(blocks, t, parentBlock.moduleId)) continue;
            rehomeInto(ex, parentBlock);
          } else {
            await placeNewInside(parentBlock, t);
          }
        } else if (!ex) {
          const nb = await buildBlock(t, 0, 0, cache);
          const br = computeRects(blocks).get(block.moduleId);
          nb.x = (br?.x ?? block.x) + (br?.w ?? 0) + 96;
          nb.y = br?.y ?? block.y;
          nb.parentId = block.parentId;
          blocks.push(nb);
          changed++;
          fresh.push(t);
        }
      }
    }
    // Thread A (a): the shown-set gains exactly the clicked IO's
    // pairs to the modules this extension drew (or that were already
    // drawn — extending through another IO adds its wire too).
    const drawnIds = new Set(blocks.map(b => b.moduleId));
    const effective = new Set<number>(drawModules);
    if (side === 'outer') {
      const pc = parentCandidates.find(t => modules.includes(t));
      if (pc != null) effective.add(pc);
    }
    const nextShown = new Set(
      stateRef.current.shownConns ?? legacyShown ?? []);
    let pairsAdded = 0;
    const targetKeys = new Set<string>();
    for (const [t, pairs] of pairMap) {
      if (!effective.has(t) || !drawnIds.has(t)) continue;
      for (const [a, b2] of pairs) {
        const key = connPairKey(a, b2);
        targetKeys.add(key);
        if (!nextShown.has(key)) {
          nextShown.add(key);
          pairsAdded++;
        }
      }
    }
    // Round 15: a hidden wire whose connection this extension
    // (re)draws comes back — deleting a wire and later extending
    // through its IO again must redraw it. (Before, the pair was
    // already in the shown-set, so the extension reported
    // "already drawn" and the hidden flag kept the wire away
    // for good; the panel Unhide was the only way back.)
    const curHidden = stateRef.current.hiddenWires;
    let nextHidden = curHidden;
    if (curHidden.length > 0 && targetKeys.size > 0) {
      const curWires = computeWires(stateRef.current.blocks, cache,
        stateRef.current.shownConns ? new Set(stateRef.current.shownConns) : null);
      const unhideIds = new Set(curWires
        .filter(w => curHidden.includes(w.id)
          && targetKeys.has(connPairKey(w.fromGid, w.toGid)))
        .map(w => w.id));
      if (unhideIds.size > 0) {
        nextHidden = curHidden.filter(id => !unhideIds.has(id));
      }
    }
    if (changed === 0 && pairsAdded === 0 && nextHidden === curHidden) {
      onMessage(`All modules connected to ${pinDisplayName(pin)} are already drawn`);
      return;
    }
    // Rule 2 (Q3): placement growth — containers grown by what
    // was just placed or rehomed inside them, cascading up the
    // ancestor chain — pushes everything beyond each grown edge's
    // line at that scope, before arrangement runs on the settled
    // geometry.
    blocks = applyGrowthPush(startBlocks, blocks);
    const placedBlocks = blocks;
    // Arrange each freshly drawn block's IOs (round 3, ruled (b)):
    // barycenter seed + local-search polish against the routed wires.
    if (fresh.length > 0) {
      const gids = new Set<number>();
      for (const b of blocks) for (const p of b.pins) {
        for (const m of p.members) gids.add(m.gid);
      }
      for (const gid of gids) {
        if (!cache.has(gid)) await getConnections(gid, cache);
      }
      const nets = new Set<number>();
      for (const gid of gids) {
        const c = cache.get(gid);
        if (!c) continue;
        for (const cc of [...c.drivers, ...c.loads]) {
          if (cc.signalGlobalId > 0 && !gids.has(cc.signalGlobalId)) nets.add(cc.signalGlobalId);
        }
      }
      for (const gid of nets) {
        if (!cache.has(gid)) await getConnections(gid, cache);
      }
      for (const id of fresh) blocks = arrangeBlockPins(blocks, id, cache, nextShown);
    }
    // Round-11 issue 6: IO arrangement can change a fresh block's
    // size after it was placed, so re-place the deferred children
    // at their final size; the growth that leaves is settled by
    // the Rule-2 push below — creating a sub-block must leave
    // nothing overlapping.
    if (deferred.length > 0 || fresh.length > 0) {
      for (const d of deferred) {
        const parent = blocks.find(b => b.moduleId === d.parentId);
        const nb = blocks.find(b => b.moduleId === d.moduleId);
        if (!parent || !nb) continue;
        const cs = contentSize(nb);
        const pos = placeInside(blocks, parent, cs.w, cs.h, d.moduleId);
        blocks = blocks.map(b => (b.moduleId === d.moduleId
          ? { ...b, x: pos.x, y: pos.y } : b));
      }
      // Rule 2 (Q3): arrangement-driven growth of the fresh
      // blocks (and of the containers enclosing them) pushes the
      // half-plane at each grown edge, exactly like placement
      // growth above. This supersedes the 11b2fda
      // resolveChildOverlaps ancestor-chain re-check, which
      // shoved only the siblings a growth actually overlapped,
      // and only downward.
      blocks = applyGrowthPush(placedBlocks, blocks);
      const rootOf = (id: number): number => {
        let cur: number | null = id;
        const seen = new Set<number>();
        while (cur != null && !seen.has(cur)) {
          seen.add(cur);
          const b = blocks.find(x => x.moduleId === cur);
          if (!b || b.parentId == null) return cur;
          cur = b.parentId;
        }
        return id;
      };
      const roots = new Set<number>([rootOf(block.moduleId)]);
      for (const f of fresh) roots.add(rootOf(f));
      // Retained ONLY for fresh top-level placement: a block just
      // drawn at the canvas level (an outer sibling at a fixed
      // offset, a wrap parent taking the extending block's place)
      // can land on an existing neighbour — placement, not growth,
      // so the Rule-2 push does not claim it; the covered
      // neighbours shift aside as before. After the pushes above
      // this is a no-op whenever the overlap came from growth.
      for (const r of roots) blocks = shiftNeighboursAside(blocks, r);
    }
    const extendRoutes = adaptRoutes(extendSnap, blocks);
    // Rule 3 (Q6-Q8): wires this extension CREATED get their
    // creation stub routes. Pre-existing wires keep whatever the
    // route adaptation gave them — re-routes never gain a stub
    // (Q7).
    const baseRoutes = extendRoutes ?? stateRef.current.wireRoutes ?? {};
    const stubRoutes = createdWireRoutes(
      startBlocks, startShown, blocks, nextShown, cache, baseRoutes);
    const hasStubs = Object.keys(stubRoutes).length > 0;
    commitState({
      blocks, shownConns: [...nextShown],
      ...((extendRoutes || hasStubs)
        ? { wireRoutes: { ...baseRoutes, ...stubRoutes } } : {}),
      ...(nextHidden !== stateRef.current.hiddenWires
        ? { hiddenWires: nextHidden } : {}),
    });
  }, [commitState, onMessage]);

  // Round 24 (ruled (a)): draw an undrawn sub-block from the
  // sub-block panel — the block only, no wires (shownConns is
  // untouched). Placement mirrors doExtend's inside path.
  const drawSubBlock = useCallback(async (parentId: number, childId: number) => {
    const cache = connCacheRef.current;
    const st = stateRef.current;
    const parent = st.blocks.find(b => b.moduleId === parentId);
    if (!parent) return;
    if (st.blocks.some(b => b.moduleId === childId)) return;
    // Round 21: blocks the placement moves carry their routes.
    const snap: AdaptSnap = new Map();
    {
      const bs = st.blocks;
      const rs = computeRects(bs);
      const byId = new Map(bs.map(b => [b.moduleId, b]));
      const shown0 = st.shownConns ? new Set(st.shownConns) : null;
      for (const w of computeWires(bs, cache, shown0)) {
        const pts = st.wireRoutes?.[w.id];
        if (!pts || !pts.length) continue;
        const ep = wireEndpointsFor(w, byId, rs);
        if (ep) snap.set(w.id, {
          w, pts: pts.map(q => ({ ...q })), aPt: ep.a, bPt: ep.b,
        });
      }
    }
    let blocks = [...st.blocks];
    const nb = await buildBlock(childId, 0, 0, cache);
    const cs = contentSize(nb);
    const pos = placeInside(blocks, parent, cs.w, cs.h);
    nb.x = pos.x;
    nb.y = pos.y;
    nb.parentId = parentId;
    blocks.push(nb);
    const cs2 = contentSize(nb);
    const pos2 = placeInside(blocks, parent, cs2.w, cs2.h, childId);
    blocks = blocks.map(b => (b.moduleId === childId
      ? { ...b, x: pos2.x, y: pos2.y } : b));
    // Rule 2 (Q3): the placed child can grow the parent, and the
    // parent its own parent in cascade; every grown edge pushes
    // the half-plane at its scope. This supersedes the old
    // resolveChildOverlaps ancestor re-check and the
    // shiftNeighboursAside on the top-level root.
    blocks = applyGrowthPush(st.blocks, blocks);
    const routes = adaptRoutes(snap, blocks);
    // Rule 3: drawing the missing endpoint of a pre-shown pair
    // creates that wire here too — it gets its creation stub.
    const baseRoutes = routes ?? st.wireRoutes ?? {};
    const stubRoutes = createdWireRoutes(
      st.blocks, st.shownConns ? new Set(st.shownConns) : null,
      blocks, st.shownConns ? new Set(st.shownConns) : null,
      cache, baseRoutes);
    const hasStubs = Object.keys(stubRoutes).length > 0;
    commitState({
      blocks,
      ...((routes || hasStubs)
        ? { wireRoutes: { ...baseRoutes, ...stubRoutes } } : {}),
    });
  }, [commitState]);

  // ---------- pointer interactions ----------

  const arrangeSelected = useCallback(() => {
    if (selBlock == null) return;
    commit(arrangeBlockPins(stateRef.current.blocks, selBlock,
      connCacheRef.current,
      stateRef.current.shownConns
        ? new Set(stateRef.current.shownConns) : null));
  }, [selBlock, commit]);

  const stopDwellTimer = useCallback(() => {
    if (dwellTimerRef.current != null) {
      window.clearInterval(dwellTimerRef.current);
      dwellTimerRef.current = null;
    }
  }, []);

  const onPointerDown = (e: React.PointerEvent) => {
    if (e.button === 0 && pendingUndoRef.current == null) {
      pendingUndoRef.current = stateRef.current;
    }
    if (e.target === svgRef.current) {
      dragRef.current = { kind: 'pan', sx: e.clientX, sy: e.clientY, tx: view.tx, ty: view.ty };
      (e.target as Element).setPointerCapture(e.pointerId);
      setSelWire(null);
      setSelBlock(null);
      setSelPin(null);
      setRouteSel(null);
    }
  };

  const startPinDrag = (
    e: React.PointerEvent, block: DiagramBlock, pin: DiagramPin, dir: PortDirection,
  ) => {
    e.stopPropagation();
    if (e.button !== 0) return;
    const rect = rects.get(block.moduleId);
    if (!rect) return;
    const startAnchors = new Map<PortDirection, { x: number; y: number }>();
    const startSpots = new Map<PortDirection, PinSpot>();
    for (const d of pinDirections(pin)) {
      startAnchors.set(d, spotAnchor(rect, pinSpot(pin, d)));
      startSpots.set(d, pinSpot(pin, d));
    }
    const startAdapt = snapshotAdapt(w =>
      (w.fromBlock === block.moduleId && w.fromPin === pin.id)
      || (w.toBlock === block.moduleId && w.toPin === pin.id));
    dragRef.current = {
      kind: 'pin', moduleId: block.moduleId, pinId: pin.id, grabbedDir: dir,
      sx: e.clientX, sy: e.clientY, startPt: toCanvas(e.clientX, e.clientY),
      startRect: rect, startAnchors, startSpots, startAdapt,
      committed: false, moved: false,
      dwellTarget: null, dwellSince: 0,
    };
    (e.target as Element).setPointerCapture(e.pointerId);
    stopDwellTimer();
    dwellTimerRef.current = window.setInterval(() => {
      // Imperative arc update only — a state re-render every 50 ms
      // can saturate the main thread on large diagrams and starve
      // the pointer events the dwell itself depends on.
      const drag = dragRef.current;
      const el = dwellArcRef.current;
      if (!drag || drag.kind !== 'pin' || !drag.dwellTarget || !el) return;
      const c = 2 * Math.PI * 10;
      const pr = Math.min(1, (performance.now() - drag.dwellSince) / DWELL_MS);
      el.setAttribute('stroke-dasharray', `${pr * c} ${c}`);
      el.setAttribute('stroke', pr >= 1 ? '#f0a35e' : '#58a6ff');
    }, 50);
  };

  const onPointerMove = (e: React.PointerEvent) => {
    const drag = dragRef.current;
    if (!drag) return;
    const pt = toCanvas(e.clientX, e.clientY);
    if (drag.kind === 'pan') {
      setView(v => ({ ...v, tx: drag.tx + (e.clientX - drag.sx), ty: drag.ty + (e.clientY - drag.sy) }));
    } else if (drag.kind === 'block') {
      const block = blocksById.get(drag.moduleId);
      if (!block) return;
      const startSelf = drag.startPos.get(drag.moduleId);
      if (!startSelf) return;
      let ddx = pt.x - drag.dx - startSelf.x;
      let ddy = pt.y - drag.dy - startSelf.y;
      // Rule 1 (Q1, 2026-12-21): a move never overlaps — the block
      // stops at contact with a sibling and slides along it, live,
      // so the position it is released at is already valid. This
      // replaces the old drag-freely behaviour (a block could be
      // dropped on top of a sibling and stayed there).
      const clamped = clampBlockMove(
        drag.startBlocks, drag.moduleId, ddx, ddy);
      ddx = clamped.dx;
      ddy = clamped.dy;
      if (drag.parentRect) {
        // Q2: a child stays inside its parent on the top/left —
        // the parent's header and label inset bound the interior
        // the geometry model gives children. Toward the
        // bottom/right there is no clamp: the parent GROWS to
        // keep the child in (computeRects encloses children),
        // and the growth pushes the parent's scope (Rule 2,
        // applied below). No drag-out reparenting.
        const pr = drag.parentRect;
        ddx = Math.max(ddx, pr.x + 6 - startSelf.x);
        ddy = Math.max(ddy, pr.y + HEADER_H + 4 - startSelf.y);
      }
      if (Math.abs(ddx) + Math.abs(ddy) > 0.5) drag.moved = true;
      if (ddx || ddy) {
        const pos = drag.startPos;
        let movedBlocks = drag.startBlocks.map(b => {
          const s = pos.get(b.moduleId);
          return s ? { ...b, x: s.x + ddx, y: s.y + ddy } : b;
        });
        // Rule 2: growth this drag causes (a container grown by
        // the child pressed out of it, cascading up the ancestor
        // chain) pushes everything beyond each grown edge's line.
        movedBlocks = applyGrowthPush(drag.startBlocks, movedBlocks);
        let wireRoutes = adaptRoutes(drag.startAdapt, movedBlocks);
        if (drag.startInternal.size) {
          // Round 21 (ruling a): internal wires follow the block —
          // exact translation by the drag delta, no anchor math.
          wireRoutes = wireRoutes
            ?? { ...(stateRef.current.wireRoutes ?? {}) };
          for (const [id, pts] of drag.startInternal) {
            wireRoutes[id] = pts.map(p => ({ x: p.x + ddx, y: p.y + ddy }));
          }
        }
        if (wireRoutes) {
          commitState({ blocks: movedBlocks, wireRoutes });
        } else {
          commit(movedBlocks);
        }
      }
    } else if (drag.kind === 'label') {
      updateBlock(drag.moduleId, b => ({
        ...b, labelDx: pt.x - drag.dx, labelDy: pt.y - drag.dy,
      }));
    } else if (drag.kind === 'pin') {
      const block = blocksById.get(drag.moduleId);
      if (!block) return;
      const rect = rects.get(block.moduleId);
      if (!rect) return;
      const pin = block.pins.find(p => p.id === drag.pinId);
      if (!pin) return;
      // Round-11 issue 3: a pin drag commits nothing until the
      // pointer has travelled 5 screen px — a plain click selects
      // the pin without nudging it, and the merge dwell cannot arm.
      if (!drag.committed) {
        if (Math.hypot(e.clientX - drag.sx, e.clientY - drag.sy) < 5) return;
        drag.committed = true;
      }
      drag.moved = true;
      // Round 23, Thread A (ruled (a)): the pin's knobs are a
      // rigid chain on the perimeter arc. The grabbed knob follows
      // the pointer exactly (round 11: its own projection is the
      // same nearestPinSpot of its translated anchor); every
      // companion keeps its arc distance from the grabbed knob, so
      // the spacing is invariant across edges and segment-end
      // clamps. This supersedes the round-11 per-knob plane
      // projection and the round-22 collision fallback: under the
      // chain there is nothing to collide with — gaps never
      // change during a drag.
      const dx = pt.x - drag.startPt.x;
      const dy = pt.y - drag.startPt.y;
      const newSpots: DiagramPin['spots'] = {};
      {
        const g0 = drag.startSpots.get(drag.grabbedDir);
        const a0g = drag.startAnchors.get(drag.grabbedDir);
        if (g0 && a0g) {
          const total = arcTotal(drag.startRect);
          const gSpot = nearestPinSpot(drag.startRect, a0g.x + dx, a0g.y + dy);
          let delta = spotToArc(drag.startRect, gSpot)
            - spotToArc(drag.startRect, g0);
          delta = ((delta % total) + total) % total;
          if (delta > total / 2) delta -= total;
          for (const d of pinDirections(pin)) {
            const s0 = drag.startSpots.get(d);
            if (!s0) continue;
            newSpots[d] = arcToSpot(drag.startRect,
              spotToArc(drag.startRect, s0) + delta);
          }
        }
      }
      const newPin = { ...pin, spots: newSpots };
      const newBlocks = stateRef.current.blocks.map(bb =>
        bb.moduleId === block.moduleId
          ? { ...bb, pins: bb.pins.map(p => (p.id === drag.pinId ? newPin : p)) }
          : bb);
      const pinRoutes = adaptRoutes(drag.startAdapt, newBlocks);
      if (pinRoutes) commitState({ blocks: newBlocks, wireRoutes: pinRoutes });
      else commit(newBlocks);
      // Dwell tracking: a merge arms only after the dragged pin has
      // been held over the same target pin for DWELL_MS (Issue-1).
      const grabbedAnchor = spotAnchor(rect, newSpots[drag.grabbedDir] ?? pinLabelSpot(newPin));
      let candidate: string | null = null;
      let bestD = MERGE_RADIUS;
      for (const other of block.pins) {
        if (other.id === drag.pinId) continue;
        for (const d of pinDirections(other)) {
          const a = spotAnchor(rect, pinSpot(other, d));
          const dd = Math.hypot(a.x - grabbedAnchor.x, a.y - grabbedAnchor.y);
          if (dd < bestD) { bestD = dd; candidate = other.id; }
        }
      }
      if (candidate !== drag.dwellTarget) {
        drag.dwellTarget = candidate;
        drag.dwellSince = performance.now();
      } else if (candidate == null) {
        drag.dwellSince = performance.now();
      }
    } else if (drag.kind === 'routePoint') {
      // Round 18, ruled (a): a knob drag moves the wire's
      // segments, not just the knob. The dragged knob takes the
      // full delta; the motion then propagates outward knob by
      // knob — each neighbour takes only the component of the
      // incoming motion perpendicular to the segment joining
      // them (that segment slides), while the along-axis
      // component extends or shrinks the segment. Every segment
      // between stored knobs stays axis-aligned, so no joiner
      // corner is ever created mid-route. A segment that is
      // diagonal in the stored points (a legacy route) or
      // zero-length transfers nothing. An end knob's pin leg
      // keeps its single derived re-attachment corner, which
      // follows the knob. Like the segment drag, nothing commits
      // until the pointer has moved 5 screen px.
      if (!drag.committed) {
        if (Math.hypot(pt.x - drag.sx, pt.y - drag.sy) * view.k < 5) return;
        drag.committed = true;
      }
      // Round 19, ruled (a): the field passes the AND
      // allow-check — a component every segment allows;
      // dropped components restrict the drag's direction.
      const start = drag.startPts;
      const wObj = wires.find(w => w.id === drag.wireId);
      const ep = wObj ? wireEndpoints(wObj) : null;
      // Round 25: magnetic snap — within 10 screen px of
      // another stored point of the same wire, the drag delta
      // snaps exactly onto it, so two knobs can be stacked
      // precisely by hand. The AND check below still decides:
      // a snap the wire cannot take simply does not happen.
      // A point the knob starts coincident with is not a
      // target, so leaving a stack stays free.
      let d0 = { x: pt.x - drag.sx, y: pt.y - drag.sy };
      {
        const me = start[drag.index];
        const cand = { x: me.x + d0.x, y: me.y + d0.y };
        let best = 10 / view.k;
        start.forEach((q, j) => {
          if (j === drag.index) return;
          if (q.x === me.x && q.y === me.y) return;
          const dd = Math.hypot(q.x - cand.x, q.y - cand.y);
          if (dd <= best) {
            best = dd;
            d0 = { x: q.x - me.x, y: q.y - me.y };
          }
        });
      }
      const { d, disp } = routeRestrictedField(
        start, [drag.index], d0,
        ep ? { a: ep.a, b: ep.b } : null);
      if (d.x === 0 && d.y === 0) return;
      const next = start.map((p, i) => ({ x: p.x + disp[i].x, y: p.y + disp[i].y }));
      setWireRoute(drag.wireId, next);
    } else if (drag.kind === 'routeSeg') {
      // A press that barely moves is a selection click, not a
      // routing gesture: commit nothing until the pointer has
      // travelled 5 screen px, so a jitter click cannot freeze the
      // wire's auto route into stored waypoints.
      if (!drag.committed) {
        if (Math.hypot(pt.x - drag.sx, pt.y - drag.sy) * view.k < 5) return;
        drag.committed = true;
      }
      if (drag.startPts.length === 0) return;
      const dx = pt.x - drag.sx, dy = pt.y - drag.sy;
      // Gated at drag start (round 15): the grabbed segment's
      // ends are both stored waypoints (base points leg-1 and
      // leg). Round 19, ruled (a): the slide is a joint motion
      // of those two knobs and passes the same AND allow-check
      // — it propagates outward instead of deforming the next
      // segment, and if the check drops its only component the
      // segment does not move at all.
      const seedDisp = drag.horizontal ? { x: 0, y: dy } : { x: dx, y: 0 };
      const wObj = wires.find(w => w.id === drag.wireId);
      const ep = wObj ? wireEndpoints(wObj) : null;
      const { d, disp } = routeRestrictedField(
        drag.startPts, [drag.leg - 1, drag.leg], seedDisp,
        ep ? { a: ep.a, b: ep.b } : null);
      if (d.x === 0 && d.y === 0) return;
      const next = drag.startPts.map((p, i) => ({ x: p.x + disp[i].x, y: p.y + disp[i].y }));
      setWireRoute(drag.wireId, next);
    } else if (drag.kind === 'resize') {
      const block = blocksById.get(drag.moduleId);
      if (!block) return;
      const dx = pt.x - drag.sx;
      const dy = pt.y - drag.sy;
      const o = drag.origRect;
      let nx = drag.origX, ny = drag.origY, nw = o.w, nh = o.h;
      const cb = drag.childBox;
      const minW0 = 150;
      const minH0 = contentSize(block).h;
      if (drag.handle.includes('e')) nw = o.w + dx;
      if (drag.handle.includes('s')) nh = o.h + dy;
      if (drag.handle.includes('w')) { nw = o.w - dx; nx = drag.origX + dx; }
      if (drag.handle.includes('n')) { nh = o.h - dy; ny = drag.origY + dy; }
      // Floors: pin content, and children stay enclosed.
      if (drag.handle.includes('w')) {
        const maxNx = cb ? cb.minX - 12 : drag.origX + o.w - minW0;
        nx = Math.min(nx, Math.min(maxNx, drag.origX + o.w - minW0));
        if (drag.parentRect) nx = Math.max(nx, drag.parentRect.x + 4);
        nw = drag.origX + o.w - nx;
      }
      if (drag.handle.includes('e')) {
        const minW = cb ? cb.maxX + 16 - nx : minW0;
        nw = Math.max(nw, Math.max(minW0, minW));
      }
      if (drag.handle.includes('n')) {
        const maxNy = cb ? cb.minY - HEADER_H - 4 : drag.origY + o.h - minH0;
        ny = Math.min(ny, Math.min(maxNy, drag.origY + o.h - minH0));
        if (drag.parentRect) ny = Math.max(ny, drag.parentRect.y + 2);
        nh = drag.origY + o.h - ny;
      }
      if (drag.handle.includes('s')) {
        const minH = cb ? cb.maxY + 16 - ny : minH0;
        nh = Math.max(nh, Math.max(minH0, minH));
      }
      // Pin floors (round-10): the moving edge may not cross a pin
      // on the parallel edges — it stops a margin short of the
      // nearest pin position.
      const pa = drag.pinAbs;
      if (drag.handle.includes('w') && pa.minTBX != null) {
        nx = Math.min(nx, pa.minTBX - PIN_EDGE_MARGIN);
        nw = drag.origX + o.w - nx;
      }
      if (drag.handle.includes('e') && pa.maxTBX != null) {
        nw = Math.max(nw, pa.maxTBX + PIN_EDGE_MARGIN - nx);
      }
      if (drag.handle.includes('n') && pa.minLRY != null) {
        ny = Math.min(ny, pa.minLRY - PIN_EDGE_MARGIN);
        nh = drag.origY + o.h - ny;
      }
      if (drag.handle.includes('s') && pa.maxLRY != null) {
        nh = Math.max(nh, pa.maxLRY + PIN_EDGE_MARGIN - ny);
      }
      // Anchoring (round-10): when the west/north edge moves, the
      // parallel edges' pins shift their offsets by the same delta,
      // so their position relative to the opposite (stationary)
      // edge — their absolute position — does not change.
      const shiftX = nx - drag.origX;
      const shiftY = ny - drag.origY;
      const buildResized = (b: DiagramBlock): DiagramBlock => {
        let pins = b.pins;
        if (shiftX || shiftY) {
          pins = b.pins.map(pin => {
            const spots = { ...pin.spots };
            for (const d of pinDirections(pin)) {
              const orig = drag.origSpots.get(`${pin.id}:${d}`);
              if (!orig) continue;
              const sp = { ...orig };
              if (shiftX && (sp.edge === 'top' || sp.edge === 'bottom')) {
                sp.pos = orig.pos - shiftX;
              }
              if (shiftY && (sp.edge === 'left' || sp.edge === 'right')) {
                sp.pos = orig.pos - shiftY;
              }
              spots[d] = sp;
            }
            return { ...pin, spots };
          });
        }
        // Round 23, Thread A: companion spacing is invariant
        // under resizes too — re-seat each multi-knob pin's
        // companions on the new rect at their drag-start arc
        // gaps. The chain's first knob keeps the spot the
        // anchoring above gave it; the seam (the largest gap)
        // absorbs the perimeter change.
        {
          const newRect = { x: nx, y: ny, w: nw, h: nh };
          pins = pins.map(pin => {
            const dirs = pinDirections(pin);
            if (dirs.length < 2) return pin;
            const startSpots: DiagramPin['spots'] = {};
            for (const d of dirs) {
              const s0 = drag.origSpots.get(`${pin.id}:${d}`);
              if (s0) startSpots[d] = s0;
            }
            if (Object.keys(startSpots).length !== dirs.length) return pin;
            const chain = pinLinearChain(drag.origRect,
              { ...pin, spots: startSpots });
            if (!chain) return pin;
            const spots = { ...pin.spots };
            let acc = spotToArc(newRect, pinSpot(pin, chain.dirs[0]));
            for (let i = 1; i < chain.dirs.length; i++) {
              acc += chain.gaps[i - 1];
              spots[chain.dirs[i]] = arcToSpot(newRect, acc);
            }
            return { ...pin, spots };
          });
        }
        return { ...b, x: nx, y: ny, w: nw, h: nh, pins };
      };
      const resizedBlocks = drag.startBlocks.map(b =>
        b.moduleId === drag.moduleId ? buildResized(b) : b);
      // Rule 2 (Q3): an outward edge movement pushes everything
      // beyond that edge's line in the block's scope by the delta
      // (and cascades through ancestors the growth reaches). A
      // shrink pushes nothing. Recomputed from the drag-start
      // state on every move, like the resize itself.
      const newBlocks = applyGrowthPush(drag.startBlocks, resizedBlocks);
      const rsRoutes = adaptRoutes(drag.startAdapt, newBlocks);
      if (rsRoutes) commitState({ blocks: newBlocks, wireRoutes: rsRoutes });
      else commit(newBlocks);
    }
  };

  const mergePins = useCallback((moduleId: number, draggedId: string, targetId: string) => {
    const block = stateRef.current.blocks.find(b => b.moduleId === moduleId);
    if (!block) return;
    const dragged = block.pins.find(p => p.id === draggedId);
    const target = block.pins.find(p => p.id === targetId);
    if (!dragged || !target) return;
    const members = [...target.members, ...dragged.members];
    let pfx = members[0].name;
    for (const m of members.slice(1)) {
      let n = 0;
      while (n < pfx.length && n < m.name.length && pfx[n] === m.name[n]) n++;
      pfx = pfx.slice(0, n);
    }
    // Spots: the target keeps its own; directions only the dragged pin
    // had join at the dragged pin's spots.
    const spots: DiagramPin['spots'] = { ...dragged.spots, ...target.spots };
    const merged: DiagramPin = {
      ...target, members, spots,
      autoName: busLabel(pfx),
      customName: target.customName ?? dragged.customName,
    };
    updateBlock(moduleId, b => ({
      ...b,
      pins: b.pins.filter(p => p.id !== draggedId).map(p => (p.id === targetId ? merged : p)),
    }));
    onMessage(`Merged into ${pinDisplayName(merged)}`);
  }, [updateBlock, onMessage]);

  const onPointerUp = () => {
    const drag = dragRef.current;
    dragRef.current = null;
    // A gesture that committed nothing (pan, plain selection) leaves
    // its snapshot equal to the current state; drop it unconsumed
    // only when the next commit is not part of this gesture — the
    // commit in this same handler already consumed it above.
    if (!drag) pendingUndoRef.current = null;
    stopDwellTimer();
    // The dwell ring renders from dragRef; with the interval stopped
    // nothing would repaint, leaving the ring frozen on screen after
    // a cancelled dwell. Force one repaint with the drag cleared.
    setDwellTick(t => t + 1);
    if (!drag) return;
    if (drag.kind === 'block' && !drag.moved) {
      setSelBlock(drag.moduleId);
      setSelPin(null);
      setSelWire(null);
    }
    if (drag.kind === 'pin') {
      if (drag.moved) suppressPinClickRef.current = performance.now();
      if (drag.dwellTarget && performance.now() - drag.dwellSince >= DWELL_MS) {
        mergePins(drag.moduleId, drag.pinId, drag.dwellTarget);
      }
    }
    dragSnapRef.current = null;
  };

  const onWheel = (e: React.WheelEvent) => {
    const rect = svgRef.current!.getBoundingClientRect();
    const mx = e.clientX - rect.left, my = e.clientY - rect.top;
    setView(v => {
      const k = Math.min(3, Math.max(0.15, v.k * (e.deltaY < 0 ? 1.1 : 1 / 1.1)));
      return { k, tx: mx - (mx - v.tx) * (k / v.k), ty: my - (my - v.ty) * (k / v.k) };
    });
  };

  // ---------- delete / hide / restore (Grill 8, Issue-5) ----------

  const deleteBlockById = useCallback((moduleId: number) => {
    const parent = blocksById.get(moduleId)?.parentId ?? null;
    // Deleting a container promotes its children one level out.
    // Its wires vanish with it: wires only draw between drawn
    // blocks.
    commit(stateRef.current.blocks
      .filter(b => b.moduleId !== moduleId)
      .map(b => (b.parentId === moduleId ? { ...b, parentId: parent } : b)));
    if (selBlock === moduleId) {
      setSelBlock(null);
      setSelPin(null);
      setSelWire(null);
    }
  }, [selBlock, blocksById, commit]);

  const deleteSelectedBlock = useCallback(() => {
    if (selBlock == null) return;
    deleteBlockById(selBlock);
  }, [selBlock, deleteBlockById]);

  // Round 23, Thread B: hide/show a sub-block (whole subtree +
  // its wires; the parent keeps its size).
  const hideBlock = useCallback((moduleId: number) => {
    const hb = stateRef.current.hiddenBlocks ?? [];
    if (hb.includes(moduleId)) return;
    commitState({ hiddenBlocks: [...hb, moduleId] });
  }, [commitState]);
  const unhideBlock = useCallback((moduleId: number) => {
    const hb = stateRef.current.hiddenBlocks ?? [];
    if (!hb.includes(moduleId)) return;
    commitState({ hiddenBlocks: hb.filter(id => id !== moduleId) });
  }, [commitState]);

  // Round 23, Thread A: set one knob gap of a pin (PinEditor
  // spacing field). Knobs before the gap stay; the knobs after it
  // shift along the arc, keeping their own gaps; the seam absorbs
  // the change, clamped so every gap and the seam stay >= 4 px.
  const setPinGap = useCallback((moduleId: number, pinId: string,
      gapIdx: number, gap: number) => {
    const st = stateRef.current;
    const block = st.blocks.find(b => b.moduleId === moduleId);
    if (!block) return;
    const pin = block.pins.find(p => p.id === pinId);
    if (!pin) return;
    const rect = computeRects(st.blocks).get(moduleId);
    if (!rect) return;
    const chain = pinLinearChain(rect, pin);
    if (!chain || gapIdx < 0 || gapIdx >= chain.gaps.length) return;
    const total = arcTotal(rect);
    const others = chain.gaps.reduce((a, g, i) => a + (i === gapIdx ? 0 : g), 0);
    const g2 = Math.max(4, Math.min(gap, total - 4 - others));
    if (Math.abs(g2 - chain.gaps[gapIdx]) < 0.01) return;
    const spots = { ...pin.spots };
    let acc = spotToArc(rect, pinSpot(pin, chain.dirs[0]));
    for (let i = 1; i < chain.dirs.length; i++) {
      acc += (i - 1 === gapIdx) ? g2 : chain.gaps[i - 1];
      spots[chain.dirs[i]] = arcToSpot(rect, acc);
    }
    const newPin = { ...pin, spots };
    commitState({ blocks: st.blocks.map(b => (b.moduleId === moduleId
      ? { ...b, pins: b.pins.map(p => (p.id === pinId ? newPin : p)) }
      : b)) });
  }, [commitState]);

  const hidePin = useCallback((moduleId: number, pinId: string) => {
    updateBlock(moduleId, b => {
      const pin = b.pins.find(p => p.id === pinId);
      if (!pin) return b;
      return {
        ...b,
        pins: b.pins.filter(p => p.id !== pinId),
        hiddenPins: [...b.hiddenPins, pin],
      };
    });
    setSelPin(null);
  }, [updateBlock]);

  const unhidePin = useCallback((moduleId: number, pinId: string) => {
    updateBlock(moduleId, b => {
      const pin = b.hiddenPins.find(p => p.id === pinId);
      if (!pin) return b;
      return {
        ...b,
        hiddenPins: b.hiddenPins.filter(p => p.id !== pinId),
        pins: [...b.pins, pin],
      };
    });
  }, [updateBlock]);

  const hideWire = useCallback((wireId: string) => {
    if (!stateRef.current.hiddenWires.includes(wireId)) {
      commitState({ hiddenWires: [...stateRef.current.hiddenWires, wireId] });
    }
    setSelWire(null);
  }, [commitState]);

  const unhideWire = useCallback((wireId: string) => {
    commitState({
      hiddenWires: stateRef.current.hiddenWires.filter(id => id !== wireId),
    });
  }, [commitState]);

  // ---------- bus editing (Grill 5) ----------

  const applyPinEdit = useCallback((
    moduleId: number, pinId: string, keepGids: Set<number>, newName: string,
  ) => {
    const block = stateRef.current.blocks.find(b => b.moduleId === moduleId);
    if (!block) return;
    const pin = block.pins.find(p => p.id === pinId);
    if (!pin) return;
    const removed = pin.members.filter(m => !keepGids.has(m.gid));
    const kept = pin.members.filter(m => keepGids.has(m.gid));
    updateBlock(moduleId, b => {
      const pins = b.pins.map(p => {
        if (p.id !== pinId) return p;
        // Directions that lost all their members lose their spot too.
        const spots: DiagramPin['spots'] = {};
        for (const d of pinDirections({ ...p, members: kept })) {
          const s = p.spots[d];
          if (s) spots[d] = s;
        }
        return {
          ...p,
          members: kept,
          spots,
          customName: newName !== (p.customName ?? p.autoName) ? newName : p.customName,
        };
      }).filter(p => p.members.length > 0);
      let grownSize: { w?: number; h?: number } = {};
      if (removed.length > 0) {
        let auto = removed[0].name;
        if (removed.length > 1) {
          let pfx = removed[0].name;
          for (const m of removed.slice(1)) {
            let n = 0;
            while (n < pfx.length && n < m.name.length && pfx[n] === m.name[n]) n++;
            pfx = pfx.slice(0, n);
          }
          auto = busLabel(pfx);
        }
        // Round-11 issue 2, refined by round-12 issue 4: the
        // split-off IO goes on the SAME edge as the source pin,
        // after the source's remaining knobs — at the next
        // AVAILABLE position: each of its knobs keeps a full row
        // (PIN_ROW_H) of clearance from every knob already on that
        // edge, so it never lands on top of another IO. (The
        // round-11 rule placed it exactly one row after the
        // source's last knob, which is usually the NEXT pin's
        // first knob — the two knobs coincided, and the coincident
        // knob read as a stray companion with nothing in it.) If
        // the edge has no room, the IO appends after the last
        // knob on the edge and the block grows to fit it.
        const edge = pinLabelSpot(pin).edge;
        const srcAfter = pins.find(p => p.id === pinId);
        const occupied: number[] = [];
        for (const p of pins) {
          for (const d of pinDirections(p)) {
            const s = p.spots[d];
            if (s && s.edge === edge) occupied.push(s.pos);
          }
        }
        let anchorPos = pinLabelSpot(pin).pos;
        if (srcAfter) {
          for (const d of pinDirections(srcAfter)) {
            const s = srcAfter.spots[d];
            if (s && s.edge === edge) {
              anchorPos = Math.max(anchorPos, s.pos);
            }
          }
        }
        const newDirs = pinDirections({ ...pin, members: removed });
        const rect = rects.get(moduleId);
        const segLen = rect ? edgeSegLen(rect, edge) : 0;
        const fitsAt = (start: number) => {
          for (let j = 0; j < newDirs.length; j++) {
            const p = start + j * PIN_ROW_H;
            if (occupied.some(q => Math.abs(p - q) < PIN_ROW_H)) return false;
          }
          return true;
        };
        let start = -1;
        for (let s = anchorPos + PIN_ROW_H;
             s + (newDirs.length - 1) * PIN_ROW_H <= segLen; s += 1) {
          if (fitsAt(s)) { start = s; break; }
        }
        if (start < 0) {
          start = (occupied.length ? Math.max(...occupied) : anchorPos)
            + PIN_ROW_H;
          const end = start + (newDirs.length - 1) * PIN_ROW_H;
          if (rect && end > segLen) {
            grownSize = edge === 'left' || edge === 'right'
              ? { h: rect.h + (end - segLen) }
              : { w: rect.w + (end - segLen) };
          }
        }
        const spots: DiagramPin['spots'] = {};
        newDirs.forEach((d, i) => {
          spots[d] = { edge, pos: start + i * PIN_ROW_H };
        });
        pins.push({
          id: nextPinId(),
          members: removed,
          autoName: auto,
          spots,
        });
      }
      return { ...b, pins, ...grownSize };
    });
    setSelPin(null);
  }, [updateBlock, rects]);

  // The IO extend menu (round-6 picker). Round 12: opened by a
  // LEFT click on the knob (was right click) — a press that
  // actually drags still drags; the click that follows a moved
  // drag is suppressed by suppressPinClickRef.
  const openExtendMenu = async (
    b: DiagramBlock, pin: DiagramPin, dir: PortDirection,
    cx: number, cy: number,
  ) => {
    const cache = connCacheRef.current;
    const [inT, outT] = await Promise.all([
      extensionTargets(b, pin, dir, 'inner', cache),
      extensionTargets(b, pin, dir, 'outer', cache),
    ]);
    const inner = inT.modules;
    const outer = outT.modules;
    if (inner.length === 0 && outer.length === 0) {
      onMessage(`No module inside or outside connects to ${pinDisplayName(pin)}`);
      return;
    }
    // Nothing to choose (one side, one module): extend directly.
    // Otherwise the menu lists the modules (ruling a).
    if (inner.length + outer.length === 1) {
      const side = inner.length ? 'inner' : 'outer';
      void doExtend(b, pin, dir, side, (inner[0] ?? outer[0]));
      return;
    }
    const r = svgRef.current!.getBoundingClientRect();
    setExtendMenu({
      x: cx - r.left, y: cy - r.top,
      block: b, pin, dir, inner, outer,
    });
  };

  // ---------- rendering helpers ----------

  const wirePath = (
    a: { x: number; y: number }, aEdge: string,
    b: { x: number; y: number }, bEdge: string,
    fromStub = false, toStub = false,
  ): string => polylinePath(routedPoints(a, aEdge, b, bEdge,
    undefined, fromStub, toStub));

  // Round 14 (issue 2, ruling a): when a block drag moves only
  // ONE end of a routed wire, the turn points at the moved end
  // follow it — the maximal run of stored points sharing that
  // end's routing channel translates by the drag delta,
  // absorbing any fixed point the run sweeps past; the interior
  // and far end stay put, so the moved pin remains joined to its route.
  const wireEndpoints = (w: (typeof wires)[number]) =>
    wireEndpointsFor(w, blocksById, rects);

  // Round 17: route adaptation snapshots + application, shared by
  // the block, pin and resize drags. A snapshot records each
  // affected wire's stored points and end anchors at drag start;
  // each move recomputes the anchors from the in-flight blocks and
  // slides the knobs (slideRoutePoints). A route that was aligned
  // at drag start and is not aligned after the slide was stranded
  // by the move (too few turns for the new geometry) and returns
  // to auto-routing (ruling a).
  const snapshotAdapt = (pred: (w: DiagramWire) => boolean): AdaptSnap => {
    const m: AdaptSnap = new Map();
    for (const w of wires) {
      const pts = state.wireRoutes?.[w.id];
      if (!pts || !pts.length || !pred(w)) continue;
      const ep = wireEndpoints(w);
      if (ep) {
        m.set(w.id, {
          w, pts: pts.map(q => ({ ...q })), aPt: ep.a, bPt: ep.b,
        });
      }
    }
    return m;
  };
  const adaptRoutes = (
    snap: AdaptSnap, blocksNow: DiagramBlock[],
  ): Record<string, { x: number; y: number }[]> | null => {
    if (!snap.size) return null;
    const rectsNow = computeRects(blocksNow);
    const byIdNow = new Map(blocksNow.map(b => [b.moduleId, b]));
    const routes = { ...(stateRef.current.wireRoutes ?? {}) };
    let any = false;
    for (const [id, s] of snap) {
      const ep = wireEndpointsFor(s.w, byIdNow, rectsNow);
      if (!ep) continue;
      const next = slideRoutePoints(s.pts, s.aPt, s.bPt, ep.a, ep.b);
      if (routeSequenceAligned(s.aPt, s.pts, s.bPt)
        && !routeSequenceAligned(ep.a, next, ep.b)) {
        delete routes[id];
      } else {
        routes[id] = next;
      }
      any = true;
    }
    return any ? routes : null;
  };

  const blockDoubleClick = (e: React.MouseEvent, b: DiagramBlock) => {
    e.stopPropagation();
    setSelBlock(b.moduleId);
    setSelPin(null);
    setSelWire(null);
    setRouteSel(null);
    onBlockDoubleClick(b.moduleId);
  };
  const blockContextMenu = (e: React.MouseEvent, b: DiagramBlock) => {
    e.preventDefault();
    e.stopPropagation();
    setSelBlock(b.moduleId);
    setSelWire(null);
    const r = svgRef.current!.getBoundingClientRect();
    setStyleMenu({ kind: 'block', id: b.moduleId, x: e.clientX - r.left, y: e.clientY - r.top, scope: 'net' });
  };
  const startBlockDrag = (e: React.PointerEvent, b: DiagramBlock) => {
    e.stopPropagation();
    const pt = toCanvas(e.clientX, e.clientY);
    const sub = subtreeIds(state.blocks, b.moduleId);
    const startPos = new Map<number, { x: number; y: number }>();
    for (const bb of state.blocks) {
      if (sub.has(bb.moduleId)) startPos.set(bb.moduleId, { x: bb.x, y: bb.y });
    }
    const parentRect = b.parentId != null ? rects.get(b.parentId) ?? null : null;
    const startInternal = new Map<string, { x: number; y: number }[]>();
    for (const w of wires) {
      if (!sub.has(w.fromBlock) || !sub.has(w.toBlock)) continue;
      const pts = state.wireRoutes?.[w.id];
      if (pts && pts.length) startInternal.set(w.id, pts.map(q => ({ ...q })));
    }
    // Round 21 generalized (2026-12-21, Rule 2): a drag can also
    // move blocks OUTSIDE the dragged subtree — a child pressing
    // out of its container grows the container, whose growth push
    // translates the container's siblings. Every routed wire is
    // snapshotted so the pushed blocks' routes follow too.
    const startAdapt = snapshotAdapt(w => !startInternal.has(w.id));
    dragRef.current = {
      kind: 'block', moduleId: b.moduleId,
      dx: pt.x - b.x, dy: pt.y - b.y, moved: false,
      startPos, startBlocks: state.blocks, startAdapt, startInternal,
      parentRect, selfRect: rects.get(b.moduleId) ?? { x: b.x, y: b.y, w: 0, h: 0 },
    };
    (e.target as Element).setPointerCapture(e.pointerId);
  };

  const wireLabel = (w: (typeof wires)[number]): string => {
    const custom = state.wireNames[w.id];
    if (custom) return custom;
    const base = w.netName ?? '';
    return w.memberCount && w.memberCount > 1
      ? `${base} \u00d7${w.memberCount}` : base;
  };

  const wireListName = (w: (typeof wires)[number]): string => {
    const label = wireLabel(w);
    if (label) return label;
    const fb = blocksById.get(w.fromBlock);
    const tb = blocksById.get(w.toBlock);
    const fp = fb?.pins.find(p => p.id === w.fromPin);
    const tp = w.toPin ? tb?.pins.find(p => p.id === w.toPin) : null;
    return `${fp ? pinDisplayName(fp) : '?'} ↔ ${tp ? pinDisplayName(tp) : (w.netName ?? 'net')}`;
  };

  const selPinObj = selPin
    ? blocksById.get(selPin.moduleId)?.pins.find(p => p.id === selPin.pinId) ?? null
    : null;
  const editingBlockObj = editingBlock != null ? blocksById.get(editingBlock) ?? null : null;
  const editingRect = editingBlock != null ? rects.get(editingBlock) : undefined;
  const selBlockObj = selBlock != null ? blocksById.get(selBlock) ?? null : null;
  // Round 24: the sub-block panel lists ALL sub-blocks of the
  // selected module — the hierarchy's child instances, drawn or
  // not — merged with the drawn children (a drawn child is never
  // missing from its parent's list), in hierarchy order.
  const childTitle = (b: DiagramBlock): string =>
    b.customName ?? kdbManager.getModuleById(b.moduleId)?.name ?? `module ${b.moduleId}`;
  const selSubBlocks = useMemo(() => {
    if (selBlock == null) {
      return [] as Array<{ moduleId: number; title: string; drawn: DiagramBlock | null }>;
    }
    const drawnById = new Map(
      state.blocks.filter(b => (b.parentId ?? null) === selBlock)
        .map(b => [b.moduleId, b] as const));
    const out: Array<{ moduleId: number; title: string; drawn: DiagramBlock | null }> = [];
    const seen = new Set<number>();
    const kidIds = kdbManager.getModuleById(selBlock)?.childModuleIds ?? [];
    for (const id of kidIds) {
      if (seen.has(id)) continue;
      seen.add(id);
      const d = drawnById.get(id) ?? null;
      out.push({
        moduleId: id,
        title: d ? childTitle(d)
          : (kdbManager.getModuleById(id)?.name ?? `module ${id}`),
        drawn: d,
      });
    }
    for (const [id, d] of drawnById) {
      if (seen.has(id)) continue;
      seen.add(id);
      out.push({ moduleId: id, title: childTitle(d), drawn: d });
    }
    return out;
  }, [state.blocks, selBlock]);
  const selHiddenWires = selBlock != null
    ? wires.filter(w => hiddenWireSet.has(w.id)
        && (w.fromBlock === selBlock || w.toBlock === selBlock))
    : [];

  // Visible wire paths hop over crossings (round 3); hit paths stay
  // plain polylines.
  const hoppedByWireId = new Map<string, string>();
  const polyByWireId = new Map<string, Pt[]>();
  {
    const geoms = visibleWires.map(w => {
      const ep = wireEndpoints(w);
      const pts = ep ? routedPoints(ep.a, ep.aEdge, ep.b, ep.bEdge,
        wireRoutes[w.id], !!w.fromStub, !!w.toStub) : [];
      polyByWireId.set(w.id, pts);
      return pts;
    });
    const hopped = pathsWithCrossingHops(geoms);
    visibleWires.forEach((w, i) => hoppedByWireId.set(w.id, hopped[i]));
  }

  // Dwell-merge progress for the ring overlay.
  let dwellRing: { x: number; y: number; progress: number } | null = null;
  {
    const drag = dragRef.current;
    if (drag?.kind === 'pin' && drag.dwellTarget) {
      const block = blocksById.get(drag.moduleId);
      const rect = rects.get(drag.moduleId);
      const target = block?.pins.find(p => p.id === drag.dwellTarget);
      if (block && rect && target) {
        const progress = Math.min(1, (performance.now() - drag.dwellSince) / DWELL_MS);
        const anchor = spotAnchor(rect, pinLabelSpot(target));
        dwellRing = { x: anchor.x, y: anchor.y, progress };
      }
    }
  }

  const RESIZE_HANDLES: Array<{ id: string; cursor: string }> = [
    { id: 'nw', cursor: 'nwse-resize' }, { id: 'n', cursor: 'ns-resize' },
    { id: 'ne', cursor: 'nesw-resize' }, { id: 'e', cursor: 'ew-resize' },
    { id: 'se', cursor: 'nwse-resize' }, { id: 's', cursor: 'ns-resize' },
    { id: 'sw', cursor: 'nesw-resize' }, { id: 'w', cursor: 'ew-resize' },
  ];
  const handlePos = (rect: Rect, id: string): { x: number; y: number } => {
    const cx = rect.x + rect.w / 2, cy = rect.y + rect.h / 2;
    switch (id) {
      case 'nw': return { x: rect.x, y: rect.y };
      case 'n': return { x: cx, y: rect.y };
      case 'ne': return { x: rect.x + rect.w, y: rect.y };
      case 'e': return { x: rect.x + rect.w, y: cy };
      case 'se': return { x: rect.x + rect.w, y: rect.y + rect.h };
      case 's': return { x: cx, y: rect.y + rect.h };
      case 'sw': return { x: rect.x, y: rect.y + rect.h };
      default: return { x: rect.x, y: cy };
    }
  };

  return (
    <div
      style={{ position: 'relative', width: '100%', height: '100%', background: '#14161a', overflow: 'hidden', userSelect: 'none', WebkitUserSelect: 'none' }}
      tabIndex={0}
      onPointerDownCapture={e => {
        // Snapshot BEFORE any child handler runs: the drag starters
        // (block rect, knob, resize/route handles) stopPropagation,
        // so a bubble-phase snapshot on the SVG never sees them.
        if (e.button === 0 && pendingUndoRef.current == null) {
          pendingUndoRef.current = stateRef.current;
        }
      }}
      onKeyDown={e => {
        if (e.key === 'Escape' && (styleMenu || extendMenu)) {
          setStyleMenu(null);
          setExtendMenu(null);
          return;
        }
        if ((e.ctrlKey || e.metaKey) && (e.key === 'z' || e.key === 'Z')
          && (e.target as HTMLElement).tagName !== 'INPUT') {
          e.preventDefault();
          revertLast();
          return;
        }
        if ((e.key === 'Delete' || e.key === 'Backspace')
          && (e.target as HTMLElement).tagName !== 'INPUT') {
          if (routeSel) {
            e.preventDefault();
            deleteRoutePoint(routeSel.wireId, routeSel.index);
          } else if (selWire) {
            e.preventDefault();
            hideWire(selWire);
          } else if (selPin) {
            e.preventDefault();
            hidePin(selPin.moduleId, selPin.pinId);
          } else if (selBlock != null) {
            e.preventDefault();
            deleteSelectedBlock();
          }
        }
      }}
    >
      {/* toolbar */}
      <div style={{
        position: 'absolute', top: 8, left: 8, zIndex: 5, display: 'flex', gap: 6, alignItems: 'center',
      }}>
        <button onClick={onReseed} title="Rebuild the diagram from the currently selected module">
          Diagram from selected module
        </button>
        <button onClick={arrangeSelected} disabled={selBlock == null}>Arrange IOs</button>
        <button onClick={deleteSelectedBlock} disabled={selBlock == null}>Delete block</button>
        <button
          onClick={revertLast} disabled={!canUndo}
          title="Revert the last diagram action (Ctrl+Z)"
        >↩ Revert</button>
        <div style={{ position: 'relative' }}>
          <button onClick={() => setExportOpen(o => !o)}>Export ▾</button>
          {exportOpen && (
            <div style={{
              position: 'absolute', top: '100%', left: 0, background: '#23262d', border: '1px solid #444',
              borderRadius: 4, padding: 4, display: 'flex', flexDirection: 'column', gap: 2, minWidth: 150,
            }}>
              <button onClick={() => { exportDiagramDrawio({ ...state, blocks: state.blocks.filter(b => !isBlockHidden(b.moduleId)) }, visibleWires); setExportOpen(false); }}>
                drawio XML
              </button>
              <button onClick={() => { exportDiagramSvg({ ...state, blocks: state.blocks.filter(b => !isBlockHidden(b.moduleId)) }, visibleWires); setExportOpen(false); }}>
                SVG
              </button>
            </div>
          )}
        </div>
        <span style={{ color: '#8a8f98', fontSize: 11 }}>
          Drag an IO to move it, hold it on another IO for 2s to merge · Right-click a knob
          to extend inside or outside · Double-click a block to open its instance source · Double-click a wire to add a turn point
        </span>
      </div>

      {/* Sub-block panel of the selected block (Round 23,
          Thread B; Round 24: ALL sub-blocks, drawn or not). */}
      {selBlockObj && selSubBlocks.length > 0 && (
        <div style={{
          position: 'absolute', top: 44, left: 280, zIndex: 5, width: 264, maxHeight: '60%',
          overflowY: 'auto', background: '#23262d', border: '1px solid #444', borderRadius: 6,
          padding: 8, color: '#e6e9ee', fontSize: 12, pointerEvents: 'none',
        }}>
          <div style={{
            position: 'absolute', top: 0, right: 0, width: 14, height: '100%',
            pointerEvents: 'auto',
          }} />
          <strong>Sub-blocks of {selBlockObj.customName
            ?? kdbManager.getModuleById(selBlockObj.moduleId)?.name ?? 'block'}</strong>
          {selSubBlocks.map(sb => {
            const rowStyle = {
              display: 'flex', justifyContent: 'space-between',
              marginTop: 5, gap: 6,
            } as const;
            if (!sb.drawn) {
              return (
                <div key={sb.moduleId} className="subblock-undrawn-item"
                  data-name={sb.title} style={rowStyle}>
                  <span>Block · {sb.title}</span>
                  <button style={{ pointerEvents: 'auto' }}
                    onClick={() => { void drawSubBlock(selBlockObj.moduleId, sb.moduleId); }}>Draw</button>
                </div>
              );
            }
            if (hiddenBlockSet.has(sb.moduleId)) {
              return (
                <div key={sb.moduleId} className="subblock-hidden-item"
                  data-name={sb.title} style={rowStyle}>
                  <span>Block · {sb.title}</span>
                  <button style={{ pointerEvents: 'auto' }}
                    onClick={() => unhideBlock(sb.moduleId)}>Unhide</button>
                </div>
              );
            }
            return (
              <div key={sb.moduleId} className="subblock-item"
                data-name={sb.title} style={rowStyle}>
                <span>Block · {sb.title}</span>
                <button style={{ pointerEvents: 'auto' }}
                  onClick={() => hideBlock(sb.moduleId)}>Hide</button>
              </div>
            );
          })}
        </div>
      )}

      {/* IO panel of the selected block (Issue-5, round-10):
          every IO with a draw/hide toggle, plus hidden wires. */}
      {selBlockObj && (
        <div style={{
          position: 'absolute', top: 44, left: 8, zIndex: 5, width: 264, maxHeight: '60%',
          overflowY: 'auto', background: '#23262d', border: '1px solid #444', borderRadius: 6,
          padding: 8, color: '#e6e9ee', fontSize: 12, pointerEvents: 'none',
        }}>
          {/* wheel-scroll strip: the panel body is click-through so
              it never blocks the canvas knobs it overlays */}
          <div style={{
            position: 'absolute', top: 0, right: 0, width: 14, height: '100%',
            pointerEvents: 'auto',
          }} />
          <strong>IOs of {selBlockObj.customName
            ?? kdbManager.getModuleById(selBlockObj.moduleId)?.name ?? 'block'}</strong>
          {selBlockObj.pins.map(p => (
            <div key={p.id} className="io-item" data-name={pinDisplayName(p)}
              style={{ display: 'flex', justifyContent: 'space-between', marginTop: 5, gap: 6 }}>
              <span>IO · {pinDisplayName(p)}{p.members.length > 1 ? ` ×${p.members.length}` : ''}</span>
              <button style={{ pointerEvents: 'auto' }}
                onClick={() => hidePin(selBlockObj.moduleId, p.id)}>Hide</button>
            </div>
          ))}
          {selBlockObj.hiddenPins.map(p => (
            <div key={p.id} className="hidden-item" data-name={pinDisplayName(p)}
              style={{ display: 'flex', justifyContent: 'space-between', marginTop: 5, gap: 6 }}>
              <span>IO · {pinDisplayName(p)}{p.members.length > 1 ? ` ×${p.members.length}` : ''}</span>
              <button style={{ pointerEvents: 'auto' }}
                onClick={() => unhidePin(selBlockObj.moduleId, p.id)}>Unhide</button>
            </div>
          ))}
          {selHiddenWires.map(w => (
            <div key={w.id} className="hidden-item" data-name={wireListName(w)}
              style={{ display: 'flex', justifyContent: 'space-between', marginTop: 5, gap: 6 }}>
              <span>Wire · {wireListName(w)}</span>
              <button style={{ pointerEvents: 'auto' }}
                onClick={() => unhideWire(w.id)}>Unhide</button>
            </div>
          ))}
        </div>
      )}

      <svg
        ref={svgRef}
        style={{ width: '100%', height: '100%', display: 'block', cursor: 'grab', touchAction: 'none' }}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onWheel={onWheel}
      >
        <g transform={`translate(${view.tx},${view.ty}) scale(${view.k})`}>
          {/* block rectangles, parents first so children draw on top */}
          {renderBlocks.map(b => {
            const rect = rects.get(b.moduleId);
            if (!rect) return null;
            const isSel = selBlock === b.moduleId;
            const isHi = selectedModuleId === b.moduleId && !isSel;
            const symbol = diagramSymbolForModule(b.moduleId);
            const blockStroke = isSel ? '#58a6ff'
              : (blockStyles[b.moduleId]?.color ?? (isHi ? '#d29922' : '#c8cdd4'));
            return (
              <g key={`rect-${b.moduleId}`}>
                <rect
                  x={rect.x} y={rect.y} width={rect.w} height={rect.h} rx={6}
                  fill={symbol ? 'transparent' : '#1f232a'}
                  stroke={symbol ? (isSel ? '#58a6ff' : 'transparent')
                    : (isSel ? '#58a6ff' : (blockStyles[b.moduleId]?.color ?? (isHi ? '#d29922' : '#4a5058')))}
                  strokeWidth={symbol ? (isSel ? 1.5 : 0) : (isSel ? 2.2 : 1.2)}
                  strokeDasharray={symbol ? undefined : patternDashArray(blockStyles[b.moduleId]?.pattern)}
                  onDoubleClick={e => blockDoubleClick(e, b)}
                  onContextMenu={e => blockContextMenu(e, b)}
                  style={{ cursor: 'move' }}
                  onPointerDown={e => startBlockDrag(e, b)}
                />
                {symbol ? (
                  <g transform={`translate(${rect.x},${rect.y})`} pointerEvents="none">
                    {symbol.primitives.map((primitive, index) => {
                      const stroke = blockStroke;
                      const dash = patternDashArray(blockStyles[b.moduleId]?.pattern);
                      if (primitive.kind === 'path') return (
                        <path key={index} d={primitive.d} fill={primitive.fill ?? 'none'}
                          stroke={stroke} strokeWidth={primitive.strokeWidth ?? 2} strokeDasharray={dash} />
                      );
                      if (primitive.kind === 'rect') return (
                        <rect key={index} x={primitive.x} y={primitive.y} width={primitive.width} height={primitive.height}
                          rx={primitive.rx} fill={primitive.fill ?? 'none'} stroke={stroke}
                          strokeWidth={primitive.strokeWidth ?? 2} strokeDasharray={dash} />
                      );
                      if (primitive.kind === 'circle') return (
                        <circle key={index} cx={primitive.cx} cy={primitive.cy} r={primitive.r}
                          fill={primitive.fill ?? 'none'} stroke={stroke}
                          strokeWidth={primitive.strokeWidth ?? 2} strokeDasharray={dash} />
                      );
                      if (primitive.kind === 'line') return (
                        <line key={index} x1={primitive.x1} y1={primitive.y1} x2={primitive.x2} y2={primitive.y2}
                          stroke={stroke} strokeWidth={primitive.strokeWidth ?? 2} strokeDasharray={dash} />
                      );
                      return (
                        <text key={index} x={primitive.x} y={primitive.y} fontSize={primitive.fontSize}
                          textAnchor={primitive.anchor ?? 'middle'} fontWeight={primitive.weight ?? 400}
                          fill={primitive.fill ?? '#e6e9ee'}>{primitive.text}</text>
                      );
                    })}
                  </g>
                ) : (
                  <line x1={rect.x} y1={rect.y + HEADER_H} x2={rect.x + rect.w} y2={rect.y + HEADER_H} stroke="#33383f" />
                )}
              </g>
            );
          })}

          {/* wires */}
          {visibleWires.map(w => {
            const ep = wireEndpoints(w);
            if (!ep) return null;
            const label = wireLabel(w);
            // Round 14 (issue 1): the label sits at the midpoint
            // of the DRAWN path, so it follows when the route is
            // dragged; the endpoint midpoint stayed at the knobs.
            const mid = pathMidpoint(polyByWireId.get(w.id) ?? [])
              ?? { x: (ep.a.x + ep.b.x) / 2, y: (ep.a.y + ep.b.y) / 2 };
            const isSel = selWire === w.id;
            return (
              <g key={w.id}>
                <path
                  d={hoppedByWireId.get(w.id) ?? wirePath(
                    ep.a, ep.aEdge, ep.b, ep.bEdge, !!w.fromStub, !!w.toStub,
                  )}
                  fill="none"
                  stroke={isSel ? '#58a6ff' : (wireStyles[w.id]?.color ?? (w.netName ? '#7d8590' : '#9aa4b0'))}
                  strokeWidth={w.memberCount && w.memberCount > 1
                    ? (isSel ? 3.4 : 2.8) : (isSel ? 2.4 : 1.4)}
                  strokeDasharray={patternDashArray(wireStyles[w.id]?.pattern)}
                  pointerEvents="none"
                />
                <path
                  className="wire-hit"
                  data-wire-id={w.id}
                  data-from-block={w.fromBlock}
                  data-to-block={w.toBlock}
                  data-net-group={netGroupByWireId.get(w.id)}
                  d={polylinePath(polyByWireId.get(w.id) ?? [])}
                  fill="none" stroke="transparent" strokeWidth={12}
                  style={{ cursor: 'pointer' }}
                  onPointerDown={e => {
                    const g = wireGeometry(w);
                    if (!g || g.base.length === 0) return;
                    const pt = toCanvas(e.clientX, e.clientY);
                    const hit = nearestSeg(g.tagged.pts, pt);
                    if (hit.index < 0 || hit.dist > 8) return;
                    e.stopPropagation();
                    setSelWire(w.id);
                    setSelPin(null);
                    setRouteSel(null);
                    // Round 15, ruling (a): a segment may slide
                    // only when BOTH its ends are user turn knobs.
                    // A segment ending at a pin or at a joiner
                    // corner (a turn with no knob) does not move
                    // at all — dragging it used to migrate the
                    // nearest knob instead and leave the corner
                    // turn knob-less.
                    const si0 = g.tagged.seqIdx[hit.index];
                    const si1 = g.tagged.seqIdx[hit.index + 1];
                    const knobBounded = si0 >= 1 && si0 <= g.base.length
                      && si1 >= 1 && si1 <= g.base.length;
                    if (!knobBounded) return;
                    dragRef.current = {
                      kind: 'routeSeg', wireId: w.id,
                      leg: g.tagged.segLeg[hit.index],
                      horizontal: g.tagged.pts[hit.index].y === g.tagged.pts[hit.index + 1].y,
                      startPts: g.base.map(p => ({ ...p })), sx: pt.x, sy: pt.y,
                      committed: false,
                    };
                  }}
                  onClick={e => {
                    e.stopPropagation();
                    setSelWire(w.id);
                    setSelPin(null);
                    setRouteSel(null);
                  }}
                  onDoubleClick={e => {
                    e.stopPropagation();
                    setSelWire(w.id);
                    setSelPin(null);
                    addRoutePoint(w, e.clientX, e.clientY);
                  }}
                  onContextMenu={e => {
                    e.preventDefault();
                    e.stopPropagation();
                    setSelWire(w.id);
                    setSelPin(null);
                    const r = svgRef.current!.getBoundingClientRect();
                    setStyleMenu({ kind: 'wire', id: w.id, x: e.clientX - r.left, y: e.clientY - r.top, scope: 'net' });
                  }}
                />
                {!w.toPin && <circle className="wire-dot" cx={ep.b.x} cy={ep.b.y} r={3} fill="#7d8590" pointerEvents="none" />}
                {label && (state.wireNames[w.id] || isSel) && (
                  <text
                    className="wire-label"
                    x={mid.x} y={mid.y - 3} fontSize={9}
                    fill={isSel ? '#58a6ff' : '#7d8590'} textAnchor="middle"
                    style={{ cursor: 'pointer' }}
                    onClick={e => {
                      e.stopPropagation();
                      setSelWire(w.id);
                      setSelPin(null);
                    }}
                    onDoubleClick={e => {
                      e.stopPropagation();
                      setSelWire(w.id);
                      setEditingWire({ id: w.id, x: mid.x, y: mid.y });
                    }}
                  >{label}</text>
                )}
              </g>
            );
          })}

          {/* titles + pins, parents first */}
          {renderBlocks.map(b => {
            const rect = rects.get(b.moduleId);
            if (!rect) return null;
            const module = kdbManager.getModuleById(b.moduleId);
            const defModule = module && module.isInstance && module.defModuleId > 0
              ? kdbManager.getModuleById(module.defModuleId) : null;
            const symbol = diagramSymbolForModule(b.moduleId);
            const title = b.customName ?? module?.name ?? `module ${b.moduleId}`;
            const subtitle = symbol ? '' : (defModule ? defModule.name : '');
            return (
              <g key={`pins-${b.moduleId}`}>
                {/* name label (movable, Grill 11) */}
                <g
                  style={{ cursor: 'grab' }}
                  onPointerDown={e => {
                    e.stopPropagation();
                    const pt = toCanvas(e.clientX, e.clientY);
                    dragRef.current = { kind: 'label', moduleId: b.moduleId, dx: pt.x - b.labelDx, dy: pt.y - b.labelDy };
                    (e.target as Element).setPointerCapture(e.pointerId);
                  }}
                  onDoubleClick={e => { e.stopPropagation(); setEditingBlock(b.moduleId); }}
                >
                  <text
                    x={rect.x + rect.w / 2 + b.labelDx} y={rect.y + (symbol ? 8 : 17) + b.labelDy}
                    fontSize={12.5} fontWeight={600} fill="#e6e9ee" textAnchor="middle"
                  >{title}</text>
                  {subtitle && (
                    <text
                      x={rect.x + rect.w / 2 + b.labelDx} y={rect.y + 31 + b.labelDy}
                      fontSize={10} fill="#8a8f98" textAnchor="middle"
                    >{subtitle}</text>
                  )}
                </g>
                {/* pins */}
                {b.pins.map(pin => {
                  if (symbol) {
                    const isPinSel = selPin?.moduleId === b.moduleId && selPin?.pinId === pin.id;
                    return (
                      <g key={pin.id}>
                        {pin.members.map(member => {
                          const port = symbol.ports[member.name];
                          if (!port) return null;
                          const anchor = { x: rect.x + port.x, y: rect.y + port.y };
                          const label = pin.members.length === 1 ? pinDisplayName(pin) : member.name;
                          return (
                            <g key={member.gid} data-symbol-port={member.name}>
                              <text
                                x={rect.x + port.labelX} y={rect.y + port.labelY}
                                fontSize={8.5} textAnchor={port.labelAnchor}
                                fill={isPinSel ? '#58a6ff' : '#c8cdd4'}
                                style={{ cursor: 'pointer' }}
                                onPointerDown={e => e.stopPropagation()}
                                onClick={e => {
                                  e.stopPropagation();
                                  setSelPin({ moduleId: b.moduleId, pinId: pin.id });
                                  setSelBlock(b.moduleId);
                                  setSelWire(null);
                                }}
                              >{label}</text>
                              <circle
                                cx={anchor.x} cy={anchor.y} r={2.8}
                                fill={KNOB_COLORS[member.direction]} stroke="#101216" strokeWidth={0.7}
                                style={{ cursor: 'pointer' }}
                                onPointerDown={e => e.stopPropagation()}
                                onClick={e => {
                                  e.stopPropagation();
                                  setSelBlock(b.moduleId);
                                  setSelPin({ moduleId: b.moduleId, pinId: pin.id });
                                  setSelWire(null);
                                  void openExtendMenu(b, pin, member.direction, e.clientX, e.clientY);
                                }}
                              >
                                <title>{`${member.name} (${DIR_NAMES[member.direction]}) — fixed CMOS symbol port`}</title>
                              </circle>
                            </g>
                          );
                        })}
                      </g>
                    );
                  }
                  const labelSpot = pinLabelSpot(pin);
                  // Round 15, ruling (a): the label sits at the
                  // middle of the pin's knob span, not on the
                  // first direction's knob — a mixed in/out bus
                  // reads as one IO centred between its knobs.
                  // Only the knobs on the label's own edge take
                  // part: a pin whose knobs straddle two edges
                  // (possible in saved/merged states) keeps its
                  // label on the label edge's knob(s).
                  const labelDirs = pinDirections(pin)
                    .filter(d => pin.spots[d]?.edge === labelSpot.edge);
                  const firstAnchor = spotAnchor(rect,
                    pin.spots[labelDirs[0]] ?? labelSpot);
                  const lastAnchor = spotAnchor(rect,
                    pin.spots[labelDirs[labelDirs.length - 1]] ?? labelSpot);
                  const labelAnchor = {
                    x: (firstAnchor.x + lastAnchor.x) / 2,
                    y: (firstAnchor.y + lastAnchor.y) / 2,
                  };
                  const dirs = pinDirections(pin);
                  const isBus = pin.members.length > 1;
                  const m0 = pin.members[0];
                  const widthSuffix = !isBus && (m0.msb > m0.lsb
                    ? ` [${m0.msb}:${m0.lsb}]` : m0.msb === m0.lsb && m0.msb > 0 ? ` [${m0.msb}]` : '');
                  const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : widthSuffix}`;
                  const lx = labelSpot.edge === 'left' ? rect.x + 11
                    : labelSpot.edge === 'right' ? rect.x + rect.w - 11 : labelAnchor.x;
                  const ly = labelSpot.edge === 'top' ? rect.y + 56
                    : labelSpot.edge === 'bottom' ? rect.y + rect.h - 12 : labelAnchor.y + 3.5;
                  const lAnchor = labelSpot.edge === 'left' ? 'start'
                    : labelSpot.edge === 'right' ? 'end' : 'middle';
                  const isPinSel = selPin?.moduleId === b.moduleId && selPin?.pinId === pin.id;
                  return (
                    <g key={pin.id}>
                      <text
                        x={lx} y={ly} fontSize={10.5} textAnchor={lAnchor as 'start' | 'end' | 'middle'}
                        fill={isPinSel ? '#58a6ff' : '#c8cdd4'} fontWeight={isBus ? 600 : 400}
                        style={{ cursor: 'grab' }}
                        onPointerDown={e => startPinDrag(e, b, pin, dirs[0])}
                        onClick={e => {
                          e.stopPropagation();
                          if (performance.now() - suppressPinClickRef.current < 350) return;
                          setSelPin({ moduleId: b.moduleId, pinId: pin.id });
                          setSelBlock(b.moduleId);
                          setSelWire(null);
                        }}
                      >{label}</text>
                      {dirs.map(dir => {
                        const anchor = spotAnchor(rect, pinSpot(pin, dir));
                        return (
                          <circle
                            key={dir}
                            cx={anchor.x} cy={anchor.y} r={4.6}
                            fill={KNOB_COLORS[dir]} stroke="#101216" strokeWidth={1}
                            style={{ cursor: 'pointer' }}
                            onPointerDown={e => startPinDrag(e, b, pin, dir)}
                            onClick={e => {
                              e.stopPropagation();
                              if (performance.now() - suppressPinClickRef.current < 350) return;
                              void openExtendMenu(b, pin, dir, e.clientX, e.clientY);
                            }}
                          >
                            <title>{`${DIR_NAMES[dir]} — click to extend inside or outside; drag to move the IO`}</title>
                          </circle>
                        );
                      })}
                    </g>
                  );
                })}
              </g>
            );
          })}

          {/* route-knob hit targets for every routed wire
              (Round 18): a control knob that overlaps an IO node
              is picked before the IO node, so these sit in the
              top layer above the pin knobs; grabbing one selects
              its wire and starts the knob drag. */}
          {wires.map(w => (wireRoutes[w.id] ?? []).map((p, i) => (
            <rect
              key={`rph-${w.id}-${i}`}
              x={p.x - 4.5} y={p.y - 4.5} width={9} height={9}
              fill="transparent"
              style={{ cursor: 'move' }}
              onPointerDown={e => {
                e.stopPropagation();
                const startPts = (wireRoutes[w.id] ?? []).map(q => ({ ...q }));
                const idx = stackIndex(w.id, startPts, i);
                setSelWire(w.id);
                setSelPin(null);
                setRouteSel({ wireId: w.id, index: idx });
                const pt = toCanvas(e.clientX, e.clientY);
                dragRef.current = {
                  kind: 'routePoint', wireId: w.id, index: idx,
                  startPts,
                  sx: pt.x, sy: pt.y, committed: false,
                };
              }}
            />
          )))}

          {/* route-point handles of the selected wire (Round-5):
              topmost, so no other wire's hit path can steal a drag */}
          {selWire && (wireRoutes[selWire] ?? []).map((p, i) => (
            <rect
              key={`rp-${selWire}-${i}`}
              className="route-point"
              data-wire-id={selWire}
              data-point-index={i}
              x={p.x - 3.5} y={p.y - 3.5} width={7} height={7}
              fill={routeSel?.wireId === selWire && routeSel.index === i ? '#f0a35e' : '#e6e9ee'}
              stroke="#101216" strokeWidth={1}
              style={{ cursor: 'move' }}
              onPointerDown={e => {
                e.stopPropagation();
                const startPts = (wireRoutes[selWire] ?? []).map(q => ({ ...q }));
                const idx = stackIndex(selWire, startPts, i);
                setRouteSel({ wireId: selWire, index: idx });
                const pt = toCanvas(e.clientX, e.clientY);
                dragRef.current = {
                  kind: 'routePoint', wireId: selWire, index: idx,
                  startPts,
                  sx: pt.x, sy: pt.y, committed: false,
                };
              }}
              onDoubleClick={e => {
                e.stopPropagation();
                deleteRoutePoint(selWire, i);
              }}
            />
          ))}

          {/* dwell-merge progress ring (Issue-1) */}
          {dwellRing && (
            <g pointerEvents="none">
              <circle cx={dwellRing.x} cy={dwellRing.y} r={10} fill="none"
                stroke="#3a3f47" strokeWidth={3} />
              <circle ref={dwellArcRef} cx={dwellRing.x} cy={dwellRing.y} r={10} fill="none"
                stroke={dwellRing.progress >= 1 ? '#f0a35e' : '#58a6ff'} strokeWidth={3}
                strokeDasharray={`${dwellRing.progress * 2 * Math.PI * 10} ${2 * Math.PI * 10}`}
                transform={`rotate(-90 ${dwellRing.x} ${dwellRing.y})`} />
            </g>
          )}

          {/* resize handles on the selected block (Issue-3) */}
          {selBlock != null && rects.get(selBlock) && !diagramSymbolForModule(selBlock) && (() => {
            const rect = rects.get(selBlock)!;
            return (
              <g>
                {RESIZE_HANDLES.map(hd => {
                  const p = handlePos(rect, hd.id);
                  return (
                    <rect
                      key={hd.id}
                      className="resize-handle"
                      data-handle={hd.id}
                      x={p.x - 4.5} y={p.y - 4.5} width={9} height={9}
                      fill="#58a6ff" stroke="#101216" strokeWidth={1}
                      style={{ cursor: hd.cursor }}
                      onPointerDown={e => {
                        e.stopPropagation();
                        const block = blocksById.get(selBlock);
                        if (!block) return;
                        const pt = toCanvas(e.clientX, e.clientY);
                        const childRects = state.blocks
                          .filter(x => x.parentId === selBlock)
                          .map(x => rects.get(x.moduleId))
                          .filter((r): r is Rect => !!r);
                        const childBox = childRects.length > 0 ? {
                          minX: Math.min(...childRects.map(r => r.x)),
                          minY: Math.min(...childRects.map(r => r.y)),
                          maxX: Math.max(...childRects.map(r => r.x + r.w)),
                          maxY: Math.max(...childRects.map(r => r.y + r.h)),
                        } : null;
                        const parentRect = block.parentId != null
                          ? rects.get(block.parentId) ?? null : null;
                        const origSpots = new Map<string, PinSpot>();
                        const pinAbs = {
                          minTBX: null as number | null,
                          maxTBX: null as number | null,
                          minLRY: null as number | null,
                          maxLRY: null as number | null,
                        };
                        for (const pin of block.pins) {
                          for (const d of pinDirections(pin)) {
                            const sp = pinSpot(pin, d);
                            origSpots.set(`${pin.id}:${d}`, { ...sp });
                            const a = spotAnchor(rect, sp);
                            if (sp.edge === 'top' || sp.edge === 'bottom') {
                              pinAbs.minTBX = pinAbs.minTBX == null ? a.x : Math.min(pinAbs.minTBX, a.x);
                              pinAbs.maxTBX = pinAbs.maxTBX == null ? a.x : Math.max(pinAbs.maxTBX, a.x);
                            } else {
                              pinAbs.minLRY = pinAbs.minLRY == null ? a.y : Math.min(pinAbs.minLRY, a.y);
                              pinAbs.maxLRY = pinAbs.maxLRY == null ? a.y : Math.max(pinAbs.maxLRY, a.y);
                            }
                          }
                        }
                        dragRef.current = {
                          kind: 'resize', moduleId: selBlock, handle: hd.id,
                          sx: pt.x, sy: pt.y, origX: block.x, origY: block.y,
                          origRect: rect, startBlocks: state.blocks,
                          childBox, parentRect,
                          origSpots, pinAbs,
                          // Rule 2: a resize's growth push can move
                          // blocks the resize does not touch; every
                          // routed wire is snapshotted so theirs
                          // follow too.
                          startAdapt: snapshotAdapt(() => true),
                        };
                        (e.target as Element).setPointerCapture(e.pointerId);
                      }}
                    />
                  );
                })}
              </g>
            );
          })()}

          {state.blocks.length === 0 && (
            <text x={60} y={80} fontSize={14} fill="#8a8f98">
              No diagram yet — select a module in the hierarchy, then press “Diagram from selected module”.
            </text>
          )}
        </g>
      </svg>

      {/* block rename overlay */}
      {editingBlockObj && editingRect && (
        <input
          autoFocus
          defaultValue={editingBlockObj.customName
            ?? kdbManager.getModuleById(editingBlockObj.moduleId)?.name ?? ''}
          style={{
            position: 'absolute', zIndex: 6,
            left: view.tx + (editingRect.x + 8) * view.k,
            top: view.ty + (editingRect.y + 2) * view.k,
            width: (editingRect.w - 16) * view.k, fontSize: 13,
          }}
          onBlur={e => {
            const v = e.target.value.trim();
            updateBlock(editingBlockObj.moduleId, b => ({ ...b, customName: v || undefined }));
            setEditingBlock(null);
          }}
          onKeyDown={e => { if (e.key === 'Enter') (e.target as HTMLInputElement).blur(); }}
        />
      )}

      {/* wire rename overlay (Issue-5: edge names editable in place) */}
      {editingWire && (
        <input
          autoFocus
          defaultValue={state.wireNames[editingWire.id]
            ?? wires.find(w => w.id === editingWire.id)?.netName ?? ''}
          style={{
            position: 'absolute', zIndex: 6,
            left: view.tx + editingWire.x * view.k - 60,
            top: view.ty + editingWire.y * view.k - 10,
            width: 130, fontSize: 12,
          }}
          onBlur={e => {
            const v = e.target.value.trim();
            const names = { ...stateRef.current.wireNames };
            if (v) names[editingWire.id] = v; else delete names[editingWire.id];
            commitState({ wireNames: names });
            setEditingWire(null);
          }}
          onKeyDown={e => { if (e.key === 'Enter') (e.target as HTMLInputElement).blur(); }}
        />
      )}

      {/* extend menu (round 6: right-click a knob; per-side module
          picker, ruling (a)) */}
      {extendMenu && (
        <>
          <div
            className="extend-menu-backdrop"
            style={{ position: 'absolute', inset: 0, zIndex: 7 }}
            onPointerDown={() => setExtendMenu(null)}
            onContextMenu={e => { e.preventDefault(); setExtendMenu(null); }}
          />
          <div
            className="extend-menu"
            style={{
              position: 'absolute', zIndex: 8, left: extendMenu.x, top: extendMenu.y,
              background: '#23262d', border: '1px solid #444', borderRadius: 6,
              padding: 6, display: 'flex', flexDirection: 'column', gap: 4,
              boxShadow: '0 4px 14px rgba(0,0,0,0.5)',
              maxHeight: 330, overflowY: 'auto', minWidth: 168,
            }}
          >
            {(['inner', 'outer'] as const).map(side => {
              const mods = side === 'inner' ? extendMenu.inner : extendMenu.outer;
              if (mods.length === 0) return null;
              const btnStyle = {
                fontSize: 11, padding: '4px 10px', borderRadius: 4,
                border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                cursor: 'pointer', textAlign: 'left',
              } as const;
              return (
                <div key={side} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                  <div
                    className="extend-menu-header"
                    style={{
                      fontSize: 10, color: '#8b949e', padding: '2px 4px',
                      textTransform: 'uppercase', letterSpacing: 0.5,
                    }}
                  >{side === 'inner' ? 'Extend inside' : 'Extend outside'}</div>
                  {mods.map(mid => (
                    <button
                      key={mid} type="button" className="extend-menu-btn"
                      data-side={side} data-module={mid}
                      onClick={() => {
                        const m = extendMenu;
                        setExtendMenu(null);
                        void doExtend(m.block, m.pin, m.dir, side, mid);
                      }}
                      style={btnStyle}
                    >{moduleLeafName(mid)}</button>
                  ))}
                  {mods.length > 1 && (
                    <button
                      type="button" className="extend-menu-btn"
                      data-side={side} data-module="all"
                      onClick={() => {
                        const m = extendMenu;
                        setExtendMenu(null);
                        void doExtend(m.block, m.pin, m.dir, side);
                      }}
                      style={btnStyle}
                    >{`Draw all (${mods.length})`}</button>
                  )}
                </div>
              );
            })}
          </div>
        </>
      )}

      {/* style menu (Round-4 ruling: right-click a block or a wire) */}
      {styleMenu && (
        <>
          <div
            className="style-menu-backdrop"
            style={{ position: 'absolute', inset: 0, zIndex: 7 }}
            onPointerDown={() => setStyleMenu(null)}
            onContextMenu={e => { e.preventDefault(); setStyleMenu(null); }}
          />
          <div
            className="style-menu"
            style={{
              position: 'absolute', zIndex: 8, left: styleMenu.x, top: styleMenu.y,
              background: '#23262d', border: '1px solid #444', borderRadius: 6,
              padding: 8, width: 204, boxShadow: '0 4px 14px rgba(0,0,0,0.5)',
            }}
          >
            <div style={{ fontSize: 11, color: '#9aa4b0', marginBottom: 6 }}>
              {styleMenu.kind === 'block' ? 'Block style' : 'Wire style'}
            </div>
            {styleMenu.kind === 'wire' && (
              <div style={{ display: 'flex', gap: 4, marginBottom: 8 }}>
                {(['segment', 'net'] as const).map(sc => (
                  <button
                    key={sc} type="button" className="style-scope-btn" data-scope={sc}
                    onClick={() => setStyleMenu({ ...styleMenu, scope: sc })}
                    style={{
                      flex: 1, fontSize: 11, padding: '3px 0', borderRadius: 4,
                      border: '1px solid #444', cursor: 'pointer',
                      background: styleMenu.scope === sc ? '#2f6fb2' : '#1b1e24',
                      color: '#e6e9ee',
                    }}
                  >{sc === 'segment' ? 'This segment' : 'Whole net'}</button>
                ))}
              </div>
            )}
            <div style={{ display: 'flex', gap: 4, marginBottom: 8 }}>
              {(['solid', 'dashed', 'dotted'] as const).map(p => (
                <button
                  key={p} type="button" className="style-pattern-btn" data-pattern={p}
                  onClick={() => applyStyle({ pattern: p })}
                  style={{
                    flex: 1, padding: '4px 0 2px', borderRadius: 4, cursor: 'pointer',
                    border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                  }}
                >
                  <svg width="30" height="6" style={{ display: 'block', margin: '0 auto' }}>
                    <line x1="1" y1="3" x2="29" y2="3" stroke="#e6e9ee" strokeWidth="1.6"
                      strokeDasharray={patternDashArray(p)} />
                  </svg>
                  <div style={{ fontSize: 10, textAlign: 'center' }}>{p}</div>
                </button>
              ))}
            </div>
            <div style={{ display: 'flex', gap: 5, alignItems: 'center', marginBottom: 8 }}>
              <button
                type="button" className="style-color-btn" data-color=""
                onClick={() => applyStyle({ color: undefined })}
                style={{
                  fontSize: 10, padding: '2px 6px', borderRadius: 4, cursor: 'pointer',
                  border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                }}
              >Auto</button>
              {DIAGRAM_STYLE_COLORS.map(c => (
                <button
                  key={c} type="button" className="style-color-btn" data-color={c}
                  onClick={() => applyStyle({ color: c })}
                  style={{
                    width: 18, height: 18, borderRadius: '50%', background: c,
                    border: '1px solid #555', cursor: 'pointer', padding: 0,
                  }}
                />
              ))}
            </div>
            {styleMenu.kind === 'wire' && (
              <button
                type="button" className="style-rename-btn"
                onClick={() => {
                  const w = visibleWires.find(x => x.id === styleMenu.id);
                  const ep = w ? wireEndpoints(w) : null;
                  setStyleMenu(null);
                  if (w && ep) {
                    setSelWire(w.id);
                    setEditingWire({
                      id: w.id,
                      x: (ep.a.x + ep.b.x) / 2, y: (ep.a.y + ep.b.y) / 2,
                    });
                  }
                }}
                style={{
                  width: '100%', fontSize: 11, padding: '3px 0', borderRadius: 4,
                  border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                  cursor: 'pointer', marginBottom: 6,
                }}
              >Rename wire</button>
            )}
            {styleMenu.kind === 'wire'
              && ((wireRoutes[styleMenu.id as string]?.length ?? 0) > 0) && (
              <button
                type="button" className="style-reset-route-btn"
                onClick={() => {
                  setWireRoute(styleMenu.id as string, []);
                  setStyleMenu(null);
                }}
                style={{
                  width: '100%', fontSize: 11, padding: '3px 0', borderRadius: 4,
                  border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                  cursor: 'pointer', marginBottom: 6,
                }}
              >Reset route</button>
            )}
            {styleMenu.kind === 'block' && (
              <button
                type="button" className="style-delete-block-btn"
                onClick={() => {
                  deleteBlockById(styleMenu.id as number);
                  setStyleMenu(null);
                }}
                style={{
                  width: '100%', fontSize: 11, padding: '3px 0', borderRadius: 4,
                  border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                  cursor: 'pointer', marginBottom: 6,
                }}
              >Delete block</button>
            )}
            <button
              type="button" className="style-reset-btn"
              onClick={() => applyStyle(null)}
              style={{
                width: '100%', fontSize: 11, padding: '3px 0', borderRadius: 4,
                border: '1px solid #444', background: '#1b1e24', color: '#e6e9ee',
                cursor: 'pointer',
              }}
            >Default style</button>
          </div>
        </>
      )}

      {/* pin editor (Grill 5 + Issue-5 hide) */}
      {selPin && selPinObj && (
        <PinEditor
          pin={selPinObj}
          onClose={() => setSelPin(null)}
          onApply={(keep, name) => applyPinEdit(selPin.moduleId, selPin.pinId, keep, name)}
          onHide={() => hidePin(selPin.moduleId, selPin.pinId)}
          gaps={(() => {
            const r = rects.get(selPin.moduleId);
            const chain = r ? pinLinearChain(r, selPinObj) : null;
            return chain
              ? chain.gaps.map((g, i) => ({ from: chain.dirs[i], to: chain.dirs[i + 1], gap: g }))
              : undefined;
          })()}
          onGapChange={(idx, v) => setPinGap(selPin.moduleId, selPin.pinId, idx, v)}
        />
      )}
    </div>
  );
};

const PinEditor: React.FC<{
  pin: DiagramPin;
  onClose: () => void;
  onApply: (keepGids: Set<number>, name: string) => void;
  onHide: () => void;
  gaps?: { from: PortDirection; to: PortDirection; gap: number }[];
  onGapChange?: (idx: number, gap: number) => void;
}> = ({ pin, onClose, onApply, onHide, gaps, onGapChange }) => {
  const [name, setName] = useState(pin.customName ?? pin.autoName);
  const [keep, setKeep] = useState<Set<number>>(new Set(pin.members.map(m => m.gid)));
  const lastIdxRef = React.useRef<number | null>(null);
  const shiftRef = React.useRef(false);
  return (
    <div style={{
      position: 'absolute', top: 44, right: 8, zIndex: 6, width: 250, maxHeight: '70%',
      overflowY: 'auto', background: '#23262d', border: '1px solid #444', borderRadius: 6, padding: 10,
      color: '#e6e9ee', fontSize: 12,
    }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <strong>{pin.members.length > 1 ? 'Bus' : 'Signal'}</strong>
        <button onClick={onClose}>✕</button>
      </div>
      <label style={{ display: 'block', marginTop: 8, color: '#8a8f98' }}>Name</label>
      <input value={name} onChange={e => setName(e.target.value)} style={{ width: '100%' }} />
      {pin.members.length > 1 && (
        <>
          <div style={{ marginTop: 8, color: '#8a8f98' }}>
            Members that stay in the bus (removed signals form a new IO):
          </div>
          <div style={{ marginTop: 4, display: 'flex', gap: 6 }}>
            <button
              className="pin-select-all"
              onClick={() => setKeep(new Set(pin.members.map(m => m.gid)))}
            >Select all</button>
            <button
              className="pin-deselect-all"
              onClick={() => setKeep(new Set())}
            >Deselect all</button>
          </div>
          {pin.members.map((m, idx) => (
            <label key={m.gid} style={{ display: 'block', marginTop: 3 }}>
              <input
                type="checkbox"
                className="pin-member-check"
                checked={keep.has(m.gid)}
                onClick={e => { shiftRef.current = e.shiftKey; }}
                onChange={e => {
                  const next = new Set(keep);
                  const apply = (mm: DiagramPin['members'][number]) => {
                    if (e.target.checked) next.add(mm.gid); else next.delete(mm.gid);
                  };
                  // Shift+click applies the same state to the whole
                  // range from the last clicked row (issue round 2 #5).
                  if (shiftRef.current && lastIdxRef.current != null) {
                    const lo = Math.min(lastIdxRef.current, idx);
                    const hi = Math.max(lastIdxRef.current, idx);
                    for (let i = lo; i <= hi; i++) apply(pin.members[i]);
                  } else {
                    apply(m);
                  }
                  shiftRef.current = false;
                  lastIdxRef.current = idx;
                  setKeep(next);
                }}
              />{' '}
              {m.name}
              <span style={{ color: '#8a8f98' }}> · {DIR_NAMES[m.direction]}</span>
            </label>
          ))}
        </>
      )}
      {gaps && gaps.length > 0 && (
        <div style={{ marginTop: 6 }}>
          <span style={{ color: '#8a8f98' }}>Knob spacing (px)</span>
          {gaps.map((g, i) => (
            <div key={i} className="pin-gap-row"
              style={{ display: 'flex', alignItems: 'center', gap: 6, marginTop: 3 }}>
              <span>{DIR_NAMES[g.from]} ↔ {DIR_NAMES[g.to]}</span>
              <input type="number" className="pin-gap-input" min={4} step={1}
                key={`${i}-${Math.round(g.gap)}`}
                defaultValue={Math.round(g.gap)}
                onKeyDown={e => {
                  if (e.key === 'Enter') (e.target as HTMLInputElement).blur();
                }}
                onBlur={e => {
                  const v = parseFloat(e.target.value);
                  if (Number.isFinite(v)) onGapChange?.(i, v);
                }}
                style={{ width: 56 }} />
            </div>
          ))}
        </div>
      )}
      {pin.members.length === 1 && (
        <div style={{ marginTop: 6, color: '#8a8f98' }}>
          {pin.members[0].name} · {DIR_NAMES[pin.members[0].direction]}
        </div>
      )}
      <div style={{ marginTop: 10, display: 'flex', gap: 6 }}>
        <button onClick={() => onApply(keep, name.trim() || pin.autoName)}>Apply</button>
        <button onClick={onHide}>Hide IO</button>
        <button onClick={onClose}>Cancel</button>
      </div>
    </div>
  );
};
