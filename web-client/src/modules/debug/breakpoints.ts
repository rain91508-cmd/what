// User breakpoints (Phase 5 item 5.2, grill 5): defined freely as
// file:line, at most MAX_ENABLED_BREAKPOINTS enabled at once (the
// 32 VPI PC-match slots). Definitions persist per project through
// the client's existing workspace-state mechanism (what-state.json
// via App capture/restore); resolution against the session ELF
// happens in the DM worker at session start and on live updates.

export interface DebugBreakpoint {
  id: string;
  /** Project-relative file (manifest name, e.g. "hello.c"). */
  file: string;
  /** Requested line, as clicked. Forward resolution may move the
   *  armed address to a later line (see BreakpointResolution). */
  line: number;
  enabled: boolean;
}

export interface BreakpointResolution {
  id: string;
  status: 'resolved' | 'unresolved';
  /** Line the address actually maps to (== requested when exact). */
  actualLine: number | null;
  address: number | null;
  function: string | null;
}

export const MAX_ENABLED_BREAKPOINTS = 32;

/** Manifest files are flat names; explorer paths carry src/. One
 *  breakpoint identity regardless of which tab set it. */
export function normalizeBreakpointFile(file: string): string {
  return file.startsWith('src/') ? file.slice(4) : file;
}

export function breakpointId(file: string, line: number): string {
  return `${normalizeBreakpointFile(file)}:${line}`;
}

type Listener = () => void;

class BreakpointManager {
  private byProject = new Map<string, DebugBreakpoint[]>();
  private resolutionsByProject = new Map<string, BreakpointResolution[]>();
  private listeners = new Set<Listener>();

  subscribe(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  private notify(): void {
    for (const l of this.listeners) l();
  }

  get(project: string): DebugBreakpoint[] {
    return [...(this.byProject.get(project) ?? [])];
  }

  getResolutions(project: string): BreakpointResolution[] {
    return [...(this.resolutionsByProject.get(project) ?? [])];
  }

  enabledCount(project: string): number {
    return this.get(project).filter((b) => b.enabled).length;
  }

  /** Restore from persisted workspace state (validated, deduped,
   *  enabled capped at the slot limit). */
  setProject(project: string, raw: unknown): void {
    const list: DebugBreakpoint[] = [];
    const seen = new Set<string>();
    if (Array.isArray(raw)) {
      for (const item of raw) {
        if (!item || typeof item !== 'object') continue;
        const file = (item as any).file;
        const line = (item as any).line;
        if (typeof file !== 'string' || !file) continue;
        if (typeof line !== 'number' || !Number.isInteger(line) || line <= 0) continue;
        const id = breakpointId(file, line);
        if (seen.has(id)) continue;
        seen.add(id);
        list.push({
          id,
          file: normalizeBreakpointFile(file),
          line,
          enabled: (item as any).enabled === true,
        });
      }
    }
    let enabled = 0;
    for (const b of list) {
      if (b.enabled) {
        enabled++;
        if (enabled > MAX_ENABLED_BREAKPOINTS) b.enabled = false;
      }
    }
    this.byProject.set(project, list);
    this.resolutionsByProject.delete(project);
    this.notify();
  }

  /** Gutter toggle at a requested line. Creating while 4 are
   *  enabled still defines the breakpoint, disabled, and reports
   *  the limit so the UI can name it. */
  toggle(
    project: string,
    file: string,
    line: number,
  ): { action: 'added' | 'removed'; breakpoint: DebugBreakpoint; limitReached: boolean } {
    const normFile = normalizeBreakpointFile(file);
    const id = breakpointId(normFile, line);
    const list = this.get(project);
    const existing = list.find((b) => b.id === id);
    if (existing) {
      this.byProject.set(project, list.filter((b) => b.id !== id));
      this.notify();
      return { action: 'removed', breakpoint: existing, limitReached: false };
    }
    const limitReached = this.enabledCount(project) >= MAX_ENABLED_BREAKPOINTS;
    const bp: DebugBreakpoint = { id, file: normFile, line, enabled: !limitReached };
    list.push(bp);
    list.sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line);
    this.byProject.set(project, list);
    this.notify();
    return { action: 'added', breakpoint: bp, limitReached };
  }

  remove(project: string, id: string): void {
    const list = this.get(project);
    if (!list.some((b) => b.id === id)) return;
    this.byProject.set(project, list.filter((b) => b.id !== id));
    this.notify();
  }

  /** Enable/disable through the list. Enabling a 5th while 4 are
   *  enabled is refused (ok:false), never queued. */
  setEnabled(
    project: string,
    id: string,
    enabled: boolean,
  ): { ok: boolean; reason?: 'limit' | 'not-found' } {
    const list = this.get(project);
    const bp = list.find((b) => b.id === id);
    if (!bp) return { ok: false, reason: 'not-found' };
    if (enabled && !bp.enabled && this.enabledCount(project) >= MAX_ENABLED_BREAKPOINTS) {
      return { ok: false, reason: 'limit' };
    }
    if (bp.enabled !== enabled) {
      bp.enabled = enabled;
      this.byProject.set(project, list);
      this.notify();
    }
    return { ok: true };
  }

  /** Session resolutions, cached for gutter display after the
   *  session ends. Cleared when the source is edited. */
  setResolutions(project: string, resolutions: BreakpointResolution[]): void {
    this.resolutionsByProject.set(project, [...resolutions]);
    this.notify();
  }

  clearResolutions(project: string): void {
    if (!this.resolutionsByProject.has(project)) return;
    this.resolutionsByProject.delete(project);
    this.notify();
  }
}

export const breakpointManager = new BreakpointManager();
