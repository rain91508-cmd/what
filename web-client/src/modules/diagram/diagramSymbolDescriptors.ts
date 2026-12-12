import { PortDirection } from '../../types/kdb';
import { pinDisplayName, type DiagramBlock } from './diagramTypes';

/**
 * Shared geometry for the example CMOS gate-level library. Coordinates are
 * compact and fixed: canvas wires and both exports use the exact outline
 * contact points in these descriptors.
 */
export type SymbolEdge = 'left' | 'right' | 'top' | 'bottom';
export type SymbolTextAnchor = 'start' | 'middle' | 'end';

export interface SymbolPortAnchor {
  x: number;
  y: number;
  edge: SymbolEdge;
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

// One quarter of the original symbol footprint (156 x 148 px), rounded to a
// compact 40 x 40 px box. Text labels remain readable at normal canvas zoom.
const W = 40;
const H = 40;
const OUTLINE = '#c8cdd4';
const BODY = '#1f232a';
const LABEL = '#e6e9ee';
const STROKE = 1.5;

const leftPort = (x: number, y: number, labelY = y + 3): SymbolPortAnchor => ({
  x, y, edge: 'left', labelX: x - 3, labelY, labelAnchor: 'end',
});
const rightPort = (x: number, y: number, labelY = y + 3): SymbolPortAnchor => ({
  x, y, edge: 'right', labelX: x + 3, labelY, labelAnchor: 'start',
});

const buffer: DiagramSymbolDescriptor = {
  kind: 'buffer', moduleNames: ['BUF', 'work@BUF'], width: W, height: H,
  ports: {
    A: leftPort(12, 22),
    Y: rightPort(32, 22),
  },
  // Contacts sit at the triangle's vertical edge and pointed output tip.
  primitives: [
    { kind: 'path', d: 'M 12 12 L 12 32 L 32 22 Z', fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
  ],
};

const inverter: DiagramSymbolDescriptor = {
  kind: 'inverter', moduleNames: ['NOT', 'work@NOT'], width: W, height: H,
  ports: {
    A: leftPort(12, 22),
    Y: rightPort(33.2, 22),
  },
  primitives: [
    { kind: 'path', d: 'M 12 12 L 12 32 L 28.8 22 Z', fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
    { kind: 'circle', cx: 31, cy: 22, r: 2.2, fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
  ],
};

const nand: DiagramSymbolDescriptor = {
  kind: 'nand', moduleNames: ['NAND', 'work@NAND'], width: W, height: H,
  ports: {
    A: leftPort(12, 17),
    B: leftPort(12, 27),
    Y: rightPort(33.4, 22),
  },
  primitives: [
    { kind: 'path', d: 'M 12 12 L 19 12 A 10 10 0 0 1 19 32 L 12 32 Z', fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
    { kind: 'circle', cx: 31.2, cy: 22, r: 2.2, fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
  ],
};

const nor: DiagramSymbolDescriptor = {
  kind: 'nor', moduleNames: ['NOR', 'work@NOR'], width: W, height: H,
  ports: {
    // On the left quadratic, y=17 and y=27 both meet x=14.25 exactly.
    A: leftPort(14.25, 17),
    B: leftPort(14.25, 27),
    Y: rightPort(35.2, 22),
  },
  primitives: [
    { kind: 'path', d: 'M 12 12 Q 18 22 12 32 Q 25 32 31 22 Q 25 12 12 12 Z', fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
    { kind: 'circle', cx: 33, cy: 22, r: 2.2, fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
  ],
};

const dffPorts: Record<string, SymbolPortAnchor> = {
  D: leftPort(12, 18),
  C: leftPort(12, 26),
  Q: rightPort(32, 18),
};
const dffBody: SymbolPrimitive[] = [
  { kind: 'rect', x: 12, y: 12, width: 20, height: 20, fill: BODY, stroke: OUTLINE, strokeWidth: STROKE },
  // Clock-edge notch is drawn inside the body; it is not an external lead.
  { kind: 'path', d: 'M 12 23 L 16 26 L 12 29 Z', fill: BODY, stroke: OUTLINE, strokeWidth: 1.1 },
  { kind: 'text', x: 22, y: 24, text: 'DFF', fontSize: 6.5, anchor: 'middle', fill: LABEL, weight: 600 },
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
      x: 22, y: 12, edge: 'top',
      labelX: 25, labelY: 11, labelAnchor: 'start',
    },
    R: {
      x: 22, y: 32, edge: 'bottom',
      labelX: 25, labelY: 39, labelAnchor: 'start',
    },
  },
  primitives: [
    ...dffBody.filter(p => !(p.kind === 'text' && p.text === 'DFF')),
    { kind: 'text', x: 22, y: 24, text: 'DFFSR', fontSize: 5.5, anchor: 'middle', fill: LABEL, weight: 600 },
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
  parts.push(`<text x="${symbol.width / 2 + titleDx}" y="${8 + titleDy}" font-size="8.5" font-weight="600" fill="#111" text-anchor="middle">${xmlText(title)}</text>`);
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
    parts.push(`<circle cx="${port.x}" cy="${port.y}" r="2.8" fill="${label.color ?? '#888'}" stroke="#101216" stroke-width="0.7"/>`);
    parts.push(`<text x="${port.labelX}" y="${port.labelY}" font-size="8.5" fill="#222" text-anchor="${port.labelAnchor}">${xmlText(label.label)}</text>`);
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
