// ============================================
// Project-Mode Guard (phase2-spec §3.9)
// ============================================
// Layer 3 of the project-mode enforcement: while a local project is
// open, no external KDB or waveform may be loaded. Menu/dialog gating
// (layers 1-2) lives in the UI; this module is the manager-level check
// consulted by KdbManager's load entry points and App's wave handlers,
// so no code path can bypass it. Loads the project itself originates
// (its compiled KDB, its simulated FST) carry the projectOriginated tag.

let active = false;
let projectName: string | null = null;

export function setProjectMode(on: boolean, name?: string | null) {
  active = on;
  projectName = on ? name ?? null : null;
}

export function isProjectMode(): boolean {
  return active;
}

export function currentProjectName(): string | null {
  return projectName;
}

/** The cached-KDB id of the current project's own KDB (§8.4). */
export function projectKdbId(): string | null {
  return projectName ? `local-${projectName}.kdb` : null;
}

export function guardKdbLoad(opts: {
  projectOriginated?: boolean;
  kdbId?: string;
}): boolean {
  if (!active) return true;
  if (opts.projectOriginated) return true;
  if (opts.kdbId && opts.kdbId === projectKdbId()) return true;
  console.warn('[ProjectMode] External KDB load refused while a project is open');
  return false;
}

export function guardWaveLoad(opts: { projectOriginated?: boolean }): boolean {
  if (!active) return true;
  if (opts.projectOriginated) return true;
  console.warn('[ProjectMode] External waveform load refused while a project is open');
  return false;
}
