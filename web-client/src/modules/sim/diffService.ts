// ============================================
// Snapshot <-> Live Line Diff (phase2-spec §3.5)
// ============================================
// One diff service backs both project-source features:
//  - changed-line highlighting in live tabs (lines that differ from the
//    KDB's compile-time snapshot get a light tint + gutter marker), and
//  - the live jump: a snapshot (file, line) target is re-calibrated to
//    the corresponding live line, but ONLY when the target sits in an
//    unchanged region of the diff. Edited/deleted targets return null —
//    the caller falls back to the snapshot tab, never a guessed line.
//
// Method: trim the common prefix/suffix, then an LCS dynamic program
// over the differing middle. If the middle is too large for the DP, it
// is treated as one changed block (no mappings inside it) — the safe
// failure direction for both features.

export interface LineDiff {
  /** 1-based live lines whose content differs from the snapshot. */
  changedLiveLines: Set<number>;
  /** live line (1-based) -> number of snapshot lines deleted just before it. */
  deletedBefore: Map<number, number>;
  /** snapshot line (1-based) -> live line, or null when not safely mappable. */
  mapSnapshotLine: (snapshotLine: number) => number | null;
  identical: boolean;
}

const DP_CELL_CAP = 4_000_000;

function splitLines(text: string): string[] {
  const lines = text.split('\n');
  // A trailing newline produces a phantom empty final line; drop it so
  // line numbers match editor lines.
  if (lines.length > 0 && lines[lines.length - 1] === '') lines.pop();
  return lines;
}

export function computeLineDiff(snapshotText: string, liveText: string): LineDiff {
  const a = splitLines(snapshotText); // snapshot lines, index+1 = line no
  const b = splitLines(liveText);
  const changedLiveLines = new Set<number>();
  const deletedBefore = new Map<number, number>();
  const mapping = new Map<number, number>();

  if (snapshotText === liveText) {
    for (let i = 1; i <= a.length; i++) mapping.set(i, i);
    return {
      changedLiveLines,
      deletedBefore,
      mapSnapshotLine: (l) => mapping.get(l) ?? null,
      identical: true,
    };
  }

  // Common prefix / suffix.
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let suf = 0;
  while (
    suf < a.length - pre &&
    suf < b.length - pre &&
    a[a.length - 1 - suf] === b[b.length - 1 - suf]
  ) {
    suf++;
  }
  for (let i = 0; i < pre; i++) mapping.set(i + 1, i + 1);
  for (let i = 0; i < suf; i++) mapping.set(a.length - suf + i + 1, b.length - suf + i + 1);

  const aMid = a.slice(pre, a.length - suf);
  const bMid = b.slice(pre, b.length - suf);

  const noteDeleted = (liveLine: number, count: number) => {
    if (count > 0) deletedBefore.set(liveLine, (deletedBefore.get(liveLine) ?? 0) + count);
  };

  if (aMid.length * Math.max(1, bMid.length) <= DP_CELL_CAP && aMid.length > 0 && bMid.length > 0) {
    // LCS DP over the middle.
    const n = aMid.length;
    const m = bMid.length;
    const dp: Uint32Array[] = [];
    for (let i = 0; i <= n; i++) dp.push(new Uint32Array(m + 1));
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        dp[i][j] =
          aMid[i] === bMid[j]
            ? dp[i + 1][j + 1] + 1
            : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    let pendingDeleted = 0;
    while (i < n && j < m) {
      if (aMid[i] === bMid[j]) {
        if (pendingDeleted > 0) {
          noteDeleted(pre + j + 1, pendingDeleted);
          pendingDeleted = 0;
        }
        mapping.set(pre + i + 1, pre + j + 1);
        i++;
        j++;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) {
        pendingDeleted++; // snapshot line deleted (or replaced)
        i++;
      } else {
        changedLiveLines.add(pre + j + 1); // live line inserted (or replacement)
        j++;
      }
    }
    while (i < n) {
      pendingDeleted++;
      i++;
    }
    while (j < m) {
      changedLiveLines.add(pre + j + 1);
      j++;
    }
    if (pendingDeleted > 0) noteDeleted(pre + bMid.length + 1, pendingDeleted);
    // A replaced line pair (delete+insert at the same spot) reads as a
    // changed live line; the deletedBefore note from noteDeleted covers
    // pure deletions.
  } else {
    // Middle too large (or one side empty): one changed block, no mapping.
    for (let j = 0; j < bMid.length; j++) changedLiveLines.add(pre + j + 1);
    if (aMid.length > 0) noteDeleted(pre + bMid.length + 1, aMid.length);
  }

  return {
    changedLiveLines,
    deletedBefore,
    mapSnapshotLine: (l) => mapping.get(l) ?? null,
    identical: false,
  };
}

// ---------- memoised access ----------

const cache = new Map<string, LineDiff>();

function hashText(s: string): string {
  let h1 = 0xdeadbeef ^ s.length;
  let h2 = 0x41c6ce57 ^ s.length;
  for (let i = 0; i < s.length; i++) {
    const ch = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 2654435761);
    h2 = Math.imul(h2 ^ ch, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return (h2 >>> 0).toString(16) + (h1 >>> 0).toString(16);
}

export function getLineDiff(fileKey: string, snapshotText: string, liveText: string): LineDiff {
  const key = `${fileKey}|${hashText(snapshotText)}|${hashText(liveText)}`;
  let d = cache.get(key);
  if (!d) {
    if (cache.size > 64) cache.clear();
    d = computeLineDiff(snapshotText, liveText);
    cache.set(key, d);
  }
  return d;
}
