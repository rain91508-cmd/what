import { PortDirection } from '../../types/kdb';
import { pinDisplayName, type DiagramBlock } from './diagramTypes';

/**
 * Shared geometry for the example CMOS gate-level library. The coordinates
 * are in the fixed symbol box: the canvas, wire router, SVG export and
 * draw.io export all consume these same named port anchors.
 */
export type SymbolEdge = 'left' | 'right' | 'top' | 'bottom';
export type SymbolTextAnchor = 'start' | 'middle' | 'end';

export interface SymbolPortAnchor {
  x: number;
  y: number;
  edge: SymbolEdge;
  /** End of the visible lead at the symbol body. */
  joinX: number;
  joinY: number;
  labelX: number;
  labelY: number;
  labelAnchor: SymbolTextAnchor;
}

export type SymbolPrimitive =
  | { kind: 'path'; d: string; fill?: string; stroke?: string; strokeWidth?: number }
  | { kind: 'rect'; x: number; y: number; width: number; height: number; rx?: number; fill?: string; stroke?: string; strokeWidth?: number }
  | { kind: 'circle'; cx: number; cy: number; r: number; fill?: string; stroke?: string; strokeWidth?: number }
  | { kind: 'line'; x1: number; y1: number; x2: number; y2: number; stroke?: string; strokeWidth?: number }
  | { kind: 'text'; x: number; y: number; text: string; fontSize: number; anchor?: SymbolTextAnchor; fill?: string; weight?: number };

export interface DiagramSymbolDescriptor {
  kind: 'buffer' | 'inverter' | 'nand' | 'nor' | 'dff' | 'dffsr';
  moduleNames: readonly string[];
  width: number;
  height: number;
  ports: Readonly<Record<string, SymbolPortAnchor>>;
  primitives: readonly SymbolPrimitive[];
}

const W = 156;
const H = 148;
const OUTLINE = '#c8cdd4';
const BODY = '#1f232a';
const LABEL = '#e6e9ee';

const leftPort = (y: number, joinX: number, labelY = y - 7): SymbolPortAnchor => ({
  x: 0, y, edge: 'left', joinX, joinY: y,
  labelX: 5, labelY, labelAnchor: 'start',
});
const rightPort = (y: number, joinX: number, labelY = y - 7): SymbolPortAnchor => ({
  x: W, y, edge: 'right', joinX, joinY: y,
  labelX: W - 5, labelY, labelAnchor: 'end',
});

const buffer: DiagramSymbolDescriptor = {
  kind: 'buffer', moduleNames: ['BUF', 'work@BUF'], width: W, height: H,
  ports: {
    A: leftPort(79, 38),
    Y: rightPort(79, 112),
  },
  primitives: [
    { kind: 'line', x1: 0, y1: 79, x2: 38, y2: 79 },
    { kind: 'path', d: 'M 38 50 L 38 108 L 112 79 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'line', x1: 112, y1: 79, x2: W, y2: 79 },
  ],
};

const inverter: DiagramSymbolDescriptor = {
  kind: 'inverter', moduleNames: ['NOT', 'work@NOT'], width: W, height: H,
  ports: {
    A: leftPort(79, 38),
    Y: rightPort(79, 120),
  },
  primitives: [
    { kind: 'line', x1: 0, y1: 79, x2: 38, y2: 79 },
    { kind: 'path', d: 'M 38 50 L 38 108 L 108 79 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'circle', cx: 114, cy: 79, r: 6, fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'line', x1: 120, y1: 79, x2: W, y2: 79 },
  ],
};

const nand: DiagramSymbolDescriptor = {
  kind: 'nand', moduleNames: ['NAND', 'work@NAND'], width: W, height: H,
  ports: {
    A: leftPort(65, 38),
    B: leftPort(93, 38),
    Y: rightPort(79, 111),
  },
  primitives: [
    { kind: 'line', x1: 0, y1: 65, x2: 38, y2: 65 },
    { kind: 'line', x1: 0, y1: 93, x2: 38, y2: 93 },
    { kind: 'path', d: 'M 38 50 L 70 50 A 29 29 0 0 1 70 108 L 38 108 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'circle', cx: 105, cy: 79, r: 6, fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'line', x1: 111, y1: 79, x2: W, y2: 79 },
  ],
};

const nor: DiagramSymbolDescriptor = {
  kind: 'nor', moduleNames: ['NOR', 'work@NOR'], width: W, height: H,
  ports: {
    A: leftPort(65, 45),
    B: leftPort(93, 45),
    Y: rightPort(79, 120),
  },
  primitives: [
    { kind: 'line', x1: 0, y1: 65, x2: 45, y2: 65 },
    { kind: 'line', x1: 0, y1: 93, x2: 45, y2: 93 },
    { kind: 'path', d: 'M 36 50 Q 62 79 36 108 Q 79 108 108 79 Q 79 50 36 50 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'circle', cx: 114, cy: 79, r: 6, fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
    { kind: 'line', x1: 120, y1: 79, x2: W, y2: 79 },
  ],
};

const dffPorts: Record<string, SymbolPortAnchor> = {
  D: leftPort(69, 42),
  C: leftPort(91, 42),
  Q: rightPort(69, 112),
};
const dffBody: SymbolPrimitive[] = [
  { kind: 'line', x1: 0, y1: 69, x2: 42, y2: 69 },
  { kind: 'line', x1: 0, y1: 91, x2: 42, y2: 91 },
  { kind: 'rect', x: 42, y: 51, width: 70, height: 56, fill: BODY, stroke: OUTLINE, strokeWidth: 2 },
  { kind: 'path', d: 'M 42 85 L 50 91 L 42 97 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 1.5 },
  { kind: 'line', x1: 112, y1: 69, x2: W, y2: 69 },
  { kind: 'text', x: 77, y: 82, text: 'DFF', fontSize: 14, anchor: 'middle', fill: LABEL, weight: 600 },
];
const dff: DiagramSymbolDescriptor = {
  kind: 'dff', moduleNames: ['DFF', 'work@DFF'], width: W, height: H,
  ports: dffPorts,
  primitives: dffBody,
};
const dffsr: DiagramSymbolDescriptor = {
  kind: 'dffsr', moduleNames: ['DFFSR', 'work@DFFSR'], width: W, height: H,
  ports: {
    ...dffPorts,
    S: {
      x: 77, y: 34, edge: 'top', joinX: 77, joinY: 51,
      labelX: 86, labelY: 46, labelAnchor: 'start',
    },
    R: {
      x: 77, y: H, edge: 'bottom', joinX: 77, joinY: 107,
      labelX: 86, labelY: H - 7, labelAnchor: 'start',
    },
  },
  primitives: [
    ...dffBody.filter(p => !(p.kind === 'text' && p.text === 'DFF')),
    { kind: 'line', x1: 77, y1: 34, x2: 77, y2: 51 },
    { kind: 'line', x1: 77, y1: 107, x2: 77, y2: H },
    { kind: 'text', x: 77, y: 82, text: 'DFFSR', fontSize: 12, anchor: 'middle', fill: LABEL, weight: 600 },
  ],
};

export const CMOS_SYMBOLS: readonly DiagramSymbolDescriptor[] = [
  buffer, inverter, nand, nor, dff, dffsr,
];

const descriptorByModuleName = new Map<string, DiagramSymbolDescriptor>(
  CMOS_SYMBOLS.flatMap(symbol => symbol.moduleNames.map(name => [name, symbol] as const)),
);

/** Exact definition-module-name lookup; no substring or instance-label matching. */
export function diagramSymbolForDefinitionName(name: string): DiagramSymbolDescriptor | null {
  return descriptorByModuleName.get(name) ?? null;
}

/** Compare the actual definition ports by name and direction against the cell contract. */
export function diagramSymbolPortsMatch(
  symbol: DiagramSymbolDescriptor,
  ports: readonly { name: string; direction: number }[],
  inputDirection: number,
  outputDirection: number,
): boolean {
  const actual = new Map(ports.map(port => [port.name, port.direction]));
  if (actual.size !== ports.length || actual.size !== Object.keys(symbol.ports).length) return false;
  for (const name of Object.keys(symbol.ports)) {
    const expected = name === 'Y' || name === 'Q' ? outputDirection : inputDirection;
    if (actual.get(name) !== expected) return false;
  }
  return true;
}

export interface SymbolPortLabel {
  portName: string;
  label: string;
  color?: string;
}

/** Port labels follow each visible signal member, so pin hide/rename state remains respected. */
export function diagramSymbolLabelsForBlock(
  block: DiagramBlock,
  symbol: DiagramSymbolDescriptor,
): SymbolPortLabel[] {
  const labels: SymbolPortLabel[] = [];
  for (const pin of block.pins) {
    for (const member of pin.members) {
      if (!symbol.ports[member.name]) continue;
      labels.push({
        portName: member.name,
        label: pin.members.length === 1 ? pinDisplayName(pin) : member.name,
        color: member.direction === PortDirection.INPUT ? '#58a6ff'
          : member.direction === PortDirection.OUTPUT ? '#f0a35e'
            : member.direction === PortDirection.INOUT ? '#b083f0' : '#888',
      });
    }
  }
  return labels;
}

function xmlText(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;').replace(/'/g, '&apos;');
}

/** Build SVG contents from the shared descriptor and visible port labels. */
export function diagramSymbolSvgContent(
  symbol: DiagramSymbolDescriptor,
  labels: readonly SymbolPortLabel[],
  title: string,
  stroke = OUTLINE,
  titleDx = 0,
  titleDy = 0,
  strokeDasharray?: string,
): string {
  const parts: string[] = [];
  parts.push(`<text x="${symbol.width / 2 + titleDx}" y="${17 + titleDy}" font-size="12.5" font-weight="600" fill="#111" text-anchor="middle">${xmlText(title)}</text>`);
  if (strokeDasharray) parts.push(`<g stroke-dasharray="${xmlText(strokeDasharray)}">`);
  for (const primitive of symbol.primitives) {
    if (primitive.kind === 'path') {
      parts.push(`<path d="${primitive.d}" fill="${primitive.fill ?? 'none'}" stroke="${stroke}" stroke-width="${primitive.strokeWidth ?? 2}"/>`);
    } else if (primitive.kind === 'rect') {
      parts.push(`<rect x="${primitive.x}" y="${primitive.y}" width="${primitive.width}" height="${primitive.height}"${primitive.rx ? ` rx="${primitive.rx}"` : ''} fill="${primitive.fill ?? 'none'}" stroke="${stroke}" stroke-width="${primitive.strokeWidth ?? 2}"/>`);
    } else if (primitive.kind === 'circle') {
      parts.push(`<circle cx="${primitive.cx}" cy="${primitive.cy}" r="${primitive.r}" fill="${primitive.fill ?? 'none'}" stroke="${stroke}" stroke-width="${primitive.strokeWidth ?? 2}"/>`);
    } else if (primitive.kind === 'line') {
      parts.push(`<line x1="${primitive.x1}" y1="${primitive.y1}" x2="${primitive.x2}" y2="${primitive.y2}" stroke="${stroke}" stroke-width="${primitive.strokeWidth ?? 2}"/>`);
    } else {
      parts.push(`<text x="${primitive.x}" y="${primitive.y}" font-size="${primitive.fontSize}"${primitive.anchor ? ` text-anchor="${primitive.anchor}"` : ''} font-weight="${primitive.weight ?? 400}" fill="${primitive.fill ?? LABEL}">${xmlText(primitive.text)}</text>`);
    }
  }
  if (strokeDasharray) parts.push('</g>');
  for (const label of labels) {
    const { portName } = label;
    const port = symbol.ports[portName];
    if (!port) continue;
    parts.push(`<circle cx="${port.x}" cy="${port.y}" r="4.6" fill="${label.color ?? '#888'}" stroke="#101216"/>`);
    parts.push(`<text x="${port.labelX}" y="${port.labelY}" font-size="10.5" fill="#222" text-anchor="${port.labelAnchor}">${xmlText(label.label)}</text>`);
  }
  return parts.join('');
}

/** Build a complete portable SVG image of the symbol, used by draw.io export. */
export function diagramSymbolSvg(
  symbol: DiagramSymbolDescriptor,
  labels: readonly SymbolPortLabel[],
  title: string,
  stroke = OUTLINE,
  titleDx = 0,
  titleDy = 0,
  strokeDasharray?: string,
): string {
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${symbol.width} ${symbol.height}" width="${symbol.width}" height="${symbol.height}">`
    + diagramSymbolSvgContent(symbol, labels, title, stroke, titleDx, titleDy, strokeDasharray)
    + '</svg>';
}
