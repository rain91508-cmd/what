import { useEffect, useRef, useState } from 'react';
import Editor, { loader } from '@monaco-editor/react';
import * as monaco from 'monaco-editor';
import type { editor } from 'monaco-editor';
import { useT } from '../i18n';
import { getLineDiff } from '../modules/sim/diffService';
import { kdbManager } from '../modules/knowledge/kdbManager';
import { useWaveformProvider } from '../contexts/WaveformProviderContext';
import { buildWasmSignals } from '../wasm/waveformProvider';
import { formatEnumValue } from '../core/waveform/signalExpansion';
import type { WasmSignalInfo, DisplayFormat } from '../core/waveformProviderInterface';
import type { EnumLiteral } from '../types/kdb';
import { getSourceViewState, saveSourceViewState } from './sourceViewState';

// ============================================
// Live project source editor (phase2-spec §3.5)
// ============================================
// A Monaco editor over the project's live OPFS file: editable, saved
// back through projectService, with changed-line highlighting against
// the KDB's compile-time snapshot (same diff service as the live jump).

const getMonacoUrl = () => {
  const base = import.meta.env.BASE_URL || '/';
  return `${base}monaco-editor/min/vs`.replace(/\/+/g, '/');
};
loader.config({ paths: { vs: getMonacoUrl() } });
loader.init().catch((err) => {
  if (err?.type === 'cancelation') return;
  console.error('[Monaco] Loader error:', err);
});

let cssInjected = false;
function injectCss() {
  if (cssInjected) return;
  cssInjected = true;
  const style = document.createElement('style');
  style.id = 'what-project-editor-css';
  style.textContent = `
    .what-changed-line { background: rgba(255, 193, 7, 0.14); }
    .what-jump-line { background: rgba(33, 150, 243, 0.22); }
    .what-jump-bar { border-left: 3px solid #1976d2; margin-left: 2px; width: 3px; }
    .what-exec-line { background: rgba(255, 160, 0, 0.30); }
    .what-exec-bar { border-left: 3px solid #ef6c00; margin-left: 2px; width: 3px; }
    .what-changed-bar { border-left: 3px solid #ffb300; margin-left: 2px; width: 3px; }
    .what-deleted-glyph { background: #ef5350; width: 6px; height: 6px; border-radius: 50%; margin-left: 5px; margin-top: 5px; }
    .monaco-editor .what-bp-enabled { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14"><circle cx="7" cy="7" r="5" fill="%23d32f2f" stroke="%238e1414"/></svg>') center no-repeat; cursor: pointer; }
    .monaco-editor .what-bp-disabled { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14"><circle cx="7" cy="7" r="5" fill="none" stroke="%23d32f2f" stroke-width="1.6"/></svg>') center no-repeat; cursor: pointer; }
    .monaco-editor .what-bp-unresolved { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14"><circle cx="7" cy="7" r="5" fill="none" stroke="%239e9e9e" stroke-width="1.6"/><line x1="3.5" y1="10.5" x2="10.5" y2="3.5" stroke="%239e9e9e" stroke-width="1.6"/></svg>') center no-repeat; cursor: pointer; }
    .monaco-editor .signal-expand-icon { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="%23666" d="M6 4l4 4-4 4V4z"/></svg>') center no-repeat; cursor: pointer; opacity: 0; transition: opacity 0.2s; }
    .monaco-editor .view-line:hover .signal-expand-icon { opacity: 0.5; }
    .monaco-editor .signal-expand-icon:hover { opacity: 1 !important; }
    .monaco-editor .signal-collapse-icon { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path fill="%231976d2" d="M4 6l4 4 4-4H4z"/></svg>') center no-repeat; cursor: pointer; opacity: 1; }
    .monaco-editor .signal-loading-icon { background: url('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" stroke="%23999" stroke-width="2" fill="none" stroke-dasharray="20" stroke-dashoffset="0"><animateTransform attributeName="transform" type="rotate" from="0 8 8" to="360 8 8" dur="1s" repeatCount="indefinite"/></circle></svg>') center no-repeat; opacity: 1; }
    .monaco-editor .signal-value-zone { background: linear-gradient(to right, #f8f9fa, #ffffff); border-left: 3px solid #1976d2; border-radius: 0 4px 4px 0; box-shadow: 0 2px 4px rgba(0,0,0,0.1); margin: 4px 0 8px 20px; padding: 8px 12px 12px 12px; font-family: 'Consolas', 'Monaco', monospace; font-size: 12px; }
    .signal-zone-header { display: flex; align-items: center; gap: 6px; margin-bottom: 8px; padding-bottom: 6px; border-bottom: 1px solid #e0e0e0; color: #666; font-size: 11px; }
    .signal-zone-header .time-value { color: #1976d2; font-weight: 600; }
    .signal-value-table { width: 100%; border-collapse: collapse; }
    .signal-value-table th { text-align: left; padding: 4px 8px; color: #999; font-size: 10px; font-weight: normal; text-transform: uppercase; }
    .signal-value-table td { padding: 4px 8px; }
    .signal-name { color: #1976d2; font-weight: 500; }
    .signal-value { font-weight: 500; font-family: 'Consolas', monospace; }
    .signal-value.value-x { color: #ff5722; }
    .signal-value.value-z { color: #ff9800; }
    .signal-value.value-normal { color: #333; }
    .signal-width, .signal-radix { color: #666; font-size: 10px; }
  `;
  document.head.appendChild(style);
}

// Expanded lines per tab, kept across unmounts (tab switches):
// the zones themselves are editor state and die with the editor,
// so they are rebuilt from this cache on remount. Keyed by the
// snapshot text so a recompile invalidates the cached lines.
const expandedByTab = new Map<string, { snapshot: string | null; lines: Set<number> }>();

let langRegistered = false;
function registerVerilog(m: typeof monaco) {
  if (langRegistered) return;
  langRegistered = true;
  if (m.languages.getLanguages().some((l) => l.id === 'verilog')) return;
  m.languages.register({ id: 'verilog' });
  m.languages.setMonarchTokensProvider('verilog', {
    tokenizer: {
      root: [
        [/\/\/.*$/, 'comment'],
        [/\/\*/, 'comment', '@blockComment'],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/\b(module|endmodule|input|output|inout|wire|reg|logic|assign|always|always_ff|always_comb|initial|begin|end|if|else|case|endcase|for|while|generate|endgenerate|parameter|localparam|typedef|struct|enum|function|endfunction|task|endtask|return|posedge|negedge|or|and|not|xor|buf|integer|real|time|genvar|default|unique|priority|import|package|endpackage|interface|endinterface|program|endprogram|class|extends|new|virtual|static|const|var|bit|byte|int|longint|shortint|signed|unsigned|void|break|continue|foreach|repeat|do|forever|fork|join|join_any|join_none|wait|event|tri|supply0|supply1|strong|weak|pullup|pulldown|highz0|highz1|always_latch|assert|assume|cover|property|endproperty|sequence|endsequence|clocking|endclocking|rand|randc|constraint|extern|pure|super|this|null|enum|packed)\b/, 'keyword'],
        [/\$[a-zA-Z_]\w*/, 'type.identifier'],
        [/\b\d[\d_]*('h[0-9a-fA-F_]+|'d[0-9_]+|'b[01_]+|'o[0-7_]+|[0-9_]*)\b/, 'number'],
        [/\b\d+\b/, 'number'],
        [/`[a-zA-Z_]\w*/, 'annotation'],
      ],
      blockComment: [
        [/[^/*]+/, 'comment'],
        [/\*\//, 'comment', '@pop'],
        [/[/*]/, 'comment'],
      ],
    },
  } as any);
  m.languages.setLanguageConfiguration('verilog', {
    comments: { lineComment: '//', blockComment: ['/*', '*/'] },
    brackets: [['{', '}'], ['[', ']'], ['(', ')']],
  });
}

let asmRegistered = false;
function registerAsm(m: typeof monaco) {
  if (asmRegistered) return;
  asmRegistered = true;
  if (m.languages.getLanguages().some((l) => l.id === 'asm')) return;
  m.languages.register({ id: 'asm' });
  m.languages.setMonarchTokensProvider('asm', {
    tokenizer: {
      root: [
        [/\/\*/, 'comment', '@blockComment'],
        [/(#|\/\/).*$/, 'comment'],
        [/"([^"\\]|\\.)*"/, 'string'],
        [/\.[a-zA-Z][\w.]*/, 'annotation'],
        [/\b(x[0-9]+|zero|ra|sp|gp|tp|t[0-6]|s[0-9]+|s1[0-1]|a[0-7]|pc)\b/, 'variable.predefined'],
        [/\b(addi?|sub|and|or|xor|andi|ori|xori|sll|srl|sra|slli|srli|srai|slt|slti|sltu|sltiu|lui|auipc|jal|jalr|beq|bne|blt|bge|bltu|bgeu|lb|lh|lw|ld|lbu|lhu|lwu|sb|sh|sw|sd|fence|fence\.i|ecall|ebreak|csrr|csrw|csrrw|csrrs|csrrc|csrrwi|csrrsi|csrrci|mret|sret|wfi|mul|mulh|mulhsu|mulhu|div|divu|rem|remu|lr\.w|lr\.d|sc\.w|sc\.d|amoswap\.w|amoswap\.d|amoadd\.w|amoadd\.d|call|ret|mv|li|la|nop|j|jr|seqz|snez|sltz|sgtz|beqz|bnez|blez|bgez|bltz|bgtz)\b/, 'keyword'],
        [/\b(0x[0-9a-fA-F]+|[0-9]+)\b/, 'number'],
        [/[A-Za-z_.$][\w.$]*:/, 'type.identifier'],
      ],
      blockComment: [
        [/[^/*]+/, 'comment'],
        [/\*\//, 'comment', '@pop'],
        [/[/*]/, 'comment'],
      ],
    },
  } as any);
  m.languages.setLanguageConfiguration('asm', {
    comments: { lineComment: '#', blockComment: ['/*', '*/'] },
    brackets: [['[', ']'], ['(', ')']],
  });
}

export interface ProjectSourceWindowProps {
  tabId: string;
  fileName: string;
  /** Project name: scopes the kept Monaco model per project so undo
   *  history never leaks across projects sharing a file name. */
  modelScope: string;
  content: string;
  savedContent: string;
  readOnly: boolean;
  jumpLine?: number;
  jumpSeq?: number;
  /** Debugger execution line (current PC) in this file, if any.
   *  Distinct from the jump/navigation highlight: selecting a
   *  call-stack frame moves the jump highlight, never this one,
   *  so the view never lies about where execution is paused. */
  executionLine?: number;
  /** KDB file id of this file in the project KDB, or null when the file
   *  is not in the snapshot. The snapshot text is fetched internally. */
  snapshotFileId: number | null;
  /** Bumped after every finished build so the snapshot is refetched. */
  snapshotVersion: number;
  onChange: (content: string) => void;
  onSave: () => void;
  /** Monaco language id; defaults to the custom Verilog language. */
  language?: string;
  onCursor: (line: number, scrollTop: number) => void;
  /** Word clicks for driver tracing, mirroring the snapshot
   *  source window: App resolves the word against the compiled
   *  snapshot (the live tab itself has no KDB context). */
  onWordClick?: (word: string, line: number, isDoubleClick: boolean, isAltKey: boolean) => void;
  /** Waveform value back-annotation (line expansion), mirroring the
   *  snapshot source window: values at the waveform cursor time for
   *  the signals named on a line, resolved against the compiled
   *  snapshot's module for that line. */
  currentTime?: number;
  /** Breakpoint gutter markers for this file (item 5.2): display
   *  line is the resolved actual line when known. */
  breakpointMarkers?: Array<{ line: number; state: 'enabled' | 'disabled' | 'unresolved' }>;
  /** Gutter click toggles a breakpoint (C/C++ and assembly
   *  files; Verilog gutter clicks keep the signal-expansion
   *  behavior). */
  onToggleBreakpoint?: (line: number) => void;
  signalRadixMap?: Map<string, DisplayFormat>;
  signalPrefix?: string;
  serverPrefix?: string;
  spaceBeforeBracket?: boolean;
  /** Suppress the file-name header row (debug tab source
   *  panel, whose header carries the paused-state info instead;
   *  the plain source tab keeps its header). */
  hideHeader?: boolean;
}

export function ProjectSourceWindow(props: ProjectSourceWindowProps) {
  const { t } = useT();
  const editorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
  const lastEmitted = useRef(props.content);
  const decorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const jumpDecorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const execDecorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const bpDecorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const bpPropsRef = useRef({ markers: props.breakpointMarkers, onToggle: props.onToggleBreakpoint, language: props.language });
  bpPropsRef.current = { markers: props.breakpointMarkers, onToggle: props.onToggleBreakpoint, language: props.language };
  // View-state persistence across unmounts (tab switches mount only
  // the active tab): save scroll/cursor/selection/folding keyed by
  // tabId, restore on remount unless an explicit jump (jumpSeq
  // bump) happened meanwhile. See sourceViewState.ts.
  const viewPropsRef = useRef({ tabId: props.tabId, jumpSeq: props.jumpSeq });
  viewPropsRef.current = { tabId: props.tabId, jumpSeq: props.jumpSeq };
  const saveViewTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const saveViewStateNow = () => {
    const ed = editorRef.current;
    if (!ed) return;
    saveSourceViewState(viewPropsRef.current.tabId, ed.saveViewState(), viewPropsRef.current.jumpSeq);
  };
  const saveViewStateSoon = () => {
    if (saveViewTimerRef.current) return;
    saveViewTimerRef.current = setTimeout(() => {
      saveViewTimerRef.current = null;
      saveViewStateNow();
    }, 150);
  };
  useEffect(() => () => {
    if (saveViewTimerRef.current) clearTimeout(saveViewTimerRef.current);
    saveViewStateNow();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [showChanged, setShowChanged] = useState(true);
  const [snapshotText, setSnapshotText] = useState<string | null>(null);
  const dirty = props.content !== props.savedContent;

  useEffect(() => {
    let cancelled = false;
    if (props.snapshotFileId === null) {
      setSnapshotText(null);
      return;
    }
    void kdbManager.getSourceFileContent(props.snapshotFileId).then((text) => {
      if (!cancelled) setSnapshotText(text);
    });
    return () => { cancelled = true; };
  }, [props.snapshotFileId, props.snapshotVersion]);

  // ---- Signal value back-annotation (line expansion) ----
  // Mirrors the snapshot source window's expansion, with the
  // module resolved per line against the compiled snapshot: the
  // live line is mapped to its snapshot line through the same
  // diff as the changed-line highlighting; a line edited since
  // the compile does not expand (recompile first), the same
  // fail-safe as the live jump.
  const { provider, waveformName } = useWaveformProvider();
  const expandPropsRef = useRef({
    currentTime: props.currentTime as number | undefined,
    signalPrefix: props.signalPrefix ?? '',
    serverPrefix: props.serverPrefix ?? '',
    spaceBeforeBracket: props.spaceBeforeBracket ?? false,
    signalRadixMap: props.signalRadixMap as Map<string, DisplayFormat> | undefined,
    provider: provider as any,
    waveformName: waveformName as string | null,
  });
  expandPropsRef.current = {
    currentTime: props.currentTime,
    signalPrefix: props.signalPrefix ?? '',
    serverPrefix: props.serverPrefix ?? '',
    spaceBeforeBracket: props.spaceBeforeBracket ?? false,
    signalRadixMap: props.signalRadixMap,
    provider: provider as any,
    waveformName: waveformName as any,
  };
  const expandedLinesRef = useRef<Set<number>>(new Set());
  const loadingLinesRef = useRef<Set<number>>(new Set());
  const viewZonesRef = useRef<Record<number, string>>({});
  const expandDecoRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const expandableCacheRef = useRef<{ key: string; lines: Set<number> } | null>(null);
  const stateRef = useRef({ snapshotText, content: props.content, snapshotFileId: props.snapshotFileId, fileName: props.fileName, showChanged });
  stateRef.current = { snapshotText, content: props.content, snapshotFileId: props.snapshotFileId, fileName: props.fileName, showChanged };
  const timeRefreshRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const snapshotLineFor = (liveLine: number): number | null => {
    const { snapshotText: snap, snapshotFileId: fid, content, fileName } = stateRef.current;
    if (snap === null || fid === null) return null;
    const diff = getLineDiff(fileName, snap, content);
    if (diff.identical) return liveLine;
    const snapCount = snap.split('\n').length;
    for (let sLine = 1; sLine <= snapCount; sLine++) {
      if (diff.mapSnapshotLine(sLine) === liveLine) return sLine;
    }
    return null;
  };

  const moduleForLiveLine = (liveLine: number): number | null => {
    const fid = stateRef.current.snapshotFileId;
    if (fid === null) return null;
    const sLine = snapshotLineFor(liveLine);
    if (sLine === null) return null;
    return kdbManager.findModuleIdAtLocation(fid, sLine);
  };

  const expandableLiveLines = (): Set<number> => {
    const { snapshotText: snap, snapshotFileId: fid, content, fileName } = stateRef.current;
    const key = `${fid}|${snap?.length ?? -1}|${content.length}|${snap === content}`;
    if (expandableCacheRef.current?.key === key) return expandableCacheRef.current.lines;
    const lines = new Set<number>();
    if (snap !== null && fid !== null) {
      const diff = getLineDiff(fileName, snap, content);
      const snapCount = snap.split('\n').length;
      for (let sLine = 1; sLine <= snapCount; sLine++) {
        if (kdbManager.findModuleIdAtLocation(fid, sLine) !== null) {
          const live = diff.mapSnapshotLine(sLine);
          if (live !== null) lines.add(live);
        }
      }
    }
    expandableCacheRef.current = { key, lines };
    return lines;
  };

  const updateExpandDecorations = () => {
    const ed = editorRef.current;
    if (!ed || !expandDecoRef.current) return;
    const model = ed.getModel();
    if (!model) return;
    const expandable = expandableLiveLines();
    const decos: monaco.editor.IModelDeltaDecoration[] = [];
    for (let line = 1; line <= model.getLineCount(); line++) {
      if (!expandable.has(line)) continue;
      let className = 'signal-expand-icon';
      if (loadingLinesRef.current.has(line)) className = 'signal-loading-icon';
      else if (expandedLinesRef.current.has(line)) className = 'signal-collapse-icon';
      decos.push({
        range: new monaco.Range(line, 1, line, 1),
        options: { isWholeLine: true, glyphMarginClassName: className },
      });
    }
    expandDecoRef.current.set(decos);
  };

  const extractIdentifiers = (lineContent: string): string[] => {
    const identifierRegex = /\b[a-zA-Z_][a-zA-Z0-9_]*\b/g;
    const matches = lineContent.match(identifierRegex) || [];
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
      'ref', 'extern', 'export', 'context', 'pure', 'import',
      'extends', 'implements', 'super', 'null', 'this', 'new', 'return',
      'break', 'continue', 'do', 'foreach', 'with', 'inside',
      'dist', 'rand', 'randc', 'constraint', 'solve', 'before', 'soft',
      'unique', 'priority', 'matches', 'tagged', 'accept_on', 'reject_on',
      'sync_accept_on', 'reject_on', 'eventually', 'nexttime', 'always_ff',
      'always_comb', 'always_latch', 'assert', 'assume', 'cover', 'expect',
      'property', 'sequence', 'clocking', 'default', 'disable',
      'iff', 'strong', 'weak', 'until', 's_until', 'until_with', 's_until_with',
      'implies', 'intersect', 'first_match',
      'throughout', 'within', 'ended', 'matched', 'triggered',
      'edge', 'deassign', 'wait_order', 'alias', 'modport',
      'clockvar',
    ]);
    return [...new Set(matches.filter((id) => !keywords.has(id)))];
  };

  const convertSignalNameForServer = (localFullName: string, localSpace: boolean): string => {
    const { signalPrefix, serverPrefix } = expandPropsRef.current;
    let serverName = localFullName;
    if (signalPrefix && localFullName.startsWith(signalPrefix)) {
      serverName = localFullName.slice(signalPrefix.length);
    }
    if (serverPrefix) {
      serverName = serverPrefix + serverName;
    }
    if (localSpace) {
      serverName = serverName.replace(/\[/g, ' [');
    }
    return serverName;
  };

  const lookupSignals = async (
    identifiers: string[],
    lookupModuleIndex: number
  ): Promise<Array<{
    globalId: number; shortName: string; fullName: string;
    width: number; msb: number; lsb: number; enumLiterals?: EnumLiteral[];
  }>> => {
    const signals: Array<{
      globalId: number; shortName: string; fullName: string;
      width: number; msb: number; lsb: number; enumLiterals?: EnumLiteral[];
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
        console.warn('[ProjectSourceWindow] Failed to lookup signal:', id, err);
      }
    }
    return signals;
  };

  const createSignalValueViewZone = (
    ed: editor.IStandaloneCodeEditor,
    lineNumber: number,
    signalValues: Array<{
      shortName: string; fullName: string; value: string;
      width: number; msb: number; lsb: number;
      radix: DisplayFormat; valueType: string;
    }>
  ) => {
    const domNode = document.createElement('div');
    domNode.className = 'signal-value-zone';
    const currentTime = expandPropsRef.current.currentTime;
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
    const heightInPx = 32 + signalValues.length * 28 + 24;
    ed.changeViewZones((accessor) => {
      if (viewZonesRef.current[lineNumber]) {
        accessor.removeZone(viewZonesRef.current[lineNumber]);
      }
      const zoneId = accessor.addZone({
        afterLineNumber: lineNumber,
        heightInPx,
        domNode,
      });
      viewZonesRef.current[lineNumber] = zoneId;
    });
  };

  const createErrorViewZone = (
    ed: editor.IStandaloneCodeEditor,
    lineNumber: number,
    errorMessage: string
  ) => {
    const domNode = document.createElement('div');
    domNode.className = 'signal-value-zone';
    domNode.style.borderLeftColor = '#f44336';
    domNode.innerHTML = `
      <div style="padding: 8px 12px; color: #f44336; font-family: 'Consolas', monospace; font-size: 12px;">
        <div style="display: flex; align-items: center; gap: 8px; margin-bottom: 8px;">
          <span>⚠️</span>
          <span style="font-weight: 600;">Failed to load signal values</span>
        </div>
        <div style="color: #666;">${errorMessage}</div>
      </div>
    `;
    ed.changeViewZones((accessor) => {
      if (viewZonesRef.current[lineNumber]) {
        accessor.removeZone(viewZonesRef.current[lineNumber]);
      }
      const zoneId = accessor.addZone({
        afterLineNumber: lineNumber,
        heightInPx: 60,
        domNode,
      });
      viewZonesRef.current[lineNumber] = zoneId;
    });
  };

  const removeViewZone = (ed: editor.IStandaloneCodeEditor, lineNumber: number) => {
    if (!viewZonesRef.current[lineNumber]) return;
    ed.changeViewZones((accessor) => {
      accessor.removeZone(viewZonesRef.current[lineNumber]);
      delete viewZonesRef.current[lineNumber];
    });
  };

  const expandLine = async (lineNumber: number): Promise<void> => {
    const ed = editorRef.current;
    if (!ed) return;
    const model = ed.getModel();
    if (!model) return;
    const { provider: prov, waveformName: waveName, currentTime, signalPrefix, serverPrefix, spaceBeforeBracket, signalRadixMap } = expandPropsRef.current;
    const moduleIndex = moduleForLiveLine(lineNumber);
    if (moduleIndex === null || moduleIndex === undefined) {
      console.log('[Expand] No compiled module for live line:', lineNumber);
      return;
    }
    const lineContent = model.getLineContent(lineNumber);
    const identifiers = extractIdentifiers(lineContent);
    if (identifiers.length === 0) return;
    const signals = await lookupSignals(identifiers, moduleIndex);
    if (signals.length === 0) return;

    const signalValues: Array<{
      shortName: string; fullName: string; value: string;
      width: number; msb: number; lsb: number;
      radix: DisplayFormat; valueType: string;
    }> = [];

    let fetchError: string | null = null;
    let fetchSuccess = false;
    let lastSpaceBeforeBracket = spaceBeforeBracket;

    if (prov && currentTime !== undefined && signals.length > 0 && waveName) {
      try {
        const uiSignals = signals.map((sig) => ({
          global_id: sig.globalId,
          name: sig.fullName,
          row: 0,
          width: sig.width,
          displayFormat: (() => {
            const serverName = convertSignalNameForServer(sig.fullName, spaceBeforeBracket);
            const mapFormat = signalRadixMap?.get(serverName) ?? signalRadixMap?.get(sig.fullName);
            const radix = mapFormat || (sig.enumLiterals?.length ? 'enum' as const : (sig.width > 1 ? 'hex' as const : 'bin' as const));
            return radix === 'enum' ? 'dec' as const : radix;
          })(),
        }));
        const wasmSignalsWithDrawId = await buildWasmSignals(uiSignals as any, waveName);
        const allWasmSignals: WasmSignalInfo[] = wasmSignalsWithDrawId.map((sig: any) => ({
          globalId: sig.global_id,
          name: sig.name,
          row: sig.row,
          width: sig.width,
          drawSigId: sig.draw_sig_id,
          displayFormat: sig.display_format === 'auto' ? undefined : sig.display_format as DisplayFormat,
          isSigned: sig.is_signed,
        }));
        const timeWindow = 10;
        const viewport = {
          startTime: Math.max(0, currentTime - timeWindow),
          endTime: currentTime + timeWindow,
          width: 800,
          height: 600,
        };
        const signalNames = allWasmSignals.map((s) => s.name);
        const is404Error = (err: any) => {
          const message = err?.message || '';
          const causeMessage = err?.cause?.message || '';
          return message.includes('404') || message.includes('SIGNAL_NOT_FOUND') ||
                 causeMessage.includes('404') || causeMessage.includes('SIGNAL_NOT_FOUND');
        };
        const fetchWithTimeout = async (sigNames: string[], spaceSetting: boolean) => {
          const fetchPromise = prov.fetchAndGetSegments(
            sigNames, viewport, allWasmSignals, 'hex',
            signalPrefix, serverPrefix, spaceSetting
          );
          const timeoutPromise = new Promise<never>((_, reject) =>
            setTimeout(() => reject(new Error('Fetch timeout')), 5000)
          );
          const result = await Promise.race([fetchPromise, timeoutPromise]);
          await new Promise((resolve) => setTimeout(resolve, 1000));
          return result;
        };
        let is404 = false;
        lastSpaceBeforeBracket = spaceBeforeBracket;
        let hasActualData = false;
        try {
          const segments = await fetchWithTimeout(signalNames, spaceBeforeBracket);
          if (segments && segments.length > 0) {
            fetchSuccess = true;
            hasActualData = true;
          } else {
            for (const sigName of signalNames) {
              const stats = await (prov as any).getSignalDataStats?.(sigName);
              if (stats && (stats.transitions > 0 || stats.buckets > 0)) {
                hasActualData = true;
                break;
              }
            }
            if (hasActualData) fetchSuccess = true;
          }
        } catch (err: any) {
          if (is404Error(err)) {
            is404 = true;
          } else {
            const maxRetries = 2;
            for (let attempt = 1; attempt <= maxRetries && !fetchSuccess; attempt++) {
              try {
                const retrySegments = await fetchWithTimeout(signalNames, spaceBeforeBracket);
                if (retrySegments && retrySegments.length > 0) {
                  fetchSuccess = true;
                  break;
                }
              } catch (retryErr: any) {
                if (is404Error(retryErr)) {
                  is404 = true;
                  break;
                }
                if (attempt < maxRetries) {
                  await new Promise((resolve) => setTimeout(resolve, 100));
                }
              }
            }
          }
        }
        const hasMultiBitSignals = signals.some((sig) => sig.width > 1);
        if (!fetchSuccess && (is404 || hasMultiBitSignals || !fetchError)) {
          try {
            const oppositeSegments = await fetchWithTimeout(signalNames, !spaceBeforeBracket);
            if (oppositeSegments && oppositeSegments.length > 0) {
              fetchSuccess = true;
              fetchError = null;
              lastSpaceBeforeBracket = !spaceBeforeBracket;
            } else {
              lastSpaceBeforeBracket = spaceBeforeBracket;
            }
          } catch {
            lastSpaceBeforeBracket = spaceBeforeBracket;
          }
        }
        if (!fetchSuccess && !fetchError) {
          fetchError = 'No data fetched';
        }
      } catch (err: any) {
        console.warn('[ProjectSourceWindow] Failed to fetch signal data:', err.message);
        fetchError = `Failed to fetch data: ${err.message}`;
      }
    }

    for (const sig of signals) {
      const serverName = convertSignalNameForServer(sig.fullName, lastSpaceBeforeBracket);
      const mapFormat = signalRadixMap?.get(serverName) ?? signalRadixMap?.get(sig.fullName);
      const radix: DisplayFormat = mapFormat || (sig.enumLiterals?.length ? 'enum' : (sig.width > 1 ? 'hex' : 'bin'));
      const fetchRadix = (radix === 'enum' ? 'dec' : radix) as 'hex' | 'bin' | 'oct' | 'dec';
      try {
        if (prov && currentTime !== undefined && waveName) {
          const originalSignalName = sig.fullName;
          const uiSignal = {
            global_id: sig.globalId,
            name: originalSignalName,
            row: 0,
            width: sig.width,
            displayFormat: fetchRadix,
          };
          const wasmSignalsWithDrawId = await buildWasmSignals([uiSignal] as any, waveName);
          const wasmSignals: WasmSignalInfo[] = wasmSignalsWithDrawId.map((s: any) => ({
            globalId: s.global_id,
            name: s.name,
            row: s.row,
            width: s.width,
            drawSigId: s.draw_sig_id,
            displayFormat: s.display_format === 'auto' ? undefined : s.display_format as DisplayFormat,
            isSigned: s.is_signed,
          }));
          let valueInfo = await prov.getSignalValueAtTime(
            originalSignalName, currentTime, wasmSignals, fetchRadix,
            signalPrefix, serverPrefix, lastSpaceBeforeBracket, undefined
          );
          if (!valueInfo) {
            for (let retryCount = 0; retryCount < 10 && !valueInfo; retryCount++) {
              await new Promise((resolve) => setTimeout(resolve, 500));
              valueInfo = await prov.getSignalValueAtTime(
                originalSignalName, currentTime, wasmSignals, fetchRadix,
                signalPrefix, serverPrefix, lastSpaceBeforeBracket, undefined
              );
              if (valueInfo) break;
            }
          }
          if (valueInfo) {
            const rawDisplayStr = (valueInfo as any).displayStr || (valueInfo as any).display_str || '0x0';
            const displayStr = radix === 'enum' ? formatEnumValue(rawDisplayStr, sig.enumLiterals) : rawDisplayStr;
            const valueType = (valueInfo as any).valueType || (valueInfo as any).value_type || 'normal';
            signalValues.push({ ...sig, value: displayStr, radix, valueType });
          }
        }
      } catch (err) {
        console.warn('[ProjectSourceWindow] Failed to get value for', serverName, err);
      }
    }

    if (signalValues.length === 0) {
      if (fetchError) {
        createErrorViewZone(ed, lineNumber, fetchError);
      }
      return;
    }
    createSignalValueViewZone(ed, lineNumber, signalValues);
  };

  const syncExpandedCache = () => {
    expandedByTab.set(props.tabId, {
      snapshot: stateRef.current.snapshotText,
      lines: new Set(expandedLinesRef.current),
    });
  };

  const toggleLineExpansion = async (lineNumber: number): Promise<void> => {
    const ed = editorRef.current;
    if (!ed) return;
    if (expandedLinesRef.current.has(lineNumber)) {
      expandedLinesRef.current.delete(lineNumber);
      syncExpandedCache();
      removeViewZone(ed, lineNumber);
      updateExpandDecorations();
      return;
    }
    expandedLinesRef.current.add(lineNumber);
    syncExpandedCache();
    loadingLinesRef.current.add(lineNumber);
    updateExpandDecorations();
    try {
      await expandLine(lineNumber);
    } finally {
      loadingLinesRef.current.delete(lineNumber);
      updateExpandDecorations();
    }
  };

  const restoreExpansions = () => {
    const ed = editorRef.current;
    if (!ed || stateRef.current.snapshotText === null) return;
    const cached = expandedByTab.get(props.tabId);
    if (!cached || cached.snapshot !== stateRef.current.snapshotText) return;
    for (const line of cached.lines) {
      if (!expandedLinesRef.current.has(line)) {
        expandedLinesRef.current.add(line);
        void expandLine(line);
      }
    }
    if (cached.lines.size > 0) updateExpandDecorations();
  };

  // Expanded values follow the waveform cursor.
  useEffect(() => {
    if (expandedLinesRef.current.size === 0) return;
    if (timeRefreshRef.current) clearTimeout(timeRefreshRef.current);
    timeRefreshRef.current = setTimeout(() => {
      for (const line of [...expandedLinesRef.current]) {
        void expandLine(line);
      }
    }, 300);
    return () => { if (timeRefreshRef.current) clearTimeout(timeRefreshRef.current); };
  }, [props.currentTime]);

  // A new snapshot (recompile) invalidates every expansion: the
  // values and line mapping belong to the previous compile.
  const snapshotSeenRef = useRef(snapshotText);
  useEffect(() => {
    if (snapshotSeenRef.current === snapshotText) return;
    const hadSnapshot = snapshotSeenRef.current !== null;
    snapshotSeenRef.current = snapshotText;
    if (!hadSnapshot) {
      restoreExpansions();
      return;
    }
    expandedByTab.delete(props.tabId);
    const ed = editorRef.current;
    if (ed) {
      for (const line of Object.keys(viewZonesRef.current)) {
        removeViewZone(ed, Number(line));
      }
    }
    viewZonesRef.current = {};
    expandedLinesRef.current.clear();
    expandableCacheRef.current = null;
    updateExpandDecorations();
  }, [snapshotText]);

  const applyDecorations = () => {
    const ed = editorRef.current;
    if (!ed || !decorationsRef.current) return;
    const { snapshotText: snap, content, fileName, showChanged: showCh } = stateRef.current;
    if (!showCh || snap === null) {
      decorationsRef.current.set([]);
      return;
    }
    const diff = getLineDiff(fileName, snap, content);
    const lineCount = ed.getModel()?.getLineCount() ?? 1;
    const decos: monaco.editor.IModelDeltaDecoration[] = [];
    for (const line of diff.changedLiveLines) {
      decos.push({
        range: new monaco.Range(line, 1, line, 1),
        options: { isWholeLine: true, className: 'what-changed-line', linesDecorationsClassName: 'what-changed-bar' },
      });
    }
    for (const [liveLine, count] of diff.deletedBefore) {
      const markerLine = Math.min(Math.max(liveLine - 1, 1), lineCount);
      decos.push({
        range: new monaco.Range(markerLine, 1, markerLine, 1),
        options: {
          glyphMarginClassName: 'what-deleted-glyph',
          glyphMarginHoverMessage: {
            value: (t('project.deletedLines') as string).replace('{n}', String(count)),
          },
        },
      });
    }
    decorationsRef.current.set(decos);
  };

  // Debounced decoration refresh on content/snapshot/toggle changes.
  useEffect(() => {
    if (debounceRef.current) clearTimeout(debounceRef.current);
    debounceRef.current = setTimeout(() => { applyDecorations(); updateExpandDecorations(); }, 500);
    return () => { if (debounceRef.current) clearTimeout(debounceRef.current); };
  }, [props.content, snapshotText, showChanged]);

  // Editing moves the user past the jump target: drop its highlight.
  // (Skips the first run so a jump that arrives with the mount survives.)
  const contentSeenRef = useRef(props.content);
  useEffect(() => {
    if (contentSeenRef.current === props.content) return;
    contentSeenRef.current = props.content;
    jumpDecorationsRef.current?.set([]);
  }, [props.content]);

  const applyBreakpointDecorations = () => {
    const ed = editorRef.current;
    if (!ed || !bpDecorationsRef.current) return;
    const markers = bpPropsRef.current.markers ?? [];
    bpDecorationsRef.current.set(markers.map((mk) => ({
      range: new monaco.Range(mk.line, 1, mk.line, 1),
      options: {
        isWholeLine: true,
        glyphMarginClassName:
          mk.state === 'enabled' ? 'what-bp-enabled'
            : mk.state === 'disabled' ? 'what-bp-disabled'
              : 'what-bp-unresolved',
        glyphMarginHoverMessage: { value: `breakpoint (${mk.state})` },
      },
    })));
  };

  useEffect(() => { applyBreakpointDecorations(); }, [props.breakpointMarkers]);

  const applyJumpHighlight = () => {
    const ed = editorRef.current;
    if (!ed || !jumpDecorationsRef.current || !props.jumpLine) return;
    jumpDecorationsRef.current.set([{
      range: new monaco.Range(props.jumpLine, 1, props.jumpLine, 1),
      options: { isWholeLine: true, className: 'what-jump-line', linesDecorationsClassName: 'what-jump-bar' },
    }]);
  };

  // External content replacement (e.g. the appended dump block): adopt it
  // when it did not originate from this editor's own typing.
  useEffect(() => {
    const ed = editorRef.current;
    if (!ed) return;
    if (props.content !== lastEmitted.current && ed.getValue() !== props.content) {
      lastEmitted.current = props.content;
      ed.setValue(props.content);
    }
  }, [props.content]);

  // Reveal on explicit jumps, with the current-line highlight.
  // Only a jumpSeq change after mount counts: the mount-time jump
  // is handled in handleMount (reveal, or view-state restore when
  // returning to the tab with no new jump requested).
  const jumpSeqSeenRef = useRef(props.jumpSeq);
  useEffect(() => {
    if (jumpSeqSeenRef.current === props.jumpSeq) return;
    jumpSeqSeenRef.current = props.jumpSeq;
    const ed = editorRef.current;
    if (!ed || !props.jumpLine) return;
    ed.revealLineInCenter(props.jumpLine);
    ed.setPosition({ lineNumber: props.jumpLine, column: 1 });
    ed.focus();
    applyJumpHighlight();
  }, [props.jumpSeq]);

  // Execution-line decoration (debugger current PC): follows
  // executionLine only, independent of jump/navigation.
  useEffect(() => {
    if (!execDecorationsRef.current) return;
    execDecorationsRef.current.set(props.executionLine ? [{
      range: new monaco.Range(props.executionLine, 1, props.executionLine, 1),
      options: { isWholeLine: true, className: 'what-exec-line', linesDecorationsClassName: 'what-exec-bar' },
    }] : []);
  }, [props.executionLine]);

  const handleMount = (ed: editor.IStandaloneCodeEditor, m: typeof monaco) => {
    editorRef.current = ed;
    injectCss();
    registerVerilog(m);
    registerAsm(m);
    decorationsRef.current = ed.createDecorationsCollection([]);
    jumpDecorationsRef.current = ed.createDecorationsCollection([]);
    execDecorationsRef.current = ed.createDecorationsCollection(
      props.executionLine ? [{
        range: new monaco.Range(props.executionLine, 1, props.executionLine, 1),
        options: { isWholeLine: true, className: 'what-exec-line', linesDecorationsClassName: 'what-exec-bar' },
      }] : [],
    );
    bpDecorationsRef.current = ed.createDecorationsCollection([]);
    expandDecoRef.current = ed.createDecorationsCollection([]);
    ed.onMouseDown((e) => {
      const lineNumber = e.target.position?.lineNumber;
      if (!lineNumber) return;
      // Breakpoint toggle shares the gutter handler (item 5.2):
      // C/C++ and assembly files toggle breakpoints from the glyph
      // margin or the line-number gutter; other files keep signal
      // expansion.
      const bp = bpPropsRef.current;
      if (
        bp.onToggle &&
        (bp.language === 'c' || bp.language === 'cpp' || bp.language === 'asm') &&
        (e.target.type === m.editor.MouseTargetType.GUTTER_GLYPH_MARGIN ||
          e.target.type === m.editor.MouseTargetType.GUTTER_LINE_NUMBERS)
      ) {
        bp.onToggle(lineNumber);
        return;
      }
      if (e.target.type !== m.editor.MouseTargetType.GUTTER_GLYPH_MARGIN) return;
      if (!expandableLiveLines().has(lineNumber)) return;
      void toggleLineExpansion(lineNumber);
    });
    ed.onDidChangeCursorPosition((e) => { props.onCursor(e.position.lineNumber, ed.getScrollTop()); saveViewStateSoon(); });
    ed.onDidChangeCursorSelection(() => saveViewStateSoon());
    ed.onMouseDown((e) => {
      if (!props.onWordClick) return;
      if (e.target.type !== m.editor.MouseTargetType.CONTENT_TEXT) return;
      const position = e.target.position;
      if (!position) return;
      const model = ed.getModel();
      if (!model) return;
      const wordInfo = model.getWordAtPosition(position);
      if (!wordInfo) return;
      props.onWordClick(wordInfo.word, position.lineNumber, e.event.detail === 2, e.event.altKey);
    });
    ed.onDidScrollChange(() => {
      const pos = ed.getPosition();
      if (pos) props.onCursor(pos.lineNumber, ed.getScrollTop());
      saveViewStateSoon();
    });
    if (ed.getValue() !== props.content) {
      // The kept model (keepCurrentModel) can hold text that changed
      // externally while this tab was unmounted; adopt the live text.
      lastEmitted.current = props.content;
      ed.setValue(props.content);
    }
    ed.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => props.onSave());
    // Returning to this tab with no new explicit jump: restore the
    // saved range/cursor/selection. A bumped jumpSeq (open-at-line,
    // new debug pause, frame select) reveals the jump line instead.
    const savedView = getSourceViewState(props.tabId);
    if (savedView && savedView.jumpSeq === props.jumpSeq) {
      // Deferred a frame: restoring synchronously during mount
      // cancels Monaco's pending folding computation and surfaces
      // as an unhandled "Canceled" rejection.
      const viewState = savedView.viewState;
      requestAnimationFrame(() => {
        if (editorRef.current === ed) ed.restoreViewState(viewState);
      });
      if (props.jumpLine) applyJumpHighlight();
    } else if (props.jumpLine) {
      ed.revealLineInCenter(props.jumpLine);
      ed.setPosition({ lineNumber: props.jumpLine, column: 1 });
      applyJumpHighlight();
    }
    applyDecorations();
    applyBreakpointDecorations();
    updateExpandDecorations();
    restoreExpansions();
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%' }} className="project-source-window" data-file={props.fileName} data-language={props.language ?? 'verilog'}>
      {!props.hideHeader && (
      <div
        data-testid="project-source-header"
        style={{
          display: 'flex', alignItems: 'center', gap: '10px',
          padding: '3px 10px', borderBottom: '1px solid #e0e0e0',
          fontSize: '12px', background: '#fafafa',
        }}
      >
        <span style={{ fontWeight: 600 }}>{props.fileName}</span>
        {dirty && <span style={{ color: '#fb8c00' }}>●</span>}
        {snapshotText !== null && (
          <label style={{ display: 'flex', alignItems: 'center', gap: '4px', cursor: 'pointer' }}>
            <input
              type="checkbox"
              checked={showChanged}
              onChange={(e) => setShowChanged(e.target.checked)}
              className="project-highlight-toggle"
            />
            {t('project.changedSinceCompile')}
          </label>
        )}
      </div>
      )}
      <div style={{ flex: 1 }}>
        <Editor
          path={`project://${props.modelScope}/${props.fileName}`}
          keepCurrentModel
          // View state is managed per tab in sourceViewState.ts;
          // the wrapper's own save/restore (keyed by model path,
          // folding included) double-restores and surfaces Monaco
          // "Canceled" rejections on tab switch.
          saveViewState={false}
          defaultValue={props.content}
          language={props.language ?? 'verilog'}
          onMount={handleMount}
          onChange={(value) => {
            const v = value ?? '';
            lastEmitted.current = v;
            props.onChange(v);
          }}
          options={{
            readOnly: props.readOnly,
            fontSize: 12,
            glyphMargin: true,
            minimap: { enabled: false },
            scrollBeyondLastLine: false,
            automaticLayout: true,
          }}
        />
      </div>
    </div>
  );
}
