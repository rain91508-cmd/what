import { useRef, useState } from 'react';
import { useT } from '../i18n';

// ============================================
// Project files panel (phase2-spec §3.2)
// ============================================
// The project-mode body of the DesignBrowser Files tab: compile /
// simulate controls in the header, the ordered project file list, and
// file management actions. All state lives in projectService; this
// component is a view over the snapshot App passes down.

export interface ProjectPanelFile {
  name: string;
  dirty: boolean;
}

export interface ProjectPanelProps {
  name: string;
  readOnly: boolean;
  files: ProjectPanelFile[];
  stale: boolean;
  building: boolean;
  simulating: boolean;
  onOpenFile: (name: string) => void;
  onCompile: () => void;
  onSimulate: () => void;
  onStop: () => void;
  onSettings: () => void;
  onCloseProject: () => void;
  onAddFiles: (files: FileList) => void;
  onNewFile: (name: string) => void;
  onRemoveFile: (name: string) => void;
  onRenameFile: (oldName: string, newName: string) => void;
  onMoveFile: (name: string, delta: -1 | 1) => void;
}

const btn: React.CSSProperties = {
  padding: '3px 8px',
  fontSize: '12px',
  border: '1px solid #c0c0c0',
  borderRadius: '4px',
  background: '#fff',
  cursor: 'pointer',
};

export function ProjectFilesPanel(props: ProjectPanelProps) {
  const { t } = useT();
  const [selected, setSelected] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ mode: 'new' | 'rename'; value: string } | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const addInputRef = useRef<HTMLInputElement>(null);
  const running = props.building || props.simulating;

  const commitEdit = () => {
    if (!editing) return;
    const value = editing.value.trim();
    if (value) {
      if (editing.mode === 'new') props.onNewFile(value);
      else if (selected) props.onRenameFile(selected, value);
    }
    setEditing(null);
  };

  return (
    <div style={{ flex: 1, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}>
      {/* Controls header (§3.2) */}
      <div
        style={{
          display: 'flex', alignItems: 'center', gap: '6px',
          padding: '6px 8px', borderBottom: '1px solid #e0e0e0', flexWrap: 'wrap',
        }}
      >
        <button
          style={btn}
          className="project-compile-btn"
          disabled={running || props.readOnly}
          onClick={props.onCompile}
        >
          ▶ {t('project.compile')}
        </button>
        <span style={{ position: 'relative', display: 'inline-flex' }}>
          <button
            style={btn}
            className="project-simulate-btn"
            disabled={running || props.readOnly}
            onClick={props.onSimulate}
            title={props.stale ? (t('project.staleHint') as string) : undefined}
          >
            ▶▶ {t('project.simulate')}
          </button>
          {props.stale && !running && (
            <span
              className="project-stale-dot"
              title={t('project.staleHint') as string}
              style={{
                position: 'absolute', top: '-3px', right: '-3px',
                width: '8px', height: '8px', borderRadius: '50%',
                background: '#fb8c00', border: '1px solid #fff',
              }}
            />
          )}
        </span>
        {running && (
          <button style={btn} className="project-stop-btn" onClick={props.onStop}>
            ■ {t('project.stop')}
          </button>
        )}
        <span style={{ flex: 1 }} />
        <button style={btn} className="project-settings-btn" onClick={props.onSettings} title={t('project.settings') as string}>
          ⚙
        </button>
        <button style={btn} className="project-close-btn" onClick={props.onCloseProject} title={t('menuItems.closeProject') as string}>
          ✕
        </button>
      </div>

      {props.readOnly && (
        <div style={{ padding: '4px 8px', fontSize: '11px', color: '#888', background: '#fff8e1' }}>
          {t('project.readOnlyProject')}
        </div>
      )}

      {/* File actions */}
      {!props.readOnly && (
        <div style={{ display: 'flex', gap: '4px', padding: '6px 8px', borderBottom: '1px solid #f0f0f0', flexWrap: 'wrap' }}>
          <button style={btn} onClick={() => setEditing({ mode: 'new', value: '' })}>{t('project.newFile')}</button>
          <button style={btn} onClick={() => addInputRef.current?.click()}>{t('project.addFiles')}</button>
          <button style={btn} disabled={!selected} onClick={() => selected && setEditing({ mode: 'rename', value: selected })}>
            {t('project.rename')}
          </button>
          <button style={btn} disabled={!selected} onClick={() => setConfirmRemove(true)}>{t('project.remove')}</button>
          <button style={btn} disabled={!selected} onClick={() => selected && props.onMoveFile(selected, -1)}>↑</button>
          <button style={btn} disabled={!selected} onClick={() => selected && props.onMoveFile(selected, 1)}>↓</button>
          <input
            ref={addInputRef}
            type="file"
            accept=".v,.sv,.vh,.svh"
            multiple
            style={{ display: 'none' }}
            onChange={(e) => {
              if (e.target.files && e.target.files.length > 0) props.onAddFiles(e.target.files);
              e.target.value = '';
            }}
          />
        </div>
      )}

      {editing && (
        <div style={{ display: 'flex', gap: '4px', padding: '6px 8px', borderBottom: '1px solid #f0f0f0' }}>
          <input
            autoFocus
            value={editing.value}
            onChange={(e) => setEditing({ ...editing, value: e.target.value })}
            onKeyDown={(e) => {
              if (e.key === 'Enter') commitEdit();
              if (e.key === 'Escape') setEditing(null);
            }}
            placeholder="name.v"
            style={{ flex: 1, padding: '3px 6px', fontSize: '12px', border: '1px solid #ccc', borderRadius: '4px' }}
          />
          <button style={btn} onClick={commitEdit}>{t('project.save')}</button>
          <button style={btn} onClick={() => setEditing(null)}>{t('project.cancel')}</button>
        </div>
      )}

      {confirmRemove && selected && (
        <div style={{ padding: '6px 8px', fontSize: '12px', background: '#ffebee', borderBottom: '1px solid #f0f0f0' }}>
          {(t('project.removeFileConfirm') as string).replace('{name}', selected)}
          <div style={{ marginTop: '4px', display: 'flex', gap: '4px' }}>
            <button
              style={{ ...btn, color: '#c62828' }}
              onClick={() => { props.onRemoveFile(selected); setSelected(null); setConfirmRemove(false); }}
            >
              {t('project.remove')}
            </button>
            <button style={btn} onClick={() => setConfirmRemove(false)}>{t('project.cancel')}</button>
          </div>
        </div>
      )}

      {/* File list */}
      <div style={{ flex: 1, overflow: 'auto' }} className="project-file-list">
        {props.files.length === 0 && (
          <div style={{ padding: '16px', color: '#999', fontSize: '12px', textAlign: 'center' }}>
            {t('project.emptyProject')}
          </div>
        )}
        {props.files.map((f) => (
          <div
            key={f.name}
            className="project-file-row"
            data-file={f.name}
            onClick={() => setSelected(f.name)}
            onDoubleClick={() => props.onOpenFile(f.name)}
            style={{
              padding: '5px 12px',
              fontSize: '12px',
              cursor: 'pointer',
              background: selected === f.name ? '#e3f2fd' : 'transparent',
              display: 'flex',
              alignItems: 'center',
              gap: '6px',
            }}
          >
            <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {f.name}
            </span>
            {f.dirty && (
              <span title={t('project.changedSinceCompile') as string} style={{ color: '#fb8c00', fontSize: '10px' }}>●</span>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
