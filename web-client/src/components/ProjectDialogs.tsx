import { useState, useEffect, type FormEvent } from 'react';
import { useT } from '../i18n';
import { isValidProjectName, listProjects, type ProjectSummary } from '../modules/sim/projectStore';

// ============================================
// Local project dialogs (phase2-spec §3.2/§3.4/§3.6/§3.9)
// ============================================

export function NewProjectDialog({
  onConfirm,
  onCancel,
}: {
  onConfirm: (name: string) => void;
  onCancel: () => void;
}) {
  const { t } = useT();
  const [name, setName] = useState('');
  const [error, setError] = useState<string | null>(null);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const trimmed = name.trim();
    if (!isValidProjectName(trimmed)) {
      setError(t('project.invalidName'));
      return;
    }
    onConfirm(trimmed);
  };
  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog" onClick={(e) => e.stopPropagation()}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.newProjectTitle')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <form onSubmit={submit}>
          <div className="dialog-body">
            <div style={{ marginBottom: '6px', color: '#666', fontSize: '12px' }}>
              {t('project.projectName')}
            </div>
            <input
              type="text"
              value={name}
              autoFocus
              onChange={(e) => { setName(e.target.value); if (error) setError(null); }}
              style={{ width: '100%', padding: '6px 8px', boxSizing: 'border-box' }}
            />
            {error && <div style={{ color: '#c62828', fontSize: '12px', marginTop: '6px' }}>{error}</div>}
          </div>
          <div className="dialog-footer">
            <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
            <button type="submit" className="primary">{t('project.create')}</button>
          </div>
        </form>
      </div>
    </div>
  );
}

export function OpenProjectDialog({
  onOpen,
  onDelete,
  onCancel,
}: {
  onOpen: (name: string) => void;
  onDelete: (name: string) => Promise<void>;
  onCancel: () => void;
}) {
  const { t } = useT();
  const [projects, setProjects] = useState<ProjectSummary[]>([]);
  const [selected, setSelected] = useState('');
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);

  const refresh = async () => {
    const list = await listProjects();
    setProjects(list);
    setSelected((prev) => (list.some((p) => p.name === prev) ? prev : list[0]?.name ?? ''));
  };
  useEffect(() => { void refresh(); }, []);

  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ minWidth: '380px' }}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.openProjectTitle')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <div className="dialog-body">
          {projects.length === 0 && (
            <div style={{ color: '#666', fontSize: '12px' }}>{t('project.emptyProject')}</div>
          )}
          <div style={{ maxHeight: '260px', overflowY: 'auto' }}>
            {projects.map((p) => (
              <div
                key={p.name}
                className="open-project-row"
                data-project={p.name}
                onClick={() => setSelected(p.name)}
                onDoubleClick={() => p.manifestOk && onOpen(p.name)}
                style={{
                  padding: '6px 8px',
                  cursor: 'pointer',
                  background: selected === p.name ? '#e3f2fd' : 'transparent',
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                }}
              >
                <span>
                  {p.name}
                  {p.readOnly && (
                    <span style={{ color: '#888', fontSize: '11px', marginLeft: '6px' }}>
                      ({t('project.readOnlyProject')})
                    </span>
                  )}
                </span>
                {confirmDelete === p.name ? (
                  <span>
                    <button
                      onClick={async (e) => {
                        e.stopPropagation();
                        await onDelete(p.name);
                        setConfirmDelete(null);
                        await refresh();
                      }}
                      style={{ color: '#c62828', marginRight: '4px' }}
                    >
                      {t('project.delete')}?
                    </button>
                    <button onClick={(e) => { e.stopPropagation(); setConfirmDelete(null); }}>
                      {t('project.cancel')}
                    </button>
                  </span>
                ) : (
                  <button
                    onClick={(e) => { e.stopPropagation(); setConfirmDelete(p.name); }}
                    title={t('project.delete')}
                  >
                    🗑
                  </button>
                )}
              </div>
            ))}
          </div>
        </div>
        <div className="dialog-footer">
          <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
          <button
            type="button"
            className="primary"
            disabled={!selected}
            onClick={() => selected && onOpen(selected)}
          >
            {t('project.openProjectTitle')}
          </button>
        </div>
      </div>
    </div>
  );
}

export function ProjectSettingsDialog({
  top,
  generation,
  backend,
  verilator,
  hasMakefile,
  defines,
  includeDirs,
  moduleNames,
  onSave,
  onCancel,
}: {
  top: string;
  generation: string;
  backend: string;
  verilator: { trace: boolean; traceDepth: number; timeoutCycles: number; resetCycles: number; template: string; firmware: string; ramBase: number; ramSize: number };
  hasMakefile: boolean;
  defines: string[];
  includeDirs: string[];
  moduleNames: string[];
  onSave: (patch: { top: string; generation: string; backend: string; verilator: { trace: boolean; traceDepth: number; timeoutCycles: number; resetCycles: number; template: string; firmware: string; ramBase: number; ramSize: number }; defines: string[]; includeDirs: string[] }) => void;
  onCancel: () => void;
}) {
  const { t } = useT();
  const [topV, setTopV] = useState(top);
  const [genV, setGenV] = useState(generation || '2005');
  const [backendV, setBackendV] = useState(backend || 'icarus');
  const [templateV, setTemplateV] = useState(verilator?.template ?? '');
  const [firmwareV, setFirmwareV] = useState(verilator?.firmware ?? '');
  const [traceV, setTraceV] = useState(verilator?.trace !== false);
  const [definesV, setDefinesV] = useState(defines.join('\n'));
  const [incV, setIncV] = useState(includeDirs.join('\n'));
  const lines = (s: string) => s.split('\n').map((x) => x.trim()).filter((x) => x.length > 0);
  const labelStyle: React.CSSProperties = { display: 'block', color: '#666', fontSize: '12px', margin: '10px 0 4px' };
  const inputStyle: React.CSSProperties = { width: '100%', padding: '6px 8px', boxSizing: 'border-box' };
  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ minWidth: '400px' }}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.settings')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <div className="dialog-body">
          <label style={labelStyle}>{t('project.topModule')}</label>
          <input type="text" list="project-top-modules" value={topV} onChange={(e) => setTopV(e.target.value)} style={inputStyle} />
          <datalist id="project-top-modules">
            {moduleNames.map((m) => <option key={m} value={m} />)}
          </datalist>
          <label style={labelStyle}>{t('project.generation')}</label>
          <select value={genV} onChange={(e) => setGenV(e.target.value)} style={inputStyle}>
            <option value="2001">Verilog-2001</option>
            <option value="2005">Verilog-2005</option>
            <option value="2012">SystemVerilog-2012</option>
          </select>
          <label style={labelStyle}>{t('project.backend')}</label>
          <select value={backendV} onChange={(e) => setBackendV(e.target.value)} style={inputStyle} disabled={hasMakefile}>
            <option value="icarus">Icarus Verilog</option>
            <option value="verilator">Verilator (WASM)</option>
            <option value="ratchet">Ratchet (Rust, Makefile)</option>
          </select>
          <div style={{ color: '#888', fontSize: '11px' }}>{hasMakefile ? t('project.backendMakefileHint') : backendV === 'ratchet' ? t('project.ratchetHint') : t('project.backendHint')}</div>
          {backendV === 'verilator' && !hasMakefile && (
            <>
              <label style={labelStyle}>{t('project.verilatorTemplate')}</label>
              <select value={templateV} onChange={(e) => setTemplateV(e.target.value)} style={inputStyle}>
                <option value="">{t('project.verilatorTemplateNone')}</option>
                <option value="picorv32">PicoRV32 SoC (RAM/UART/done)</option>
                <option value="cva6">CVA6 SoC (AXI RAM/UART/done)</option>
              </select>
              <label style={labelStyle}>{t('project.verilatorFirmware')}</label>
              <input type="text" value={firmwareV} onChange={(e) => setFirmwareV(e.target.value)} style={inputStyle} placeholder="build/hello.elf" />
              <div style={{ color: '#888', fontSize: '11px' }}>{t('project.verilatorFirmwareHint')}</div>
              <label style={{ ...labelStyle, display: 'flex', alignItems: 'center', gap: '6px' }}>
                <input type="checkbox" checked={traceV} onChange={(e) => setTraceV(e.target.checked)} />
                {t('project.verilatorTrace')}
              </label>
            </>
          )}
          <label style={labelStyle}>{t('project.defines')}</label>
          <textarea value={definesV} onChange={(e) => setDefinesV(e.target.value)} rows={4} style={inputStyle} />
          <div style={{ color: '#888', fontSize: '11px' }}>{t('project.definesHint')}</div>
          <label style={labelStyle}>{t('project.includeDirs')}</label>
          <textarea value={incV} onChange={(e) => setIncV(e.target.value)} rows={2} style={inputStyle} />
        </div>
        <div className="dialog-footer">
          <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
          <button
            type="button"
            className="primary"
            onClick={() => onSave({ top: topV.trim(), generation: genV, backend: backendV, verilator: { ...verilator, template: templateV, firmware: firmwareV.trim(), trace: traceV }, defines: lines(definesV), includeDirs: lines(incV) })}
          >
            {t('project.save')}
          </button>
        </div>
      </div>
    </div>
  );
}

export function DumpBlockDialog({
  top,
  onAppend,
  onAnyway,
  onCancel,
}: {
  top: string;
  onAppend: () => void;
  onAnyway: () => void;
  onCancel: () => void;
}) {
  const { t } = useT();
  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ maxWidth: '480px' }}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.dumpTitle')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <div className="dialog-body">
          <div style={{ color: '#444', fontSize: '13px' }}>{t('project.dumpBody')}</div>
          <pre style={{ background: '#f5f5f5', padding: '8px', fontSize: '12px', overflowX: 'auto' }}>
{`// Added by WHAT local simulation
initial begin
  $dumpfile("dump.fst");
  $dumpvars(0, ${top || 'top'});
end`}
          </pre>
        </div>
        <div className="dialog-footer">
          <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
          <button type="button" onClick={onAnyway}>{t('project.simulateAnyway')}</button>
          <button type="button" className="primary" onClick={onAppend}>{t('project.appendAndSimulate')}</button>
        </div>
      </div>
    </div>
  );
}

export function RestoreConflictDialog({
  onExitAndRestore,
  onCancel,
}: {
  onExitAndRestore: () => void;
  onCancel: () => void;
}) {
  const { t } = useT();
  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog" onClick={(e) => e.stopPropagation()} style={{ maxWidth: '440px' }}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.modeChip')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <div className="dialog-body">
          <div style={{ color: '#444', fontSize: '13px' }}>
            This session refers to an external KDB or waveform, which cannot be restored while a
            project is open. Exit project mode and restore it, or cancel.
          </div>
        </div>
        <div className="dialog-footer">
          <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
          <button type="button" className="primary" onClick={onExitAndRestore}>
            Exit project mode and restore
          </button>
        </div>
      </div>
    </div>
  );
}

export function UnsavedChangesDialog({
  files,
  onSaveAll,
  onDiscard,
  onCancel,
}: {
  files: string[];
  onSaveAll: () => void;
  onDiscard: () => void;
  onCancel: () => void;
}) {
  const { t } = useT();
  return (
    <div className="dialog-overlay" onClick={onCancel}>
      <div className="dialog unsaved-changes-dialog" onClick={(e) => e.stopPropagation()} style={{ maxWidth: '440px' }}>
        <div className="dialog-header">
          <span className="dialog-title">{t('project.unsavedTitle')}</span>
          <button className="dialog-close" onClick={onCancel}>×</button>
        </div>
        <div className="dialog-body">
          <div style={{ color: '#444', fontSize: '13px' }}>{t('project.unsavedBody')}</div>
          <div style={{ marginTop: '6px', fontSize: '12px', color: '#666', maxHeight: '160px', overflowY: 'auto' }}>
            {files.map((f) => (
              <div key={f} className="unsaved-file-name">{f}</div>
            ))}
          </div>
        </div>
        <div className="dialog-footer">
          <button type="button" onClick={onCancel}>{t('project.cancel')}</button>
          <button type="button" className="unsaved-discard-btn" onClick={onDiscard}>{t('project.discardChanges')}</button>
          <button type="button" className="primary unsaved-save-btn" onClick={onSaveAll}>{t('project.saveAll')}</button>
        </div>
      </div>
    </div>
  );
}
