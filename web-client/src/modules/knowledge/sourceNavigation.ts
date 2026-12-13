import { kdbManager } from './kdbManager';

export interface HierarchySourceTarget {
  displayModuleId: number;
  fileId: number | undefined;
  highlightLine: number;
  displayRange: { fileId: number; startLine: number; endLine: number } | null;
}

/** Resolve the source definition opened by a hierarchy-row double-click. */
export function resolveHierarchySourceTarget(moduleIndex: number): HierarchySourceTarget | null {
  const clickedModule = kdbManager.getModuleById(moduleIndex);
  if (!clickedModule) return null;

  let displayModuleId = moduleIndex;
  let highlightLine = clickedModule.definition?.startLine || 1;

  if (clickedModule.isInstance && clickedModule.defModuleId) {
    const definitionModule = kdbManager.getModuleById(clickedModule.defModuleId);
    if (definitionModule) {
      displayModuleId = clickedModule.defModuleId;
      highlightLine = definitionModule.definition?.startLine || 1;
    }
  }

  const displayRange = kdbManager.getDisplayRange(displayModuleId);
  const fileId = displayRange?.fileId
    ?? kdbManager.getModuleById(displayModuleId)?.definition?.fileId
    ?? undefined;
  if (displayRange?.startLine) highlightLine = displayRange.startLine;

  return { displayModuleId, fileId, highlightLine, displayRange };
}
