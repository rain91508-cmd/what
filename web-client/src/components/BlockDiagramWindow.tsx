/**
 * Block diagram tab: a nested SVG canvas of module blocks.
 *
 * Blocks show their ports as draggable IO pins (buses grouped by the
 * Grill-1 rule, one knob spot per direction class). Double-clicking a
 * knob's inner half extends to the modules inside — drawn nested in
 * this block's rectangle — and the outer half to the parent/sibling
 * modules outside (Issue-2 ruling: true nesting). Dragging an IO moves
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
  pinSpot, pinLabelSpot, type PinSpot,
} from '../modules/diagram/diagramTypes';
import {
  HEADER_H, computeRects, contentSize, pinPoint, spotAnchor, nearestPinSpot,
  spotToArc, arcToSpot, buildBlock, extensionTargets, computeWires,
  getConnections, busLabel, nextPinId, pinSeqValue, normalizeDiagramState,
  subtreeIds, isAncestor, blockDepth, placeInside, CHILD_INSET_X, CHILD_INSET_Y,
  type ConnCache, type Rect,
} from '../modules/diagram/diagramModel';
import { exportDiagramDrawio, exportDiagramSvg } from '../modules/diagram/diagramExport';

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
  state: DiagramState;
  onChange: (s: DiagramState) => void;
  selectedModuleId: number | null;
  onReseed: () => void;
  onMessage: (msg: string) => void;
}

type Drag =
  | { kind: 'pan'; sx: number; sy: number; tx: number; ty: number }
  | {
      kind: 'block'; moduleId: number; dx: number; dy: number; moved: boolean;
      startPos: Map<number, { x: number; y: number }>;
      parentRect: Rect | null; selfRect: Rect;
    }
  | { kind: 'label'; moduleId: number; dx: number; dy: number }
  | {
      kind: 'pin'; moduleId: number; pinId: string; grabbedDir: PortDirection;
      startArc: number; origSpots: Map<PortDirection, PinSpot>; moved: boolean;
      dwellTarget: string | null; dwellSince: number;
    }
  | {
      kind: 'resize'; moduleId: number; handle: string;
      sx: number; sy: number; origX: number; origY: number;
      origRect: Rect; childBox: { minX: number; minY: number; maxX: number; maxY: number } | null;
      parentRect: Rect | null;
    }
  | null;

export const BlockDiagramWindow: React.FC<Props> = ({
  state, onChange, selectedModuleId, onReseed, onMessage,
}) => {
  const [view, setView] = useState({ k: 1, tx: 30, ty: 20 });
  const [selBlock, setSelBlock] = useState<number | null>(null);
  const [selPin, setSelPin] = useState<{ moduleId: number; pinId: string } | null>(null);
  const [selWire, setSelWire] = useState<string | null>(null);
  const [editingBlock, setEditingBlock] = useState<number | null>(null);
  const [editingWire, setEditingWire] = useState<{ id: string; x: number; y: number } | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [connVersion, setConnVersion] = useState(0);
  const [, setDwellTick] = useState(0);
  const svgRef = useRef<SVGSVGElement>(null);
  const dragRef = useRef<Drag>(null);
  const dwellTimerRef = useRef<number | null>(null);
  const suppressPinClickRef = useRef(0);
  const stateRef = useRef(state);
  stateRef.current = state;
  const connCacheRef = useRef<ConnCache>(new Map());
  const viewRef = useRef(view);
  viewRef.current = view;

  // Migrate states saved by older builds (single edge/pos pins, no
  // parentId/hidden fields) the first time one is handed to us.
  const normalizedRef = useRef<DiagramState | null>(null);
  useEffect(() => {
    if (normalizedRef.current === state) return;
    const n = normalizeDiagramState(state);
    normalizedRef.current = n;
    if (n !== state) onChange(n);
  }, [state, onChange]);

  const blocksById = useMemo(
    () => new Map(state.blocks.map(b => [b.moduleId, b])), [state.blocks]);
  const rects = useMemo(() => computeRects(state.blocks), [state.blocks]);
  const sortedBlocks = useMemo(
    () => [...state.blocks].sort((a, b) =>
      blockDepth(state.blocks, a.moduleId) - blockDepth(state.blocks, b.moduleId)),
    [state.blocks]);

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
        if (!cache.has(gid)) { await getConnections(gid, cache); grew = true; }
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
        if (!cache.has(gid)) { await getConnections(gid, cache); grew = true; }
      }
      if (!cancelled && grew) setConnVersion(v => v + 1);
    })();
    return () => { cancelled = true; };
  }, [state.blocks]);

  const wires = useMemo(
    () => computeWires(state.blocks, connCacheRef.current),
    [state.blocks, connVersion]); // eslint-disable-line react-hooks/exhaustive-deps
  const hiddenWireSet = useMemo(() => new Set(state.hiddenWires), [state.hiddenWires]);
  const visibleWires = useMemo(
    () => wires.filter(w => !hiddenWireSet.has(w.id)), [wires, hiddenWireSet]);

  const toCanvas = useCallback((clientX: number, clientY: number) => {
    const rect = svgRef.current!.getBoundingClientRect();
    const v = viewRef.current;
    return {
      x: (clientX - rect.left - v.tx) / v.k,
      y: (clientY - rect.top - v.ty) / v.k,
    };
  }, []);

  const commitState = useCallback((partial: Partial<DiagramState>) => {
    const cur = stateRef.current;
    onChange({
      blocks: partial.blocks ?? cur.blocks,
      seedModuleId: partial.seedModuleId !== undefined ? partial.seedModuleId : cur.seedModuleId,
      nextPinSeq: Math.max(cur.nextPinSeq, pinSeqValue()),
      hiddenWires: partial.hiddenWires ?? cur.hiddenWires,
      wireNames: partial.wireNames ?? cur.wireNames,
    });
  }, [onChange]);

  const commit = useCallback((blocks: DiagramBlock[]) => {
    commitState({ blocks });
  }, [commitState]);

  const updateBlock = useCallback((moduleId: number, fn: (b: DiagramBlock) => DiagramBlock) => {
    commit(stateRef.current.blocks.map(b => (b.moduleId === moduleId ? fn(b) : b)));
  }, [commit]);

  // ---------- extension (Grills 3 + 4, nesting per Issue-2) ----------

  const doExtend = useCallback(async (
    block: DiagramBlock, pin: DiagramPin, dir: PortDirection, side: 'inner' | 'outer',
  ) => {
    const cache = connCacheRef.current;
    const { modules, parentCandidates } = await extensionTargets(block, pin, dir, side, cache);
    if (modules.length === 0) {
      onMessage(side === 'inner'
        ? `No module inside connects to ${pinDisplayName(pin)}`
        : `No module outside connects to ${pinDisplayName(pin)}`);
      return;
    }
    let blocks = [...stateRef.current.blocks];
    const byId = () => new Map(blocks.map(b => [b.moduleId, b]));
    let changed = 0;

    const placeNewInside = async (parent: DiagramBlock, moduleId: number) => {
      const nb = await buildBlock(moduleId, 0, 0, cache);
      const cs = contentSize(nb);
      const pos = placeInside(blocks, parent, cs.w, cs.h);
      nb.x = pos.x;
      nb.y = pos.y;
      nb.parentId = parent.moduleId;
      blocks.push(nb);
      changed++;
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
      for (const t of modules) {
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
      const siblings = modules.filter(t => t !== parentCand);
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
        }
      }
    }
    if (changed === 0) {
      onMessage(`All modules connected to ${pinDisplayName(pin)} are already drawn`);
      return;
    }
    commit(blocks);
  }, [commit, onMessage]);

  // ---------- pointer interactions ----------

  const stopDwellTimer = useCallback(() => {
    if (dwellTimerRef.current != null) {
      window.clearInterval(dwellTimerRef.current);
      dwellTimerRef.current = null;
    }
  }, []);

  const onPointerDown = (e: React.PointerEvent) => {
    if (e.target === svgRef.current) {
      dragRef.current = { kind: 'pan', sx: e.clientX, sy: e.clientY, tx: view.tx, ty: view.ty };
      (e.target as Element).setPointerCapture(e.pointerId);
      setSelWire(null);
    }
  };

  const startPinDrag = (
    e: React.PointerEvent, block: DiagramBlock, pin: DiagramPin, dir: PortDirection,
  ) => {
    e.stopPropagation();
    const rect = rects.get(block.moduleId);
    if (!rect) return;
    const origSpots = new Map<PortDirection, PinSpot>();
    for (const d of pinDirections(pin)) origSpots.set(d, pinSpot(pin, d));
    dragRef.current = {
      kind: 'pin', moduleId: block.moduleId, pinId: pin.id, grabbedDir: dir,
      startArc: spotToArc(rect, pinSpot(pin, dir)), origSpots, moved: false,
      dwellTarget: null, dwellSince: 0,
    };
    (e.target as Element).setPointerCapture(e.pointerId);
    stopDwellTimer();
    dwellTimerRef.current = window.setInterval(() => setDwellTick(t => t + 1), 50);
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
      let nx = pt.x - drag.dx;
      let ny = pt.y - drag.dy;
      const startSelf = drag.startPos.get(drag.moduleId);
      if (!startSelf) return;
      if (drag.parentRect) {
        // Nested blocks stay inside their parent (Grill 9's bound,
        // literal under nesting).
        const pr = drag.parentRect;
        const minX = pr.x + 6;
        const maxX = pr.x + pr.w - 6 - drag.selfRect.w;
        const minY = pr.y + HEADER_H + 4;
        const maxY = pr.y + pr.h - 6 - drag.selfRect.h;
        if (maxX >= minX) nx = Math.min(maxX, Math.max(minX, nx));
        if (maxY >= minY) ny = Math.min(maxY, Math.max(minY, ny));
      }
      const ddx = nx - startSelf.x;
      const ddy = ny - startSelf.y;
      if (Math.abs(ddx) + Math.abs(ddy) > 0.5) drag.moved = true;
      if (ddx || ddy) {
        const pos = drag.startPos;
        commit(stateRef.current.blocks.map(b => {
          const s = pos.get(b.moduleId);
          return s ? { ...b, x: s.x + ddx, y: s.y + ddy } : b;
        }));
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
      drag.moved = true;
      // Rigid translation of every spot of the pin along the perimeter
      // (Issue-4 amendment: a bus's knobs drag together).
      const arc = spotToArc(rect, nearestPinSpot(rect, pt.x, pt.y));
      let delta = arc - drag.startArc;
      const total = 2 * ((rect.w - 48) + (rect.h - HEADER_H - 8 - 8));
      if (delta > total / 2) delta -= total;
      if (delta < -total / 2) delta += total;
      const newSpots: DiagramPin['spots'] = {};
      for (const [d, s] of drag.origSpots) {
        newSpots[d] = arcToSpot(rect, spotToArc(rect, s) + delta);
      }
      const newPin = { ...pin, spots: newSpots };
      updateBlock(block.moduleId, b => ({
        ...b, pins: b.pins.map(p => (p.id === drag.pinId ? newPin : p)),
      }));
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
      updateBlock(drag.moduleId, b => ({ ...b, x: nx, y: ny, w: nw, h: nh }));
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
    stopDwellTimer();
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

  const deleteSelectedBlock = useCallback(() => {
    if (selBlock == null) return;
    const parent = blocksById.get(selBlock)?.parentId ?? null;
    // Deleting a container promotes its children one level out.
    commit(stateRef.current.blocks
      .filter(b => b.moduleId !== selBlock)
      .map(b => (b.parentId === selBlock ? { ...b, parentId: parent } : b)));
    setSelBlock(null);
    setSelPin(null);
    setSelWire(null);
  }, [selBlock, blocksById, commit]);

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
        // The split-off IO starts at the original pin's spots, nudged
        // along the perimeter so the two don't sit exactly on top.
        const rect = rects.get(moduleId);
        const spots: DiagramPin['spots'] = {};
        for (const d of pinDirections({ ...pin, members: removed })) {
          const s = pin.spots[d] ?? pinLabelSpot(pin);
          spots[d] = rect
            ? arcToSpot(rect, spotToArc(rect, s) + 22)
            : { edge: s.edge, pos: Math.min(1, s.pos + 0.05) };
        }
        pins.push({
          id: nextPinId(),
          members: removed,
          autoName: auto,
          spots,
        });
      }
      return { ...b, pins };
    });
    setSelPin(null);
  }, [updateBlock, rects]);

  // ---------- rendering helpers ----------

  const wirePath = (
    a: { x: number; y: number }, aEdge: string,
    b: { x: number; y: number }, bEdge: string,
  ): string => {
    const n = (edge: string) => edge === 'left' ? { x: -1, y: 0 } : edge === 'right' ? { x: 1, y: 0 }
      : edge === 'top' ? { x: 0, y: -1 } : { x: 0, y: 1 };
    const na = n(aEdge), nb = n(bEdge);
    const d = Math.max(26, Math.min(130, Math.hypot(b.x - a.x, b.y - a.y) * 0.4));
    return `M ${a.x} ${a.y} C ${a.x + na.x * d} ${a.y + na.y * d}, ${b.x + nb.x * d} ${b.y + nb.y * d}, ${b.x} ${b.y}`;
  };

  const wireEndpoints = (w: (typeof wires)[number]) => {
    const fb = blocksById.get(w.fromBlock);
    const tb = blocksById.get(w.toBlock);
    if (!fb || !tb) return null;
    const fr = rects.get(w.fromBlock);
    const tr = rects.get(w.toBlock);
    if (!fr || !tr) return null;
    const fp = fb.pins.find(p => p.id === w.fromPin);
    if (!fp) return null;
    const a = pinPoint(fr, fp, w.fromDir);
    const aEdge = pinSpot(fp, w.fromDir).edge;
    let b: { x: number; y: number };
    let bEdge: string;
    if (w.toPin) {
      const tp = tb.pins.find(p => p.id === w.toPin);
      if (!tp) return null;
      b = pinPoint(tr, tp, w.toDir);
      bEdge = pinSpot(tp, w.toDir).edge;
    } else {
      bEdge = a.x < tr.x + tr.w / 2 ? 'left' : 'right';
      const y = Math.min(tr.y + tr.h - 10, Math.max(tr.y + 10, a.y));
      b = { x: bEdge === 'left' ? tr.x : tr.x + tr.w, y };
    }
    return { a, b, aEdge, bEdge };
  };

  const wireLabel = (w: (typeof wires)[number]): string => {
    const custom = state.wireNames[w.id];
    if (custom) return custom;
    return w.netName ?? '';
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
  const selHiddenWires = selBlock != null
    ? wires.filter(w => hiddenWireSet.has(w.id)
        && (w.fromBlock === selBlock || w.toBlock === selBlock))
    : [];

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
      style={{ position: 'relative', width: '100%', height: '100%', background: '#14161a', overflow: 'hidden' }}
      tabIndex={0}
      onKeyDown={e => {
        if ((e.key === 'Delete' || e.key === 'Backspace')
          && (e.target as HTMLElement).tagName !== 'INPUT') {
          if (selWire) {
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
        <button onClick={deleteSelectedBlock} disabled={selBlock == null}>Delete block</button>
        <div style={{ position: 'relative' }}>
          <button onClick={() => setExportOpen(o => !o)}>Export ▾</button>
          {exportOpen && (
            <div style={{
              position: 'absolute', top: '100%', left: 0, background: '#23262d', border: '1px solid #444',
              borderRadius: 4, padding: 4, display: 'flex', flexDirection: 'column', gap: 2, minWidth: 150,
            }}>
              <button onClick={() => { exportDiagramDrawio(state, visibleWires); setExportOpen(false); }}>
                drawio XML
              </button>
              <button onClick={() => { exportDiagramSvg(state, visibleWires); setExportOpen(false); }}>
                SVG
              </button>
            </div>
          )}
        </div>
        <span style={{ color: '#8a8f98', fontSize: 11 }}>
          Drag an IO to move it, hold it on another IO for 2s to merge · Double-click a knob:
          inner half = modules inside, outer half = modules outside
        </span>
      </div>

      {/* hidden items of the selected block (Issue-5) */}
      {selBlockObj && (selBlockObj.hiddenPins.length > 0 || selHiddenWires.length > 0) && (
        <div style={{
          position: 'absolute', top: 44, left: 8, zIndex: 5, width: 264, maxHeight: '60%',
          overflowY: 'auto', background: '#23262d', border: '1px solid #444', borderRadius: 6,
          padding: 8, color: '#e6e9ee', fontSize: 12,
        }}>
          <strong>Hidden in {selBlockObj.customName
            ?? kdbManager.getModuleById(selBlockObj.moduleId)?.name ?? 'block'}</strong>
          {selBlockObj.hiddenPins.map(p => (
            <div key={p.id} className="hidden-item" data-name={pinDisplayName(p)}
              style={{ display: 'flex', justifyContent: 'space-between', marginTop: 5, gap: 6 }}>
              <span>IO · {pinDisplayName(p)}{p.members.length > 1 ? ` ×${p.members.length}` : ''}</span>
              <button onClick={() => unhidePin(selBlockObj.moduleId, p.id)}>Unhide</button>
            </div>
          ))}
          {selHiddenWires.map(w => (
            <div key={w.id} className="hidden-item" data-name={wireListName(w)}
              style={{ display: 'flex', justifyContent: 'space-between', marginTop: 5, gap: 6 }}>
              <span>Wire · {wireListName(w)}</span>
              <button onClick={() => unhideWire(w.id)}>Unhide</button>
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
        onWheel={onWheel}
      >
        <g transform={`translate(${view.tx},${view.ty}) scale(${view.k})`}>
          {/* block rectangles, parents first so children draw on top */}
          {sortedBlocks.map(b => {
            const rect = rects.get(b.moduleId);
            if (!rect) return null;
            const isSel = selBlock === b.moduleId;
            const isHi = selectedModuleId === b.moduleId && !isSel;
            return (
              <g key={`rect-${b.moduleId}`}>
                <rect
                  x={rect.x} y={rect.y} width={rect.w} height={rect.h} rx={6}
                  fill="#1f232a" stroke={isSel ? '#58a6ff' : isHi ? '#d29922' : '#4a5058'}
                  strokeWidth={isSel ? 2.2 : 1.2}
                  strokeDasharray={isHi ? '6 3' : undefined}
                  style={{ cursor: 'move' }}
                  onPointerDown={e => {
                    e.stopPropagation();
                    const pt = toCanvas(e.clientX, e.clientY);
                    const sub = subtreeIds(state.blocks, b.moduleId);
                    const startPos = new Map<number, { x: number; y: number }>();
                    for (const bb of state.blocks) {
                      if (sub.has(bb.moduleId)) startPos.set(bb.moduleId, { x: bb.x, y: bb.y });
                    }
                    const parentRect = b.parentId != null ? rects.get(b.parentId) ?? null : null;
                    dragRef.current = {
                      kind: 'block', moduleId: b.moduleId,
                      dx: pt.x - b.x, dy: pt.y - b.y, moved: false,
                      startPos, parentRect, selfRect: rect,
                    };
                    (e.target as Element).setPointerCapture(e.pointerId);
                  }}
                />
                <line x1={rect.x} y1={rect.y + HEADER_H} x2={rect.x + rect.w} y2={rect.y + HEADER_H} stroke="#33383f" />
              </g>
            );
          })}

          {/* wires */}
          {visibleWires.map(w => {
            const ep = wireEndpoints(w);
            if (!ep) return null;
            const label = wireLabel(w);
            const mid = { x: (ep.a.x + ep.b.x) / 2, y: (ep.a.y + ep.b.y) / 2 };
            const isSel = selWire === w.id;
            return (
              <g key={w.id}>
                <path
                  d={wirePath(ep.a, ep.aEdge, ep.b, ep.bEdge)}
                  fill="none"
                  stroke={isSel ? '#58a6ff' : w.netName ? '#7d8590' : '#9aa4b0'}
                  strokeWidth={isSel ? 2.4 : 1.4}
                  strokeDasharray={w.netName ? '5 4' : undefined}
                  pointerEvents="none"
                />
                <path
                  className="wire-hit"
                  data-wire-id={w.id}
                  d={wirePath(ep.a, ep.aEdge, ep.b, ep.bEdge)}
                  fill="none" stroke="transparent" strokeWidth={12}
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
                />
                {!w.toPin && <circle cx={ep.b.x} cy={ep.b.y} r={3} fill="#7d8590" pointerEvents="none" />}
                {label && (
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
          {sortedBlocks.map(b => {
            const rect = rects.get(b.moduleId);
            if (!rect) return null;
            const module = kdbManager.getModuleById(b.moduleId);
            const defModule = module && module.isInstance && module.defModuleId > 0
              ? kdbManager.getModuleById(module.defModuleId) : null;
            const title = b.customName ?? module?.name ?? `module ${b.moduleId}`;
            const subtitle = defModule ? defModule.name : '';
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
                    x={rect.x + rect.w / 2 + b.labelDx} y={rect.y + 17 + b.labelDy}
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
                  const labelSpot = pinLabelSpot(pin);
                  const labelAnchor = spotAnchor(rect, labelSpot);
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
                            onDoubleClick={e => {
                              e.stopPropagation();
                              const pt = toCanvas(e.clientX, e.clientY);
                              const inner = pt.x > rect.x && pt.x < rect.x + rect.w
                                && pt.y > rect.y && pt.y < rect.y + rect.h;
                              void doExtend(b, pin, dir, inner ? 'inner' : 'outer');
                            }}
                          >
                            <title>{`${DIR_NAMES[dir]} — double-click inside the block to extend inward, outside to extend outward; drag to move the IO`}</title>
                          </circle>
                        );
                      })}
                    </g>
                  );
                })}
              </g>
            );
          })}

          {/* dwell-merge progress ring (Issue-1) */}
          {dwellRing && (
            <g pointerEvents="none">
              <circle cx={dwellRing.x} cy={dwellRing.y} r={10} fill="none"
                stroke="#3a3f47" strokeWidth={3} />
              <circle cx={dwellRing.x} cy={dwellRing.y} r={10} fill="none"
                stroke={dwellRing.progress >= 1 ? '#f0a35e' : '#58a6ff'} strokeWidth={3}
                strokeDasharray={`${dwellRing.progress * 2 * Math.PI * 10} ${2 * Math.PI * 10}`}
                transform={`rotate(-90 ${dwellRing.x} ${dwellRing.y})`} />
            </g>
          )}

          {/* resize handles on the selected block (Issue-3) */}
          {selBlock != null && rects.get(selBlock) && (() => {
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
                        dragRef.current = {
                          kind: 'resize', moduleId: selBlock, handle: hd.id,
                          sx: pt.x, sy: pt.y, origX: block.x, origY: block.y,
                          origRect: rect, childBox, parentRect,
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

      {/* pin editor (Grill 5 + Issue-5 hide) */}
      {selPin && selPinObj && (
        <PinEditor
          pin={selPinObj}
          onClose={() => setSelPin(null)}
          onApply={(keep, name) => applyPinEdit(selPin.moduleId, selPin.pinId, keep, name)}
          onHide={() => hidePin(selPin.moduleId, selPin.pinId)}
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
}> = ({ pin, onClose, onApply, onHide }) => {
  const [name, setName] = useState(pin.customName ?? pin.autoName);
  const [keep, setKeep] = useState<Set<number>>(new Set(pin.members.map(m => m.gid)));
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
          {pin.members.map(m => (
            <label key={m.gid} style={{ display: 'block', marginTop: 3 }}>
              <input
                type="checkbox"
                checked={keep.has(m.gid)}
                onChange={e => {
                  const next = new Set(keep);
                  if (e.target.checked) next.add(m.gid); else next.delete(m.gid);
                  setKeep(next);
                }}
              />{' '}
              {m.name}
              <span style={{ color: '#8a8f98' }}> · {DIR_NAMES[m.direction]}</span>
            </label>
          ))}
        </>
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
