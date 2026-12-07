import { useRef, useState } from 'react';
import { useT } from '../i18n';

// ============================================
// Project files panel (phase2-spec §3.2, unified tree per the
// 2026-12-07 issue batch fixes 3+4)
// ============================================
// ONE Files tree in project mode — no Project/KDB sub-tabs:
//  - the project's live source files (with the new-file action row),
//  - the build outputs (design.kdb, dump.fst) once a build produced
//    them, so the compiled KDB is visible right where the sources are,
//  - any other files the KDB carries that are not project files
//    (compile-time snapshots, opened read-only through the KDB path).
// Compile/Simulate live on the toolbar and in the Project menu; rows
// dispatch by kind/extension.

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
  /** build nonce: re-probe artifact existence when it changes. */
  buildNonce: number;
  onOpenFile: (name: string) => void;
  onAddFiles: (files: FileList) => void;
  onNewFile: (name: string) => void;
  onRemoveFile: (name: string) => void;
  onRenameFile: (oldName: string, newName: string) => void;
  onMoveFile: (name: string, delta: -1 | 1) => void;
  /** Build artifacts present in the project's build/ folder. */
  artifacts: { kdb: boolean; fst: boolean };
  onOpenArtifact: (kind: 'kdb' | 'fst') => void;
  /** KDB files that are not project files (snapshot-only). */
  snapshotFiles: { id: number; name: string }[];
  onOpenSnapshotFile: (fileId: number) => void;
}

const btn: React.CSSProperties = {
  padding: '3px 8px',
  fontSize: '12px',
  border: '1px solid #c0c0c0',
  borderRadius: '4px',
  background: '#fff',
  cursor: 'pointer',
};

const sectionHeader: React.CSSProperties = {
  padding: '6px 12px 2px',
  fontSize: '11px',
  fontWeight: 600,
  color: '#666',
  textTransform: 'uppercase',
  letterSpacing: '0.4px',
};

const rowStyle: React.CSSProperties = {
  padding: '5px 12px',
  fontSize: '12px',
  cursor: 'pointer',
  display: 'flex',
  alignItems: 'center',
  gap: '6px',
  userSelect: 'none',
};

export function ProjectFilesPanel(props: ProjectPanelProps) {
  const { t } = useT();
  const [selected, setSelected] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ mode: 'new' | 'rename'; value: string } | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const addInputRef = useRef<HTMLInputElement>(null);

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
      {props.readOnly && (
        <div style={{ padding: '4px 8px', fontSize: '11px', color: '#888', background: '#fff8e1' }}>
          {t('project.readOnlyProject')}
        </div>
      )}

      {/* File actions — the panel's only action row (fix 3) */}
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

      {editing && editing.mode === 'new' && (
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

      {/* Unified file tree */}
      <div style={{ flex: 1, overflow: 'auto' }} className="project-file-list">
        {props.files.length === 0 && (
          <div style={{ padding: '16px', color: '#999', fontSize: '12px', textAlign: 'center' }}>
            {t('project.emptyProject')}
          </div>
        )}
        {props.files.map((f) => (
          editing && editing.mode === 'rename' && selected === f.name ? (
            <div
              key={f.name}
              className="project-file-row project-file-row-editing"
              data-file={f.name}
              style={{ ...rowStyle, background: '#fff8e1' }}
            >
              <input
                autoFocus
                value={editing.value}
                onChange={(e) => setEditing({ ...editing, value: e.target.value })}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') commitEdit();
                  if (e.key === 'Escape') setEditing(null);
                }}
                style={{ flex: 1, padding: '2px 6px', fontSize: '12px', border: '1px solid #ccc', borderRadius: '4px' }}
              />
              <button style={btn} onClick={commitEdit}>{t('project.save')}</button>
              <button style={btn} onClick={() => setEditing(null)}>{t('project.cancel')}</button>
            </div>
          ) : (
          <div
            key={f.name}
            className="project-file-row"
            data-file={f.name}
            onClick={() => setSelected(f.name)}
            onDoubleClick={() => props.onOpenFile(f.name)}
            style={{
              ...rowStyle,
              background: selected === f.name ? '#e3f2fd' : 'transparent',
            }}
          >
            <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {f.name}
            </span>
            {f.dirty && (
              <span title={t('project.changedSinceCompile') as string} style={{ color: '#fb8c00', fontSize: '10px' }}>●</span>
            )}
          </div>
          )
        ))}

        {(props.artifacts.kdb || props.artifacts.fst) && (
          <>
            <div style={sectionHeader}>{t('project.buildOutputs')}</div>
            {props.artifacts.kdb && (
              <div
                className="project-artifact-row"
                data-artifact="design.kdb"
                onDoubleClick={() => props.onOpenArtifact('kdb')}
                style={rowStyle}
                title="design.kdb"
              >
                <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  🗄 design.kdb
                </span>
              </div>
            )}
            {props.artifacts.fst && (
              <div
                className="project-artifact-row"
                data-artifact="dump.fst"
                onDoubleClick={() => props.onOpenArtifact('fst')}
                style={rowStyle}
                title="dump.fst"
              >
                <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  〰 dump.fst
                </span>
              </div>
            )}
          </>
        )}

        {props.snapshotFiles.length > 0 && (
          <>
            <div style={sectionHeader}>{t('project.otherKdbFiles')}</div>
            {props.snapshotFiles.map((f) => (
              <div
                key={f.id}
                className="project-snapshot-row"
                data-file-id={f.id}
                onDoubleClick={() => props.onOpenSnapshotFile(f.id)}
                style={rowStyle}
                title={f.name}
              >
                <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {f.name}
                </span>
              </div>
            ))}
          </>
        )}
      </div>
    </div>
  );
}
