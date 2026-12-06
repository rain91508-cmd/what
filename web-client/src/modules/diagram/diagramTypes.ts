/**
 * Block diagram state (see the Diagram tab).
 *
 * The diagram is a nested canvas of module blocks: a block drawn by
 * inner extension lives inside its parent block's rectangle (Issue-2
 * ruling: true nesting). Each block shows the module instance's ports
 * as IO pins on its perimeter; pins with several member signals are
 * buses. A bus carries one knob spot per direction class present
 * (Issue-4 ruling); the spots are independent positions, but dragging
 * any part of a bus moves all of its spots together.
 *
 * All state here is plain JSON so it can ride the session save/restore
 * (Grill 12: saved with the session, not in the KDB).
 */
import { PortDirection } from '../../types/kdb';

export interface DiagramPinMember {
  /** Global signal id of the member (instance-context id). */
  gid: number;
  name: string;
  direction: PortDirection;
  msb: number;
  lsb: number;
}

export type DiagramEdge = 'left' | 'right' | 'top' | 'bottom';

export interface PinSpot {
  // pos: absolute offset in px along the edge's pin segment,
  // measured from the segment's start corner (top for the vertical
  // edges, left for the horizontal ones). Round-10: spots used to
  // be 0..1 fractions of the segment; DiagramState.spotVersion
  // distinguishes the two (absent/1 = fractions, 2 = absolute).
  edge: DiagramEdge;
  /** Offset along the edge in px from the segment's start corner
   *  (round-10; older saves stored a 0..1 fraction — see
   *  DiagramState.spotVersion). */
  pos: number;
}

export interface DiagramPin {
  id: string;
  members: DiagramPinMember[];
  /** Label derived from the members (common prefix for a bus, the signal
   *  name for a single). Recomputed when membership changes — unless the
   *  user renamed the pin (customName wins, Grill 12). */
  autoName: string;
  customName?: string;
  /** Knob position per direction class present in the pin. A pin's
   *  label sits at its first direction's spot. */
  spots: Partial<Record<PortDirection, PinSpot>>;
}

export interface DiagramBlock {
  moduleId: number;
  x: number;
  y: number;
  /** User-resized rectangle size (Issue-3 ruling). When absent, the
   *  size is derived from the block's pins; a container's derived size
   *  always grows to enclose its children. */
  w?: number;
  h?: number;
  customName?: string;
  /** Name-label offset from its default spot (Grill 11). */
  labelDx: number;
  labelDy: number;
  pins: DiagramPin[];
  /** IOs the user hid (Issue-5 ruling): removed from `pins`, restorable
   *  from the selected block's hidden list. */
  hiddenPins: DiagramPin[];
  /** Module id of the block this block is nested inside, or null when
   *  the block sits on the canvas. Set by the extension that drew the
   *  block (inner extension nests into the extender; outer extension
   *  wraps the extender in its new parent). */
  parentId: number | null;
  /** Legacy Grill-9 group root, kept so older saved sessions parse;
   *  unused since nesting landed. */
  groupRoot: number;
}

/** User-chosen line style (Round-4 ruling: line style is decoration set
 *  from the right-click menu — nothing is dashed automatically). */
export type DiagramLinePattern = 'solid' | 'dashed' | 'dotted';

export interface DiagramObjectStyle {
  pattern?: DiagramLinePattern;
  color?: string;
}

/** Colours offered by the right-click style menu (plus "default"). */
export const DIAGRAM_STYLE_COLORS = [
  '#f85149', '#f0a35e', '#e3b341', '#3fb950', '#58a6ff', '#bc8cff', '#f778ba',
];

export interface DiagramState {
  blocks: DiagramBlock[];
  seedModuleId: number | null;
  nextPinSeq: number;
  /** Ids of wires the user hid (Issue-5 ruling), restorable from the
   *  selected block's hidden list. */
  hiddenWires: string[];
  /** Module ids of sub-blocks the user hid from the parent block's
   *  sub-block panel (Round 23, Thread B, ruled (a): the whole
   *  subtree and its wires hide with it; the parent keeps its
   *  size). Absent = nothing hidden (pre-round-23 saves). */
  hiddenBlocks?: number[];
  /** Connection pairs ("minGid:maxGid") the user has chosen to
   *  draw, added by extension actions only (Round-7 Thread-A ruling
   *  (a): a block's wires are NOT all drawn when it is drawn — only
   *  the clicked IO's connections are). Absent = a diagram saved
   *  before this rule existed: all connections are derived, and the
   *  first extension snapshots them into an explicit set. */
  shownConns?: string[];
  /** Custom wire labels by wire id (Issue-5 ruling: edge names are
   *  editable in place and sticky). */
  wireNames: Record<string, string>;
  /** User-chosen block border styles by module id (Round-4 ruling:
   *  right-click menu; saved with the diagram in the session). */
  blockStyles: Record<number, DiagramObjectStyle>;
  /** User-chosen wire styles by wire id (Round-4 ruling). */
  wireStyles: Record<string, DiagramObjectStyle>;
  /** User-placed turn points per wire id, in canvas coordinates
   *  (Round-5 ruling (b): manual wire routing). */
  wireRoutes: Record<string, { x: number; y: number }[]>;
  /** Pin-spot encoding: absent/1 = 0..1 fractions (pre-round-10
   *  saves), 2 = absolute px offsets. normalizeDiagramState
   *  migrates old states. */
  spotVersion?: number;
}

export const EMPTY_DIAGRAM: DiagramState = {
  blocks: [], seedModuleId: null, nextPinSeq: 1, hiddenWires: [], hiddenBlocks: [], wireNames: {},
  blockStyles: {}, wireStyles: {}, wireRoutes: {}, spotVersion: 2,
};

export function pinDisplayName(pin: DiagramPin): string {
  return pin.customName ?? pin.autoName;
}

export function pinDirections(pin: DiagramPin): PortDirection[] {
  const out: PortDirection[] = [];
  for (const d of [PortDirection.INPUT, PortDirection.OUTPUT, PortDirection.INOUT]) {
    if (pin.members.some(m => m.direction === d)) out.push(d);
  }
  return out;
}

/** The spot a direction's knob occupies; falls back to the first spot. */
export function pinSpot(pin: DiagramPin, dir: PortDirection): PinSpot {
  const s = pin.spots[dir];
  if (s) return s;
  for (const d of pinDirections(pin)) {
    const s2 = pin.spots[d];
    if (s2) return s2;
  }
  return { edge: 'left', pos: 0.5 };
}

/** The spot the pin's label sits at (its first direction's spot). */
export function pinLabelSpot(pin: DiagramPin): PinSpot {
  const dirs = pinDirections(pin);
  return pinSpot(pin, dirs[0] ?? PortDirection.INPUT);
}
