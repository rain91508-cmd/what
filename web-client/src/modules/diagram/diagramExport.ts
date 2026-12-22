/**
 * Diagram export (Grill 13): draw.io XML (editable shapes + connectors)
 * and SVG (static snapshot), covering the whole diagram as arranged —
 * nested blocks with their effective rectangles, hidden IOs/wires omitted,
 * and CMOS symbols rendered from the same descriptors used by the canvas.
 */
import { PortDirection } from '../../types/kdb';
import { kdbManager } from '../knowledge/kdbManager';
import {
  DiagramState, pinDisplayName, pinDirections, pinSpot, pinLabelSpot,
} from './diagramTypes';
import {
  computeRects, spotAnchor, blockDepth,
  pathsWithCrossingHops, wireEndpointsFor, patternDashArray, routedPoints,
  pathMidpoint,
  type DiagramWire, type Rect,
} from './diagramModel';
import {
  diagramSymbolForModule, resolveDiagramSymbols,
} from './diagramSymbols';
import {
  diagramSymbolLabelsForBlock, diagramSymbolSvg, diagramSymbolSvgContent,
} from './diagramSymbolDescriptors';

function esc(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function download(filename: string, content: string, mime: string): void {
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}

function blockTitle(state: DiagramState, moduleId: number): { title: string; subtitle: string } {
  const b = state.blocks.find(x => x.moduleId === moduleId);
  const module = kdbManager.getModuleById(moduleId);
  const defModule = module && module.isInstance && module.defModuleId > 0
    ? kdbManager.getModuleById(module.defModuleId) : null;
  return {
    title: b?.customName ?? module?.name ?? `module ${moduleId}`,
    subtitle: defModule ? defModule.name : '',
  };
}

function sortedBlocks(state: DiagramState) {
  return [...state.blocks].sort((a, b) =>
    blockDepth(state.blocks, a.moduleId) - blockDepth(state.blocks, b.moduleId));
}

function bounds(state: DiagramState, rects: Map<number, Rect>): { x: number; y: number; w: number; h: number } {
  if (state.blocks.length === 0) return { x: 0, y: 0, w: 400, h: 200 };
  const rs = state.blocks.map(b => rects.get(b.moduleId)).filter((r): r is Rect => !!r);
  const minX = Math.min(...rs.map(r => r.x)) - 30;
  const minY = Math.min(...rs.map(r => r.y)) - 30;
  const maxX = Math.max(...rs.map(r => r.x + r.w)) + 30;
  const maxY = Math.max(...rs.map(r => r.y + r.h)) + 30;
  return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
}

function wireLabel(state: DiagramState, w: DiagramWire): string {
  return state.wireNames[w.id] ?? '';
}

function wireEndpoints(
  state: DiagramState, rects: Map<number, Rect>, w: DiagramWire,
): { a: { x: number; y: number }; aEdge: string; b: { x: number; y: number }; bEdge: string } | null {
  const byId = new Map(state.blocks.map(b => [b.moduleId, b]));
  return wireEndpointsFor(w, byId, rects);
}

const KNOB_COLORS: Record<number, string> = {
  [PortDirection.INPUT]: '#58a6ff',
  [PortDirection.OUTPUT]: '#f0a35e',
  [PortDirection.INOUT]: '#b083f0',
};

function symbolPortForSignal(
  blockId: number, pinId: string | null, gid: number, state: DiagramState,
) {
  const symbol = diagramSymbolForModule(blockId);
  const block = state.blocks.find(candidate => candidate.moduleId === blockId);
  const pin = pinId ? block?.pins.find(candidate => candidate.id === pinId) : undefined;
  const member = pin?.members.find(candidate => candidate.gid === gid);
  const port = member ? symbol?.ports[member.name] : undefined;
  return symbol && port ? { symbol, port } : null;
}

/** Pure document builder; resolving symbols first makes reload/export deterministic. */
export async function buildDiagramSvg(state: DiagramState, wires: DiagramWire[]): Promise<string> {
  await resolveDiagramSymbols(state.blocks.map(block => block.moduleId));
  const rects = computeRects(state.blocks);
  const bb = bounds(state, rects);
  const parts: string[] = [];
  parts.push(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="${bb.x} ${bb.y} ${bb.w} ${bb.h}" width="${bb.w}" height="${bb.h}">`);
  parts.push(`<rect x="${bb.x}" y="${bb.y}" width="${bb.w}" height="${bb.h}" fill="#ffffff"/>`);
  for (const b of sortedBlocks(state)) {
    const rect = rects.get(b.moduleId);
    if (!rect) continue;
    const { title, subtitle } = blockTitle(state, b.moduleId);
    const bs = state.blockStyles?.[b.moduleId];
    const bDash = patternDashArray(bs?.pattern);
    const symbol = diagramSymbolForModule(b.moduleId);
    if (symbol) {
      const symbolSvg = diagramSymbolSvgContent(symbol, [], title, bs?.color ?? '#c8cdd4', b.labelDx, b.labelDy, bDash);
      parts.push(`<svg x="${rect.x}" y="${rect.y}" width="${symbol.width}" height="${symbol.height}" viewBox="0 0 ${symbol.width} ${symbol.height}">${symbolSvg}</svg>`);
    } else {
      parts.push(`<rect x="${rect.x}" y="${rect.y}" width="${rect.w}" height="${rect.h}" rx="6" fill="#f4f6f8" stroke="${bs?.color ?? '#4a5058'}"${bDash ? ` stroke-dasharray="${bDash}"` : ''}/>`);
      parts.push(`<text x="${rect.x + rect.w / 2 + b.labelDx}" y="${rect.y + 17 + b.labelDy}" font-size="12.5" font-weight="600" fill="#111" text-anchor="middle">${esc(title)}</text>`);
      if (subtitle) {
        parts.push(`<text x="${rect.x + rect.w / 2 + b.labelDx}" y="${rect.y + 31 + b.labelDy}" font-size="10" fill="#666" text-anchor="middle">${esc(subtitle)}</text>`);
      }
      parts.push(`<line x1="${rect.x}" y1="${rect.y + 42}" x2="${rect.x + rect.w}" y2="${rect.y + 42}" stroke="#ccc"/>`);
    }
  }
  const svgEps = wires.map(w => wireEndpoints(state, rects, w));
  const svgPts = svgEps.map((ep, i) =>
    ep ? routedPoints(ep.a, ep.aEdge, ep.b, ep.bEdge,
      state.wireRoutes?.[wires[i].id], !!wires[i].fromStub, !!wires[i].toStub) : []);
  const svgHopped = pathsWithCrossingHops(svgPts);
  wires.forEach((w, wi) => {
    const ep = svgEps[wi];
    if (!ep) return;
    const { a, b } = ep;
    const ws = state.wireStyles?.[w.id];
    const wDash = patternDashArray(ws?.pattern);
    parts.push(`<path d="${svgHopped[wi]}" fill="none" stroke="${ws?.color ?? '#666'}" stroke-width="1.4"${wDash ? ` stroke-dasharray="${wDash}"` : ''}/>`);
    if (!w.toPin) parts.push(`<circle cx="${b.x}" cy="${b.y}" r="3" fill="#666"/>`);
    const label = wireLabel(state, w);
    if (label) {
      const midP = pathMidpoint(svgPts[wi]);
      const mx = midP ? midP.x : (a.x + b.x) / 2;
      const my = midP ? midP.y : (a.y + b.y) / 2;
      parts.push(`<text x="${mx}" y="${my - 3}" font-size="9" fill="#888" text-anchor="middle">${esc(label)}</text>`);
    }
  });
  for (const b of sortedBlocks(state)) {
    const rect = rects.get(b.moduleId);
    if (!rect) continue;
    const symbol = diagramSymbolForModule(b.moduleId);
    if (symbol) {
      for (const { portName, label } of diagramSymbolLabelsForBlock(b, symbol)) {
        const port = symbol.ports[portName];
        const member = b.pins.flatMap(pin => pin.members).find(m => m.name === portName);
        if (!member) continue;
        parts.push(`<text x="${rect.x + port.labelX}" y="${rect.y + port.labelY}" font-size="8.5" fill="#222" text-anchor="${port.labelAnchor}">${esc(label)}</text>`);
        parts.push(`<circle cx="${rect.x + port.x}" cy="${rect.y + port.y}" r="2.8" fill="${KNOB_COLORS[member.direction] ?? '#888'}" stroke="#101216" stroke-width="0.7"/>`);
      }
      continue;
    }
    for (const pin of b.pins) {
      const labelSpot = pinLabelSpot(pin);
      const anchor = spotAnchor(rect, labelSpot);
      const isBus = pin.members.length > 1;
      const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : ''}`;
      const lx = labelSpot.edge === 'left' ? rect.x + 11 : labelSpot.edge === 'right' ? rect.x + rect.w - 11 : anchor.x;
      const ly = labelSpot.edge === 'top' ? rect.y + 56 : labelSpot.edge === 'bottom' ? rect.y + rect.h - 12 : anchor.y + 3.5;
      const anch = labelSpot.edge === 'left' ? 'start' : labelSpot.edge === 'right' ? 'end' : 'middle';
      parts.push(`<text x="${lx}" y="${ly}" font-size="10.5" fill="#222" text-anchor="${anch}"${isBus ? ' font-weight="600"' : ''}>${esc(label)}</text>`);
      for (const dir of pinDirections(pin)) {
        const ka = spotAnchor(rect, pinSpot(pin, dir));
        parts.push(`<circle cx="${ka.x}" cy="${ka.y}" r="4.6" fill="${KNOB_COLORS[dir]}" stroke="#101216"/>`);
      }
    }
  }
  parts.push('</svg>');
  return parts.join('\n');
}

export async function exportDiagramSvg(state: DiagramState, wires: DiagramWire[]): Promise<void> {
  download('diagram.svg', await buildDiagramSvg(state, wires), 'image/svg+xml');
}

/** Pure document builder that preserves symbol port exit/entry points. */
export async function buildDiagramDrawio(state: DiagramState, wires: DiagramWire[]): Promise<string> {
  await resolveDiagramSymbols(state.blocks.map(block => block.moduleId));
  const rects = computeRects(state.blocks);
  const cells: string[] = [];
  let seq = 2;
  const blockCellId = new Map<number, string>();
  for (const b of sortedBlocks(state)) {
    const rect = rects.get(b.moduleId);
    if (!rect) continue;
    const id = `b${seq++}`;
    blockCellId.set(b.moduleId, id);
    const { title, subtitle } = blockTitle(state, b.moduleId);
    const symbol = diagramSymbolForModule(b.moduleId);
    if (symbol) {
      const image = encodeURIComponent(diagramSymbolSvg(
        symbol, diagramSymbolLabelsForBlock(b, symbol), title,
        state.blockStyles?.[b.moduleId]?.color ?? '#c8cdd4', b.labelDx, b.labelDy,
        patternDashArray(state.blockStyles?.[b.moduleId]?.pattern),
      ));
      cells.push(
        `<mxCell id="${id}" value="" style="shape=image;image=data:image/svg+xml,${image};imageAspect=0;" vertex="1" parent="1">`
        + `<mxGeometry x="${rect.x}" y="${rect.y}" width="${symbol.width}" height="${symbol.height}" as="geometry"/></mxCell>`);
      continue;
    }
    const value = subtitle
      ? `&lt;b&gt;${esc(title)}&lt;/b&gt;&lt;div&gt;${esc(subtitle)}&lt;/div&gt;`
      : `&lt;b&gt;${esc(title)}&lt;/b&gt;`;
    const bs = state.blockStyles?.[b.moduleId];
    const bStyle = `rounded=1;whiteSpace=wrap;html=1;fillColor=#f4f6f8;strokeColor=${bs?.color ?? '#4a5058'};verticalAlign=top;spacingTop=4;`
      + (bs?.pattern === 'dashed' ? 'dashed=1;' : bs?.pattern === 'dotted' ? 'dashed=1;dashPattern=1 2;' : '');
    cells.push(
      `<mxCell id="${id}" value="${value}" style="${bStyle}" vertex="1" parent="1">`
      + `<mxGeometry x="${rect.x}" y="${rect.y}" width="${rect.w}" height="${rect.h}" as="geometry"/></mxCell>`);
    for (const pin of b.pins) {
      const labelSpot = pinLabelSpot(pin);
      const anchor = spotAnchor(rect, labelSpot);
      const pid = `p${seq++}`;
      const isBus = pin.members.length > 1;
      const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : ''}`;
      const wdt = 110;
      const px = labelSpot.edge === 'left' ? anchor.x + 6
        : labelSpot.edge === 'right' ? anchor.x - wdt - 6 : anchor.x - wdt / 2;
      const py = labelSpot.edge === 'top' ? rect.y + 44 : labelSpot.edge === 'bottom'
        ? rect.y + rect.h - 24 : anchor.y - 7;
      const align = labelSpot.edge === 'left' ? 'left' : labelSpot.edge === 'right' ? 'right' : 'center';
      cells.push(
        `<mxCell id="${pid}" value="${esc(label)}" style="text;html=1;align=${align};fontSize=10;${isBus ? 'fontStyle=1;' : ''}" vertex="1" parent="1">`
        + `<mxGeometry x="${px}" y="${py}" width="${wdt}" height="14" as="geometry"/></mxCell>`);
    }
  }
  for (const w of wires) {
    const src = blockCellId.get(w.fromBlock);
    const dst = blockCellId.get(w.toBlock);
    if (!src || !dst) continue;
    const label = wireLabel(state, w);
    const id = `e${seq++}`;
    const ws = state.wireStyles?.[w.id];
    const from = symbolPortForSignal(w.fromBlock, w.fromPin, w.fromGid, state);
    const to = symbolPortForSignal(w.toBlock, w.toPin, w.toGid, state);
    const anchorStyle = from
      ? `exitX=${from.port.x / from.symbol.width};exitY=${from.port.y / from.symbol.height};exitPerimeter=0;` : '';
    const targetStyle = to
      ? `entryX=${to.port.x / to.symbol.width};entryY=${to.port.y / to.symbol.height};entryPerimeter=0;` : '';
    const wStyle = 'edgeStyle=orthogonalEdgeStyle;rounded=0;jumpStyle=arc;jumpSize=6;html=1;fontSize=9;'
      + anchorStyle + targetStyle
      + (ws?.color ? `strokeColor=${ws.color};` : '')
      + (ws?.pattern === 'dashed' ? 'dashed=1;' : ws?.pattern === 'dotted' ? 'dashed=1;dashPattern=1 2;' : '');
    const wps = state.wireRoutes?.[w.id] ?? [];
    const geom = wps.length
      ? `<mxGeometry relative="1" as="geometry"><Array as="points">${wps.map(p => `<mxPoint x="${p.x}" y="${p.y}"/>`).join('')}</Array></mxGeometry>`
      : `<mxGeometry relative="1" as="geometry"/>`;
    cells.push(
      `<mxCell id="${id}" value="${esc(label)}" style="${wStyle}" edge="1" parent="1" source="${src}" target="${dst}">`
      + `${geom}</mxCell>`);
  }
  return `<mxfile host="app.diagrams.net"><diagram name="Block Diagram"><mxGraphModel><root>`
    + `<mxCell id="0"/><mxCell id="1" parent="0"/>${cells.join('')}`
    + `</root></mxGraphModel></diagram></mxfile>`;
}

export async function exportDiagramDrawio(state: DiagramState, wires: DiagramWire[]): Promise<void> {
  download('diagram.drawio', await buildDiagramDrawio(state, wires), 'application/xml');
}
