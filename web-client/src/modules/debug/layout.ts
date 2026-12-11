// Debug tab bottom-row tab selection (layout reorganization,
// 2026-12-11): Registers / Call Stack / Breakpoints / Memory /
// Watchpoint as tabs under the source|disassembly row. Selection
// persists per project through the workspace-state mechanism
// (what-state.json via App capture/restore), mirroring
// fstSnapshotManager. Default: Registers.

export type DebugBottomTab =
  | 'registers' | 'call-stack' | 'breakpoints' | 'memory' | 'watchpoint';

export const DEBUG_BOTTOM_TABS: DebugBottomTab[] = [
  'registers', 'call-stack', 'breakpoints', 'memory', 'watchpoint',
];

type Listener = () => void;

export interface DebugLayoutProportions {
  /** Source share of source|disassembly width (default 0.6). */
  sourceRatio: number;
  /** Top-row share of top/bottom height (default 0.65). */
  topRatio: number;
}

export const DEFAULT_PROPORTIONS: DebugLayoutProportions = {
  sourceRatio: 0.6,
  topRatio: 0.65,
};

function clampRatio(v: unknown, fallback: number): number {
  return typeof v === 'number' && Number.isFinite(v)
    ? Math.min(0.85, Math.max(0.15, v))
    : fallback;
}

class DebugLayoutManager {
  private byProject = new Map<string, DebugBottomTab>();
  private proportionsByProject = new Map<string, DebugLayoutProportions>();
  private listeners = new Set<Listener>();

  subscribe(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  private notify(): void {
    for (const l of this.listeners) l();
  }

  get(project: string): DebugBottomTab {
    return this.byProject.get(project) ?? 'registers';
  }

  /** Restore from persisted workspace state. Anything that is
   *  not a known tab id (hand-edited state, older state without
   *  the key) drops to the default: Registers. */
  setProject(project: string, raw: unknown): void {
    this.byProject.set(
      project,
      DEBUG_BOTTOM_TABS.includes(raw as DebugBottomTab)
        ? (raw as DebugBottomTab)
        : 'registers',
    );
    this.notify();
  }

  set(project: string, tab: DebugBottomTab): void {
    if (this.byProject.get(project) === tab) return;
    this.byProject.set(project, tab);
    this.notify();
  }

  getProportions(project: string): DebugLayoutProportions {
    return this.proportionsByProject.get(project) ?? DEFAULT_PROPORTIONS;
  }

  /** Restore proportions from persisted workspace state;
   *  invalid values drop to defaults, ratios clamp to a usable
   *  range so a hand-edited state cannot collapse a pane. */
  setProportionsProject(project: string, raw: unknown): void {
    const r = (raw ?? {}) as Partial<DebugLayoutProportions>;
    this.proportionsByProject.set(project, {
      sourceRatio: clampRatio(r.sourceRatio, DEFAULT_PROPORTIONS.sourceRatio),
      topRatio: clampRatio(r.topRatio, DEFAULT_PROPORTIONS.topRatio),
    });
    this.notify();
  }

  setProportions(project: string, p: DebugLayoutProportions): void {
    this.proportionsByProject.set(project, {
      sourceRatio: clampRatio(p.sourceRatio, DEFAULT_PROPORTIONS.sourceRatio),
      topRatio: clampRatio(p.topRatio, DEFAULT_PROPORTIONS.topRatio),
    });
    this.notify();
  }
}

export const debugLayoutManager = new DebugLayoutManager();
