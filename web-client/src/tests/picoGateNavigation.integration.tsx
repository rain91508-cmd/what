import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import type { editor } from 'monaco-editor';
import { DesignBrowser } from '../components/DesignBrowser';
import { I18nProvider } from '../i18n/context';
import { kdbManager } from '../modules/knowledge/kdbManager';
import { resolveHierarchySourceTarget } from '../modules/knowledge/sourceNavigation';

// Match the App's lazy-loaded source pane: the KDB window may be ready before
// Monaco's editor mounts, so first-jump coverage must include that ordering.
const LazyMonacoSourceCodeWindow = React.lazy(() => import('../components/MonacoSourceCodeWindow'));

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
        ? React.createElement(React.Suspense, {
            fallback: React.createElement('div', { style: { padding: 16, color: '#666' } }, 'Loading source editor…'),
          }, React.createElement(LazyMonacoSourceCodeWindow, {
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
            }))
        : React.createElement('div', { style: { padding: 16, color: '#666' } }, 'Double-click the CPU row to open its source.'))));
  }

  const root = createRoot(mount);
  try {
    report('Mounting the real hierarchy and source editor components…');
    root.render(React.createElement(Harness));

    const cpuRow = await waitFor(() => {
      const rows = Array.from(mount.querySelectorAll<HTMLElement>('.tree-node'));
      return rows.find(row => Array.from(row.querySelectorAll<HTMLSpanElement>('span[title]'))
        .some(span => span.textContent?.trim() === 'cpu' && !span.title.endsWith('.cpu.cpu')));
    }, 'the top-level CPU hierarchy row');
    const cpuFullName = cpuRow.querySelector<HTMLSpanElement>('span[title]')?.title;
    assert(cpuFullName, 'CPU hierarchy row has no full-name title');
    let cpuModuleId = 0;
    for (let id = 1; kdbManager.getModuleById(id); ++id) {
      if (kdbManager.calculateModuleFullName(id) === cpuFullName) {
        cpuModuleId = id;
        break;
      }
    }
    assert(cpuModuleId > 0, `Could not resolve the CPU hierarchy ID for ${cpuFullName}`);
    const cpuModule = await kdbManager.getModuleByFullName(cpuFullName);
    assert(cpuModule, `Could not resolve CPU hierarchy row ${cpuFullName}`);

    const waitForNavigation = async (afterJumpSeq: number, description: string) => waitFor(() => {
      if (harnessError) throw harnessError;
      return navigation && navigation.jumpSeq > afterJumpSeq ? navigation : null;
    }, description);

    const getRowForModule = (moduleId: number): HTMLElement | null => {
      const fullName = kdbManager.calculateModuleFullName(moduleId);
      return Array.from(mount.querySelectorAll<HTMLElement>('.tree-node')).find(row =>
        Array.from(row.querySelectorAll<HTMLSpanElement>('span[title]'))
          .some(span => span.title === fullName)) ?? null;
    };

    const doubleClick = (row: HTMLElement) => {
      row.dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true }));
    };

    const assertNavigation = async (
      current: NavigationState,
      expectedAbsoluteLine: number,
      description: string
    ): Promise<void> => {
      const clickedModule = kdbManager.getModuleById(current.moduleIndex);
      assert(clickedModule, `${description}: hierarchy module is missing`);
      assert(current.target.displayRange?.startLine === expectedAbsoluteLine,
        `${description}: expected definition at source line ${expectedAbsoluteLine}, got ${current.target.displayRange?.startLine ?? '(missing)'}`);
      assert(current.target.highlightLine === expectedAbsoluteLine,
        `${description}: expected highlight at absolute line ${expectedAbsoluteLine}, got ${current.target.highlightLine}`);
      assert(current.target.fileId !== undefined, `${description}: definition has no source file ID`);

      const sourceInfo = await kdbManager.getSourceFileInfo(current.target.fileId);
      assert(sourceInfo?.path === '/build/synth-gates.v',
        `${description}: expected /build/synth-gates.v, got ${sourceInfo?.path ?? '(missing)'}`);
      const sourceContent = await kdbManager.getSourceFileContent(current.target.fileId);
      assert(sourceContent !== null, `${description}: could not read the generated gate-level source`);
      const sourceLines = sourceContent.split(/\r?\n/);
      const expectedLine = sourceLines[expectedAbsoluteLine - 1];
      assert(expectedLine !== undefined && expectedLine.trim().length > 0,
        `${description}: KDB source line ${expectedAbsoluteLine} is empty`);

      await waitFor(() => {
        const header = Array.from(mount.querySelectorAll<HTMLElement>('[title]'))
          .find(element => element.getAttribute('title') === '/build/synth-gates.v');
        const model = sourceEditor.current?.getModel();
        return header && model && model.getLineCount() > 0 ? true : false;
      }, `${description}: generated source path and editor model`);

      const liveEditor = await waitFor(() => sourceEditor.current, `${description}: Monaco editor mount`);
      await waitFor(() => {
        const { width, height } = liveEditor.getLayoutInfo();
        return width >= 300 && height >= 500 ? true : false;
      }, `${description}: Monaco to fill the visible source pane`, 5000);
      await waitFor(() => {
        const model = liveEditor.getModel();
        const position = liveEditor.getPosition();
        if (!model || !position) return false;
        const windowStartLine = findWindowStartLine(sourceLines, model.getValue());
        if (windowStartLine === null) return false;
        const expectedModelLine = expectedAbsoluteLine - windowStartLine + 1;
        const selectedLine = model.getLineContent(position.lineNumber);
        const activeGutter = liveEditor.getDomNode()
          ?.querySelector<HTMLElement>('.margin .line-numbers.active-line-number')
          ?.textContent?.trim();
        const renderedLine = Array.from(liveEditor.getDomNode()?.querySelectorAll<HTMLElement>('.view-line') ?? [])
          .map(element => (element.textContent ?? '').replace(/\u00a0/g, ' '))
          .some(line => line.trimEnd() === expectedLine.trimEnd());
        const visible = liveEditor.getVisibleRanges().some(range =>
          position.lineNumber >= range.startLineNumber && position.lineNumber <= range.endLineNumber);
        return position.lineNumber === expectedModelLine && visible && renderedLine &&
          selectedLine.trimEnd() === expectedLine.trimEnd() && activeGutter === String(expectedAbsoluteLine);
      }, `${description}: visible selected source line and active absolute gutter`);

      const position = liveEditor.getPosition();
      const model = liveEditor.getModel();
      assert(position && model, `${description}: editor lost its model or selection`);
      const windowStartLine = findWindowStartLine(sourceLines, model.getValue());
      assert(windowStartLine !== null, `${description}: could not map Monaco’s window to the generated source`);
      const expectedModelLine = expectedAbsoluteLine - windowStartLine + 1;
      assert(position.lineNumber === expectedModelLine,
        `${description}: cursor is on model line ${position.lineNumber} in a window starting at ${windowStartLine}; expected model line ${expectedModelLine}`);
      const selectedLine = model.getLineContent(position.lineNumber);
      assert(selectedLine.trimEnd() === expectedLine.trimEnd(),
        `${description}: editor selected a different source line: ${selectedLine.trimEnd()}`);
      const targetLabel = String(expectedAbsoluteLine);
      const editorDom = liveEditor.getDomNode();
      const visibleLabels = Array.from(editorDom?.querySelectorAll<HTMLElement>('.margin .line-numbers') ?? [])
        .map(element => element.textContent?.trim());
      const activeGutterLabel = editorDom
        ?.querySelector<HTMLElement>('.margin .line-numbers.active-line-number')
        ?.textContent?.trim();
      assert(visibleLabels.includes(targetLabel),
        `${description}: absolute line label ${targetLabel} is not visible in the gutter`);
      assert(activeGutterLabel === targetLabel,
        `${description}: expected active gutter line ${targetLabel}, got ${activeGutterLabel ?? '(missing)'}`);
      report(`PASS ${description}: ${sourceInfo.path}, absolute line ${expectedAbsoluteLine}, visible text ${JSON.stringify(expectedLine.trim())}, active gutter ${activeGutterLabel}.`);
    };

    report('Double-clicking the top-level CPU hierarchy row…');
    const initialJumpSeq = nextJumpSeq;
    doubleClick(cpuRow);
    const topCpuNavigation = await waitForNavigation(initialJumpSeq, 'top-level CPU navigation to resolve');
    assert(topCpuNavigation.target.displayModuleId === cpuModule.defModuleId,
      'Top-level CPU navigation did not resolve to its definition module');
    assert(topCpuNavigation.target.displayRange?.startLine === 109716,
      `Expected top-level CPU definition at source line 109716, got ${topCpuNavigation.target.displayRange?.startLine ?? '(missing)'}`);
    await assertNavigation(topCpuNavigation, 109716, 'top-level CPU navigation');

    const cpuExpand = cpuRow.querySelector<HTMLElement>('.tree-node-expand');
    assert(cpuExpand, 'Top-level CPU row has no expand control');
    cpuExpand.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    const nestedModules = await kdbManager.getChildModules(cpuModuleId);
    const nestedCpu = nestedModules.find(module => module.name === 'cpu');
    assert(nestedCpu, 'The top-level CPU hierarchy module has no nested CPU instance');
    const nestedCpuRecord = kdbManager.getModuleById(nestedCpu.id);
    assert(nestedCpuRecord?.isInstance, 'Nested CPU hierarchy row is not a module instance');
    const nestedCpuDefinition = kdbManager.getModuleById(nestedCpuRecord.defModuleId);
    assert(nestedCpuDefinition?.name.includes('picorv32'),
      `Nested CPU resolves to unexpected definition ${nestedCpuDefinition?.name ?? '(missing)'}`);
    const nestedTarget = resolveHierarchySourceTarget(nestedCpu.id);
    assert(nestedTarget?.displayRange?.startLine === 6,
      `Expected nested CPU definition at source line 6, got ${nestedTarget?.displayRange?.startLine ?? '(missing)'}`);

    const nestedCpuRow = await waitFor(() => getRowForModule(nestedCpu.id), 'nested CPU hierarchy row to appear after expansion');
    report('Double-clicking the nested parameterized CPU hierarchy row…');
    const beforeNestedJumpSeq = nextJumpSeq;
    doubleClick(nestedCpuRow);
    const nestedCpuNavigation = await waitForNavigation(beforeNestedJumpSeq, 'nested CPU navigation to resolve');
    assert(nestedCpuNavigation.moduleIndex === nestedCpu.id, 'Nested navigation selected the wrong hierarchy module');
    assert(nestedCpuNavigation.target.displayModuleId === nestedCpuRecord.defModuleId,
      'Nested CPU navigation did not resolve to the parameterized CPU definition');
    await assertNavigation(nestedCpuNavigation, 6, 'nested CPU navigation');

    const refreshedCpuRow = await waitFor(() => getRowForModule(cpuModuleId), 'top-level CPU row after nested navigation');
    report('Returning to the top-level CPU hierarchy row…');
    const beforeReturnJumpSeq = nextJumpSeq;
    doubleClick(refreshedCpuRow);
    const returnedCpuNavigation = await waitForNavigation(beforeReturnJumpSeq, 'return CPU navigation to resolve');
    assert(returnedCpuNavigation.moduleIndex === cpuModuleId, 'Return navigation selected the wrong CPU hierarchy module');
    await assertNavigation(returnedCpuNavigation, 109716, 'return to top-level CPU navigation');

    report('Repeating the top-level CPU jump to verify same-file navigation remains stable…');
    const beforeRepeatJumpSeq = nextJumpSeq;
    doubleClick(refreshedCpuRow);
    const repeatedCpuNavigation = await waitForNavigation(beforeRepeatJumpSeq, 'repeated CPU navigation to resolve');
    await assertNavigation(repeatedCpuNavigation, 109716, 'repeated top-level CPU navigation');
  } finally {
    root.unmount();
    mount.replaceChildren();
  }
}
