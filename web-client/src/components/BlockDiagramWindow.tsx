/**
 * Block diagram tab (Grills 1-13): a flat SVG canvas of module blocks.
 * Blocks show their ports as draggable IO pins (buses grouped by the
 * Grill-1 rule); double-clicking a pin knob's inner half extends to the
 * child modules inside, the outer half to the parent/sibling modules
 * outside. Blocks drag within their hierarchy group (Grill 9); names are
 * editable and their labels movable (Grills 10-11); the diagram state is
 * owned by App and saved with the session (Grill 12).
 */
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { PortDirection } from '../types/kdb';
import { kdbManager } from '../modules/knowledge/kdbManager';
import {
  DiagramState, DiagramBlock, DiagramPin, pinDisplayName, pinDirections,
} from '../modules/diagram/diagramTypes';
import {
  BLOCK_W, blockHeight, pinPoint, nearestPinSpot, placeBeside,
  buildBlock, extensionTargets, computeWires, getConnections,
  busLabel, nextPinId, pinSeqValue, type ConnCache,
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

interface Props {
  state: DiagramState;
  onChange: (s: DiagramState) => void;
  selectedModuleId: number | null;
  onReseed: () => void;
  onMessage: (msg: string) => void;
}

type Drag =
  | { kind: 'pan'; sx: number; sy: number; tx: number; ty: number }
  | { kind: 'block'; moduleId: number; dx: number; dy: number; moved: boolean }
  | { kind: 'label'; moduleId: number; dx: number; dy: number }
  | { kind: 'pin'; moduleId: number; pinId: string; moved: boolean }
  | null;

export const BlockDiagramWindow: React.FC<Props> = ({
  state, onChange, selectedModuleId, onReseed, onMessage,
}) => {
  const [view, setView] = useState({ k: 1, tx: 30, ty: 20 });
  const [selBlock, setSelBlock] = useState<number | null>(null);
  const [selPin, setSelPin] = useState<{ moduleId: number; pinId: string } | null>(null);
  const [editingBlock, setEditingBlock] = useState<number | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [connVersion, setConnVersion] = useState(0);
  const svgRef = useRef<SVGSVGElement>(null);
  const dragRef = useRef<Drag>(null);
  const stateRef = useRef(state);
  stateRef.current = state;
  const connCacheRef = useRef<ConnCache>(new Map());
  const viewRef = useRef(view);
  viewRef.current = view;

  const blocksById = useMemo(
    () => new Map(state.blocks.map(b => [b.moduleId, b])), [state.blocks]);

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

  const toCanvas = useCallback((clientX: number, clientY: number) => {
    const rect = svgRef.current!.getBoundingClientRect();
    const v = viewRef.current;
    return {
      x: (clientX - rect.left - v.tx) / v.k,
      y: (clientY - rect.top - v.ty) / v.k,
    };
  }, []);

  const commit = useCallback((blocks: DiagramBlock[], seedModuleId?: number | null) => {
    onChange({
      blocks,
      seedModuleId: seedModuleId !== undefined ? seedModuleId : stateRef.current.seedModuleId,
      nextPinSeq: Math.max(stateRef.current.nextPinSeq, pinSeqValue()),
    });
  }, [onChange]);

  const updateBlock = useCallback((moduleId: number, fn: (b: DiagramBlock) => DiagramBlock) => {
    commit(stateRef.current.blocks.map(b => (b.moduleId === moduleId ? fn(b) : b)));
  }, [commit]);

  // ---------- extension (Grills 3 + 4) ----------

  const doExtend = useCallback(async (
    block: DiagramBlock, pin: DiagramPin, dir: PortDirection, side: 'inner' | 'outer',
  ) => {
    const cache = connCacheRef.current;
    const targets = await extensionTargets(block, pin, dir, side, cache);
    const drawn = new Set(stateRef.current.blocks.map(b => b.moduleId));
    const fresh = targets.filter(t => !drawn.has(t));
    if (targets.length === 0) {
      onMessage(side === 'inner'
        ? `No module inside connects to ${pinDisplayName(pin)}`
        : `No module outside connects to ${pinDisplayName(pin)}`);
      return;
    }
    if (fresh.length === 0) {
      onMessage(`All modules connected to ${pinDisplayName(pin)} are already drawn`);
      return;
    }
    const placeSide = side === 'outer'
      ? (pin.edge === 'left' ? 'left' : 'right')
      : (pin.edge === 'left' ? 'right' : 'left');
    const blocks = [...stateRef.current.blocks];
    for (const t of fresh) {
      const pos = placeBeside(block, placeSide as 'left' | 'right', blocks);
      const nb = await buildBlock(
        t, pos.x, pos.y, side === 'inner' ? block.groupRoot : t, cache);
      blocks.push(nb);
    }
    commit(blocks);
  }, [commit, onMessage]);

  // ---------- pointer interactions ----------

  const onPointerDown = (e: React.PointerEvent) => {
    if (e.target === svgRef.current) {
      dragRef.current = { kind: 'pan', sx: e.clientX, sy: e.clientY, tx: view.tx, ty: view.ty };
      (e.target as Element).setPointerCapture(e.pointerId);
    }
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
      const nx = pt.x - drag.dx;
      const ny = pt.y - drag.dy;
      if (Math.abs(nx - block.x) + Math.abs(ny - block.y) > 0.5) drag.moved = true;
      if (block.groupRoot === block.moduleId) {
        // Root drags move the whole hierarchy group (Grill 9).
        const ddx = nx - block.x, ddy = ny - block.y;
        if (ddx || ddy) {
          commit(stateRef.current.blocks.map(b =>
            b.groupRoot === block.groupRoot ? { ...b, x: b.x + ddx, y: b.y + ddy } : b));
        }
      } else {
        // Bounded by the group's other members (Grill 9).
        const others = stateRef.current.blocks.filter(
          b => b.groupRoot === block.groupRoot && b.moduleId !== block.moduleId);
        let cx = nx, cy = ny;
        if (others.length > 0) {
          const M = 240;
          const minX = Math.min(...others.map(b => b.x)) - M;
          const maxX = Math.max(...others.map(b => b.x + BLOCK_W)) + M - BLOCK_W;
          const minY = Math.min(...others.map(b => b.y)) - M;
          const maxY = Math.max(...others.map(b => b.y + blockHeight(b))) + M - blockHeight(block);
          cx = Math.min(maxX, Math.max(minX, nx));
          cy = Math.min(maxY, Math.max(minY, ny));
        }
        updateBlock(block.moduleId, b => ({ ...b, x: cx, y: cy }));
      }
    } else if (drag.kind === 'label') {
      updateBlock(drag.moduleId, b => ({
        ...b, labelDx: pt.x - drag.dx, labelDy: pt.y - drag.dy,
      }));
    } else if (drag.kind === 'pin') {
      const block = blocksById.get(drag.moduleId);
      if (!block) return;
      drag.moved = true;
      const spot = nearestPinSpot(block, pt.x, pt.y);
      updateBlock(block.moduleId, b => ({
        ...b,
        pins: b.pins.map(p => (p.id === drag.pinId ? { ...p, edge: spot.edge, pos: spot.pos } : p)),
      }));
    }
  };

  const onPointerUp = (e: React.PointerEvent) => {
    const drag = dragRef.current;
    dragRef.current = null;
    if (!drag) return;
    if (drag.kind === 'block' && !drag.moved) {
      setSelBlock(drag.moduleId);
      setSelPin(null);
    }
    if (drag.kind === 'pin' && drag.moved) {
      // Grill 5 amendment: dropping a pin onto another pin merges them.
      const block = blocksById.get(drag.moduleId);
      if (!block) return;
      const pin = block.pins.find(p => p.id === drag.pinId);
      if (!pin) return;
      const pt = pinPoint(block, pin);
      const other = block.pins.find(p => {
        if (p.id === pin.id) return false;
        const q = pinPoint(block, p);
        return Math.hypot(q.x - pt.x, q.y - pt.y) < 16;
      });
      if (other) {
        const members = [...other.members, ...pin.members];
        let pfx = members[0].name;
        for (const m of members.slice(1)) {
          let n = 0;
          while (n < pfx.length && n < m.name.length && pfx[n] === m.name[n]) n++;
          pfx = pfx.slice(0, n);
        }
        const merged: DiagramPin = {
          ...other,
          members,
          autoName: busLabel(pfx),
          customName: other.customName ?? pin.customName,
        };
        updateBlock(block.moduleId, b => ({
          ...b,
          pins: b.pins.filter(p => p.id !== pin.id).map(p => (p.id === other.id ? merged : p)),
        }));
        onMessage(`Merged into ${pinDisplayName(merged)}`);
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

  const deleteSelected = useCallback(() => {
    if (selBlock == null) return;
    commit(stateRef.current.blocks.filter(b => b.moduleId !== selBlock));
    setSelBlock(null);
    setSelPin(null);
  }, [selBlock, commit]);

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
      let pins = b.pins.map(p => {
        if (p.id !== pinId) return p;
        return {
          ...p,
          members: kept,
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
        pins = [...pins, {
          id: nextPinId(),
          members: removed,
          autoName: auto,
          edge: pin.edge,
          pos: Math.min(1, pin.pos + 0.05),
        }];
      }
      return { ...b, pins };
    });
    setSelPin(null);
  }, [updateBlock]);

  // ---------- rendering helpers ----------

  const knobOffset = (pin: DiagramPin, dir: PortDirection): { dx: number; dy: number } => {
    const dirs = pinDirections(pin);
    const i = dirs.indexOf(dir);
    const off = (i - (dirs.length - 1) / 2) * 13;
    return pin.edge === 'left' || pin.edge === 'right' ? { dx: 0, dy: off } : { dx: off, dy: 0 };
  };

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

  const selPinObj = selPin
    ? blocksById.get(selPin.moduleId)?.pins.find(p => p.id === selPin.pinId) ?? null
    : null;
  const editingBlockObj = editingBlock != null ? blocksById.get(editingBlock) ?? null : null;

  return (
    <div
      style={{ position: 'relative', width: '100%', height: '100%', background: '#14161a', overflow: 'hidden' }}
      tabIndex={0}
      onKeyDown={e => {
        if ((e.key === 'Delete' || e.key === 'Backspace') && selBlock != null
          && (e.target as HTMLElement).tagName !== 'INPUT') {
          e.preventDefault();
          deleteSelected();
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
        <button onClick={deleteSelected} disabled={selBlock == null}>Delete block</button>
        <div style={{ position: 'relative' }}>
          <button onClick={() => setExportOpen(o => !o)}>Export ▾</button>
          {exportOpen && (
            <div style={{
              position: 'absolute', top: '100%', left: 0, background: '#23262d', border: '1px solid #444',
              borderRadius: 4, padding: 4, display: 'flex', flexDirection: 'column', gap: 2, minWidth: 150,
            }}>
              <button onClick={() => { exportDiagramDrawio(state, wires); setExportOpen(false); }}>
                drawio XML
              </button>
              <button onClick={() => { exportDiagramSvg(state, wires); setExportOpen(false); }}>
                SVG
              </button>
            </div>
          )}
        </div>
        <span style={{ color: '#8a8f98', fontSize: 11 }}>
          Double-click a knob: inner half = modules inside, outer half = modules outside
        </span>
      </div>

      <svg
        ref={svgRef}
        style={{ width: '100%', height: '100%', display: 'block', cursor: 'grab', touchAction: 'none' }}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onWheel={onWheel}
      >
        <g transform={`translate(${view.tx},${view.ty}) scale(${view.k})`}>
          {/* wires */}
          {wires.map(w => {
            const fb = blocksById.get(w.fromBlock);
            const tb = blocksById.get(w.toBlock);
            if (!fb || !tb) return null;
            const fp = fb.pins.find(p => p.id === w.fromPin);
            if (!fp) return null;
            const fa = pinPoint(fb, fp);
            const fo = knobOffset(fp, w.fromDir);
            const a = { x: fa.x + fo.dx, y: fa.y + fo.dy };
            let b: { x: number; y: number };
            let bEdge: string;
            if (w.toPin) {
              const tp = tb.pins.find(p => p.id === w.toPin);
              if (!tp) return null;
              const ta = pinPoint(tb, tp);
              const to = knobOffset(tp, w.toDir);
              b = { x: ta.x + to.dx, y: ta.y + to.dy };
              bEdge = tp.edge;
            } else {
              // Net anchor on the target block's facing edge.
              bEdge = a.x < tb.x + BLOCK_W / 2 ? 'left' : 'right';
              const y = Math.min(tb.y + blockHeight(tb) - 10, Math.max(tb.y + 10, a.y));
              b = { x: bEdge === 'left' ? tb.x : tb.x + BLOCK_W, y };
            }
            return (
              <g key={w.id} pointerEvents="none">
                <path
                  d={wirePath(a, fp.edge, b, bEdge)}
                  fill="none"
                  stroke={w.netName ? '#7d8590' : '#9aa4b0'}
                  strokeWidth={1.4}
                  strokeDasharray={w.netName ? '5 4' : undefined}
                />
                {!w.toPin && <circle cx={b.x} cy={b.y} r={3} fill="#7d8590" />}
                {w.netName && (
                  <text x={(a.x + b.x) / 2} y={(a.y + b.y) / 2 - 3} fontSize={9}
                    fill="#7d8590" textAnchor="middle">{w.netName}</text>
                )}
              </g>
            );
          })}

          {/* blocks */}
          {state.blocks.map(b => {
            const h = blockHeight(b);
            const module = kdbManager.getModuleById(b.moduleId);
            const defModule = module && module.isInstance && module.defModuleId > 0
              ? kdbManager.getModuleById(module.defModuleId) : null;
            const title = b.customName ?? module?.name ?? `module ${b.moduleId}`;
            const subtitle = defModule ? defModule.name : '';
            const isSel = selBlock === b.moduleId;
            const isHi = selectedModuleId === b.moduleId && !isSel;
            return (
              <g key={b.moduleId}>
                <rect
                  x={b.x} y={b.y} width={BLOCK_W} height={h} rx={6}
                  fill="#1f232a" stroke={isSel ? '#58a6ff' : isHi ? '#d29922' : '#4a5058'}
                  strokeWidth={isSel ? 2.2 : 1.2}
                  strokeDasharray={isHi ? '6 3' : undefined}
                  style={{ cursor: 'move' }}
                  onPointerDown={e => {
                    e.stopPropagation();
                    const pt = toCanvas(e.clientX, e.clientY);
                    dragRef.current = { kind: 'block', moduleId: b.moduleId, dx: pt.x - b.x, dy: pt.y - b.y, moved: false };
                    (e.target as Element).setPointerCapture(e.pointerId);
                  }}
                />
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
                    x={b.x + BLOCK_W / 2 + b.labelDx} y={b.y + 17 + b.labelDy}
                    fontSize={12.5} fontWeight={600} fill="#e6e9ee" textAnchor="middle"
                  >{title}</text>
                  {subtitle && (
                    <text
                      x={b.x + BLOCK_W / 2 + b.labelDx} y={b.y + 31 + b.labelDy}
                      fontSize={10} fill="#8a8f98" textAnchor="middle"
                    >{subtitle}</text>
                  )}
                </g>
                <line x1={b.x} y1={b.y + 42} x2={b.x + BLOCK_W} y2={b.y + 42} stroke="#33383f" />
                {/* pins */}
                {b.pins.map(pin => {
                  const anchor = pinPoint(b, pin);
                  const dirs = pinDirections(pin);
                  const isBus = pin.members.length > 1;
                  const m0 = pin.members[0];
                  const widthSuffix = !isBus && (m0.msb > m0.lsb
                    ? ` [${m0.msb}:${m0.lsb}]` : m0.msb === m0.lsb && m0.msb > 0 ? ` [${m0.msb}]` : '');
                  const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : widthSuffix}`;
                  const lx = pin.edge === 'left' ? b.x + 11
                    : pin.edge === 'right' ? b.x + BLOCK_W - 11 : anchor.x;
                  const ly = pin.edge === 'top' ? b.y + 56
                    : pin.edge === 'bottom' ? b.y + h - 12 : anchor.y + 3.5;
                  const lAnchor = pin.edge === 'left' ? 'start'
                    : pin.edge === 'right' ? 'end' : 'middle';
                  const isPinSel = selPin?.moduleId === b.moduleId && selPin?.pinId === pin.id;
                  return (
                    <g key={pin.id}>
                      <text
                        x={lx} y={ly} fontSize={10.5} textAnchor={lAnchor as 'start' | 'end' | 'middle'}
                        fill={isPinSel ? '#58a6ff' : '#c8cdd4'} fontWeight={isBus ? 600 : 400}
                        style={{ cursor: 'grab' }}
                        onPointerDown={e => {
                          e.stopPropagation();
                          dragRef.current = { kind: 'pin', moduleId: b.moduleId, pinId: pin.id, moved: false };
                          (e.target as Element).setPointerCapture(e.pointerId);
                        }}
                        onClick={e => { e.stopPropagation(); setSelPin({ moduleId: b.moduleId, pinId: pin.id }); setSelBlock(b.moduleId); }}
                      >{label}</text>
                      {dirs.map(dir => {
                        const off = knobOffset(pin, dir);
                        return (
                          <circle
                            key={dir}
                            cx={anchor.x + off.dx} cy={anchor.y + off.dy} r={4.6}
                            fill={KNOB_COLORS[dir]} stroke="#101216" strokeWidth={1}
                            style={{ cursor: 'pointer' }}
                            onDoubleClick={e => {
                              e.stopPropagation();
                              const pt = toCanvas(e.clientX, e.clientY);
                              const inner = pt.x > b.x && pt.x < b.x + BLOCK_W
                                && pt.y > b.y && pt.y < b.y + h;
                              void doExtend(b, pin, dir, inner ? 'inner' : 'outer');
                            }}
                          >
                            <title>{`${DIR_NAMES[dir]} — double-click inside the block to extend inward, outside to extend outward`}</title>
                          </circle>
                        );
                      })}
                    </g>
                  );
                })}
              </g>
            );
          })}

          {state.blocks.length === 0 && (
            <text x={60} y={80} fontSize={14} fill="#8a8f98">
              No diagram yet — select a module in the hierarchy, then press “Diagram from selected module”.
            </text>
          )}
        </g>
      </svg>

      {/* block rename overlay */}
      {editingBlockObj && (
        <input
          autoFocus
          defaultValue={editingBlockObj.customName
            ?? kdbManager.getModuleById(editingBlockObj.moduleId)?.name ?? ''}
          style={{
            position: 'absolute', zIndex: 6,
            left: view.tx + (editingBlockObj.x + 8) * view.k,
            top: view.ty + (editingBlockObj.y + 2) * view.k,
            width: (BLOCK_W - 16) * view.k, fontSize: 13,
          }}
          onBlur={e => {
            const v = e.target.value.trim();
            updateBlock(editingBlockObj.moduleId, b => ({ ...b, customName: v || undefined }));
            setEditingBlock(null);
          }}
          onKeyDown={e => { if (e.key === 'Enter') (e.target as HTMLInputElement).blur(); }}
        />
      )}

      {/* pin editor (Grill 5) */}
      {selPin && selPinObj && (
        <PinEditor
          pin={selPinObj}
          onClose={() => setSelPin(null)}
          onApply={(keep, name) => applyPinEdit(selPin.moduleId, selPin.pinId, keep, name)}
        />
      )}
    </div>
  );
};

const PinEditor: React.FC<{
  pin: DiagramPin;
  onClose: () => void;
  onApply: (keepGids: Set<number>, name: string) => void;
}> = ({ pin, onClose, onApply }) => {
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
        <button onClick={onClose}>Cancel</button>
      </div>
    </div>
  );
};
