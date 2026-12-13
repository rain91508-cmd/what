import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import type { editor } from 'monaco-editor';
import { DesignBrowser } from '../components/DesignBrowser';
import MonacoSourceCodeWindow from '../components/MonacoSourceCodeWindow';
import { I18nProvider } from '../i18n/context';
import { kdbManager } from '../modules/knowledge/kdbManager';
import { resolveHierarchySourceTarget } from '../modules/knowledge/sourceNavigation';

interface NavigationState {
  moduleIndex: number;
  target: NonNullable<ReturnType<typeof resolveHierarchySourceTarget>>;
  jumpSeq: number;
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

async function waitFor<T>(
  read: () => T | null | undefined | false,
  description: string,
  timeoutMs = 90_000
): Promise<T> {
  const startedAt = Date.now();
  while (Date.now() - startedAt < timeoutMs) {
    const value = read();
    if (value) return value as T;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new Error(`Timed out waiting for ${description}`);
}

function findWindowStartLine(sourceLines: string[], windowContent: string): number | null {
  const windowLines = windowContent.split(/\r?\n/);
  if (windowLines.length === 0) return null;
  const samples = [...new Set([
    0,
    1,
    2,
    Math.min(10, windowLines.length - 1),
    Math.floor(windowLines.length / 2),
    Math.max(0, windowLines.length - 2),
  ])];
  let candidate = sourceLines.indexOf(windowLines[0]);
  while (candidate >= 0) {
    if (samples.every(index => sourceLines[candidate + index] === windowLines[index])) {
      return candidate + 1;
    }
    candidate = sourceLines.indexOf(windowLines[0], candidate + 1);
  }
  return null;
}

export async function runPicoGateNavigationRegression(
  mount: HTMLElement,
  report: (message: string) => void
): Promise<void> {
  let navigation: NavigationState | null = null;
  let harnessError: Error | null = null;
  let nextJumpSeq = 0;
  const sourceEditor: { current: editor.IStandaloneCodeEditor | null } = { current: null };

  function Harness() {
    const [selectedModuleIndex, setSelectedModuleIndex] = useState<number | null>(null);
    const [sourceTarget, setSourceTarget] = useState<NavigationState | null>(null);

    const handleModuleDoubleClick = (moduleIndex: number) => {
      try {
        const target = resolveHierarchySourceTarget(moduleIndex);
        if (!target) throw new Error(`Hierarchy module ${moduleIndex} has no source target`);
        const next = { moduleIndex, target, jumpSeq: ++nextJumpSeq };
        navigation = next;
        setSelectedModuleIndex(moduleIndex);
        setSourceTarget(next);
      } catch (error) {
        harnessError = error instanceof Error ? error : new Error(String(error));
      }
    };

    return React.createElement(I18nProvider, null,
      React.createElement('div', {
        style: { display: 'flex', width: '100%', height: '100%', minHeight: 560 },
      },
      React.createElement('div', {
        style: { width: 330, minWidth: 280, height: '100%', overflow: 'hidden', borderRight: '1px solid #aaa' },
      },
      React.createElement(DesignBrowser, {
        onModuleSelect: setSelectedModuleIndex,
        onModuleDoubleClick: handleModuleDoubleClick,
        selectedModuleIndex,
        kdbLoaded: true,
      })),
      React.createElement('div', {
        style: { flex: 1, minWidth: 0, height: '100%', overflow: 'hidden' },
      }, sourceTarget
        ? React.createElement(MonacoSourceCodeWindow, {
            tabId: 'pico-gate-navigation-regression',
            moduleIndex: sourceTarget.moduleIndex,
            displayModuleIndex: sourceTarget.target.displayModuleId,
            fileId: sourceTarget.target.fileId,
            signalDeclarationLine: sourceTarget.target.highlightLine,
            jumpSeq: sourceTarget.jumpSeq,
            moduleStartLine: sourceTarget.target.displayRange?.startLine,
            moduleEndLine: sourceTarget.target.displayRange?.endLine,
            moduleFullName: kdbManager.calculateModuleFullName(sourceTarget.target.displayModuleId),
            editorRef: sourceEditor,
          })
        : React.createElement('div', { style: { padding: 16, color: '#666' } }, 'Double-click the CPU row to open its source.'))));
  }

  const root = createRoot(mount);
  try {
    report('Mounting the real hierarchy and source editor components…');
    root.render(React.createElement(Harness));

    const cpuRow = await waitFor(() => {
      const rows = Array.from(mount.querySelectorAll<HTMLElement>('.tree-node'));
      return rows.find(row => Array.from(row.querySelectorAll('span[title]'))
        .some(span => span.textContent?.trim() === 'cpu'));
    }, 'the CPU hierarchy row');

    report('Double-clicking the CPU hierarchy row…');
    cpuRow.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));

    const clickedNavigation = await waitFor(() => {
      if (harnessError) throw harnessError;
      return navigation;
    }, 'hierarchy navigation to resolve');
    const clickedModule = kdbManager.getModuleById(clickedNavigation.moduleIndex);
    assert(clickedModule?.name === 'cpu', `Expected the CPU row, got ${clickedModule?.name ?? '(missing)'}`);
    assert(clickedNavigation.target.displayModuleId === clickedModule.defModuleId,
      'CPU hierarchy navigation did not resolve to its definition module');
    assert(clickedNavigation.target.displayRange?.startLine === 109716,
      `Expected CPU definition at source line 109716, got ${clickedNavigation.target.displayRange?.startLine ?? '(missing)'}`);
    assert(clickedNavigation.target.fileId !== undefined, 'CPU definition has no source file ID');

    const sourceInfo = await kdbManager.getSourceFileInfo(clickedNavigation.target.fileId);
    assert(sourceInfo?.path === '/build/synth-gates.v',
      `Expected /build/synth-gates.v, got ${sourceInfo?.path ?? '(missing)'}`);
    const sourceContent = await kdbManager.getSourceFileContent(clickedNavigation.target.fileId);
    assert(sourceContent !== null, 'Could not read the generated gate-level source');
    const sourceLines = sourceContent.split(/\r?\n/);
    const expectedLine = sourceLines[clickedNavigation.target.highlightLine - 1];
    const definitionModule = kdbManager.getModuleById(clickedNavigation.target.displayModuleId);
    const definitionContext = sourceLines.slice(
      Math.max(0, clickedNavigation.target.displayRange!.startLine - 10),
      clickedNavigation.target.displayRange!.endLine
    ).join('\n');
    report(`KDB target definition source text: ${JSON.stringify(expectedLine)}`);
    assert(definitionModule?.name.includes('picorv32_gate_top') && definitionContext.includes('picorv32_gate_top'),
      'The CPU target range is not the picorv32_gate_top definition');
    assert(expectedLine !== undefined && expectedLine.trim().length > 0,
      `KDB source line ${clickedNavigation.target.highlightLine} is empty`);

    await waitFor(() => {
      const header = Array.from(mount.querySelectorAll<HTMLElement>('[title]'))
        .find(element => element.getAttribute('title') === '/build/synth-gates.v');
      const model = sourceEditor.current?.getModel();
      return header && model && model.getLineCount() > 0 ? true : false;
    }, 'the generated source path and editor model');

    const liveEditor = await waitFor(() => sourceEditor.current, 'Monaco editor mount');
    await waitFor(() => {
      const model = liveEditor.getModel();
      const position = liveEditor.getPosition();
      if (!model || !position) return false;
      const windowStartLine = findWindowStartLine(sourceLines, model.getValue());
      if (windowStartLine === null) return false;
      const expectedModelLine = clickedNavigation.target.highlightLine - windowStartLine + 1;
      const selectedLine = model.getLineContent(position.lineNumber);
      const visible = liveEditor.getVisibleRanges().some(range =>
        position.lineNumber >= range.startLineNumber && position.lineNumber <= range.endLineNumber);
      return position.lineNumber === expectedModelLine && visible &&
        selectedLine.trimEnd() === expectedLine.trimEnd();
    }, 'the correct definition line to be selected and visible');

    const position = liveEditor.getPosition();
    const model = liveEditor.getModel();
    assert(position && model, 'Editor lost its model or selection after navigation');
    const windowStartLine = findWindowStartLine(sourceLines, model.getValue());
    assert(windowStartLine !== null, 'Could not map Monaco’s window back to the generated source');
    const expectedModelLine = clickedNavigation.target.highlightLine - windowStartLine + 1;
    assert(position.lineNumber === expectedModelLine,
      `Editor cursor is on model line ${position.lineNumber} in a window starting at ${windowStartLine}; expected model line ${expectedModelLine} for absolute source line ${clickedNavigation.target.highlightLine}`);
    const selectedLine = model.getLineContent(position.lineNumber);
    assert(selectedLine.trimEnd() === expectedLine.trimEnd(),
      `Editor selected a different line: ${selectedLine.trimEnd()}`);
    const targetLabel = String(clickedNavigation.target.highlightLine);
    const lineLabelVisible = await waitFor(() => {
      const labels = Array.from(liveEditor.getDomNode()?.querySelectorAll<HTMLElement>('.margin .line-numbers') ?? [])
        .map(element => element.textContent?.trim());
      return labels.includes(targetLabel) ? true : false;
    }, 'the absolute source line number in Monaco’s gutter', 5000).catch(() => false);
    const visibleLabels = Array.from(liveEditor.getDomNode()?.querySelectorAll<HTMLElement>('.margin .line-numbers') ?? [])
      .map(element => element.textContent?.trim());
    const visibleRanges = liveEditor.getVisibleRanges().map(range =>
      `${range.startLineNumber}-${range.endLineNumber}`).join(', ');
    report(`Editor viewport: window starts ${windowStartLine}, cursor model line ${position.lineNumber}, visible ${visibleRanges}, line labels ${visibleLabels[0]}–${visibleLabels[visibleLabels.length - 1]} (${visibleLabels.length}).`);
    assert(lineLabelVisible,
      `Absolute line label ${clickedNavigation.target.highlightLine} was not visible; labels included ${visibleLabels.slice(0, 8).join(', ')}`);

    report(`PASS CPU row opens ${sourceInfo.path} at absolute line ${clickedNavigation.target.highlightLine}; the definition line and line number are visible.`);
  } finally {
    root.unmount();
    mount.replaceChildren();
  }
}
