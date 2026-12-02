/**
 * Diagram export (Grill 13): drawio XML (editable shapes + connectors)
 * and SVG (static snapshot), covering the whole diagram as arranged.
 */
import { PortDirection } from '../../types/kdb';
import { kdbManager } from '../knowledge/kdbManager';
import { DiagramState, pinDisplayName, pinDirections } from './diagramTypes';
import { BLOCK_W, blockHeight, pinPoint, type DiagramWire } from './diagramModel';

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

function bounds(state: DiagramState): { x: number; y: number; w: number; h: number } {
  if (state.blocks.length === 0) return { x: 0, y: 0, w: 400, h: 200 };
  const minX = Math.min(...state.blocks.map(b => b.x)) - 30;
  const minY = Math.min(...state.blocks.map(b => b.y)) - 30;
  const maxX = Math.max(...state.blocks.map(b => b.x + BLOCK_W)) + 30;
  const maxY = Math.max(...state.blocks.map(b => b.y + blockHeight(b))) + 30;
  return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
}

const KNOB_COLORS: Record<number, string> = {
  [PortDirection.INPUT]: '#58a6ff',
  [PortDirection.OUTPUT]: '#f0a35e',
  [PortDirection.INOUT]: '#b083f0',
};

export function exportDiagramSvg(state: DiagramState, wires: DiagramWire[]): void {
  const bb = bounds(state);
  const byId = new Map(state.blocks.map(b => [b.moduleId, b]));
  const parts: string[] = [];
  parts.push(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="${bb.x} ${bb.y} ${bb.w} ${bb.h}" width="${bb.w}" height="${bb.h}">`);
  parts.push(`<rect x="${bb.x}" y="${bb.y}" width="${bb.w}" height="${bb.h}" fill="#ffffff"/>`);
  for (const w of wires) {
    const fb = byId.get(w.fromBlock);
    const tb = byId.get(w.toBlock);
    if (!fb || !tb) continue;
    const fp = fb.pins.find(p => p.id === w.fromPin);
    if (!fp) continue;
    const a = pinPoint(fb, fp);
    let bx: number, by: number;
    if (w.toPin) {
      const tp = tb.pins.find(p => p.id === w.toPin);
      if (!tp) continue;
      const t = pinPoint(tb, tp);
      bx = t.x; by = t.y;
    } else {
      bx = a.x < tb.x + BLOCK_W / 2 ? tb.x : tb.x + BLOCK_W;
      by = Math.min(tb.y + blockHeight(tb) - 10, Math.max(tb.y + 10, a.y));
    }
    const d = Math.max(26, Math.min(130, Math.hypot(bx - a.x, by - a.y) * 0.4));
    const aDir = fp.edge === 'left' ? -1 : 1;
    parts.push(`<path d="M ${a.x} ${a.y} C ${a.x + aDir * d} ${a.y}, ${bx - aDir * d} ${by}, ${bx} ${by}" fill="none" stroke="#666" stroke-width="1.4"${w.netName ? ' stroke-dasharray="5 4"' : ''}/>`);
    if (w.netName) {
      parts.push(`<text x="${(a.x + bx) / 2}" y="${(a.y + by) / 2 - 3}" font-size="9" fill="#888" text-anchor="middle">${esc(w.netName)}</text>`);
    }
  }
  for (const b of state.blocks) {
    const h = blockHeight(b);
    const { title, subtitle } = blockTitle(state, b.moduleId);
    parts.push(`<rect x="${b.x}" y="${b.y}" width="${BLOCK_W}" height="${h}" rx="6" fill="#f4f6f8" stroke="#4a5058"/>`);
    parts.push(`<text x="${b.x + BLOCK_W / 2 + b.labelDx}" y="${b.y + 17 + b.labelDy}" font-size="12.5" font-weight="600" fill="#111" text-anchor="middle">${esc(title)}</text>`);
    if (subtitle) {
      parts.push(`<text x="${b.x + BLOCK_W / 2 + b.labelDx}" y="${b.y + 31 + b.labelDy}" font-size="10" fill="#666" text-anchor="middle">${esc(subtitle)}</text>`);
    }
    parts.push(`<line x1="${b.x}" y1="${b.y + 42}" x2="${b.x + BLOCK_W}" y2="${b.y + 42}" stroke="#ccc"/>`);
    for (const pin of b.pins) {
      const anchor = pinPoint(b, pin);
      const isBus = pin.members.length > 1;
      const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : ''}`;
      const lx = pin.edge === 'left' ? b.x + 11 : pin.edge === 'right' ? b.x + BLOCK_W - 11 : anchor.x;
      const ly = pin.edge === 'top' ? b.y + 56 : pin.edge === 'bottom' ? b.y + h - 12 : anchor.y + 3.5;
      const anch = pin.edge === 'left' ? 'start' : pin.edge === 'right' ? 'end' : 'middle';
      parts.push(`<text x="${lx}" y="${ly}" font-size="10.5" fill="#222" text-anchor="${anch}"${isBus ? ' font-weight="600"' : ''}>${esc(label)}</text>`);
      const dirs = pinDirections(pin);
      dirs.forEach((dir, i) => {
        const off = (i - (dirs.length - 1) / 2) * 13;
        const cx = anchor.x + (pin.edge === 'top' || pin.edge === 'bottom' ? off : 0);
        const cy = anchor.y + (pin.edge === 'left' || pin.edge === 'right' ? off : 0);
        parts.push(`<circle cx="${cx}" cy="${cy}" r="4.6" fill="${KNOB_COLORS[dir]}" stroke="#101216"/>`);
      });
    }
  }
  parts.push('</svg>');
  download('diagram.svg', parts.join('\n'), 'image/svg+xml');
}

export function exportDiagramDrawio(state: DiagramState, wires: DiagramWire[]): void {
  const cells: string[] = [];
  let seq = 2;
  const blockCellId = new Map<number, string>();
  for (const b of state.blocks) {
    const id = `b${seq++}`;
    blockCellId.set(b.moduleId, id);
    const { title, subtitle } = blockTitle(state, b.moduleId);
    const value = subtitle
      ? `&lt;b&gt;${esc(title)}&lt;/b&gt;&lt;div&gt;${esc(subtitle)}&lt;/div&gt;`
      : `&lt;b&gt;${esc(title)}&lt;/b&gt;`;
    cells.push(
      `<mxCell id="${id}" value="${value}" style="rounded=1;whiteSpace=wrap;html=1;fillColor=#f4f6f8;strokeColor=#4a5058;verticalAlign=top;spacingTop=4;" vertex="1" parent="1">` +
      `<mxGeometry x="${b.x}" y="${b.y}" width="${BLOCK_W}" height="${blockHeight(b)}" as="geometry"/></mxCell>`);
    // Pin labels as small text vertices pinned to the block's sides.
    for (const pin of b.pins) {
      const anchor = pinPoint(b, pin);
      const pid = `p${seq++}`;
      const isBus = pin.members.length > 1;
      const label = `${pinDisplayName(pin)}${isBus ? ` ×${pin.members.length}` : ''}`;
      const wdt = 110;
      const px = pin.edge === 'left' ? anchor.x + 6
        : pin.edge === 'right' ? anchor.x - wdt - 6 : anchor.x - wdt / 2;
      const py = pin.edge === 'top' ? b.y + 44 : pin.edge === 'bottom'
        ? b.y + blockHeight(b) - 24 : anchor.y - 7;
      const align = pin.edge === 'left' ? 'left' : pin.edge === 'right' ? 'right' : 'center';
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
    const label = w.netName ?? (fp ? pinDisplayName(fp) : '');
    const id = `e${seq++}`;
    cells.push(
      `<mxCell id="${id}" value="${esc(label)}" style="edgeStyle=orthogonalEdgeStyle;rounded=0;html=1;fontSize=9;${w.netName ? 'dashed=1;' : ''}" edge="1" parent="1" source="${src}" target="${dst}">` +
      `<mxGeometry relative="1" as="geometry"/></mxCell>`);
  }
  const xml = `<mxfile host="app.diagrams.net"><diagram name="Block Diagram"><mxGraphModel><root>` +
    `<mxCell id="0"/><mxCell id="1" parent="0"/>${cells.join('')}</root></mxGraphModel></diagram></mxfile>`;
  download('diagram.drawio', xml, 'application/xml');
}
