// Waveform snapshot on halt (auto-flush): client side.
//
// The dbg_vpi module (parent-implemented) postMessages, at every
// pause except step-complete and only when the session opted in,
// the raw MEMFS dump.fst prefix plus a sidecar holding the
// finalization blocks (geometry + blackout + hierarchy) that a
// finished FST would carry at its tail. The dump prefix is a
// live file: it ends with the in-progress section — a SKIP
// placeholder block (tag 255, "used while block is being
// written") or a partial block whose length field promises bytes
// not yet flushed. synthesizeSnapshot() cuts the prefix at the
// last complete block boundary and appends the sidecar, yielding
// a standalone FST whose waveform ends at the last flushed
// section end (which may lag the halt time — the UI states both,
// never the halt time as the waveform end).
//
// FST block framing (fstapi.h, enum fstBlockType): each block is
// a 1-byte tag followed by an 8-byte big-endian length; the total
// block size is 1 + length (the length counts its own 8 bytes
// plus the payload). Tag values:
//   0 HDR, 1 VCDATA, 2 BLACKOUT, 3 GEOM, 4 HIER,
//   5 VCDATA_DYN_ALIAS, 6 HIER_LZ4, 7 HIER_LZ4DUO,
//   8 VCDATA_DYN_ALIAS2, 254 ZWRAPPER, 255 SKIP.
// Value-change (VC) sections are tags 1, 5 and 8.

const TAG_HDR = 0;
const TAG_BLACKOUT = 2;
const TAG_GEOM = 3;
const VC_TAGS = new Set([1, 5, 8]); // VCDATA, VCDATA_DYN_ALIAS, VCDATA_DYN_ALIAS2
const HIER_TAGS = new Set([4, 6, 7]); // HIER, HIER_LZ4, HIER_LZ4DUO
const KNOWN_TAGS = new Set([0, 1, 2, 3, 4, 5, 6, 7, 8]);
const TAG_SKIP = 255;

interface BlockWalk {
  /** Offset just past the last complete block. */
  end: number;
  tags: number[];
}

/** Walk complete blocks from offset 0. Stops (without consuming)
 *  at the first incomplete block, SKIP placeholder, unknown tag,
 *  or a length field too small to hold itself (< 8) — that tail
 *  is the in-progress section or garbage, never trusted. A length
 *  with nonzero high bytes exceeds any in-memory buffer and is
 *  likewise incomplete. */
function walkBlocks(bytes: Uint8Array): BlockWalk {
  const tags: number[] = [];
  let off = 0;
  while (off + 9 <= bytes.length) {
    const tag = bytes[off];
    if (tag === TAG_SKIP || !KNOWN_TAGS.has(tag)) break;
    // 8-byte big-endian length; reject values that cannot fit a
    // JS buffer before doing arithmetic on them.
    if (bytes[off + 1] !== 0 || bytes[off + 2] !== 0 ||
        bytes[off + 3] !== 0 || bytes[off + 4] !== 0) break;
    const len = bytes[off + 5] * 0x1000000 + bytes[off + 6] * 0x10000 +
      bytes[off + 7] * 0x100 + bytes[off + 8];
    if (len < 8) break;
    const total = 1 + len;
    if (off + total > bytes.length) break; // incomplete tail block
    tags.push(tag);
    off += total;
  }
  return { end: off, tags };
}

/** Build a standalone FST from a live dump prefix + sidecar.
 *
 *  Returns null (no snapshot registered; the caller states why)
 *  when:
 *  - the dump does not start with a complete HDR block, or has
 *    no complete value-change section yet (header alone — e.g.
 *    a halt before the first section flushed — is not a
 *    waveform);
 *  - the sidecar is not exactly a sequence of complete
 *    finalization blocks containing geometry and hierarchy
 *    (appending a malformed sidecar would register a broken
 *    waveform as if it were good).
 *  Otherwise returns dump[0..last complete block) ++ sidecar.
 *  The waveform therefore ends at the last flushed section, not
 *  necessarily at the halt. */
export function synthesizeSnapshot(
  dump: Uint8Array,
  sidecar: Uint8Array,
): Uint8Array | null {
  const walked = walkBlocks(dump);
  if (walked.tags.length === 0 || walked.tags[0] !== TAG_HDR) return null;
  if (!walked.tags.some((tag) => VC_TAGS.has(tag))) return null;

  const side = walkBlocks(sidecar);
  if (side.end !== sidecar.length || side.tags.length === 0) return null;
  if (!side.tags.every(
    (tag) => tag === TAG_BLACKOUT || tag === TAG_GEOM || HIER_TAGS.has(tag),
  )) return null;
  if (!side.tags.includes(TAG_GEOM)) return null;
  if (!side.tags.some((tag) => HIER_TAGS.has(tag))) return null;

  const out = new Uint8Array(walked.end + sidecar.length);
  out.set(dump.subarray(0, walked.end), 0);
  out.set(sidecar, walked.end);
  return out;
}

// Per-project opt-in, mirroring watchpointManager: persisted
// through the workspace-state mechanism (what-state.json via App
// capture/restore), default off. The flag is read once at
// session start (it becomes a sim-worker global before callMain),
// so toggling it while a session is live applies on restart —
// the tab says so instead of pretending otherwise.

type Listener = () => void;

class FstSnapshotManager {
  private byProject = new Map<string, boolean>();
  private listeners = new Set<Listener>();

  subscribe(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  private notify(): void {
    for (const l of this.listeners) l();
  }

  get(project: string): boolean {
    return this.byProject.get(project) ?? false;
  }

  /** Restore from persisted workspace state. Anything that is
   *  not exactly `true` (hand-edited state, older state without
   *  the key) drops to the default: off. */
  setProject(project: string, raw: unknown): void {
    this.byProject.set(project, raw === true);
    this.notify();
  }

  set(project: string, enabled: boolean): void {
    this.byProject.set(project, enabled);
    this.notify();
  }
}

export const fstSnapshotManager = new FstSnapshotManager();
