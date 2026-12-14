import { useEffect, useMemo, useRef, useState } from 'react';
import { useT } from '../i18n';
import type { ProjectTreeEntry } from '../modules/sim/projectStore';

// ============================================
// Project file explorer (explorer grill, 2026-12-08)
// ============================================
// ONE Files tree in project mode, rendering the project FOLDER as
// it actually is (projectService.tree): every file and directory
// except what-state.json. The manifest stays the compile truth —
// its members are badged, and membership is toggled explicitly.
// Rows dispatch by kind/extension via onOpenEntry (App routes:
// manifest source -> editor tab, other text -> path-keyed editor
// tab with per-language highlighting, .kdb -> design, .fst/.vcd ->
// wave, binary -> hex viewer). Full CRUD with manifest auto-sync
// lives behind the action row; KDB snapshot files (not project
// files) keep their own section at the bottom.

export interface ProjectPanelFile {
  name: string;
  dirty: boolean;
}

export interface ProjectPanelProps {
  name: string;
  readOnly: boolean;
  files: ProjectPanelFile[];
  /** The folder tree (flat, pre-order, dirs first per level). */
  tree: ProjectTreeEntry[];
  /** Full paths of manifest include files ('include/<dir>/<name>'). */
  includePaths: string[];
  /** Open non-manifest text files (dirty lookup). */
  explorerFiles: { path: string; dirty: boolean }[];
  stale: boolean;
  building: boolean;
  simulating: boolean;
  /** build nonce: re-probe artifact existence when it changes. */
  buildNonce: number;
  onOpenEntry: (path: string) => void;
  onRefresh: () => void;
  onCreateEntry: (path: string, kind: 'file' | 'dir') => void;
  onRenameEntry: (oldPath: string, newPath: string) => void;
  onDeleteEntry: (path: string) => void;
  onAddToProject: (path: string) => void;
  onRemoveFromProject: (path: string) => void;
  onAddFiles: (files: FileList) => void;
  onMoveFile: (name: string, delta: -1 | 1) => void;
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

interface TreeNode {
  path: string;
  name: string;
  kind: 'dir' | 'file';
  size: number;
  children: TreeNode[];
}

function buildTree(entries: ProjectTreeEntry[]): TreeNode[] {
  const roots: TreeNode[] = [];
  const byPath = new Map<string, TreeNode>();
  for (const e of entries) {
    const node: TreeNode = {
      path: e.path,
      name: e.path.split('/').pop() ?? e.path,
      kind: e.kind,
      size: e.size,
      children: [],
    };
    byPath.set(e.path, node);
    const parentPath = e.path.includes('/')
      ? e.path.slice(0, e.path.lastIndexOf('/'))
      : '';
    const parent = parentPath ? byPath.get(parentPath) : undefined;
    if (parent) parent.children.push(node);
    else roots.push(node);
  }
  return roots;
}

function fmtSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

export function ProjectFilesPanel(props: ProjectPanelProps) {
  const { t } = useT();
  const [selected, setSelected] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(['src', 'build', 'include']));
  const [creating, setCreating] = useState<
    { dir: string; kind: 'file' | 'dir'; value: string } | null>(null);
  const [renaming, setRenaming] = useState<{ path: string; value: string } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const addInputRef = useRef<HTMLInputElement>(null);

  // A different project starts with the default expansion.
  useEffect(() => {
    setExpanded(new Set(['src', 'build', 'include']));
    setSelected(null);
    setCreating(null);
    setRenaming(null);
    setConfirmDelete(null);
  }, [props.name]);

  const roots = useMemo(() => buildTree(props.tree), [props.tree]);
  const nodeByPath = useMemo(() => {
    const map = new Map<string, TreeNode>();
    const walk = (nodes: TreeNode[]) => {
      for (const n of nodes) { map.set(n.path, n); walk(n.children); }
    };
    walk(roots);
    return map;
  }, [roots]);

  const memberPaths = useMemo(() => {
    const set = new Set<string>();
    for (const f of props.files) set.add(`src/${f.name}`);
    for (const p of props.includePaths) set.add(p);
    return set;
  }, [props.files, props.includePaths]);

  const dirtyPaths = useMemo(() => {
    const set = new Set<string>();
    for (const f of props.files) if (f.dirty) set.add(`src/${f.name}`);
    for (const f of props.explorerFiles) if (f.dirty) set.add(f.path);
    return set;
  }, [props.files, props.explorerFiles]);

  const selectedNode = selected ? nodeByPath.get(selected) : undefined;
  const selectedIsMember = !!selected && memberPaths.has(selected);
  const canAddToProject = !!selectedNode && selectedNode.kind === 'file' &&
    !selectedIsMember &&
    ((selected!.startsWith('src/') && !selected!.slice(4).includes('/')) ||
     (selected!.split('/').length === 3 && selected!.startsWith('include/')));
  const guarded = selected === 'what-project.json';

  const targetDir = (): string => {
    if (!selected) return '';
    const node = nodeByPath.get(selected);
    if (node?.kind === 'dir') return selected;
    return selected.includes('/')
      ? selected.slice(0, selected.lastIndexOf('/'))
      : '';
  };

  const startCreate = (kind: 'file' | 'dir') => {
    setCreating({ dir: targetDir(), kind, value: '' });
    setRenaming(null);
  };

  const commitCreate = () => {
    if (!creating) return;
    const value = creating.value.trim();
    if (value && !value.includes('/')) {
      props.onCreateEntry(
        creating.dir ? `${creating.dir}/${value}` : value, creating.kind);
      if (creating.dir) {
        setExpanded((prev) => new Set(prev).add(creating.dir));
      }
    }
    setCreating(null);
  };

  const commitRename = () => {
    if (!renaming) return;
    const value = renaming.value.trim();
    const dir = renaming.path.includes('/')
      ? renaming.path.slice(0, renaming.path.lastIndexOf('/'))
      : '';
    if (value && !value.includes('/')) {
      props.onRenameEntry(renaming.path, dir ? `${dir}/${value}` : value);
    }
    setRenaming(null);
  };

  const toggleDir = (path: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };

  const renderNodes = (nodes: TreeNode[], depth: number): React.ReactNode[] => {
    const out: React.ReactNode[] = [];
    for (const node of nodes) {
      const isDir = node.kind === 'dir';
      const isOpen = expanded.has(node.path);
      const artifact = node.path === 'build/design.kdb' ? 'design.kdb'
        : node.path === 'build/dump.fst' ? 'dump.fst' : null;
      if (renaming && renaming.path === node.path) {
        out.push(
          <div
            key={node.path}
            className="project-file-row project-file-row-editing"
            data-file={node.name}
            data-path={node.path}
            style={{ ...rowStyle, background: '#fff8e1', paddingLeft: 12 + depth * 14 }}
          >
            <input
              autoFocus
              value={renaming.value}
              onChange={(e) => setRenaming({ ...renaming, value: e.target.value })}
              onKeyDown={(e) => {
                if (e.key === 'Enter') commitRename();
                if (e.key === 'Escape') setRenaming(null);
              }}
              style={{ flex: 1, padding: '2px 6px', fontSize: '12px', border: '1px solid #ccc', borderRadius: '4px' }}
            />
            <button style={btn} onClick={commitRename}>{t('project.save')}</button>
            <button style={btn} onClick={() => setRenaming(null)}>{t('project.cancel')}</button>
          </div>);
        continue;
      }
      out.push(
        <div
          key={node.path}
          className={artifact
            ? 'project-file-row project-artifact-row'
            : 'project-file-row'}
          data-file={node.name}
          data-path={node.path}
          {...(artifact ? { 'data-artifact': artifact } : {})}
          onClick={() => {
            setSelected(node.path);
            if (isDir) toggleDir(node.path);
          }}
          onDoubleClick={() => {
            if (!isDir) props.onOpenEntry(node.path);
          }}
          style={{
            ...rowStyle,
            paddingLeft: 12 + depth * 14,
            background: selected === node.path ? '#e3f2fd' : 'transparent',
            fontWeight: isDir ? 600 : 400,
          }}
          title={node.path}
        >
          <span style={{ width: '12px', flexShrink: 0, color: '#888' }}>
            {isDir ? (isOpen ? '▾' : '▸') : ''}
          </span>
          <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {node.name}
          </span>
          {!isDir && memberPaths.has(node.path) && (
            <span
              className="project-member-badge"
              title={t('project.projectSource') as string}
              style={{ color: '#1976d2', fontSize: '9px' }}
            >◆</span>
          )}
          {dirtyPaths.has(node.path) && (
            <span title={t('project.changedSinceCompile') as string} style={{ color: '#fb8c00', fontSize: '10px' }}>●</span>
          )}
          {!isDir && node.size > 0 && (
            <span style={{ color: '#999', fontSize: '10px' }}>{fmtSize(node.size)}</span>
          )}
        </div>);
      if (isDir && isOpen) out.push(...renderNodes(node.children, depth + 1));
    }
    return out;
  };

  const inputRow = (
    value: string,
    onChange: (v: string) => void,
    onCommit: () => void,
    onCancel: () => void,
    prefix: string,
    placeholder: string,
  ) => (
    <div style={{ display: 'flex', gap: '4px', padding: '6px 8px', borderBottom: '1px solid #f0f0f0', alignItems: 'center' }}>
      {prefix && <span style={{ fontSize: '12px', color: '#888' }}>{prefix}/</span>}
      <input
        autoFocus
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') onCommit();
          if (e.key === 'Escape') onCancel();
        }}
        placeholder={placeholder}
        style={{ flex: 1, padding: '3px 6px', fontSize: '12px', border: '1px solid #ccc', borderRadius: '4px' }}
      />
      <button style={btn} onClick={onCommit}>{t('project.save')}</button>
      <button style={btn} onClick={onCancel}>{t('project.cancel')}</button>
    </div>
  );

  return (
    <div style={{ flex: 1, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}>
      {props.readOnly && (
        <div style={{ padding: '4px 8px', fontSize: '11px', color: '#888', background: '#fff8e1' }}>
          {t('project.readOnlyProject')}
        </div>
      )}

      {/* Action row: adapts to the selection. */}
      <div style={{ display: 'flex', gap: '4px', padding: '6px 8px', borderBottom: '1px solid #f0f0f0', flexWrap: 'wrap' }}>
        {!props.readOnly && (
          <>
            <button style={btn} onClick={() => startCreate('file')}>{t('project.newFile')}</button>
            <button style={btn} onClick={() => startCreate('dir')}>{t('project.newFolder')}</button>
            <button style={btn} onClick={() => addInputRef.current?.click()}>{t('project.addFiles')}</button>
            <button
              style={btn}
              disabled={!selected || guarded}
              onClick={() => selected && setRenaming({
                path: selected, value: selected.split('/').pop() ?? selected })}
            >{t('project.rename')}</button>
            <button
              style={btn}
              disabled={!selected || guarded}
              onClick={() => selected && setConfirmDelete(selected)}
            >{t('project.deleteEntry')}</button>
            {canAddToProject && (
              <button style={btn} onClick={() => selected && props.onAddToProject(selected)}>
                {t('project.addToProject')}
              </button>
            )}
            {selectedIsMember && !props.readOnly && (
              <button style={btn} onClick={() => selected && props.onRemoveFromProject(selected)}>
                {t('project.removeFromProject')}
              </button>
            )}
            {selectedIsMember && selected!.startsWith('src/') && (
              <>
                <button style={btn} onClick={() => props.onMoveFile(selected!.slice(4), -1)}>↑</button>
                <button style={btn} onClick={() => props.onMoveFile(selected!.slice(4), 1)}>↓</button>
              </>
            )}
          </>
        )}
        <button style={btn} onClick={() => props.onRefresh()}>{t('project.refresh')}</button>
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

      {creating && inputRow(
        creating.value,
        (v) => setCreating({ ...creating, value: v }),
        commitCreate,
        () => setCreating(null),
        creating.dir,
        creating.kind === 'dir' ? 'folder' : 'name.v',
      )}

      {confirmDelete && (
        <div style={{ padding: '6px 8px', fontSize: '12px', background: '#ffebee', borderBottom: '1px solid #f0f0f0' }}>
          {(t('project.deleteEntryConfirm') as string).replace('{name}', confirmDelete)}
          <div style={{ marginTop: '4px', display: 'flex', gap: '4px' }}>
            <button
              style={{ ...btn, color: '#c62828' }}
              onClick={() => {
                props.onDeleteEntry(confirmDelete);
                setSelected(null);
                setConfirmDelete(null);
              }}
            >
              {t('project.deleteEntry')}
            </button>
            <button style={btn} onClick={() => setConfirmDelete(null)}>{t('project.cancel')}</button>
          </div>
        </div>
      )}

      {/* The folder tree */}
      <div style={{ flex: 1, overflow: 'auto' }} className="project-file-list">
        {props.tree.length === 0 && (
          <div style={{ padding: '16px', color: '#999', fontSize: '12px', textAlign: 'center' }}>
            {t('project.emptyProject')}
          </div>
        )}
        {renderNodes(roots, 0)}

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
