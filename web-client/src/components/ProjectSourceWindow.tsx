import { useEffect, useRef, useState } from 'react';
import Editor, { loader } from '@monaco-editor/react';
import * as monaco from 'monaco-editor';
import type { editor } from 'monaco-editor';
import { useT } from '../i18n';
import { getLineDiff } from '../modules/sim/diffService';
import { kdbManager } from '../modules/knowledge/kdbManager';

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
    .what-changed-bar { border-left: 3px solid #ffb300; margin-left: 2px; width: 3px; }
    .what-deleted-glyph { background: #ef5350; width: 6px; height: 6px; border-radius: 50%; margin-left: 5px; margin-top: 5px; }
  `;
  document.head.appendChild(style);
}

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
  /** KDB file id of this file in the project KDB, or null when the file
   *  is not in the snapshot. The snapshot text is fetched internally. */
  snapshotFileId: number | null;
  /** Bumped after every finished build so the snapshot is refetched. */
  snapshotVersion: number;
  onChange: (content: string) => void;
  onSave: () => void;
  onCursor: (line: number, scrollTop: number) => void;
  /** Word clicks for driver tracing, mirroring the snapshot
   *  source window: App resolves the word against the compiled
   *  snapshot (the live tab itself has no KDB context). */
  onWordClick?: (word: string, line: number, isDoubleClick: boolean, isAltKey: boolean) => void;
}

export function ProjectSourceWindow(props: ProjectSourceWindowProps) {
  const { t } = useT();
  const editorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
  const lastEmitted = useRef(props.content);
  const decorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const jumpDecorationsRef = useRef<editor.IEditorDecorationsCollection | null>(null);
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

  const applyDecorations = () => {
    const ed = editorRef.current;
    if (!ed || !decorationsRef.current) return;
    if (!showChanged || snapshotText === null) {
      decorationsRef.current.set([]);
      return;
    }
    const diff = getLineDiff(props.fileName, snapshotText, props.content);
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
    debounceRef.current = setTimeout(applyDecorations, 500);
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
  useEffect(() => {
    const ed = editorRef.current;
    if (!ed || !props.jumpLine) return;
    ed.revealLineInCenter(props.jumpLine);
    ed.setPosition({ lineNumber: props.jumpLine, column: 1 });
    ed.focus();
    applyJumpHighlight();
  }, [props.jumpSeq]);

  const handleMount = (ed: editor.IStandaloneCodeEditor, m: typeof monaco) => {
    editorRef.current = ed;
    injectCss();
    registerVerilog(m);
    decorationsRef.current = ed.createDecorationsCollection([]);
    jumpDecorationsRef.current = ed.createDecorationsCollection([]);
    ed.onDidChangeCursorPosition((e) => props.onCursor(e.position.lineNumber, ed.getScrollTop()));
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
    });
    if (ed.getValue() !== props.content) {
      // The kept model (keepCurrentModel) can hold text that changed
      // externally while this tab was unmounted; adopt the live text.
      lastEmitted.current = props.content;
      ed.setValue(props.content);
    }
    ed.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => props.onSave());
    if (props.jumpLine) {
      ed.revealLineInCenter(props.jumpLine);
      ed.setPosition({ lineNumber: props.jumpLine, column: 1 });
      applyJumpHighlight();
    }
    applyDecorations();
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%' }} className="project-source-window" data-file={props.fileName}>
      <div
        style={{
          display: 'flex', alignItems: 'center', gap: '10px',
          padding: '3px 10px', borderBottom: '1px solid #e0e0e0',
          fontSize: '12px', background: '#fafafa',
        }}
      >
        <span style={{ fontWeight: 600 }}>{props.fileName}</span>
        {dirty && <span style={{ color: '#fb8c00' }}>●</span>}
        <button
          onClick={props.onSave}
          disabled={!dirty || props.readOnly}
          style={{ padding: '1px 8px', fontSize: '11px', cursor: 'pointer' }}
          className="project-editor-save"
        >
          {t('project.save')}
        </button>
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
      <div style={{ flex: 1 }}>
        <Editor
          path={`project://${props.modelScope}/${props.fileName}`}
          keepCurrentModel
          defaultValue={props.content}
          language="verilog"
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
