// Per-tab Monaco view state (scroll range, cursor, selection,
// folding), kept across editor unmounts: only the active tab is
// mounted, so without this every tab switch reset the source view
// to the top. Keyed by tab identity (the debug source view uses
// "<debugTabId>-<path>", plain tabs their tab id, so the same file
// in both keeps independent ranges).
//
// jumpSeq records the explicit-jump counter at save time: on
// remount the saved range is restored only when jumpSeq is
// unchanged. A bumped jumpSeq means an explicit jump (open at
// line, debug pause/frame select) happened while unmounted, and
// revealing that line wins over the saved range.
import type { editor } from 'monaco-editor';

export interface SavedSourceViewState {
  viewState: editor.ICodeEditorViewState;
  jumpSeq: number | undefined;
}

const cache = new Map<string, SavedSourceViewState>();

export function saveSourceViewState(
  tabId: string,
  viewState: editor.ICodeEditorViewState | null,
  jumpSeq: number | undefined,
): void {
  if (!viewState) return;
  cache.set(tabId, { viewState: withoutFolding(viewState), jumpSeq });
}

/** Restoring Monaco's folding contribution state cancels its
 *  pending folding computation and surfaces as an unhandled
 *  "Canceled" rejection; scroll/cursor/selection restore without
 *  it. Folding state is therefore not preserved. */
export function withoutFolding(
  viewState: editor.ICodeEditorViewState,
): editor.ICodeEditorViewState {
  // All contribution states dropped: restoring them (folding in
  // particular) cancels pending Monaco computations and surfaces
  // as an unhandled "Canceled" rejection. Scroll, cursor, and
  // selection live outside contributionsState and restore fine.
  return { ...viewState, contributionsState: {} };
}

export function getSourceViewState(tabId: string): SavedSourceViewState | undefined {
  return cache.get(tabId);
}

/** Seed from persisted project state (reload restore). The view
 *  state is plain JSON (Monaco ICodeEditorViewState), so it
 *  round-trips through the OPFS project state file. */
export function seedSourceViewState(
  tabId: string,
  viewState: unknown,
  jumpSeq: number | undefined,
): void {
  if (!viewState || typeof viewState !== 'object') return;
  cache.set(tabId, {
    viewState: viewState as editor.ICodeEditorViewState,
    jumpSeq,
  });
}
