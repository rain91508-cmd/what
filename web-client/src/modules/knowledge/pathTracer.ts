// ============================================
// Path Tracer - A->B signal path finding over the loads CSR graph
// ============================================
//
// Pure function over flat typed arrays (the OPFS loads.bin + loads-index.bin
// layout), so it can be unit-tested outside the browser and, if profiling
// ever demands it, ported to Wasm with the buffers unchanged.
//
// Graph model: nodes are signal instances. The loads CSR gives, for each
// node U, the signals V that read U (data flows U -> V). Each load record
// carries the kind + edge-triggered flag of V's assignment that reads U
// (copied from the dual driver record when the load index was built).
//
// An edge is SEQUENTIAL (a flop boundary) iff kind == NONBLOCKING and
// edgeTriggered. Everything else is combinational; edges from pre-kind
// KDBs (kind == UNKNOWN) are treated as combinational because sequentiality
// cannot be proven.
//
// Search: breadth-first (shortest path in hops) per stage. A stage is one
// combinational cone: sequential edges are not traversed, their far ends
// are recorded as boundary hits. With maxStages > 1 the search continues
// into the next stage seeded from the previous stage's boundary hits
// (STA-style register-to-register segments, chained).
//
// Loop detection: iterative three-colour DFS over the combinational edges
// of the explored cones. An edge into a grey (on-stack) node is a back
// edge; the cycle is recovered by walking DFS parents. This finds the
// combinational loops a trace can actually run into; a whole-design audit
// would use Tarjan SCC over the same CSR instead.

import { DriverKind } from '../../types/kdb';

export interface TraceGraph {
  signalCount: number;
  /** loads-index.bin: per signal, loadStart u32 @ i*8, loadCount u32 @ i*8+4. */
  loadsIndex: DataView;
  /** loads.bin: 14-byte records: target u64 @0, line u32 @8, kind u8 @12, edge u8 @13. */
  loads: DataView;
}

export interface TraceHop {
  /** The signal this hop lands on. */
  gid: number;
  /** Assignment line of the edge into this signal (0 for the start node). */
  line: number;
  /** DriverKind of the edge into this signal (Unknown for the start node). */
  kind: DriverKind;
  edgeTriggered: boolean;
  /** Stage (combinational segment) this hop belongs to; increments after each flop crossing. */
  stage: number;
  /** True when the edge into this signal is the sequential (flop) crossing. */
  sequential: boolean;
}

export interface BoundaryHit {
  /** The flop-side signal that blocked expansion. */
  gid: number;
  /** The combinational-side signal that drives it. */
  fromGid: number;
  line: number;
  /** Stage at whose frontier this hit was recorded. */
  stage: number;
}

export interface TraceResult {
  found: boolean;
  /** Start..target inclusive, when found. */
  path: TraceHop[];
  /** Number of flop crossings in the found path (0 when not found). */
  stagesCrossed: number;
  /** Combinational nodes visited across all stages. */
  exploredNodes: number;
  /** Boundary hits at the final frontier (where expansion stopped). */
  boundaryHits: BoundaryHit[];
  /** Distinct combinational cycles found in the explored cones (node gids, first == last not repeated). */
  loops: number[][];
  /** True when a cap stopped the search or the loop scan early. */
  truncated: boolean;
  /** True when at least one traversed edge carried kind data (regenerated KDB). */
  sawKindData: boolean;
}

export interface TraceOptions {
  /** Stages the search may span: 1 = stop at the first flop boundary. */
  maxStages?: number;
  /** Cap on distinct loops reported. */
  maxLoops?: number;
  /** Cap on nodes explored per stage (UI-thread protection). */
  maxExploredPerStage?: number;
}

const LOAD_RECORD_SIZE = 14;

export interface FlopLeaf {
  /** Gid path from the trace source to the node whose expansion was blocked. */
  prefix: number[];
  /** The flop-side signal on the far side of the blocking sequential edge. */
  flopGid: number;
  line: number;
}

export interface AllPathsResult {
  /** Every simple (node-non-repeating) path found, start..target inclusive. */
  paths: TraceHop[][];
  /** True when maxPaths, maxHops, or the edge-visit budget cut the enumeration. */
  truncated: boolean;
  /** Distinct nodes entered during the enumeration. */
  exploredNodes: number;
  /** Stage-limit blocks encountered (deduped by prefix + flop). */
  flopLeaves: FlopLeaf[];
  sawKindData: boolean;
}

export interface AllPathsOptions {
  maxStages?: number;
  maxPaths?: number;
  maxHops?: number;
  maxEdgeVisits?: number;
}

/**
 * Enumerate all simple paths from `from` to `to` by iterative DFS with an
 * on-path set. Parallel load records to the same target (a signal read at
 * several statements) count as ONE branch: paths are node sequences.
 * Sequential edges follow the same stage rule as the BFS: crossing costs
 * one stage; at the stage limit the branch ends in a flop leaf.
 */
export function traceAllPaths(graph: TraceGraph, from: number, to: number, options: AllPathsOptions = {}): AllPathsResult {
  const maxStages = Math.max(1, options.maxStages ?? 1);
  const maxPaths = options.maxPaths ?? 100;
  const maxHops = options.maxHops ?? 64;
  const maxEdgeVisits = options.maxEdgeVisits ?? 2_000_000;
  const n = graph.signalCount;
  const idx = graph.loadsIndex;
  const loads = graph.loads;
  const result: AllPathsResult = { paths: [], truncated: false, exploredNodes: 0, flopLeaves: [], sawKindData: false };
  if (from < 0 || to < 0 || from >= n || to >= n) return result;
  if (from === to) {
    result.paths = [[{ gid: from, line: 0, kind: DriverKind.Unknown, edgeTriggered: false, stage: 0, sequential: false }]];
    return result;
  }
  const loadStart = (gid: number) => idx.getUint32(gid * 8, true);
  const loadCount = (gid: number) => idx.getUint32(gid * 8 + 4, true);

  const onPath = new Uint8Array(n);
  const everEntered = new Uint8Array(n);
  const hopStack: TraceHop[] = [{ gid: from, line: 0, kind: DriverKind.Unknown, edgeTriggered: false, stage: 0, sequential: false }];
  const flopKeys = new Set<string>();
  let edgeVisits = 0;
  let aborted = false;

  interface Frame { node: number; nextEdge: number; stage: number; seenTargets: Set<number> }
  const stack: Frame[] = [{ node: from, nextEdge: 0, stage: 0, seenTargets: new Set() }];
  onPath[from] = 1;
  everEntered[from] = 1;
  result.exploredNodes = 1;

  while (stack.length > 0 && !aborted) {
    const frame = stack[stack.length - 1];
    const u = frame.node;
    const start = loadStart(u);
    const count = loadCount(u);
    if (frame.nextEdge >= count) {
      stack.pop();
      hopStack.pop();
      onPath[u] = 0;
      continue;
    }
    const i = frame.nextEdge++;
    if (++edgeVisits > maxEdgeVisits) { result.truncated = true; break; }
    const off = (start + i) * LOAD_RECORD_SIZE;
    const v = loads.getUint32(off, true);
    if (frame.seenTargets.has(v)) continue;
    frame.seenTargets.add(v);
    const line = loads.getUint32(off + 8, true);
    const kind = loads.getUint8(off + 12) as DriverKind;
    const edge = loads.getUint8(off + 13) === 1;
    if (kind !== DriverKind.Unknown) result.sawKindData = true;
    const seq = isSequential(kind, edge);
    if (seq && frame.stage + 1 >= maxStages) {
      const prefix = hopStack.map(h => h.gid);
      const key = prefix.join(',') + '>' + v;
      if (!flopKeys.has(key)) {
        flopKeys.add(key);
        result.flopLeaves.push({ prefix, flopGid: v, line });
      }
      continue;
    }
    if (onPath[v]) continue;
    const depth = hopStack.length; // edges the extended path would have
    if (depth > maxHops) { result.truncated = true; continue; }
    const hop: TraceHop = {
      gid: v, line, kind, edgeTriggered: edge,
      stage: seq ? frame.stage + 1 : frame.stage,
      sequential: seq,
    };
    if (v === to) {
      result.paths.push([...hopStack, hop]);
      if (result.paths.length >= maxPaths) { result.truncated = true; aborted = true; }
      continue;
    }
    if (!everEntered[v]) { everEntered[v] = 1; result.exploredNodes++; }
    onPath[v] = 1;
    hopStack.push(hop);
    stack.push({ node: v, nextEdge: 0, stage: seq ? frame.stage + 1 : frame.stage, seenTargets: new Set() });
  }
  return result;
}

export interface TrieNode {
  gid: number;
  line: number;
  kind: DriverKind;
  edgeTriggered: boolean;
  sequential: boolean;
  stage: number;
  /** Paths passing through this node (0 for explored-only flop branches). */
  through: number;
  /** Paths ending at this node (the target). */
  endsHere: number;
  children: TrieNode[];
  /** Flop leaves attached at this node (stage-limit blocks). */
  flopLeaves: Array<{ flopGid: number; line: number }>;
}

/**
 * Merge paths into a shared-prefix trie. Flop-leaf prefixes are inserted
 * as explored-only branches (through = 0) so blocked routes stay visible.
 * Children are sorted by path count, descending.
 */
export function buildPathTrie(paths: TraceHop[][], flopLeaves: FlopLeaf[]): TrieNode | null {
  if (paths.length === 0 && flopLeaves.length === 0) return null;
  const mk = (hop: TraceHop): TrieNode => ({
    gid: hop.gid, line: hop.line, kind: hop.kind, edgeTriggered: hop.edgeTriggered,
    sequential: hop.sequential, stage: hop.stage, through: 0, endsHere: 0, children: [], flopLeaves: [],
  });
  let root: TrieNode | null = null;
  const ensureRoot = (hop: TraceHop) => { if (!root) root = mk(hop); return root; };
  for (const path of paths) {
    let node = ensureRoot(path[0]);
    node.through++;
    for (let i = 1; i < path.length; i++) {
      let child = node.children.find(c => c.gid === path[i].gid);
      if (!child) { child = mk(path[i]); node.children.push(child); }
      child.through++;
      node = child;
    }
    node.endsHere++;
  }
  for (const leaf of flopLeaves) {
    // The prefix gids carry no hop metadata; synthesize neutral hops.
    const hops: TraceHop[] = leaf.prefix.map(gid => ({
      gid, line: 0, kind: DriverKind.Unknown, edgeTriggered: false,
      stage: 0, sequential: false,
    }));
    if (hops.length === 0) continue;
    let node = ensureRoot(hops[0]);
    for (let i = 1; i < hops.length; i++) {
      let child = node.children.find(c => c.gid === hops[i].gid);
      if (!child) { child = mk(hops[i]); node.children.push(child); }
      node = child;
    }
    if (!node.flopLeaves.some(f => f.flopGid === leaf.flopGid)) {
      node.flopLeaves.push({ flopGid: leaf.flopGid, line: leaf.line });
    }
  }
  const sortRec = (node: TrieNode) => {
    node.children.sort((a, b) => b.through - a.through);
    node.children.forEach(sortRec);
  };
  if (root) sortRec(root);
  return root;
}

function isSequential(kind: number, edgeTriggered: boolean): boolean {
  return kind === DriverKind.NonBlocking && edgeTriggered;
}

export function tracePath(graph: TraceGraph, from: number, to: number, options: TraceOptions = {}): TraceResult {
  const maxStages = Math.max(1, options.maxStages ?? 1);
  const maxLoops = options.maxLoops ?? 8;
  const maxExploredPerStage = options.maxExploredPerStage ?? 4_000_000;
  const n = graph.signalCount;
  const idx = graph.loadsIndex;
  const loads = graph.loads;

  const result: TraceResult = {
    found: false, path: [], stagesCrossed: 0, exploredNodes: 0,
    boundaryHits: [], loops: [], truncated: false, sawKindData: false,
  };
  if (from < 0 || to < 0 || from >= n || to >= n) return result;
  if (from === to) {
    result.found = true;
    result.path = [{ gid: from, line: 0, kind: DriverKind.Unknown, edgeTriggered: false, stage: 0, sequential: false }];
    return result;
  }

  const visited = new Uint8Array(n);
  const parent = new Int32Array(n).fill(-1);
  const parentLine = new Uint32Array(n);
  const parentKind = new Uint8Array(n);
  const parentEdge = new Uint8Array(n);
  const nodeStage = new Int32Array(n);
  const queue = new Uint32Array(n);

  const loadStart = (gid: number) => idx.getUint32(gid * 8, true);
  const loadCount = (gid: number) => idx.getUint32(gid * 8 + 4, true);

  let seeds: number[] = [from];
  visited[from] = 1;
  nodeStage[from] = 0;
  const crossedSeeds: number[] = [from];
  let foundStage = -1;

  stageLoop:
  for (let stage = 0; stage < maxStages; stage++) {
    // BFS over combinational edges from this stage's seeds.
    let qHead = 0;
    let qTail = 0;
    for (const s of seeds) queue[qTail++] = s;
    const stageBoundary = new Map<number, BoundaryHit>();
    let exploredThisStage = 0;

    while (qHead < qTail) {
      const u = queue[qHead++];
      exploredThisStage++;
      if (exploredThisStage > maxExploredPerStage) { result.truncated = true; break stageLoop; }
      const start = loadStart(u);
      const count = loadCount(u);
      for (let i = 0; i < count; i++) {
        const off = (start + i) * LOAD_RECORD_SIZE;
        const v = loads.getUint32(off, true); // target gid (low word of the u64)
        const line = loads.getUint32(off + 8, true);
        const kind = loads.getUint8(off + 12);
        const edge = loads.getUint8(off + 13) === 1;
        if (kind !== DriverKind.Unknown) result.sawKindData = true;
        if (isSequential(kind, edge)) {
          // Crossing into the target is a found path iff another stage remains.
          if (v === to && stage + 1 < maxStages) {
            parent[v] = u; parentLine[v] = line; parentKind[v] = kind; parentEdge[v] = 1;
            nodeStage[v] = stage + 1; visited[v] = 1;
            foundStage = stage + 1;
            break stageLoop;
          }
          if (!visited[v] && !stageBoundary.has(v)) {
            stageBoundary.set(v, { gid: v, fromGid: u, line, stage });
          }
          continue;
        }
        if (visited[v]) continue;
        visited[v] = 1;
        parent[v] = u; parentLine[v] = line; parentKind[v] = kind; parentEdge[v] = edge ? 1 : 0;
        nodeStage[v] = stage;
        if (v === to) { foundStage = stage; break stageLoop; }
        queue[qTail++] = v;
      }
    }
    result.exploredNodes += exploredThisStage;

    if (stage + 1 >= maxStages) {
      result.boundaryHits = [...stageBoundary.values()];
      break;
    }
    // Seed the next stage from this stage's boundary hits.
    const nextSeeds: number[] = [];
    for (const hit of stageBoundary.values()) {
      if (visited[hit.gid]) continue;
      visited[hit.gid] = 1;
      parent[hit.gid] = hit.fromGid;
      parentLine[hit.gid] = hit.line;
      parentKind[hit.gid] = DriverKind.NonBlocking;
      parentEdge[hit.gid] = 1;
      nodeStage[hit.gid] = stage + 1;
      nextSeeds.push(hit.gid);
      crossedSeeds.push(hit.gid);
    }
    if (nextSeeds.length === 0) {
      result.boundaryHits = [...stageBoundary.values()];
      break;
    }
    seeds = nextSeeds;
    result.boundaryHits = [...stageBoundary.values()];
  }

  if (foundStage >= 0) {
    result.found = true;
    result.stagesCrossed = foundStage;
    const hops: TraceHop[] = [];
    let cur = to;
    while (cur !== -1) {
      const st = nodeStage[cur];
      const isStart = cur === from;
      hops.push({
        gid: cur,
        line: isStart ? 0 : parentLine[cur],
        kind: isStart ? DriverKind.Unknown : (parentKind[cur] as DriverKind),
        edgeTriggered: isStart ? false : parentEdge[cur] === 1,
        stage: st,
        sequential: !isStart && isSequential(parentKind[cur], parentEdge[cur] === 1),
      });
      if (isStart) break;
      cur = parent[cur];
    }
    hops.reverse();
    result.path = hops;
  }

  // ---- Combinational loop scan: iterative 3-colour DFS over comb edges,
  // seeded from every stage seed (their cones are exactly what BFS explored).
  const WHITE = 0, GREY = 1, BLACK = 2;
  const color = new Uint8Array(n);
  const dfsParent = new Int32Array(n).fill(-1);
  const seenCycles = new Set<string>();
  const stack: Array<{ node: number; nextEdge: number }> = [];

  const recordCycle = (u: number, v: number) => {
    // Walk DFS parents from u up to v (v is grey, hence an ancestor of u).
    const cyc: number[] = [v];
    const chain: number[] = [];
    let cur = u;
    while (cur !== v && cur !== -1) { chain.push(cur); cur = dfsParent[cur]; }
    if (cur !== v) return; // not an ancestor (shouldn't happen for grey)
    chain.reverse();
    const full = [...cyc, ...chain];
    const key = [...full].sort((a, b) => a - b).join(',');
    if (seenCycles.has(key)) return;
    seenCycles.add(key);
    if (result.loops.length < maxLoops) result.loops.push(full);
    else result.truncated = true;
  };

  for (const seed of crossedSeeds) {
    if (color[seed] !== WHITE) continue;
    color[seed] = GREY;
    stack.push({ node: seed, nextEdge: 0 });
    while (stack.length > 0) {
      const frame = stack[stack.length - 1];
      const u = frame.node;
      const start = loadStart(u);
      const count = loadCount(u);
      if (frame.nextEdge >= count) { color[u] = BLACK; stack.pop(); continue; }
      const i = frame.nextEdge++;
      const off = (start + i) * LOAD_RECORD_SIZE;
      const v = loads.getUint32(off, true);
      const kind = loads.getUint8(off + 12);
      const edge = loads.getUint8(off + 13) === 1;
      if (isSequential(kind, edge)) continue;
      if (color[v] === GREY) { recordCycle(u, v); continue; }
      if (color[v] === BLACK) continue;
      color[v] = GREY;
      dfsParent[v] = u;
      stack.push({ node: v, nextEdge: 0 });
    }
  }

  return result;
}
