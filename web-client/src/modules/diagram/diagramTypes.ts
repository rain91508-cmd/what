/**
 * Block diagram state (see the Diagram tab).
 *
 * The diagram is a flat canvas of module blocks. Each block shows the
 * module instance's ports as IO pins on its perimeter; pins with several
 * member signals are buses. All state here is plain JSON so it can ride
 * the session save/restore (Grill 12: saved with the session, not in the
 * KDB).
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

export interface DiagramPin {
  id: string;
  members: DiagramPinMember[];
  /** Label derived from the members (common prefix for a bus, the signal
   *  name for a single). Recomputed when membership changes — unless the
   *  user renamed the pin (customName wins, Grill 12). */
  autoName: string;
  customName?: string;
  edge: DiagramEdge;
  /** Position along the edge, 0..1. */
  pos: number;
}

export interface DiagramBlock {
  moduleId: number;
  x: number;
  y: number;
  customName?: string;
  /** Name-label offset from its default spot above the block (Grill 11). */
  labelDx: number;
  labelDy: number;
  pins: DiagramPin[];
  /** Module id of this block's hierarchy-group root (Grill 9): a block
   *  drawn by inner extension inherits the extending block's group; any
   *  other block is its own root. Dragging is bounded by the group. */
  groupRoot: number;
}

export interface DiagramState {
  blocks: DiagramBlock[];
  seedModuleId: number | null;
  nextPinSeq: number;
}

export const EMPTY_DIAGRAM: DiagramState = { blocks: [], seedModuleId: null, nextPinSeq: 1 };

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
