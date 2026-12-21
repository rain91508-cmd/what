import { useState, useEffect, useRef, useCallback } from 'react';
import Editor, { useMonaco, loader } from '@monaco-editor/react';
import * as monaco from 'monaco-editor';
import { kdbManager } from '../modules/knowledge/kdbManager';
import type { editor } from 'monaco-editor';
import { LargeFileController, type FileMetadata } from '../services/largeFileController';
import type { WaveformProviderInterface, WasmSignalInfo, DisplayFormat } from '../core/waveformProviderInterface';
import { useWaveformProvider } from '../contexts/WaveformProviderContext';
import { buildWasmSignals, getSignalManager } from '../wasm/waveformProvider';
import { formatEnumValue } from '../core/waveform/signalExpansion';
import type { EnumLiteral } from '../types/kdb';
import { useT } from '../i18n';
import { withoutFolding } from './sourceViewState';

// Configure monaco loader to use local files
// Local files are copied to public/monaco-editor during build
// Use relative path to work with base URL
const getMonacoUrl = () => {
  const base = import.meta.env.BASE_URL || '/';
  return `${base}monaco-editor/min/vs`.replace(/\/+/g, '/');
};

// Configure loader to use local files
loader.config({
  paths: {
    vs: getMonacoUrl()
  }
});

// Handle loader errors (ignore cancelation errors)
loader.init().catch((err) => {
  if (err?.type === 'cancelation') {
    return;
  }
  console.error('[Monaco] Loader error:', err);
});

// Global cache for editor state (key: moduleIndex_fileId)
interface EditorStateCache {
  viewState: editor.ICodeEditorViewState;
  jumpSeq?: number;  // explicit-jump counter at save time; a bumped seq wins over restore
  expandedLines: number[];
  topLineNumber: number;
  cursorLineNumber: number | null;  // Mouse click line position
  // Large-file (windowed) mode only: the same place in ABSOLUTE file
  // lines. The fields above are model-relative (window-relative) in
  // windowed mode, so they cannot locate the user's place once a
  // fresh window is loaded around the navigation target on remount.
  // Recorded only when the mount had completed its initial
  // navigation — an earlier save is the untouched initial view,
  // not a place the user chose.
  absoluteTopLineNumber?: number;
  absoluteCursorLineNumber?: number | null;
  absoluteCursorColumn?: number;
}
const editorStateCache = new Map<string, EditorStateCache>();

interface MonacoSourceCodeWindowProps {
  tabId: string;  // Tab ID for state caching
  moduleIndex: number | null;  // Selected module (for lookups)
  displayModuleIndex?: number | null;  // Displayed module (for loading source file, e.g., def_module)
  fileId?: number | null;      // File ID (for loading file directly when displayModuleIndex is 0)
  startFromLine1?: boolean;
  signalDeclarationLine?: number;
  jumpSeq?: number;  // Bumped on every explicit jump; a repeat jump to the same line must still reveal it
  moduleStartLine?: number;  // Module start line for graying out
  moduleEndLine?: number;    // Module end line for graying out
  moduleFullName?: string;   // Module full hierarchy name for display
  editorRef?: React.MutableRefObject<editor.IStandaloneCodeEditor | null>;
  onWordClick?: (word: string, lineNumber: number, isDoubleClick: boolean, isAltKey?: boolean) => void;  // Click handler for word lookup
  onAddToTrace?: (which: 'from' | 'to', word: string, lineNumber: number) => void;  // Context menu: add word as a trace endpoint
  onWordSelectionChange?: (hasWord: boolean) => void;  // Whether the editor cursor sits on a word (enables Find Driver/Definition)
  // Signal value expansion props
  currentTime?: number;  // Current cursor time from waveform tab (LoD0Unit)
  signalRadixMap?: Map<string, DisplayFormat>;  // Signal radix map from waveform tab
  viewRange?: { start: number; end: number };  // View range from waveform tab (LoD0Unit)
  // Prefix settings for signal name conversion (from WaveformProviderContext)
  signalPrefix?: string;      // Local prefix (removed from local signal name)
  serverPrefix?: string;      // Server prefix (added to server signal name)
  spaceBeforeBracket?: boolean;  // Whether to add space before bracket in signal name
}

const modelCache = new Map<string, editor.ITextModel>();

function MonacoSourceCodeWindow({
  tabId,
  moduleIndex,
  displayModuleIndex,
  fileId,
  startFromLine1,
  signalDeclarationLine,
  jumpSeq,
  moduleStartLine,
  moduleEndLine,
  moduleFullName,
  editorRef: externalEditorRef,
  onWordClick,
  onAddToTrace,
  onWordSelectionChange,
  currentTime,
  signalRadixMap,
  viewRange,
  signalPrefix = '',
  serverPrefix = '',
  spaceBeforeBracket = false
}: MonacoSourceCodeWindowProps) {
  // Get shared provider from context
  const { provider, waveformName } = useWaveformProvider();
  const { t, language } = useT();
  const [content, setContent] = useState<string>('');
  const contentRef = useRef(content);
  contentRef.current = content;
  const [filePath, setFilePath] = useState<string>('');
  const [loading, setLoading] = useState(false);
  const [highlightLine, setHighlightLine] = useState<number | null>(null);
  const [moduleName, setModuleName] = useState<string>('');
  const [totalLines, setTotalLines] = useState<number>(0);
  const [, setIsLargeFile] = useState(false);
  const [windowStartLine, setWindowStartLine] = useState(1);
  // Mirror of windowStartLine (and last highlight) kept in a ref so decorations
  // can be translated synchronously when the large-file window changes.
  const windowStartLineRef = useRef(1);
  const largeFileWindowReadyRef = useRef(false);
  const initialLargeFileNavigationReadyRef = useRef(false);
  const lastLargeFileViewSyncKeyRef = useRef<string | null>(null);
  // Scroll-triggered window swaps must preserve the user's place.
  // The scroll handler records the absolute anchor (first visible +
  // cursor line) in scrollAnchorRef and clears navigationLoadRef;
  // navigation loads (initial open, hierarchy/signal jumps) set it.
  // onContentChange and the highlight effects consult the flag: for a
  // scroll swap they restore the anchor instead of re-applying the
  // module highlight, whose reveal otherwise snaps scroll and cursor
  // back to the module line on every swap — with the window sized so
  // the visible range + buffer barely fits, a swap triggers after
  // ~20 lines of scrolling, so the view never advances (the reported
  // "page basically stuck" for large netlists).
  const scrollAnchorRef = useRef<{ firstLine: number; cursorLine: number; cursorColumn: number } | null>(null);
  const navigationLoadRef = useRef(true);
  const scrollSwapInFlightRef = useRef(false);
  // Tab-return restore (large files): loadSourceFile found a
  // same-jumpSeq cache entry carrying an absolute saved place, so
  // this mount must put the user back there instead of revealing
  // the navigation target. While set, window loads restore the
  // scroll anchor (seeded from the cache) rather than the
  // highlight, and the reveal paths stand down. Cleared by the
  // next loadSourceFile run or by a jumpSeq bump (a fresh explicit
  // jump within the same mount).
  const tabReturnRestoreRef = useRef(false);
  const restoreJumpSeqRef = useRef<number | undefined>(undefined);
  const highlightLineRef = useRef<number | null>(null);
  const internalEditorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
  const editorRef = externalEditorRef || internalEditorRef;
  const pendingHighlightRef = useRef<number | null>(null);
  const pendingHighlightLayoutFrameRef = useRef<number | null>(null);
  const decorationsRef = useRef<string[]>([]);
  const grayOutDecorationsRef = useRef<string[]>([]);
  const monacoInstance = useMonaco();
  const largeFileControllerRef = useRef<LargeFileController | null>(null);
  const isLargeFileModeRef = useRef(false);

  // Refs mirroring the latest props so the Monaco event listeners (which are
  // attached exactly ONCE on editor mount, via onMount) always read up-to-date
  // values instead of the stale closure captured at mount time.
  //
  // Without this, after a trace-driver jumps the source to a new module scope,
  // the click handler keeps using the mount-time module range and silently
  // blocks every click (returning *before* onWordClick is invoked) — which
  // looked like "double-click does nothing, no console prints".
  const onWordClickRef = useRef(onWordClick);
  onWordClickRef.current = onWordClick;
  const onAddToTraceRef = useRef(onAddToTrace);
  onAddToTraceRef.current = onAddToTrace;
  const onWordSelectionChangeRef = useRef(onWordSelectionChange);
  onWordSelectionChangeRef.current = onWordSelectionChange;
  const moduleRangeRef = useRef<{ start?: number | null; end?: number | null }>({
    start: moduleStartLine,
    end: moduleEndLine,
  });
  moduleRangeRef.current = { start: moduleStartLine, end: moduleEndLine };

  // In windowed (large-file) mode the Monaco model only holds lines
  // [windowStartLine, windowStartLine + N - 1], so absolute file line numbers
  // must be shifted into model-relative (1-based) coordinates.
  const absToModelLine = useCallback((absLine: number): number => {
    if (isLargeFileModeRef.current && windowStartLineRef.current > 1) {
      return absLine - windowStartLineRef.current + 1;
    }
    return absLine;
  }, []);

  const syncLargeFileEditorView = useCallback((activeEditor: editor.IStandaloneCodeEditor, force = false) => {
    if (!isLargeFileModeRef.current || !largeFileWindowReadyRef.current) return;
    const model = activeEditor.getModel();
    if (!model || model.getValue() !== contentRef.current) return;

    const windowStart = windowStartLineRef.current;
    const syncKey = `${model.uri.toString()}:${model.getVersionId()}:${windowStart}`;
    if (!force && lastLargeFileViewSyncKeyRef.current === syncKey) return;

    // Reattaching this same model makes Monaco rebuild its rendered rows and
    // gutter after the async window was loaded before the editor mounted.
    activeEditor.setModel(model);
    activeEditor.layout();
    lastLargeFileViewSyncKeyRef.current = syncKey;
  }, []);

  // Widths for header sections (module info and file path)
  const [moduleInfoWidth, setModuleInfoWidth] = useState(300);
  const [isDragging, setIsDragging] = useState(false);
  const dragStartX = useRef(0);
  const dragStartWidth = useRef(0);

  // Signal value expansion state
  const expandedLines = useRef<Set<number>>(new Set());
  const viewZones = useRef<Record<number, string>>({});
  const loadingLines = useRef<Set<number>>(new Set());
  const expandDecorationsRef = useRef<string[]>([]);

  // Apply highlight to a specific line
  const applyHighlight = useCallback((editor: editor.IStandaloneCodeEditor, line: number, revealInCenter: boolean = true) => {
    if (!line) return;

    // Remember the absolute line so the highlight can be re-applied (translated)
    // after a large-file window change.
    highlightLineRef.current = line;
    if (isLargeFileModeRef.current && !largeFileWindowReadyRef.current) return;

    // App tabs can mount the editor before the async KDB window arrives. In
    // that case the model/cursor update but Monaco can keep rendering the
    // window's first line until it is laid out again.
    const layoutToContainer = () => {
      const container = editor.getDomNode()?.parentElement;
      const rect = container?.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      editor.layout({ width: Math.floor(rect.width), height: Math.floor(rect.height) });
    };
    layoutToContainer();

    // In windowed large-file mode the model only contains a slice of the file,
    // so shift the absolute line into model-relative (1-based) coordinates.
    const modelLine = absToModelLine(line);


    // Reveal the line in center of view only if requested
    if (revealInCenter) {
      editor.revealLineInCenter(modelLine);
    }
    
    // Use Monaco's built-in line highlighting via selection
    editor.setSelection(new monaco.Range(modelLine, 1, modelLine, 1));

    // The first layout can precede Monaco's asynchronous value update. Reflow
    // once more next frame so the selected line and absolute gutter are rendered
    // together; cancel stale frames when hierarchy navigation is rapid.
    if (pendingHighlightLayoutFrameRef.current !== null) {
      cancelAnimationFrame(pendingHighlightLayoutFrameRef.current);
    }
    pendingHighlightLayoutFrameRef.current = requestAnimationFrame(() => {
      pendingHighlightLayoutFrameRef.current = null;
      if (highlightLineRef.current !== line || !editor.getModel()) return;
      layoutToContainer();
      // The initial large-file window can be installed after the editor's first
      // layout; reattach after selection/scroll so Monaco rebuilds both rows and
      // the active absolute-line gutter for the committed hierarchy jump.
      if (isLargeFileModeRef.current) syncLargeFileEditorView(editor, true);
      if (revealInCenter) editor.revealLineInCenter(absToModelLine(line));
    });
    
    // Clear previous decorations
    if (decorationsRef.current.length > 0) {
      editor.deltaDecorations(decorationsRef.current, []);
      decorationsRef.current = [];
    }
    
    // Add decoration for persistent highlighting
    decorationsRef.current = editor.deltaDecorations([], [
      {
        range: new monaco.Range(modelLine, 1, modelLine, 1),
        options: {
          isWholeLine: true,
          className: 'my-highlighted-line',
          linesDecorationsClassName: 'my-line-decoration',
        }
      }
    ]);
  }, [absToModelLine, syncLargeFileEditorView]);

  // Apply gray out decoration for lines outside module range
  const applyGrayOutDecoration = useCallback((editor: editor.IStandaloneCodeEditor, startLine: number, endLine: number, _totalLines: number) => {
    if (!startLine || !endLine) return;

    const model = editor.getModel();
    const modelLineCount = model ? model.getLineCount() : 0;
    if (modelLineCount <= 0) return;

    // Clear previous gray out decorations
    if (grayOutDecorationsRef.current.length > 0) {
      editor.deltaDecorations(grayOutDecorationsRef.current, []);
      grayOutDecorationsRef.current = [];
    }

    const decorations: monaco.editor.IModelDeltaDecoration[] = [];

    // In windowed large-file mode the model only holds a slice of the file
    // starting at windowStartLine. Only the part of the module range that falls
    // inside the current window should be grayed out.
    const ws = windowStartLineRef.current;
    const windowAbsEnd = ws + modelLineCount - 1;


    // Gray out the portion of the window that lies BEFORE the module start
    const beforeAbsEnd = Math.min(startLine - 1, windowAbsEnd);
    if (beforeAbsEnd >= ws) {
      const modelEnd = beforeAbsEnd - ws + 1;
      decorations.push({
        range: new monaco.Range(1, 1, modelEnd, 1),
        options: {
          isWholeLine: true,
          className: 'grayed-out-line',
          overviewRuler: {
            color: 'rgba(200, 200, 200, 0.3)',
            position: monaco.editor.OverviewRulerLane.Full
          }
        }
      });
    }

    // Gray out the portion of the window that lies AFTER the module end
    const afterAbsStart = Math.max(endLine + 1, ws);
    if (afterAbsStart <= windowAbsEnd) {
      const modelStart = afterAbsStart - ws + 1;
      decorations.push({
        range: new monaco.Range(modelStart, 1, modelLineCount, 1),
        options: {
          isWholeLine: true,
          className: 'grayed-out-line',
          overviewRuler: {
            color: 'rgba(200, 200, 200, 0.3)',
            position: monaco.editor.OverviewRulerLane.Full
          }
        }
      });
    }

    if (decorations.length > 0) {
      grayOutDecorationsRef.current = editor.deltaDecorations([], decorations);
    }
  }, []);

  // ==================== Signal Value Expansion Functions ====================

  // Extract identifiers from line content
  const extractIdentifiers = useCallback((lineContent: string): string[] => {
    const identifierRegex = /\b[a-zA-Z_][a-zA-Z0-9_]*\b/g;
    const matches = lineContent.match(identifierRegex) || [];

    // Verilog/SystemVerilog keywords to exclude
    const keywords = new Set([
      'module', 'endmodule', 'input', 'output', 'inout', 'wire', 'reg', 'logic',
      'integer', 'real', 'parameter', 'localparam', 'assign', 'always', 'initial',
      'begin', 'end', 'if', 'else', 'case', 'casex', 'casez', 'endcase', 'for',
      'while', 'repeat', 'forever', 'posedge', 'negedge', 'or', 'and', 'not',
      'function', 'endfunction', 'task', 'endtask', 'generate', 'endgenerate',
      'specify', 'endspecify', 'primitive', 'endprimitive', 'table', 'endtable',
      'defparam', 'disable', 'force', 'release', 'fork', 'join', 'wait',
      'event', 'typedef', 'enum', 'struct', 'union', 'packed', 'signed', 'unsigned',
      'bit', 'byte', 'shortint', 'int', 'longint', 'time', 'shortreal', 'string',
      'chandle', 'virtual', 'void', 'const', 'var', 'automatic', 'static',
      'ref', 'extern', 'export', 'context', 'pure', 'import', 'export',
      'extends', 'implements', 'super', 'null', 'this', 'new', 'return',
      'break', 'continue', 'do', 'while', 'foreach', 'with', 'inside',
      'dist', 'rand', 'randc', 'constraint', 'solve', 'before', 'soft',
      'unique', 'priority', 'matches', 'tagged', 'accept_on', 'reject_on',
      'sync_accept_on', 'sync_reject_on', 'eventually', 'nexttime', 'always_ff',
      'always_comb', 'always_latch', 'assert', 'assume', 'cover', 'expect',
      'property', 'sequence', 'clocking', 'default', 'clocking', 'disable',
      'iff', 'strong', 'weak', 'until', 's_until', 'until_with', 's_until_with',
      'implies', 'iff', 'not', 'and', 'or', 'intersect', 'first_match',
      'throughout', 'within', 'ended', 'matched', 'triggered', 'posedge', 'negedge',
      'edge', 'deassign', 'release', 'wait', 'wait_order', 'alias', 'modport',
      'clockvar', 'input', 'output', 'inout', 'ref'
    ]);

    return [...new Set(matches.filter(id => !keywords.has(id)))];
  }, []);

  // Convert signal name for server query (apply prefix settings)
  const convertSignalNameForServer = useCallback((localFullName: string, localspaceBeforeBracket: boolean = spaceBeforeBracket): string => {
    // Step 1: Remove local prefix if present
    let serverName = localFullName;
    if (signalPrefix && localFullName.startsWith(signalPrefix)) {
      serverName = localFullName.slice(signalPrefix.length);
    }

    // Step 2: Add server prefix
    if (serverPrefix) {
      serverName = serverPrefix + serverName;
    }

    // Step 3: Handle space before bracket
    if (localspaceBeforeBracket) {
      // Add space before [ if not already present
      serverName = serverName.replace(/\[/g, ' [');
    }

    return serverName;
  }, [signalPrefix, serverPrefix, spaceBeforeBracket]);

  // Lookup signals in KDB
  const lookupSignals = useCallback(async (
    identifiers: string[],
    lookupModuleIndex: number
  ): Promise<Array<{
    globalId: number;
    shortName: string;
    fullName: string;
    width: number;
    msb: number;
    lsb: number;
    enumLiterals?: EnumLiteral[];
  }>> => {
    const signals: Array<{
      globalId: number;
      shortName: string;
      fullName: string;
      width: number;
      msb: number;
      lsb: number;
      enumLiterals?: EnumLiteral[];
    }> = [];

    for (const id of identifiers) {
      try {
        const globalId = await kdbManager.findSignalByName(lookupModuleIndex, id);
        if (globalId !== null) {
          const signal = await kdbManager.buildSignal(globalId);
          if (signal) {
            const width = signal.msb !== signal.lsb
              ? Math.abs(signal.msb - signal.lsb) + 1
              : 1;
            signals.push({
              globalId,
              shortName: signal.name,
              fullName: signal.fullName,
              width,
              msb: signal.msb,
              lsb: signal.lsb,
              enumLiterals: signal.enumLiterals,
            });
          }
        }
      } catch (err) {
        console.warn('[MonacoSourceCodeWindow] Failed to lookup signal:', id, err);
      }
    }

    return signals;
  }, []);

  // Create ViewZone for signal values
  const createSignalValueViewZone = useCallback((
    editor: editor.IStandaloneCodeEditor,
    lineNumber: number,
    signalValues: Array<{
      shortName: string;
      fullName: string;
      value: string;
      width: number;
      msb: number;
      lsb: number;
      radix: DisplayFormat;
      valueType: string;
    }>
  ) => {
    const domNode = document.createElement('div');
    domNode.className = 'signal-value-zone';

    // Format time display
    const timeNs = currentTime !== undefined ? currentTime / 1000 : 0;
    const timeDisplay = `${timeNs.toFixed(3)} ns`;

    let html = `
      <div class="signal-zone-header">
        <span class="time-icon">⏱</span>
        <span class="time-label">${t('panel.source.cursorTime')}</span>
        <span class="time-value">${timeDisplay}</span>
      </div>
      <table class="signal-value-table">
        <thead>
          <tr>
            <th>${t('panel.source.signal')}</th>
            <th>${t('panel.source.value')}</th>
            <th>${t('panel.source.width')}</th>
            <th>${t('panel.source.radix')}</th>
          </tr>
        </thead>
        <tbody>
    `;

    for (const sig of signalValues) {
      const valueClass = sig.valueType === 'has_x' ? 'value-x' :
                         sig.valueType === 'has_z' ? 'value-z' : 'value-normal';
      const widthStr = sig.width > 1 ? `[${sig.msb}:${sig.lsb}]` : '[0]';

      html += `
        <tr>
          <td class="signal-name" title="${sig.fullName}">${sig.shortName}</td>
          <td class="signal-value ${valueClass}">${sig.value}</td>
          <td class="signal-width">${widthStr}</td>
          <td class="signal-radix">${sig.radix}</td>
        </tr>
      `;
    }

    html += '</tbody></table>';
    domNode.innerHTML = html;

    // Calculate dynamic height - increased for better visibility
    const rowHeight = 28; // Increased from 22
    const headerHeight = 32; // Increased from 28
    const padding = 24; // Increased from 20 to accommodate bottom margin/padding
    const heightInPx = headerHeight + signalValues.length * rowHeight + padding;

    editor.changeViewZones(accessor => {
      // Remove existing zone if any
      if (viewZones.current[lineNumber]) {
        accessor.removeZone(viewZones.current[lineNumber]);
      }

      const zoneId = accessor.addZone({
        afterLineNumber: lineNumber,
        heightInPx,
        domNode,
      });

      viewZones.current[lineNumber] = zoneId;
    });
  }, [currentTime, t]);

  // Create ViewZone for error messages
  const createErrorViewZone = useCallback((
    editor: editor.IStandaloneCodeEditor,
    lineNumber: number,
    errorMessage: string
  ) => {
    const domNode = document.createElement('div');
    domNode.className = 'signal-value-zone';
    domNode.style.borderLeftColor = '#f44336'; // Red for errors

    const html = `
      <div style="padding: 8px 12px; color: #f44336; font-family: 'Consolas', monospace; font-size: 12px;">
        <div style="display: flex; align-items: center; gap: 8px; margin-bottom: 8px;">
          <span>⚠️</span>
          <span style="font-weight: 600;">Failed to load signal values</span>
        </div>
        <div style="color: #666;">${errorMessage}</div>
      </div>
    `;

    domNode.innerHTML = html;

    const heightInPx = 60; // Fixed height for error message

    editor.changeViewZones(accessor => {
      // Remove existing zone if any
      if (viewZones.current[lineNumber]) {
        accessor.removeZone(viewZones.current[lineNumber]);
      }

      const zoneId = accessor.addZone({
        afterLineNumber: lineNumber,
        heightInPx,
        domNode,
      });

      viewZones.current[lineNumber] = zoneId;
    });
  }, []);

  // Remove ViewZone
  const removeViewZone = useCallback((
    editor: editor.IStandaloneCodeEditor,
    lineNumber: number
  ) => {
    if (!viewZones.current[lineNumber]) return;

    editor.changeViewZones(accessor => {
      accessor.removeZone(viewZones.current[lineNumber]);
      delete viewZones.current[lineNumber];
    });
  }, []);

  // Update expand decorations (only within module range)
  const updateExpandDecorations = useCallback((
    editor: editor.IStandaloneCodeEditor,
    startLine?: number,
    endLine?: number
  ) => {
    const model = editor.getModel();
    if (!model) return;

    const decorations: monaco.editor.IModelDeltaDecoration[] = [];
    const lineCount = model.getLineCount();

    // Determine range to show expand icons
    const effectiveStartLine = startLine || 1;
    const effectiveEndLine = endLine || lineCount;

    for (let line = 1; line <= lineCount; line++) {
      // Only show decoration if within module range
      const isInModuleRange = line >= effectiveStartLine && line <= effectiveEndLine;
      if (!isInModuleRange) continue;

      let className = 'signal-expand-icon';
      if (loadingLines.current.has(line)) {
        className = 'signal-loading-icon';
      } else if (expandedLines.current.has(line)) {
        className = 'signal-collapse-icon';
      }

      decorations.push({
        range: new monaco.Range(line, 1, line, 1),
        options: {
          isWholeLine: true,
          glyphMarginClassName: className,
        }
      });
    }

    expandDecorationsRef.current = editor.deltaDecorations(
      expandDecorationsRef.current,
      decorations
    );
  }, []);

  // Expand line to show signal values
  const expandLine = useCallback(async (
    editor: editor.IStandaloneCodeEditor,
    lineNumber: number
  ) => {
    const model = editor.getModel();
    if (!model) {
      console.warn('[Expand] No model available for line:', lineNumber);
      return;
    }

    if (!displayModuleIndex) {
      console.warn('[Expand] No displayModuleIndex available for line:', lineNumber);
      return;
    }

    // Get line content
    const lineContent = model.getLineContent(lineNumber);
    console.log('[Expand] Expanding line', lineNumber, 'content:', lineContent.substring(0, 50));

    // Extract identifiers
    const identifiers = extractIdentifiers(lineContent);
    if (identifiers.length === 0) {
      console.log('[Expand] No identifiers found in line:', lineNumber);
      return;
    }
    console.log('[Expand] Found identifiers:', identifiers);

    // Lookup signals in KDB
    const signals = await lookupSignals(identifiers, displayModuleIndex);
    if (signals.length === 0) {
      console.log('[Expand] No matching signals found for line:', lineNumber);
      return;
    }
    console.log('[Expand] Found signals:', signals.map(s => s.shortName));

    // Fetch values for each signal
    const signalValues: Array<{
      shortName: string;
      fullName: string;
      value: string;
      width: number;
      msb: number;
      lsb: number;
      radix: DisplayFormat;
      valueType: string;
    }> = [];

    // First, fetch data for all signals to populate the cache
    // This is necessary because getSignalValueAtTime reads from the cache
    // Use original signal names (not converted), let WASM handle the conversion
    let fetchError: string | null = null;
    let fetchSuccess = false;
    let lastSpaceBeforeBracket = false;
    
    if (provider && currentTime !== undefined && signals.length > 0 && waveformName) {
      try {
        // Build WasmSignalInfo array for all signals using ORIGINAL names
        // Use buildWasmSignals to get correct draw_sig_id from SignalIdManager
        const uiSignals = signals.map((sig) => ({
          global_id: sig.globalId,
          name: sig.fullName,
          row: 0,
          width: sig.width,
          displayFormat: (() => {
            const serverName = convertSignalNameForServer(sig.fullName);
            const mapFormat = signalRadixMap?.get(serverName) ?? signalRadixMap?.get(sig.fullName);
            // 23.2: a KDB-known radix is the annotation's default - an
            // enum signal defaults to its literals, as in the wave view.
            const radix = mapFormat || (sig.enumLiterals?.length ? 'enum' as const : (sig.width > 1 ? 'hex' as const : 'bin' as const));
            // The WASM has no enum format: fetch as dec, map client-side.
            return radix === 'enum' ? 'dec' as const : radix;
          })(),
        }));

        // Build wasm signals with correct draw_sig_id from SignalIdManager
        const wasmSignalsWithDrawId = await buildWasmSignals(uiSignals, waveformName);
        
        // Convert to WasmSignalInfo format
        const allWasmSignals: WasmSignalInfo[] = wasmSignalsWithDrawId.map((sig, index) => ({
          globalId: sig.global_id,
          name: sig.name,
          row: sig.row,
          width: sig.width,
          drawSigId: sig.draw_sig_id,  // Use correct draw_sig_id from SignalIdManager
          displayFormat: sig.display_format === 'auto' ? undefined : sig.display_format as DisplayFormat,
          isSigned: sig.is_signed,
        }));

        // Define a small viewport around the current time to fetch data
        // Use ±10 to ensure we get LoD0 (original data, no downsampling)
        const timeWindow = 10; // Fetch 10 units around current time (LoD0)
        const viewport = {
          startTime: Math.max(0, currentTime - timeWindow),
          endTime: currentTime + timeWindow,
          width: 800,
          height: 600,
        };

        const signalNames = allWasmSignals.map(s => s.name);

        // Helper function to check if error is 404 (signal not found)
        // Check both the error message and the cause (for wrapped errors)
        const is404Error = (err: any) => {
          const message = err?.message || '';
          const causeMessage = err?.cause?.message || '';
          return message.includes('404') || message.includes('SIGNAL_NOT_FOUND') ||
                 causeMessage.includes('404') || causeMessage.includes('SIGNAL_NOT_FOUND');
        };
        
        // Helper function to fetch with timeout and wait for WASM to be ready
        const fetchWithTimeout = async (sigNames: string[], spaceBeforeBracketSetting: boolean) => {
          const fetchPromise = provider.fetchAndGetSegments(
            sigNames,
            viewport,
            allWasmSignals,
            'hex',
            signalPrefix,
            serverPrefix,
            spaceBeforeBracketSetting
          );
          
          const timeoutPromise = new Promise<never>((_, reject) => 
            setTimeout(() => reject(new Error('Fetch timeout')), 5000)
          );
          
          const result = await Promise.race([fetchPromise, timeoutPromise]);
          
          // Wait for WASM to process the fetched data
          await new Promise(resolve => setTimeout(resolve, 1000));
          
          return result;
        };

        // First attempt with current spaceBeforeBracket setting
        let is404 = false;
        lastSpaceBeforeBracket = spaceBeforeBracket;
        let hasActualData = false;  // Track if signal_data has actual data
        
        try {
          const segments = await fetchWithTimeout(signalNames, spaceBeforeBracket);
          
          if (segments && segments.length > 0) {
            fetchSuccess = true;
            hasActualData = true;
          } else {
            console.log('[Expand] Fetch returned empty segments');
            // Check if signal_data has actual data (transitions or buckets > 0)
            for (const sigName of signalNames) {
              const stats = await (provider as any).getSignalDataStats?.(sigName);
              if (stats && (stats.transitions > 0 || stats.buckets > 0)) {
                hasActualData = true;
                break;
              }
            }
            if (hasActualData) {
              fetchSuccess = true;
            }
          }
        } catch (err: any) {
          console.log(`[Expand] Fetch failed with current spaceBeforeBracket:`, err.message);
          
          if (is404Error(err)) {
            // 404 error means signal not found - don't retry, try opposite space immediately
            is404 = true;
            console.log('[Expand] 404 error detected - will try opposite spaceBeforeBracket');
          } else {
            // Timeout or other error - retry with current setting
            console.log('[Expand] Timeout or other error - will retry');
            const maxRetries = 2;
            for (let attempt = 1; attempt <= maxRetries && !fetchSuccess; attempt++) {
              try {
                console.log(`[Expand] Retrying (attempt ${attempt + 1}/${maxRetries + 1})...`);
                const retrySegments = await fetchWithTimeout(signalNames, spaceBeforeBracket);
                
                if (retrySegments && retrySegments.length > 0) {
                  fetchSuccess = true;
                  console.log(`[Expand] Retry succeeded: ${retrySegments.length} segments`);
                  break;
                }
              } catch (retryErr: any) {
                if (is404Error(retryErr)) {
                  is404 = true;
                  console.log('[Expand] 404 error on retry - will try opposite space');
                  break;
                }
                console.log(`[Expand] Retry failed (attempt ${attempt + 1}):`, retryErr.message);
                
                if (attempt < maxRetries) {
                  await new Promise(resolve => setTimeout(resolve, 100));
                }
              }
            }
          }
        }

        // If fetch failed (404, timeout, or empty), try with opposite spaceBeforeBracket
        const hasMultiBitSignals = signals.some(s => s.width > 1);
        if (!fetchSuccess && (is404 || hasMultiBitSignals || !fetchError)) {
          console.log(`[Expand] Trying opposite spaceBeforeBracket (is404=${is404}, hasMultiBit=${hasMultiBitSignals})`);
          let oppositeFetchSuccess = false;
          try {
            const oppositeSegments = await fetchWithTimeout(signalNames, !spaceBeforeBracket);
            
            if (oppositeSegments && oppositeSegments.length > 0) {
              console.log(`[Expand] Successfully fetched ${oppositeSegments.length} segments with opposite spaceBeforeBracket=${!spaceBeforeBracket} (LoD0)`);
              fetchSuccess = true;
              oppositeFetchSuccess = true;
              fetchError = null;
              lastSpaceBeforeBracket = !spaceBeforeBracket;  // Use opposite space for getSignalValueAtTime
            } else {
              console.log('[Expand] Fetch returned empty segments with opposite space setting');
              // Revert to original space setting for getSignalValueAtTime
              lastSpaceBeforeBracket = spaceBeforeBracket;
            }
          } catch (err: any) {
            console.log(`[Expand] Failed with opposite spaceBeforeBracket:`, err.message);
            // Revert to original space setting for getSignalValueAtTime
            lastSpaceBeforeBracket = spaceBeforeBracket;
          }
          
          // If opposite space fetch failed, use original space for getSignalValueAtTime
          if (!oppositeFetchSuccess) {
            console.log(`[Expand] Opposite space fetch failed, will use original spaceBeforeBracket=${spaceBeforeBracket} for getSignalValueAtTime`);
          }
        }
        
        if (!fetchSuccess && !fetchError) {
          fetchError = 'No data fetched';
        }
        
        console.log('[Expand] Fetch completed, success=' + fetchSuccess + ', error=' + fetchError);
      } catch (err: any) {
        console.warn('[MonacoSourceCodeWindow] Failed to fetch signal data:', err.message);
        fetchError = `Failed to fetch data: ${err.message}`;
      }
    }
    
    // Note: Don't return early on fetch error - continue to getSignalValueAtTime which has retry logic
    // The getSignalValueAtTime will handle the case where data is not yet available

    // Now get values for each signal
    for (const sig of signals) {
      // Calculate server name for display and radix lookup
      const serverName = convertSignalNameForServer(sig.fullName, lastSpaceBeforeBracket);
      
      // Get radix from waveform tab using server name, or use default.
      // 23.2: a KDB-known radix is the default - an enum signal defaults
      // to its literals, as in the wave view.
      const mapFormat = signalRadixMap?.get(serverName) ?? signalRadixMap?.get(sig.fullName);
      const radix: DisplayFormat = mapFormat || (sig.enumLiterals?.length ? 'enum' : (sig.width > 1 ? 'hex' : 'bin'));
      // The WASM has no enum format: fetch as dec, map client-side.
      const fetchRadix = (radix === 'enum' ? 'dec' : radix) as 'hex' | 'bin' | 'oct' | 'dec';

      try {
        if (provider && currentTime !== undefined && waveformName) {
          // Use ORIGINAL signal name for cache lookup
          // The cache is populated by fetchAndGetSegments using original names
          const originalSignalName = sig.fullName;
          
          // Build UI signal format for buildWasmSignals
          const uiSignal = {
            global_id: sig.globalId,
            name: originalSignalName,
            row: 0,
            width: sig.width,
            displayFormat: fetchRadix,
          };
          
          // Build wasm signal with correct draw_sig_id from SignalIdManager
          const wasmSignalsWithDrawId = await buildWasmSignals([uiSignal], waveformName);
          
          // Convert to WasmSignalInfo format
          const wasmSignals: WasmSignalInfo[] = wasmSignalsWithDrawId.map((s) => ({
            globalId: s.global_id,
            name: s.name,
            row: s.row,
            width: s.width,
            drawSigId: s.draw_sig_id,  // Use correct draw_sig_id from SignalIdManager
            displayFormat: s.display_format === 'auto' ? undefined : s.display_format as DisplayFormat,
            isSigned: s.is_signed,
          }));

          // First attempt: use current spaceBeforeBracket setting
          let valueInfo = await provider.getSignalValueAtTime(
            originalSignalName,  // Use ORIGINAL name for cache lookup
            currentTime,
            wasmSignals,
            fetchRadix,
            signalPrefix,
            serverPrefix,
            lastSpaceBeforeBracket,
            viewRange  // Pass view range from waveform tab
          );

          // If no value found, retry with delay (WASM may still be processing fetched data)
          if (!valueInfo) {
            for (let retryCount = 0; retryCount < 10 && !valueInfo; retryCount++) {
              await new Promise(resolve => setTimeout(resolve, 500));
              valueInfo = await provider.getSignalValueAtTime(
                originalSignalName,
                currentTime,
                wasmSignals,
                fetchRadix,
                signalPrefix,
                serverPrefix,
                lastSpaceBeforeBracket,
                viewRange  // Pass view range from waveform tab
              );
              if (valueInfo) {
                break;
              }
            }
          }

          if (valueInfo) {
            // Handle both camelCase (displayStr) and snake_case (display_str) from WASM
            const rawDisplayStr = (valueInfo as any).displayStr || (valueInfo as any).display_str || '0x0';
            const displayStr = radix === 'enum' ? formatEnumValue(rawDisplayStr, sig.enumLiterals) : rawDisplayStr;
            const valueType = (valueInfo as any).valueType || (valueInfo as any).value_type || 'normal';
            
            signalValues.push({
              ...sig,
              value: displayStr,
              radix,
              valueType: valueType,
            });
          }
        }
      } catch (err) {
        console.warn('[MonacoSourceCodeWindow] Failed to get value for', serverName, err);
      }
    }

    if (signalValues.length === 0) {
      console.log('[Expand] No signal values to display for line:', lineNumber);
      // Show error message if fetch had an error
      if (fetchError) {
        createErrorViewZone(editor, lineNumber, fetchError);
      }
      return;
    }

    // Create ViewZone
    console.log('[Expand] Creating ViewZone for line', lineNumber, 'with', signalValues.length, 'signals');
    createSignalValueViewZone(editor, lineNumber, signalValues);
    console.log('[Expand] Successfully expanded line:', lineNumber);
  }, [currentTime, displayModuleIndex, provider, signalRadixMap, extractIdentifiers, lookupSignals, createSignalValueViewZone, language]);

  // Toggle line expansion
  const toggleLineExpansion = useCallback(async (
    editor: editor.IStandaloneCodeEditor,
    lineNumber: number
  ) => {
    const isExpanded = expandedLines.current.has(lineNumber);

    if (isExpanded) {
      // Collapse
      removeViewZone(editor, lineNumber);
      expandedLines.current.delete(lineNumber);
      
      // Update cache immediately with a copy of the array
      const cacheKey = tabId;
      const existingState = editorStateCache.get(cacheKey);
      const expandedLinesCopy = Array.from(expandedLines.current);
      if (existingState) {
        editorStateCache.set(cacheKey, {
          ...existingState,
          expandedLines: expandedLinesCopy,
        });
        console.log('[State] Collapsed line', lineNumber, '- saved', expandedLinesCopy.length, 'expanded lines to cache');
      } else {
        // Cache doesn't exist yet, create it with expandedLines
        const topLineNumber = editor.getVisibleRanges()[0]?.startLineNumber || 1;
        const cursorPosition = editor.getPosition();
        const cursorLineNumber = cursorPosition?.lineNumber || null;
        const viewState = editor.saveViewState();
        
        editorStateCache.set(cacheKey, {
          viewState: viewState!,
          jumpSeq,
          expandedLines: expandedLinesCopy,
          topLineNumber,
          cursorLineNumber,
        });
        console.log('[State] Collapsed line', lineNumber, '- created cache with', expandedLinesCopy.length, 'expanded lines');
      }
    } else {
      // Expand
      if (!provider) {
        alert('No waveform loaded. Please open a waveform file first to view signal values.');
        return;
      }

      if (currentTime === undefined) {
        alert('No cursor time available. Please open a waveform tab first.');
        return;
      }

      if (!displayModuleIndex) {
        return;
      }

      loadingLines.current.add(lineNumber);
      updateExpandDecorations(editor, moduleStartLine, moduleEndLine);

      try {
        await expandLine(editor, lineNumber);
        expandedLines.current.add(lineNumber);
        
        // Update cache immediately with a copy of the array
        const cacheKey = tabId;
        const existingState = editorStateCache.get(cacheKey);
        const expandedLinesCopy = Array.from(expandedLines.current);
        if (existingState) {
          editorStateCache.set(cacheKey, {
            ...existingState,
            expandedLines: expandedLinesCopy,
          });
          console.log('[State] Expanded line', lineNumber, '- saved', expandedLinesCopy.length, 'expanded lines to cache');
        } else {
          // Cache doesn't exist yet, create it with expandedLines
          const topLineNumber = editor.getVisibleRanges()[0]?.startLineNumber || 1;
          const cursorPosition = editor.getPosition();
          const cursorLineNumber = cursorPosition?.lineNumber || null;
          const viewState = editor.saveViewState();
          
          editorStateCache.set(cacheKey, {
            viewState: viewState!,
            expandedLines: expandedLinesCopy,
            topLineNumber,
            cursorLineNumber,
          });
          console.log('[State] Expanded line', lineNumber, '- created cache with', expandedLinesCopy.length, 'expanded lines');
        }
      } finally {
        loadingLines.current.delete(lineNumber);
        updateExpandDecorations(editor, moduleStartLine, moduleEndLine);
      }
    }
  }, [currentTime, displayModuleIndex, moduleStartLine, moduleEndLine, expandLine, removeViewZone, updateExpandDecorations, provider, tabId, jumpSeq]);

  // Handle drag start for resizing module info width
  const handleDragStart = (e: React.MouseEvent) => {
    e.preventDefault();
    setIsDragging(true);
    dragStartX.current = e.clientX;
    dragStartWidth.current = moduleInfoWidth;
  };

  // Handle drag move
  useEffect(() => {
    const handleMouseMove = (e: MouseEvent) => {
      if (!isDragging) return;
      const delta = e.clientX - dragStartX.current;
      const newWidth = Math.max(100, Math.min(600, dragStartWidth.current + delta));
      setModuleInfoWidth(newWidth);
    };

    const handleMouseUp = () => {
      setIsDragging(false);
    };

    if (isDragging) {
      document.addEventListener('mousemove', handleMouseMove);
      document.addEventListener('mouseup', handleMouseUp);
      return () => {
        document.removeEventListener('mousemove', handleMouseMove);
        document.removeEventListener('mouseup', handleMouseUp);
      };
    }
  }, [isDragging, moduleInfoWidth]);

  // Handle editor mount
  const handleEditorDidMount = useCallback((editor: editor.IStandaloneCodeEditor) => {
    editorRef.current = editor;
    console.log('[State] Editor mounted for tabId:', tabId);

    // A source tab can mount before Monaco has measured its app panel. In that
    // case Monaco keeps its 5x5 fallback layout even though the panel is visible.
    // Size from the actual container once now, then keep the editor aligned as
    // the tab or split pane changes size.
    const container = editor.getDomNode()?.parentElement;
    const layoutToContainer = () => {
      const rect = container?.getBoundingClientRect();
      if (!rect || rect.width <= 0 || rect.height <= 0) return;
      editor.layout({ width: Math.floor(rect.width), height: Math.floor(rect.height) });
    };
    let layoutObserver: ResizeObserver | null = null;
    if (container && typeof ResizeObserver !== 'undefined') {
      layoutObserver = new ResizeObserver(layoutToContainer);
      layoutObserver.observe(container);
    }
    layoutToContainer();
    // The App may load the KDB window before this lazy editor chunk mounts.
    // In that order the post-commit effect has no editor ref to synchronize.
    syncLargeFileEditorView(editor);
    let syncFrame: number | null = null;
    const layoutFrame = requestAnimationFrame(() => {
      layoutToContainer();
      syncFrame = requestAnimationFrame(() => {
        syncFrame = null;
        layoutToContainer();
        // Monaco's onMount callback can run before its first view rows exist;
        // force a second reattachment after that initial render has settled.
        syncLargeFileEditorView(editor, true);
      });
    });
    editor.onDidDispose(() => {
      cancelAnimationFrame(layoutFrame);
      if (syncFrame !== null) cancelAnimationFrame(syncFrame);
      layoutObserver?.disconnect();
    });

    // Restore state if available (use tabId as cache key for stable identity)
    const cacheKey = tabId;
    const savedStateRaw = editorStateCache.get(cacheKey);
    const savedState = savedStateRaw && savedStateRaw.jumpSeq === jumpSeq ? savedStateRaw : undefined;
    if (savedState) {
      console.log('[State] Found saved state for tabId:', cacheKey, {
        expandedLinesCount: savedState.expandedLines.length,
        topLineNumber: savedState.topLineNumber,
        cursorLineNumber: savedState.cursorLineNumber,
      });

      // Large-file tab return: the saved view state's scroll/cursor
      // coordinates belong to the previous window's model, and the
      // saved top line below is window-relative — restoring either
      // lands on the wrong range. loadSourceFile/onContentChange
      // restore the absolute saved place instead; only the
      // expanded-line restore in the timeout still applies.
      const isLargeReturn = isLargeFileModeRef.current &&
        typeof savedState.absoluteTopLineNumber === 'number';
      if (!isLargeReturn) {
        // Restore view state (includes scroll position and cursor position)
        editor.restoreViewState(withoutFolding(savedState.viewState));
      }

      // Restore expanded lines after a short delay to ensure editor is ready
      setTimeout(async () => {
        console.log('[State] Restoring', savedState.expandedLines.length, 'expanded lines...');
        
        // Restore each expanded line sequentially
        for (const lineNumber of savedState.expandedLines) {
          console.log('[State] Attempting to restore line:', lineNumber);
          await expandLine(editor, lineNumber);
          console.log('[State] Finished restoring line:', lineNumber);
        }
        
        console.log('[State] Successfully restored expanded lines:', savedState.expandedLines);

        // Update expandedLines ref to match restored state
        savedState.expandedLines.forEach(lineNumber => {
          expandedLines.current.add(lineNumber);
        });
        console.log('[State] Updated expandedLines ref:', Array.from(expandedLines.current));

        // Apply highlight line if exists (from Tab's signalDeclarationLine)
        // Don't reveal in center when restoring from cache (preserve scroll position)
        // (Skipped on a large-file tab return: both the highlight and
        // the window-relative top line below would move the view off
        // the restored absolute place.)
        if (!isLargeReturn && highlightLine) {
          applyHighlight(editor, highlightLine, false);
        }

        // Restore top line position (what was at the top of the viewport)
        if (!isLargeReturn && savedState.topLineNumber) {
          editor.setScrollTop(editor.getTopForLineNumber(savedState.topLineNumber));
          console.log('[State] Restored top line position to:', savedState.topLineNumber);
        }

        // Cache kept: repeated tab switches restore the range
        // again; an explicit jump bumps jumpSeq and wins instead.
      }, 100);
    } else {
      console.log('[State] No saved state found for tabId:', tabId);
      // No cached state, but have highlightLine - apply it directly
      // Reveal in center since there's no previous scroll position to preserve
      if (highlightLine) {
        setTimeout(() => {
          applyHighlight(editor, highlightLine, true);
        }, 100);
      }
    }

    // Handle single click (and double-click detection) - use onMouseDown
    const handleMouseDown = (e: monaco.editor.IEditorMouseEvent) => {
      if (e.target.type !== monaco.editor.MouseTargetType.CONTENT_TEXT) return;

      const position = e.target.position;
      if (!position) return;

      const lineNumber = position.lineNumber;

      // Check if line is within the CURRENT module range (read live via ref so
      // it always reflects the displayed scope, not the mount-time closure).
      // If outside, block the click — the signal belongs to a different module
      // and should not be traced from this scope.
      const { start: modStart, end: modEnd } = moduleRangeRef.current;
      if (modStart && modEnd) {
        if (lineNumber < modStart || lineNumber > modEnd) {
          return; // Outside range, do nothing
        }
      }

      // Get the word at the clicked position
      const model = editor.getModel();
      if (!model) return;

      const wordInfo = model.getWordAtPosition(position);
      if (!wordInfo) return;

      const word = wordInfo.word;

      // detail === 2 indicates a double click (Monaco's IMouseEvent carries the
      // click count). Fall back to single-click otherwise.
      const isDoubleClick = e.event.detail === 2;

      // Call the callback (live ref, always up to date). Alt is forwarded so
      // Alt+double-click can trace loads instead of drivers.
      if (onWordClickRef.current) {
        onWordClickRef.current(word, lineNumber, isDoubleClick, e.event.altKey);
      }
    };

    // Handle glyph margin click for signal value expansion
    const handleGlyphMarginClick = (e: monaco.editor.IEditorMouseEvent) => {
      if (e.target.type !== monaco.editor.MouseTargetType.GUTTER_GLYPH_MARGIN) {
        return;
      }

      const lineNumber = e.target.position?.lineNumber;
      if (!lineNumber) return;

      // Check if line is within display module range (same logic as driver lookup)
      const { start: modStart, end: modEnd } = moduleRangeRef.current;
      if (modStart && modEnd) {
        if (lineNumber < modStart || lineNumber > modEnd) {
          return; // Silently ignore clicks outside module range
        }
      }

      toggleLineExpansion(editor, lineNumber);
    };

    // Subscribe to events
    const disposable1 = editor.onMouseDown(handleMouseDown);

    // Trace endpoints: right-clicking a word offers "Add to Trace
    // From/To" in Monaco's context menu; App resolves the word to a
    // signal and fills the Trace tab fields.
    const traceCtxKey = editor.createContextKey<boolean>('whatWordIsSignal', false);
    let traceCtxWord = '';
    let traceCtxLine = 0;
    editor.onContextMenu((e) => {
      const pos = e.target.position;
      const model = editor.getModel();
      const w = pos && model ? model.getWordAtPosition(pos) : null;
      traceCtxWord = w ? w.word : '';
      traceCtxLine = pos ? pos.lineNumber : 0;
      traceCtxKey.set(!!w);
    });
    const addTraceAction = (which: 'from' | 'to', label: string, order: number) => {
      editor.addAction({
        id: `what.addToTrace.${which}`,
        label,
        contextMenuGroupId: 'navigation',
        contextMenuOrder: order,
        precondition: 'whatWordIsSignal',
        run: () => {
          if (traceCtxWord && onAddToTraceRef.current) {
            onAddToTraceRef.current(which, traceCtxWord, traceCtxLine);
          }
        },
      });
    };
    addTraceAction('from', 'Add to Trace From', 1.51);
    addTraceAction('to', 'Add to Trace To', 1.52);
    const disposable4 = editor.onMouseDown(handleGlyphMarginClick);

    // Report whether the cursor sits on a word so App can enable the
    // Navigate > Find Driver / Find Definition items (P2-#1).
    let lastHasWord: boolean | null = null;
    const reportWordAtCursor = () => {
      const model = editor.getModel();
      const pos = editor.getPosition();
      const has = !!(model && pos && model.getWordAtPosition(pos));
      if (has !== lastHasWord) {
        lastHasWord = has;
        onWordSelectionChangeRef.current?.(has);
      }
    };
    const disposable5 = editor.onDidChangeCursorPosition(reportWordAtCursor);
    reportWordAtCursor();

    // Handle scroll for large file mode
    const disposable3 = editor.onDidScrollChange(async () => {
      const controller = largeFileControllerRef.current;
      if (!isLargeFileModeRef.current || !controller || !largeFileWindowReadyRef.current) return;
      if (!initialLargeFileNavigationReadyRef.current) return;
      if (!controller.isWindowReady()) return;

      const windowStart = windowStartLineRef.current;
      if (controller.getWindowState().startLine !== windowStart) return;

      const visibleRanges = editor.getVisibleRanges();
      if (!visibleRanges || visibleRanges.length === 0) return;

      const visibleRange = visibleRanges[0];
      const visibleStart = visibleRange.startLineNumber;
      const visibleEnd = visibleRange.endLineNumber;

      // Adjust for window offset in large file mode
      const adjustedStart = visibleStart + windowStart - 1;
      const adjustedEnd = visibleEnd + windowStart - 1;

      // Only a scroll that leaves the loaded window's buffered range
      // swaps the window, and only a swap can lose the user's place
      // (the read-only value swap resets Monaco's scroll state).
      // Capture the anchor only then — and never while a swap is in
      // flight: the swap's own scroll-reset event would otherwise
      // overwrite the anchor with the new window's top line.
      if (scrollSwapInFlightRef.current) return;
      const ws = controller.getWindowState();
      if (ws.startLine <= adjustedStart - 1000 && ws.endLine >= adjustedEnd + 1000) return;

      const cursorPos = editor.getPosition();
      navigationLoadRef.current = false;
      scrollAnchorRef.current = {
        firstLine: adjustedStart,
        cursorLine: cursorPos ? cursorPos.lineNumber + windowStart - 1 : adjustedStart,
        cursorColumn: cursorPos ? cursorPos.column : 1,
      };
      scrollSwapInFlightRef.current = true;

      try {
        // Ask for +-500 lines beyond the visible range: the
        // controller adds its own +-1000 buffer, so the loaded
        // window then covers ~1500 lines past the view and the next
        // swap is ~500 lines of scrolling away instead of ~3 (the
        // bare visible range leaves the trailing buffer exactly
        // consumed, so every further notch would reload the window).
        await controller.ensureWindow(adjustedStart - 500, adjustedEnd + 500);
        if (controller.getWindowState().startLine === windowStart &&
            controller.getWindowState().endLine === ws.endLine) {
          // No swap happened (a covering load was already in flight):
          // release the guard and drop the unused anchor.
          scrollSwapInFlightRef.current = false;
          scrollAnchorRef.current = null;
        }
      } catch (error) {
        scrollSwapInFlightRef.current = false;
        console.error('[MonacoSourceCodeWindow] Failed to load visible large-file window:', error);
      }
    });

    // Check if there's a pending highlight to apply
    // Only reveal in center if no cached state (preserve scroll position when restoring)
    const cachedForMount = editorStateCache.get(tabId);
    const hasCachedState = !!cachedForMount && cachedForMount.jumpSeq === jumpSeq;
    setTimeout(() => {
      const initialLargeFileTarget = signalDeclarationLine ?? (startFromLine1 ? 1 : null) ??
        pendingHighlightRef.current ?? highlightLineRef.current ?? highlightLine ?? moduleStartLine;
      if (pendingHighlightRef.current) {
        applyHighlight(editor, pendingHighlightRef.current, !hasCachedState);
        pendingHighlightRef.current = null;
      } else if (highlightLine && !hasCachedState) {
        // Only apply highlight with scroll if no cached state
        // (highlight is already applied in the cache restoration logic above)
        applyHighlight(editor, highlightLine, true);
      }

      // The App's KDB window can be ready before the lazy Monaco editor mounts,
      // so the post-commit navigation effect may have already returned without
      // an editor ref. Complete that first jump from the mount path once both
      // the current model value and the loaded window are installed.
      const mountedModel = editor.getModel();
      if (isLargeFileModeRef.current && largeFileWindowReadyRef.current &&
          mountedModel?.getValue() === contentRef.current) {
        syncLargeFileEditorView(editor, true);
        if (initialLargeFileTarget && !tabReturnRestoreRef.current) {
          const windowStart = windowStartLineRef.current;
          const windowEnd = windowStart + mountedModel.getLineCount() - 1;
          if (initialLargeFileTarget >= windowStart && initialLargeFileTarget <= windowEnd) {
            applyHighlight(editor, initialLargeFileTarget, !hasCachedState);
            syncLargeFileEditorView(editor, true);
          }
        }
        initialLargeFileNavigationReadyRef.current = true;
      }

      // Apply gray out decoration if module range is set
      if (moduleStartLine && moduleEndLine && totalLines > 0) {
        applyGrayOutDecoration(editor, moduleStartLine, moduleEndLine, totalLines);
      }

      // Initialize expand decorations (only within module range)
      updateExpandDecorations(editor, moduleStartLine, moduleEndLine);
    }, 100);

    // Cleanup function
    return () => {
      // Save state before unmounting (use tabId as cache key for stable identity)
      const cacheKey = tabId;
      const viewState = editor.saveViewState();
      
      // Use a copy of expandedLines array (already saved in cache by toggleLineExpansion)
      const expandedLinesArray = Array.from(expandedLines.current);
      
      const topLineNumber = editor.getVisibleRanges()[0]?.startLineNumber || 1;
      
      // Get cursor position (mouse click line)
      const cursorPosition = editor.getPosition();
      const cursorLineNumber = cursorPosition?.lineNumber || null;
      // Windowed mode: the values above are relative to the loaded
      // window. Record the absolute place too — a tab return loads
      // a fresh window around the navigation target, where the
      // relative numbers point at a different range.
      const absoluteState = isLargeFileModeRef.current && initialLargeFileNavigationReadyRef.current
        ? {
            absoluteTopLineNumber: topLineNumber + windowStartLineRef.current - 1,
            absoluteCursorLineNumber: cursorLineNumber !== null
              ? cursorLineNumber + windowStartLineRef.current - 1
              : null,
            absoluteCursorColumn: cursorPosition?.column ?? 1,
          }
        : {};

      if (viewState) {
        editorStateCache.set(cacheKey, {
          viewState,
          jumpSeq,
          expandedLines: expandedLinesArray,
          topLineNumber,
          cursorLineNumber,
          ...absoluteState,
        });
        console.log('[State] Saved state on unmount for tabId:', cacheKey, {
          expandedLines: expandedLinesArray,
          topLineNumber,
          cursorLineNumber,
        });
      } else {
        console.log('[State] Failed to save state (no viewState) for tabId:', cacheKey);
      }

      disposable1.dispose();
      disposable3.dispose();
      disposable4.dispose();
      disposable5.dispose();
    };
  }, [highlightLine, applyHighlight, content, applyGrayOutDecoration, windowStartLine, toggleLineExpansion, displayModuleIndex, fileId, tabId, jumpSeq, syncLargeFileEditorView, signalDeclarationLine, startFromLine1, moduleStartLine]);

  // Save editor state when component unmounts
  // Note: We don't rely on this for expandedLines since the ref may be reset on remount
  // expandedLines are saved immediately in toggleLineExpansion
  useEffect(() => {
    return () => {
      const editor = editorRef.current;
      if (!editor) {
        console.log('[State] Cannot save state on unmount - no editor for tabId:', tabId);
        return;
      }
      
      const cacheKey = tabId;
      const viewState = editor.saveViewState();
      
      // Use expandedLines ref directly (it's always up-to-date)
      const expandedLinesArray = Array.from(expandedLines.current);
      
      const topLineNumber = editor.getVisibleRanges()[0]?.startLineNumber || 1;
      const cursorPosition = editor.getPosition();
      const cursorLineNumber = cursorPosition?.lineNumber || null;
      // Windowed mode: the values above are relative to the loaded
      // window. Record the absolute place too — a tab return loads
      // a fresh window around the navigation target, where the
      // relative numbers point at a different range.
      const absoluteState = isLargeFileModeRef.current && initialLargeFileNavigationReadyRef.current
        ? {
            absoluteTopLineNumber: topLineNumber + windowStartLineRef.current - 1,
            absoluteCursorLineNumber: cursorLineNumber !== null
              ? cursorLineNumber + windowStartLineRef.current - 1
              : null,
            absoluteCursorColumn: cursorPosition?.column ?? 1,
          }
        : {};

      if (viewState) {
        editorStateCache.set(cacheKey, {
          viewState,
          jumpSeq,
          expandedLines: expandedLinesArray,
          topLineNumber,
          cursorLineNumber,
          ...absoluteState,
        });
        console.log('[State] Saved state on unmount (useEffect) for tabId:', cacheKey, {
          expandedLines: expandedLinesArray,
          topLineNumber,
          cursorLineNumber,
        });
      } else {
        console.log('[State] Failed to save state on unmount (no viewState) for tabId:', cacheKey);
      }
    };
  }, [tabId, jumpSeq]);

  // Update cache when expandedLines changes
  // Note: This effect won't work because expandedLines is a Set (mutable reference)
  // We manually update cache in toggleLineExpansion instead
  // useEffect(() => {
  //   const cacheKey = tabId;
  //   const expandedLinesArray = Array.from(expandedLines.current);
  //   
  //   // Only update cache if it already exists (don't create new cache entries)
  //   const existingState = editorStateCache.get(cacheKey);
  //   if (existingState) {
  //     editorStateCache.set(cacheKey, {
  //       ...existingState,
  //       expandedLines: expandedLinesArray,
  //     });
  //     console.log('[MonacoSourceCodeWindow] Updated cache expandedLines:', expandedLinesArray);
  //   }
  // }, [tabId]);

  // Load source file when module or highlight settings change
  useEffect(() => {
    largeFileWindowReadyRef.current = false;
    windowStartLineRef.current = 1;
    setWindowStartLine(1);
    highlightLineRef.current = null;
    loadSourceFile();

    // Cleanup large file controller when component unmounts or file changes
    return () => {
      largeFileWindowReadyRef.current = false;
      if (largeFileControllerRef.current) {
        largeFileControllerRef.current.dispose();
        largeFileControllerRef.current = null;
      }
    };
  }, [moduleIndex, displayModuleIndex, startFromLine1, signalDeclarationLine]);

  // Re-apply gray out decoration when module range changes
  useEffect(() => {
    const editor = editorRef.current;
    if (!editor || totalLines <= 0) return;

    if (moduleStartLine && moduleEndLine) {
      applyGrayOutDecoration(editor, moduleStartLine, moduleEndLine, totalLines);
    } else {
      // Clear gray out decorations if no range specified
      if (grayOutDecorationsRef.current.length > 0) {
        editor.deltaDecorations(grayOutDecorationsRef.current, []);
        grayOutDecorationsRef.current = [];
      }
    }
  }, [moduleStartLine, moduleEndLine, totalLines, applyGrayOutDecoration]);

  // Register Verilog language
  useEffect(() => {
    if (monacoInstance) {
      if (!monacoInstance.languages.getLanguages().some(l => l.id === 'verilog')) {
        monacoInstance.languages.register({ id: 'verilog' });
        
        monacoInstance.languages.setMonarchTokensProvider('verilog', {
          keywords: [
            'module', 'endmodule', 'input', 'output', 'inout', 'wire', 'reg', 'logic',
            'integer', 'real', 'parameter', 'localparam', 'assign', 'always', 'initial',
            'begin', 'end', 'if', 'else', 'case', 'casex', 'casez', 'endcase', 'for',
            'while', 'repeat', 'forever', 'posedge', 'negedge', 'or', 'and', 'not',
            'function', 'endfunction', 'task', 'endtask', 'generate', 'endgenerate',
            'specify', 'endspecify', 'primitive', 'endprimitive', 'table', 'endtable',
            'defparam', 'disable', 'force', 'release', 'fork', 'join', 'wait',
            'event', 'typedef', 'enum', 'struct', 'union', 'packed', 'signed', 'unsigned'
          ],
          operators: [
            '=', '>', '<', '!', '~', '?', ':', '==', '<=', '>=', '!=',
            '&&', '||', '++', '--', '+', '-', '*', '/', '&', '|', '^', '%',
            '<<', '>>', '>>>', '<<<', '+=', '-=', '*=', '/=', '&=', '|=',
            '^=', '%=', '<<=', '>>=', '>>>=', '<<<=', '&&&'
          ],
          symbols: /[=><!~?:&|+\-*\/\^%]+/,
          tokenizer: {
            root: [
              [/[a-zA-Z_]\w*/, {
                cases: {
                  '@keywords': 'keyword',
                  '@default': 'identifier'
                }
              }],
              { include: '@whitespace' },
              [/@symbols/, {
                cases: {
                  '@operators': 'operator',
                  '@default': ''
                }
              }],
              [/\d*'[bBoOdDhH][\dxXzZ?]+/, 'number.binary'],
              [/[0-9]+/, 'number'],
              [/"[^"]*"/, 'string'],
              [/'[^']*'/, 'string'],
              [/[{}()\[\]]/, '@brackets'],
              [/[;,.]/, 'delimiter'],
              [/[`]\w+/, 'preprocessor'],
              [/\/\/.*$/, 'comment'],
              [/\/\*/, 'comment', '@comment'],
            ],
            whitespace: [
              [/[ \t\r\n]+/, 'white'],
            ],
            comment: [
              [/[^\/*]+/, 'comment'],
              [/\/\*/, 'comment', '@push'],
              ["\\*/", 'comment', '@pop'],
              [/[^\/*]/, 'comment']
            ]
          }
        });
        
        monacoInstance.languages.setLanguageConfiguration('verilog', {
          comments: {
            lineComment: '//',
            blockComment: ['/*', '*/']
          },
          brackets: [
            ['{', '}'],
            ['[', ']'],
            ['(', ')']
          ],
          autoClosingPairs: [
            { open: '{', close: '}' },
            { open: '[', close: ']' },
            { open: '(', close: ')' },
            { open: '"', close: '"' },
            { open: "'", close: "'" }
          ],
          surroundingPairs: [
            { open: '{', close: '}' },
            { open: '[', close: ']' },
            { open: '(', close: ')' },
            { open: '"', close: '"' },
            { open: "'", close: "'" }
          ]
        });
      }
    }
  }, [monacoInstance]);

  // Genuine navigations arrive as prop/state changes (new tab, new
  // jump sequence, new highlight or declaration line). Track their
  // key: only an actual change marks the next window load as a
  // navigation. Effect re-runs from callback-identity churn during
  // scroll swaps must not — they would re-arm the highlight reveal
  // that pins the view to the module line.
  const navKeyRef = useRef<string | null>(null);
  useEffect(() => {
    const key = `${tabId}|${jumpSeq}|${highlightLine}|${signalDeclarationLine}`;
    if (navKeyRef.current !== key) {
      navKeyRef.current = key;
      navigationLoadRef.current = true;
    }
  }, [tabId, jumpSeq, highlightLine, signalDeclarationLine]);

  // A fresh explicit jump (jumpSeq bump) within the same mount ends
  // a tab-return restore: the jump, not the saved place, owns the
  // view from here on.
  useEffect(() => {
    if (tabReturnRestoreRef.current && restoreJumpSeqRef.current !== jumpSeq) {
      tabReturnRestoreRef.current = false;
    }
  }, [jumpSeq]);

  // Apply highlight when highlightLine changes and editor is ready
  // Clear cache after applying highlight to ensure subsequent double-clicks work
  useEffect(() => {
    if (!highlightLine) return;
    const editor = editorRef.current;
    if (!editor) {
      pendingHighlightRef.current = highlightLine;
      return;
    }

    const cacheKey = tabId;
    const cachedState = editorStateCache.get(cacheKey);
    const hasCachedState = !!cachedState && cachedState.jumpSeq === jumpSeq;

    // Only reveal in center if no cached state (first time or after cache cleared)
    const shouldRevealInCenter = !hasCachedState;

    // In large-file (windowed) mode the highlight may fall outside the currently
    // loaded window (e.g. jumping between instances in the SAME file, where fileId
    // does not change and loadSourceFile does not re-run). We must ensure the window
    // covers the target line before translating it into model coordinates,
    // otherwise the model-relative line is out of range and Monaco clamps it wrong.
    if (isLargeFileModeRef.current && largeFileControllerRef.current) {
      // Tab return: the saved place owns the view — do not load the
      // highlight's window or re-apply the highlight over it.
      if (tabReturnRestoreRef.current) return;
      largeFileControllerRef.current.ensureWindow(highlightLine - 50, highlightLine + 50)
        .then(() => {
          // A scroll-triggered swap can satisfy this ensureWindow too;
          // only a genuine navigation (flag set by the nav-key tracker
          // below or by the initial load) may re-apply the highlight.
          if (!navigationLoadRef.current) return;
          applyHighlight(editor, highlightLine, shouldRevealInCenter);
          if (moduleStartLine && moduleEndLine) {
            applyGrayOutDecoration(editor, moduleStartLine, moduleEndLine, 0);
          }
        })
        .catch(error => {
          console.error('[MonacoSourceCodeWindow] Failed to load highlight window:', error);
        });
    } else {
      applyHighlight(editor, highlightLine, shouldRevealInCenter);
    }
  }, [highlightLine, applyHighlight, applyGrayOutDecoration, moduleStartLine, moduleEndLine, tabId, jumpSeq]);

  // Handle signalDeclarationLine change (when jumping to different signal in same file)
  // Always reveal in center when user explicitly jumps to a signal (double-click)
  useEffect(() => {
    if (!navigationLoadRef.current) return;
    if (editorRef.current && signalDeclarationLine && content) {
      // For an instance, signalDeclarationLine is its VpiLineNo = the instance-name
      // line (e.g. `) u_inst (`). That is the exact line the user wants highlighted,
      // and it is identical regardless of hierarchy depth.
      setHighlightLine(signalDeclarationLine);
      // Tab return (large file): the saved absolute place is being
      // restored by loadSourceFile/onContentChange; the cached view
      // state and top line below are window-relative and land wrong.
      if (isLargeFileModeRef.current && tabReturnRestoreRef.current) return;
      const cached = editorStateCache.get(tabId);
      if (cached && cached.jumpSeq === jumpSeq) {
        // Tab switch back (content just loaded): restore the saved
        // range instead of revealing the declaration line anew.
        editorRef.current.restoreViewState(withoutFolding(cached.viewState));
        if (cached.topLineNumber) {
          editorRef.current.setScrollTop(editorRef.current.getTopForLineNumber(cached.topLineNumber));
        }
        applyHighlight(editorRef.current, signalDeclarationLine, false);
      } else {
        // Reveal in center for explicit jumps (double-click from hierarchy/signal panel)
        applyHighlight(editorRef.current, signalDeclarationLine, true);
      }
    }
  }, [signalDeclarationLine, jumpSeq, content, applyHighlight, tabId]);

  // The App can create a source tab and deliver its jump target before Monaco
  // has installed the first large-file window into the new editor model. The
  // earlier selection is then clamped to the old model's line count. Reapply
  // after the content/window state commits and Monaco has installed that exact
  // value in its model. Do not release scroll handling while the old model is
  // still active: it clamps the absolute target to the start of the window.
  useEffect(() => {
    const editor = editorRef.current;
    const line = signalDeclarationLine ?? (startFromLine1 ? 1 : null) ??
      highlightLineRef.current ?? highlightLine ?? moduleStartLine;
    if (!editor || !isLargeFileModeRef.current || !largeFileWindowReadyRef.current) return;

    const windowStart = windowStartLineRef.current;
    let frame = 0;
    let attempts = 0;
    let cancelled = false;
    const applyWhenModelReady = () => {
      if (cancelled || windowStartLineRef.current !== windowStart) return;
      const model = editor.getModel();
      if (!model || model.getValue() !== content) {
        if (attempts++ < 120) frame = requestAnimationFrame(applyWhenModelReady);
        return;
      }

      // If the editor mounted after the content commit, this is the first
      // point where both its live model and the loaded source window are ready.
      if (!initialLargeFileNavigationReadyRef.current) syncLargeFileEditorView(editor);

      if (tabReturnRestoreRef.current) {
        // Tab return: never reveal the navigation target here. Apply
        // the saved anchor as well — onContentChange's restore races
        // the editor mount, and this is the first point where the
        // committed model is known to be in place.
        const anchor = scrollAnchorRef.current;
        if (anchor) {
          const firstModelLine = anchor.firstLine - windowStart + 1;
          if (firstModelLine >= 1 && firstModelLine <= model.getLineCount()) {
            editor.setScrollTop(editor.getTopForLineNumber(firstModelLine));
          }
          const cursorModelLine = anchor.cursorLine - windowStart + 1;
          if (cursorModelLine >= 1 && cursorModelLine <= model.getLineCount()) {
            editor.setPosition({ lineNumber: cursorModelLine, column: anchor.cursorColumn });
          }
        }
        initialLargeFileNavigationReadyRef.current = true;
        return;
      }

      if (!navigationLoadRef.current) {
        // Scroll-triggered window swap: onContentChange restores the
        // user's scroll anchor; re-applying the module highlight here
        // would snap the view back to the module line.
        initialLargeFileNavigationReadyRef.current = true;
        return;
      }

      if (!line) {
        initialLargeFileNavigationReadyRef.current = true;
        return;
      }

      const windowEnd = windowStart + model.getLineCount() - 1;
      if (line < windowStart || line > windowEnd) return;
      const modelLine = absToModelLine(line);
      if (modelLine < 1 || modelLine > model.getLineCount()) return;
      const cachedState = editorStateCache.get(tabId);
      // A StrictMode cleanup can save the editor's initial view before the
      // first hierarchy highlight is committed. That same-sequence cache is
      // not a restored user view, so the first completed jump must still reveal.
      const shouldReveal = !initialLargeFileNavigationReadyRef.current ||
        !cachedState || cachedState.jumpSeq !== jumpSeq;
      applyHighlight(editor, line, shouldReveal);
      initialLargeFileNavigationReadyRef.current = true;
    };
    frame = requestAnimationFrame(applyWhenModelReady);

    return () => {
      cancelled = true;
      cancelAnimationFrame(frame);
    };
  }, [content, windowStartLine, highlightLine, signalDeclarationLine, startFromLine1, moduleStartLine, tabId, jumpSeq, applyHighlight, absToModelLine, syncLargeFileEditorView]);

  // Refresh all view zones when language changes
  useEffect(() => {
    if (editorRef.current && expandedLines.current.size > 0) {
      // Store the expanded lines before clearing
      const linesToRefresh = Array.from(expandedLines.current);
      
      // Clear all view zones first
      editorRef.current.changeViewZones(accessor => {
        Object.values(viewZones.current).forEach(zoneId => {
          accessor.removeZone(zoneId);
        });
      });
      viewZones.current = {};
      
      // Re-expand all lines to recreate view zones with new translations
      linesToRefresh.forEach(lineNumber => {
        // We need to recall expandLine, but it's async
        // Let's store a flag and let the next click re-expand
        // For now, just clear expanded lines so user has to re-click
        expandedLines.current.delete(lineNumber);
      });
    }
  }, [language]);

  const loadSourceFile = async () => {
    largeFileWindowReadyRef.current = false;
    initialLargeFileNavigationReadyRef.current = false;
    scrollSwapInFlightRef.current = false;
    scrollAnchorRef.current = null;
    navigationLoadRef.current = true;
    tabReturnRestoreRef.current = false;
    restoreJumpSeqRef.current = undefined;
    lastLargeFileViewSyncKeyRef.current = null;
    windowStartLineRef.current = 1;

    // Determine how to load the file:
    // 1. If displayModuleIndex > 0, use it to get module and fileId
    // 2. If fileId is provided (for file mode when displayModuleIndex is 0), use it directly
    // 3. Otherwise, try moduleIndex
    let targetFileId: number | null = null;
    let targetModuleName: string = '';
    let targetModuleStartLine: number | null = null;
    
    if (displayModuleIndex && displayModuleIndex > 0) {
      // Use the SAME display-range logic as setSourceDisplay (getDisplayRange),
      // so the loaded file matches the gray-out range. For an instance,
      // getDisplayRange returns the DEF-module's file/range (i.e. the file where
      // the displayed instance is actually declared), NOT the parent instance's
      // own definition file. Using module.definition.fileId here would open the
      // parent's file instead of the file that contains the instance declaration.
      const range = kdbManager.getDisplayRange(displayModuleIndex);
      const module = kdbManager.getModuleById(displayModuleIndex);
      if (range) {
        targetFileId = range.fileId;
        targetModuleName = module?.name || '';
        targetModuleStartLine = range.startLine;
      } else if (module) {
        targetFileId = module.definition?.fileId || null;
        targetModuleName = module.name;
        targetModuleStartLine = module.definition?.startLine || null;
      }
    } else if (fileId) {
      // Use fileId directly (file mode)
      targetFileId = fileId;
      targetModuleName = '';
      targetModuleStartLine = null;
    } else if (moduleIndex) {
      // Fallback to moduleIndex
      const module = kdbManager.getModuleById(moduleIndex);
      if (module) {
        targetFileId = module.definition?.fileId || null;
        targetModuleName = module.name;
        targetModuleStartLine = module.definition?.startLine || null;
      }
    }
    
    if (!targetFileId) {
      setContent('');
      setFilePath('');
      setHighlightLine(null);
      setModuleName('');
      return;
    }

    try {
      setLoading(true);
      
      setModuleName(targetModuleName);
      
      // Get file info first
      const fileInfo = await kdbManager.getSourceFileInfo(targetFileId);
      if (!fileInfo) {
        throw new Error('File info not found');
      }
      
      setFilePath(fileInfo.path);
      setTotalLines(fileInfo.totalLines);
      
      // Check if this is a large file
      // For now, we use totalLines as a proxy for file size
      // In production, you should store actual file size in metadata
      const estimatedSize = fileInfo.totalLines * 50; // Rough estimate: 50 bytes per line
      const metadata: FileMetadata = {
        id: targetFileId,
        path: fileInfo.path,
        name: fileInfo.name,
        fullName: fileInfo.fullName,
        totalLines: fileInfo.totalLines,
        size: estimatedSize,
        kdbId: fileInfo.kdbId,
      };
      
      const isLarge = LargeFileController.isLargeFile(metadata);
      setIsLargeFile(isLarge);
      isLargeFileModeRef.current = isLarge;
      
      if (isLarge) {
        // Large file mode: use windowed loading
        
        // Clean up previous controller
        if (largeFileControllerRef.current) {
          largeFileControllerRef.current.dispose();
        }
        
        // Create new controller
        const controller = new LargeFileController({
          onContentChange: (content, startLine) => {
            windowStartLineRef.current = startLine;
            largeFileWindowReadyRef.current = true;
            setContent(content);
            setWindowStartLine(startLine);

            const editor = editorRef.current;
            if (editor) {
              // The same source tab can switch from a late-file window to an
              // early one (or back) without remounting Monaco. Wait until both
              // React state and Monaco's model contain this exact window, then
              // refresh the rendered rows/gutter after applying the new target.
              let syncAttempts = 0;
              const syncCommittedWindow = () => {
                if (windowStartLineRef.current !== startLine) return;
                const model = editor.getModel();
                if (contentRef.current !== content || !model || model.getValue() !== content) {
                  if (syncAttempts++ < 120) window.setTimeout(syncCommittedWindow, 16);
                  return;
                }

                syncLargeFileEditorView(editor, true);
                scrollSwapInFlightRef.current = false;
                const targetLine = signalDeclarationLine ?? (startFromLine1 ? 1 : null) ??
                  highlightLineRef.current ?? highlightLine ?? moduleStartLine;
                const windowEnd = startLine + model.getLineCount() - 1;
                if (moduleStartLine && moduleEndLine) {
                  applyGrayOutDecoration(editor, moduleStartLine, moduleEndLine, 0);
                }
                const scrollAnchor = navigationLoadRef.current && !tabReturnRestoreRef.current ? null : scrollAnchorRef.current;
                if (scrollAnchor) {
                  // Scroll-triggered swap: put the user back on the
                  // absolute lines they were reading. (The read-only
                  // value swap resets Monaco's scroll; the highlight
                  // re-apply below would then reveal the module line
                  // and pin the view there.) The anchor is NOT
                  // consumed: one scroll gesture can produce several
                  // content changes (a swap, then extension loads as
                  // the window's trailing buffer is exactly the
                  // visible range + 1000), and every one of them must
                  // restore the same place. The scroll handler
                  // refreshes the anchor on the next uncovered scroll.
                  const lineCount = model.getLineCount();
                  const firstModelLine = scrollAnchor.firstLine - startLine + 1;
                  if (firstModelLine >= 1 && firstModelLine <= lineCount) {
                    editor.setScrollTop(editor.getTopForLineNumber(firstModelLine));
                  }
                  const cursorModelLine = scrollAnchor.cursorLine - startLine + 1;
                  if (cursorModelLine >= 1 && cursorModelLine <= lineCount) {
                    editor.setPosition({ lineNumber: cursorModelLine, column: scrollAnchor.cursorColumn });
                  }
                  initialLargeFileNavigationReadyRef.current = true;
                } else if (navigationLoadRef.current && targetLine && targetLine >= startLine && targetLine <= windowEnd) {
                  const cachedState = editorStateCache.get(tabId);
                  const shouldReveal = !initialLargeFileNavigationReadyRef.current ||
                    !cachedState || cachedState.jumpSeq !== jumpSeq;
                  applyHighlight(editor, targetLine, shouldReveal);
                  syncLargeFileEditorView(editor, true);
                  initialLargeFileNavigationReadyRef.current = true;
                } else if (!navigationLoadRef.current || !targetLine) {
                  initialLargeFileNavigationReadyRef.current = true;
                }
              };
              window.setTimeout(syncCommittedWindow, 0);
            }
          },
          onLoadingChange: (loading) => {
            setLoading(loading);
          },
          onError: (error) => {
            largeFileWindowReadyRef.current = false;
            console.error('[MonacoSourceCodeWindow] Large file error:', error);
            setContent(`// Error loading large file: ${error}`);
          },
        });
        
        largeFileControllerRef.current = controller;
        
        // Initialize controller
        const success = await controller.init(metadata);
        if (!success) {
          throw new Error('Failed to initialize large file controller');
        }
        
        // Determine initial visible range
        let targetLine = 1;
        if (signalDeclarationLine) {
          targetLine = signalDeclarationLine;
        } else if (targetModuleStartLine) {
          targetLine = targetModuleStartLine;
        }
        
        // Tab return: a cache entry from this tab's previous mount
        // with the same jumpSeq and an absolute saved place means
        // the user is coming back to where they left off. Load the
        // first window around that place and seed the scroll anchor
        // from it; onContentChange then restores the anchor instead
        // of revealing the navigation target.
        const cachedForLoad = editorStateCache.get(tabId);
        const restoreEntry = cachedForLoad && cachedForLoad.jumpSeq === jumpSeq &&
          typeof cachedForLoad.absoluteTopLineNumber === 'number'
          ? cachedForLoad
          : null;
        let visibleStart = Math.max(1, targetLine - 50);
        let visibleEnd = Math.min(fileInfo.totalLines, targetLine + 50);
        if (restoreEntry) {
          const savedTop = restoreEntry.absoluteTopLineNumber!;
          const savedCursor = restoreEntry.absoluteCursorLineNumber ?? savedTop;
          tabReturnRestoreRef.current = true;
          restoreJumpSeqRef.current = jumpSeq;
          scrollAnchorRef.current = {
            firstLine: savedTop,
            cursorLine: savedCursor,
            cursorColumn: restoreEntry.absoluteCursorColumn ?? 1,
          };
          visibleStart = Math.max(1, Math.min(savedTop, savedCursor) - 50);
          visibleEnd = Math.min(fileInfo.totalLines, Math.max(savedTop, savedCursor) + 50);
        }
        navigationLoadRef.current = true;
        await controller.ensureWindow(visibleStart, visibleEnd);
        
        // Set highlight
        if (signalDeclarationLine) {
          setHighlightLine(signalDeclarationLine);
        } else if (targetModuleStartLine) {
          setHighlightLine(targetModuleStartLine);
        }
        
      } else {
        // Small file mode: load entire content
        
        const fileContent = await kdbManager.getSourceFileContent(targetFileId);
        
        if (fileContent !== null) {
          setContent(fileContent);
          windowStartLineRef.current = 1;
          largeFileWindowReadyRef.current = false;
          setWindowStartLine(1);
          
          // Priority: signalDeclarationLine > startFromLine1 > module.startLine
          if (signalDeclarationLine) {
            setHighlightLine(signalDeclarationLine);
          } else if (startFromLine1) {
            setHighlightLine(1);
          } else if (targetModuleStartLine) {
            setHighlightLine(targetModuleStartLine);
          } else {
            setHighlightLine(null);
          }
        } else {
          throw new Error('File content not found');
        }
      }
    } catch (err) {
      console.error('[MonacoSourceCodeWindow] Error loading source file:', err);
      setContent(`// Error loading source file: ${err}`);
      setFilePath('');
      setTotalLines(0);
      setHighlightLine(null);
    } finally {
      setLoading(false);
    }
  };

  // Get or create model for the file
  const getModel = useCallback(() => {
    if (!monacoInstance || !filePath || !content) return null;

    const normalizedPath = filePath.startsWith('/') ? filePath.slice(1) : filePath;
    const modelUri = monacoInstance.Uri.parse(`file://${normalizedPath}`);
    
    if (modelCache.has(filePath)) {
      const cachedModel = modelCache.get(filePath)!;
      if (!cachedModel.isDisposed()) {
        if (cachedModel.getValue() !== content) {
          cachedModel.setValue(content);
        }
        return cachedModel;
      }
      modelCache.delete(filePath);
    }

    // The same path can be mounted in more than one source tab, and Monaco's
    // registry can outlive an individual cache entry. Reuse its model instead
    // of throwing when createModel sees an already-registered URI.
    const registeredModel = monacoInstance.editor.getModel(modelUri);
    if (registeredModel) {
      if (registeredModel.getValue() !== content) {
        registeredModel.setValue(content);
      }
      modelCache.set(filePath, registeredModel);
      return registeredModel;
    }
    
    const model = monacoInstance.editor.createModel(
      content,
      'verilog',
      modelUri
    );
    
    modelCache.set(filePath, model);
    
    if (modelCache.size > 10) {
      const firstKey = modelCache.keys().next().value as string;
      const oldModel = modelCache.get(firstKey);
      if (oldModel) {
        oldModel.dispose();
      }
      modelCache.delete(firstKey);
    }
    
    return model;
  }, [monacoInstance, filePath, content]);

  getModel();

  // IMPORTANT: We must NOT unmount the editor while loading. Toggling `loading`
  // used to swap the render to a `<div>Loading</div>`, which unmounted Monaco and
  // remounted it on completion. Each remount fires `onDidScrollChange` →
  // `ensureWindow` → `onLoadingChange(true)` → unmount → ... an infinite reload
  // loop on large files. So the editor stays mounted and `loading` is shown as
  // an overlay instead.
  if (!filePath) {
    return (
      <div style={{ 
        height: '100%', 
        display: 'flex', 
        alignItems: 'center', 
        justifyContent: 'center',
        color: '#999',
        fontSize: '12px',
      }}>
        {moduleName ? `No source file for: ${moduleName}` : t('panel.source.selectInstance')}
      </div>
    );
  }

  // Format long text to show rightmost part
  const formatLongText = (text: string, maxLen: number = 50): string => {
    if (!text || text.length <= maxLen) return text || '';
    return '...' + text.slice(-(maxLen - 3));
  };

  // Remove trailing slash from path
  const removeTrailingSlash = (path: string): string => {
    return path.replace(/\/$/, '');
  };

  // Check if we should show module info (only when moduleFullName is provided and not from file tab)
  const showModuleInfo = moduleFullName && moduleStartLine && moduleEndLine;

  return (
    <div style={{ height: '100%', display: 'flex', flexDirection: 'column' }}>
      <div style={{
        height: '22px',
        background: 'linear-gradient(to bottom, #e0e8f0, #c0d0e0)',
        borderBottom: '1px solid #a0b0c0',
        display: 'flex',
        alignItems: 'center',
        fontSize: '11px',
        fontWeight: 600,
        whiteSpace: 'nowrap',
      }}>
        {/* Module info section (only show when module info is available) */}
        {showModuleInfo && (
          <>
            <div style={{
              width: moduleInfoWidth,
              minWidth: 100,
              maxWidth: 600,
              padding: '0 6px',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              direction: 'rtl',
              textAlign: 'left',
            }} title={removeTrailingSlash(moduleFullName || '')}>
              <span style={{ color: '#1976d2' }}>{removeTrailingSlash(moduleFullName || '')}</span>
            </div>
            {/* Draggable splitter */}
            <div
              style={{
                width: '4px',
                cursor: 'col-resize',
                background: isDragging ? '#1976d2' : 'transparent',
                height: '100%',
              }}
              onMouseDown={handleDragStart}
              title="Drag to resize"
            />
            <div style={{ width: '1px', height: '100%', background: '#a0b0c0' }} />
          </>
        )}
        {/* File path section */}
        <div style={{
          flex: 1,
          padding: '0 6px',
          overflow: 'hidden',
          textOverflow: 'ellipsis',
          direction: 'rtl',  // Show rightmost part
          textAlign: 'left',
        }} title={removeTrailingSlash(filePath)}>
          {formatLongText(removeTrailingSlash(filePath), 60) || moduleName || 'Source Code'}
        </div>
      </div>
      <div style={{ flex: 1, overflow: 'hidden', position: 'relative' }}>
        <Editor
          height="100%"
          defaultLanguage="verilog"
          theme="vs"
          value={content}
          path={filePath || undefined}
          onMount={handleEditorDidMount}
          options={{
            readOnly: true,
            minimap: { enabled: false },
            scrollBeyondLastLine: false,
            fontSize: 12,
            fontFamily: 'Consolas, Monaco, monospace',
            lineNumbers: (lineNumber: number) => String(
              isLargeFileModeRef.current
                ? lineNumber + windowStartLineRef.current - 1
                : lineNumber
            ),
            renderLineHighlight: 'all',
            automaticLayout: true,
            folding: true,
            wordWrap: 'off',
            glyphMargin: true,
            selectOnLineNumbers: false,
          }}
        />
        {loading && (
          <div style={{
            position: 'absolute',
            inset: 0,
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            color: '#999',
            fontSize: '12px',
            background: 'rgba(255, 255, 255, 0.6)',
            zIndex: 5,
            pointerEvents: 'none',
          }}>
            Loading source file...
          </div>
        )}
      </div>
      <style>{`
        .monaco-editor .my-highlighted-line {
          background-color: rgba(255, 235, 59, 0.3) !important;
        }
        .monaco-editor .my-line-decoration {
          background-color: #ff9800;
          width: 4px !important;
          margin-left: 2px;
          border-radius: 2px;
        }
        .monaco-editor .grayed-out-line {
          background-color: rgba(200, 200, 200, 0.25) !important;
        }
        /* Signal value expansion styles */
        /* Default: hide expand icons */
        .monaco-editor .signal-expand-icon {
          background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="%23666" d="M6 4l4 4-4 4V4z"/></svg>') center no-repeat;
          cursor: pointer;
          opacity: 0;
          transition: opacity 0.2s;
        }
        /* Show expand icon on line hover */
        .monaco-editor .view-line:hover .signal-expand-icon {
          opacity: 0.5;
        }
        .monaco-editor .signal-expand-icon:hover {
          opacity: 1 !important;
        }
        /* Collapse icon is always visible when expanded */
        .monaco-editor .signal-collapse-icon {
          background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="%231976d2" d="M4 6l4 4 4-4H4z"/></svg>') center no-repeat;
          cursor: pointer;
          opacity: 1;
        }
        /* Loading icon is always visible when loading */
        .monaco-editor .signal-loading-icon {
          background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" stroke="%23999" stroke-width="2" fill="none" stroke-dasharray="20" stroke-dashoffset="0"><animateTransform attributeName="transform" type="rotate" from="0 8 8" to="360 8 8" dur="1s" repeatCount="indefinite"/></circle></svg>') center no-repeat;
          opacity: 1;
        }
        .monaco-editor .signal-value-zone {
          background: linear-gradient(to right, #f8f9fa, #ffffff);
          border-left: 3px solid #1976d2;
          border-radius: 0 4px 4px 0;
          box-shadow: 0 2px 4px rgba(0,0,0,0.1);
          margin: 4px 0 8px 20px;
          padding: 8px 12px 12px 12px;
          font-family: 'Consolas', 'Monaco', monospace;
          font-size: 12px;
        }
        .signal-zone-header {
          display: flex;
          align-items: center;
          gap: 6px;
          margin-bottom: 8px;
          padding-bottom: 6px;
          border-bottom: 1px solid #e0e0e0;
          color: #666;
          font-size: 11px;
        }
        .signal-zone-header .time-value {
          color: #1976d2;
          font-weight: 600;
        }
        .signal-value-table {
          width: 100%;
          border-collapse: collapse;
        }
        .signal-value-table th {
          text-align: left;
          padding: 4px 8px;
          color: #999;
          font-size: 10px;
          font-weight: normal;
          text-transform: uppercase;
        }
        .signal-value-table td {
          padding: 4px 8px;
        }
        .signal-name {
          color: #1976d2;
          font-weight: 500;
        }
        .signal-value {
          font-weight: 500;
          font-family: 'Consolas', monospace;
        }
        .signal-value.value-x {
          color: #ff5722;
        }
        .signal-value.value-z {
          color: #ff9800;
        }
        .signal-value.value-normal {
          color: #333;
        }
        .signal-width, .signal-radix {
          color: #666;
          font-size: 10px;
        }
      `}</style>
    </div>
  );
}

// Default export for React.lazy
export default MonacoSourceCodeWindow;
