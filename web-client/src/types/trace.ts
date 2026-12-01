// ============================================
// Trace Types - Trace tab groups (path tracing results)
// ============================================

import type { DriverKind } from './kdb';

/** A node of the shared-prefix path trie shown in the Trace tab. */
export interface TraceTrieNode {
  gid: number;
  name: string;
  line: number;
  kind: DriverKind;
  edgeTriggered: boolean;
  /** The edge into this node is a flop (sequential) crossing. */
  sequential: boolean;
  stage: number;
  /** Paths passing through this node (0 for explored-only flop branches). */
  through: number;
  /** Paths ending at this node (the target). */
  endsHere: number;
  children: TraceTrieNode[];
  /** Stage-limit blocks hanging off this node. */
  flopLeaves: Array<{ gid: number; name: string; line: number }>;
}

export interface TraceGroup {
  id: string;
  fromGid: number;
  toGid: number;
  fromName: string;
  toName: string;
  maxStages: number;
  mode: 'shortest' | 'all';
  found: boolean;
  /** Number of distinct paths found (1 for a found shortest trace). */
  pathCount: number;
  truncated: boolean;
  exploredNodes: number;
  stagesCrossed: number;
  trie: TraceTrieNode | null;
  /** Final-frontier boundary hits when no path was found. */
  boundary: Array<{ gid: number; name: string; fromName: string; line: number }>;
  /** Combinational loops in the explored cone (signal names per cycle). */
  loops: string[][];
  sawKindData: boolean;
  isExpanded: boolean;
  createdAt: number;
}
