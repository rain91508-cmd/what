/**
 * Diagram export (Grill 13): drawio XML (editable shapes + connectors)
 * and SVG (static snapshot), covering the whole diagram as arranged —
 * nested blocks with their effective (grown-to-fit) rectangles, hidden
 * IOs and wires omitted, custom wire names honoured.
 */
import { PortDirection } from '../../types/kdb';
import { kdbManager } from '../knowledge/kdbManager';
import {
  DiagramState, pinDisplayName, pinDirections, pinSpot, pinLabelSpot,
} from './diagramTypes';
import {
  computeRects, pinPoint, spotAnchor, blockDepth, type DiagramWire, type Rect,
} from './diagramModel';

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
  return state.wireNames[w.id] ?? w.netName ?? '';
}

function wireEndpoints(
  state: DiagramState, rects: Map<number, Rect>, w: DiagramWire,
): { a: { x: number; y: number }; b: { x: number; y: number } } | null {
  const byId = new Map(state.blocks.map(b => [b.moduleId, b]));
  const fb = byId.get(w.fromBlock);
  const tb = byId.get(w.toBlock);
  const fr = rects.get(w.fromBlock);
  const tr = rects.get(w.toBlock);
  if (!fb || !tb || !fr || !tr) return null;
  const fp = fb.pins.find(p => p.id === w.fromPin);
  if (!fp) return null;
  const a = pinPoint(fr, fp, w.fromDir);
  if (w.toPin) {
    const tp = tb.pins.find(p => p.id === w.toPin);
    if (!tp) return null;
    return { a, b: pinPoint(tr, tp, w.toDir) };
  }
  const bx = a.x < tr.x + tr.w / 2 ? tr.x : tr.x + tr.w;
  const by = Math.min(tr.y + tr.h - 10, Math.max(tr.y + 10, a.y));
  return { a, b: { x: bx, y: by } };
}

const KNOB_COLORS: Record<number, string> = {
  [PortDirection.INPUT]: '#58a6ff',
  [PortDirection.OUTPUT]: '#f0a35e',
  [PortDirection.INOUT]: '#b083f0',
};

export function exportDiagramSvg(state: DiagramState, wires: DiagramWire[]): void {
  const rects = computeRects(state.blocks);
  const bb = bounds(state, rects);
  const parts: string[] = [];
  parts.push(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="${bb.x} ${bb.y} ${bb.w} ${bb.h}" width="${bb.w}" height="${bb.h}">`);
  parts.push(`<rect x="${bb.x}" y="${bb.y}" width="${bb.w}" height="${bb.h}" fill="#ffffff"/>`);
  for (const b of sortedBlocks(state)) {
    const rect = rects.get(b.moduleId);
    if (!rect) continue;
    const { title, subtitle } = blockTitle(state, b.moduleId);
    parts.push(`<rect x="${rect.x}" y="${rect.y}" width="${rect.w}" height="${rect.h}" rx="6" fill="#f4f6f8" stroke="#4a5058"/>`);
    parts.push(`<text x="${rect.x + rect.w / 2 + b.labelDx}" y="${rect.y + 17 + b.labelDy}" font-size="12.5" font-weight="600" fill="#111" text-anchor="middle">${esc(title)}</text>`);
    if (subtitle) {
      parts.push(`<text x="${rect.x + rect.w / 2 + b.labelDx}" y="${rect.y + 31 + b.labelDy}" font-size="10" fill="#666" text-anchor="middle">${esc(subtitle)}</text>`);
    }
    parts.push(`<line x1="${rect.x}" y1="${rect.y + 42}" x2="${rect.x + rect.w}" y2="${rect.y + 42}" stroke="#ccc"/>`);
  }
  for (const w of wires) {
    const ep = wireEndpoints(state, rects, w);
    if (!ep) continue;
    const { a, b } = ep;
    const d = Math.max(26, Math.min(130, Math.hypot(b.x - a.x, b.y - a.y) * 0.4));
    parts.push(`<path d="M ${a.x} ${a.y} C ${a.x + d} ${a.y}, ${b.x - d} ${b.y}, ${b.x} ${b.y}" fill="none" stroke="#666" stroke-width="1.4"${w.netName ? ' stroke-dasharray="5 4"' : ''}/>`);
    const label = wireLabel(state, w);
    if (label) {
      parts.push(`<text x="${(a.x + b.x) / 2}" y="${(a.y + b.y) / 2 - 3}" font-size="9" fill="#888" text-anchor="middle">${esc(label)}</text>`);
    }
  }
  for (const b of sortedBlocks(state)) {
    const rect = rects.get(b.moduleId);
    if (!rect) continue;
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
  download('diagram.svg', parts.join('\n'), 'image/svg+xml');
}

export function exportDiagramDrawio(state: DiagramState, wires: DiagramWire[]): void {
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
    const value = subtitle
      ? `&lt;b&gt;${esc(title)}&lt;/b&gt;&lt;div&gt;${esc(subtitle)}&lt;/div&gt;`
      : `&lt;b&gt;${esc(title)}&lt;/b&gt;`;
    cells.push(
      `<mxCell id="${id}" value="${value}" style="rounded=1;whiteSpace=wrap;html=1;fillColor=#f4f6f8;strokeColor=#4a5058;verticalAlign=top;spacingTop=4;" vertex="1" parent="1">` +
      `<mxGeometry x="${rect.x}" y="${rect.y}" width="${rect.w}" height="${rect.h}" as="geometry"/></mxCell>`);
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
        `<mxCell id="${pid}" value="${esc(label)}" style="text;html=1;align=${align};fontSize=10;${isBus ? 'fontStyle=1;' : ''}" vertex="1" parent="1">` +
        `<mxGeometry x="${px}" y="${py}" width="${wdt}" height="14" as="geometry"/></mxCell>`);
    }
  }
  const byId = new Map(state.blocks.map(b => [b.moduleId, b]));
  for (const w of wires) {
    const src = blockCellId.get(w.fromBlock);
    const dst = blockCellId.get(w.toBlock);
    if (!src || !dst) continue;
    const fb = byId.get(w.fromBlock);
    const fp = fb?.pins.find(p => p.id === w.fromPin);
    const label = wireLabel(state, w) || (fp ? pinDisplayName(fp) : '');
    const id = `e${seq++}`;
    cells.push(
      `<mxCell id="${id}" value="${esc(label)}" style="edgeStyle=orthogonalEdgeStyle;rounded=0;html=1;fontSize=9;${w.netName ? 'dashed=1;' : ''}" edge="1" parent="1" source="${src}" target="${dst}">` +
      `<mxGeometry relative="1" as="geometry"/></mxCell>`);
  }
  const xml = `<mxfile host="app.diagrams.net"><diagram name="Block Diagram"><mxGraphModel><root>` +
    `<mxCell id="0"/><mxCell id="1" parent="0"/>${cells.join('')}</root></mxGraphModel></diagram></mxfile>`;
  download('diagram.drawio', xml, 'application/xml');
}
