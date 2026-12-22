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

/** Resolve the parent source location where the current module instance is declared. */
export function resolveParentInstanceSourceTarget(
  moduleIndex: number | null | undefined,
  displayModuleIndex: number | null | undefined,
  sourceFileId?: number | null,
): HierarchySourceTarget | null {
  const displayedModule = displayModuleIndex ? kdbManager.getModuleById(displayModuleIndex) : null;
  const selectedModule = moduleIndex ? kdbManager.getModuleById(moduleIndex) : null;
  const instanceId = displayedModule?.isInstance
    ? displayModuleIndex
    : selectedModule?.isInstance && selectedModule.defModuleId === displayModuleIndex
      ? moduleIndex
      : null;
  const instance = instanceId ? kdbManager.getModuleById(instanceId) : null;
  if (!instance?.parentModuleId || !instance.definition?.fileId || !instance.definition.startLine) return null;

  const currentRange = kdbManager.getDisplayRange(instanceId!);
  if (sourceFileId != null && currentRange?.fileId !== sourceFileId) return null;

  const displayRange = kdbManager.getDisplayRange(instance.parentModuleId);
  if (!displayRange || displayRange.fileId !== instance.definition.fileId) return null;
  if (instance.definition.startLine < displayRange.startLine || instance.definition.startLine > displayRange.endLine) return null;

  return {
    displayModuleId: instance.parentModuleId,
    fileId: instance.definition.fileId,
    highlightLine: instance.definition.startLine,
    displayRange,
  };
}
