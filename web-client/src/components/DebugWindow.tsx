import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useT } from '../i18n';
import type {
  DebugArtifactSource,
  DebugState,
} from '../modules/debug/debugSession';
import {
  MAX_ENABLED_BREAKPOINTS,
  type DebugBreakpoint,
} from '../modules/debug/breakpoints';
import {
  watchpointRefusal,
  type DebugWatchpoint,
} from '../modules/debug/watchpoint';
import type { DebugFrame } from '../modules/debug/protocol';
import {
  DEBUG_BOTTOM_TABS,
  DEFAULT_PROPORTIONS,
  type DebugBottomTab,
  type DebugLayoutProportions,
} from '../modules/debug/layout';

// Debug tab layout (reorganized 2026-12-11): header row 1
// design/ELF picker + ELF mode + waveform-snapshot checkbox and
// snapshot label right after the ELF info (explanation as hint
// tooltip; toggle applies live via the options SAB); header
// row 2 all verb buttons on one row; top row C source |
// disassembly side by side (~60/40, stacked below 700px tab
// width; disassembly follows PC by default, go-to detaches
// until the pc button), source panel header carries the
// paused/state info replacing the editor file-name/save row;
// bottom row tabs (~35% height) Registers / Call Stack /
// Breakpoints / Memory / Watchpoint. Software UART output is
// routed to the shared message Console, not a Debug pane.

export interface DebugPickerOption {
  /** Selection identity, e.g. project:build/sim.vvp, upload:name. */
  key: string;
  label: string;
  source: DebugArtifactSource;
}

export interface DebugWindowProps {
  state: DebugState;
  sourceView: ReactNode;
  breakpoints: DebugBreakpoint[];
  designOptions: DebugPickerOption[];
  elfOptions: DebugPickerOption[];
  designKey: string;
  elfKey: string;
  onPickDesign: (key: string) => void;
  onPickElf: (key: string) => void;
  onUploadDesign: (file: File) => void;
  onUploadElf: (file: File) => void;
  /** Returns false when enabling is refused at the slot limit. */
  onSetBreakpointEnabled: (id: string, enabled: boolean) => boolean;
  onRemoveBreakpoint: (id: string) => void;
  /** The one write watchpoint (Phase 5 final item): settable
   *  before Debug (persisted per project, armed at entry) and
   *  live while paused; a change while running queues until
   *  the next pause (state.watchpointPending). */
  watchpoint: DebugWatchpoint | null;
  onWatchpointChange: (wp: DebugWatchpoint | null) => void;
  /** Waveform snapshot on halt (auto-flush), persisted per
   *  project. Toggling applies live at the next qualifying
   *  pause (options SAB). The last snapshot outcome arrives
   *  via state.fstSnapshot. */
  fstSnapshotOnHalt: boolean;
  onFstSnapshotChange: (enabled: boolean) => void;
  /** Frame click: navigate the source view to that frame's line
   *  (source mode). Selection changes navigation only — the
   *  execution highlight and registers stay with the current
   *  frame; there are no per-frame registers. */
  onSelectFrame: (frame: DebugFrame) => void;
  selectedFrameIndex: number | null;
  /** Memory view: go-to-address read (256 B window, SBA while
   *  paused, re-read at every later pause) and byte/word edit
   *  with readback verification. */
  onReadMemory: (address: number) => void;
  onWriteMemory: (address: number, size: 1 | 4, value: number) => void;
  /** Register poke while paused: click a value in the registers
   *  pane, Enter commits (hex), Esc cancels; x0 is not editable.
   *  Result + readback arrive via state.registerWrite. */
  onWriteRegister: (reg: number, valueHex: string) => void;
  /** Disassembly go-to-address; null returns to following PC. */
  onReadDisassembly: (address: number | null) => void;
  onRun: () => void;
  onHalt: () => void;
  onResume: () => void;
  onStep: () => void;
  onStepOver: () => void;
  onStop: () => void;
  onRestart: () => void;
  /** Bottom-row tab selection, persisted per project. */
  bottomTab: DebugBottomTab;
  onBottomTabChange: (tab: DebugBottomTab) => void;
  /** Adjustable divider proportions, persisted per project.
   *  commit=false during drag moves, true on release/reset. */
  proportions: DebugLayoutProportions;
  onProportionsChange: (p: DebugLayoutProportions, commit: boolean) => void;
}

const hex = (v: number) => `0x${v.toString(16).padStart(8, '0')}`;

/** Strict hex parse for memory inputs: optional 0x prefix, hex
 *  digits only. Phase 4 RV64 addresses (RAM at 0x8000_0000) need
 *  more than 32 bits; values must stay exact JS integers (< 2^53).
 *  Anything else is rejected, never silently coerced. */
function parseHex(text: string): number | null {
  const m = /^(?:0x)?([0-9a-fA-F]{1,16})$/.exec(text.trim());
  if (!m) return null;
  const v = parseInt(m[1], 16);
  return Number.isSafeInteger(v) ? v : null;
}

export function DebugWindow(props: DebugWindowProps) {
  const { t } = useT();
  const s = props.state;
  const snap = s.snapshot;
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [tabWidth, setTabWidth] = useState(0);
  const [bpBadge, setBpBadge] = useState(false);
  const [wpBadge, setWpBadge] = useState(false);
  const designUploadRef = useRef<HTMLInputElement | null>(null);
  const elfUploadRef = useRef<HTMLInputElement | null>(null);
  const [bpNotice, setBpNotice] = useState('');
  const [wpAddr, setWpAddr] = useState('');
  const [wpError, setWpError] = useState('');
  const [memAddr, setMemAddr] = useState('0x00000000');
  const [memInputError, setMemInputError] = useState('');
  const [editAddr, setEditAddr] = useState('');
  const [editValue, setEditValue] = useState('');
  const [editSize, setEditSize] = useState<1 | 4>(1);
  const [editingReg, setEditingReg] = useState<number | null>(null);
  const [editRegValue, setEditRegValue] = useState('');
  const [regInputError, setRegInputError] = useState('');
  const [disasmAddr, setDisasmAddr] = useState('');
  const [disasmInputError, setDisasmInputError] = useState('');
  const disasmCurrentRef = useRef<HTMLDivElement | null>(null);

  // A register edit belongs to one pause: moving on cancels it
  // rather than committing against a later pause's registers.
  useEffect(() => {
    setEditingReg(null);
    setRegInputError('');
  }, [s.pauseSeq, s.status]);

  // Local input state belongs to one project/session: a go-to
  // address or memory window typed against picorv32 must not
  // linger into a CVA6 session (stale 0x112f8 disasm box in the
  // 2026-12-16 photo). Clear on project switch and on each new
  // session start (starting with no pause yet).
  const sessionKey = `${s.projectName ?? ''}|${s.status === 'starting' && s.pauseSeq === 0 ? 'start' : ''}`;
  const lastSessionKeyRef = useRef(sessionKey);
  useEffect(() => {
    if (lastSessionKeyRef.current === sessionKey) return;
    lastSessionKeyRef.current = sessionKey;
    setDisasmAddr('');
    setDisasmInputError('');
    setMemAddr(s.verilatorDebug ? '0x80000000' : '0x00000000');
    setMemInputError('');
    setEditAddr('');
    setEditValue('');
    setWpAddr('');
    setWpError('');
    setBpNotice('');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionKey]);

  // Keep the current instruction visible as the marker follows
  // step / step-over / breakpoint hits.
  useEffect(() => {
    disasmCurrentRef.current?.scrollIntoView({ block: 'nearest' });
  }, [s.disassembly]);

  // Narrow tab: source/disassembly stack vertically.
  useEffect(() => {
    const el = rootRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => setTabWidth(el.clientWidth));
    ro.observe(el);
    setTabWidth(el.clientWidth);
    return () => ro.disconnect();
  }, []);

  // Hit badges: a breakpoint/watchpoint hit while its bottom
  // tab is not selected badges that tab; the badge persists
  // until the tab is opened (selecting clears it below).
  useEffect(() => {
    if (s.hitBreakpointIds.length > 0 && props.bottomTab !== 'breakpoints') {
      setBpBadge(true);
    }
    if (snap?.cause === 8 && snap.watchpointHit && props.bottomTab !== 'watchpoint') {
      setWpBadge(true);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [s.pauseSeq]);

  const selectBottomTab = (tab: DebugBottomTab) => {
    if (tab === 'breakpoints') setBpBadge(false);
    if (tab === 'watchpoint') setWpBadge(false);
    props.onBottomTabChange(tab);
  };
  const narrow = tabWidth > 0 && tabWidth < 700;
  const topRowRef = useRef<HTMLDivElement | null>(null);
  const mainRef = useRef<HTMLDivElement | null>(null);
  const proportionsRef = useRef(props.proportions);
  proportionsRef.current = props.proportions;

  // Adjustable dividers (pointer events: mouse + touch).
  // Min sizes keep panes usable: source 240px, disassembly
  // 200px, top row 160px, bottom row 120px. Double-click
  // resets that divider to its default proportion.
  const startDividerDrag = (kind: 'source' | 'top') =>
    (e: React.PointerEvent<HTMLDivElement>) => {
      e.preventDefault();
      const el = e.currentTarget;
      el.setPointerCapture(e.pointerId);
      let last = proportionsRef.current;
      const move = (ev: PointerEvent) => {
        if (kind === 'source') {
          const rect = topRowRef.current?.getBoundingClientRect();
          if (!rect || rect.width === 0) return;
          const ratio = Math.min(
            1 - 200 / rect.width,
            Math.max(240 / rect.width, (ev.clientX - rect.left) / rect.width),
          );
          last = { ...proportionsRef.current, sourceRatio: ratio };
        } else {
          const rect = mainRef.current?.getBoundingClientRect();
          if (!rect || rect.height === 0) return;
          const ratio = Math.min(
            1 - 120 / rect.height,
            Math.max(160 / rect.height, (ev.clientY - rect.top) / rect.height),
          );
          last = { ...proportionsRef.current, topRatio: ratio };
        }
        props.onProportionsChange(last, false);
      };
      const up = () => {
        el.removeEventListener('pointermove', move);
        el.removeEventListener('pointerup', up);
        el.removeEventListener('pointercancel', up);
        props.onProportionsChange(last, true);
      };
      el.addEventListener('pointermove', move);
      el.addEventListener('pointerup', up);
      el.addEventListener('pointercancel', up);
    };
  const resetDivider = (kind: 'source' | 'top') => () => {
    props.onProportionsChange(
      kind === 'source'
        ? { ...proportionsRef.current, sourceRatio: DEFAULT_PROPORTIONS.sourceRatio }
        : { ...proportionsRef.current, topRatio: DEFAULT_PROPORTIONS.topRatio },
      true,
    );
  };
  const divider = (kind: 'source' | 'top') => (
    <div
      data-testid={`debug-divider-${kind}`}
      role="separator"
      aria-orientation={kind === 'source' ? 'vertical' : 'horizontal'}
      title={t('debug.dividerHint') as string}
      onPointerDown={startDividerDrag(kind)}
      onDoubleClick={resetDivider(kind)}
      style={{
        flexShrink: 0,
        width: kind === 'source' ? '8px' : undefined,
        height: kind === 'top' ? '8px' : undefined,
        cursor: kind === 'source' ? 'col-resize' : 'row-resize',
        touchAction: 'none',
        background: '#e8e8e8',
        borderLeft: kind === 'source' ? '1px solid #c0c0c0' : undefined,
        borderRight: kind === 'source' ? '1px solid #c0c0c0' : undefined,
        borderTop: kind === 'top' ? '1px solid #c0c0c0' : undefined,
        borderBottom: kind === 'top' ? '1px solid #c0c0c0' : undefined,
        display: 'flex', alignItems: 'center', justifyContent: 'center',
        zIndex: 5,
      }}
    >
      <div
        style={{
          width: kind === 'source' ? '3px' : '30px',
          height: kind === 'source' ? '30px' : '3px',
          backgroundColor: '#909090', borderRadius: 1.5,
        }}
      />
    </div>
  );

  const statusLabel = t(`debug.state.${s.status}`) as string;
  const causeLabel = snap ? (t(`debug.cause.${snap.cause}`) as string) : '';
  const location = snap?.location;
  // Honest location by detected ELF mode: source line only with
  // DWARF, function name only with symbols, address only otherwise.
  // Never dress an address up as a source line.
  const locationText = location && location.file && location.line !== null
    ? `${location.function ? `${location.function} — ` : ''}${location.file}:${location.line}`
    : location?.function
      ? `${location.function}${snap ? ` @ ${hex(snap.pc)}` : ''}`
      : snap
        ? `${hex(snap.pc)} (${t('debug.noLocation')})`
        : (t('debug.noLocation') as string);
  const live = ['starting', 'running', 'paused', 'stopping'].includes(s.status);
  // Snapshot is last-pause data while execution moves on; label it
  // stale like memory/disassembly instead of presenting its
  // location/cause as current.
  const snapshotStale = !!snap && ['starting', 'running', 'stopping'].includes(s.status);
  const stalePrefix = snapshotStale
    ? `${(t('debug.snapshotStale') as string).replace('{seq}', String(s.pauseSeq))} · `
    : '';
  const paused = s.status === 'paused';
  const running = s.status === 'running' || s.status === 'starting';

  const btn = (label: string, testId: string, onClick: () => void, disabled: boolean) => (
    <button
      data-testid={testId}
      onClick={onClick}
      disabled={disabled}
      style={{ padding: '1px 8px', fontSize: '12px', cursor: disabled ? 'default' : 'pointer' }}
    >
      {label}
    </button>
  );

  // Waveform auto-dump checkbox + snapshot label: first header
  // row, immediately after the ELF info. Explanation hint-only;
  // toggle applies live (options SAB).
  const fstCheckbox = (
    <label
      data-testid="debug-fst-snapshot-label"
      title={t('debug.fstSnapshotNote') as string}
      style={{
        display: 'flex', alignItems: 'center', gap: '4px',
        cursor: 'pointer', whiteSpace: 'nowrap', flexShrink: 0,
      }}
    >
      <input
        type="checkbox"
        data-testid="debug-fst-snapshot"
        aria-label={t('debug.fstSnapshotNote') as string}
        checked={props.fstSnapshotOnHalt}
        onChange={(e) => props.onFstSnapshotChange(e.target.checked)}
      />
      <span>{t('debug.fstSnapshot')}</span>
      <span
        data-testid="debug-fst-snapshot-hint"
        title={t('debug.fstSnapshotNote') as string}
        aria-label={t('debug.fstSnapshotNote') as string}
        style={{ color: '#888', border: '1px solid #ccc', borderRadius: '50%', width: '14px', height: '14px', lineHeight: '14px', textAlign: 'center', fontSize: '10px' }}
      >
        ?
      </span>
    </label>
  );
  const fstSnapshotInfo = s.fstSnapshot && (
    <span
      data-testid="debug-fst-snapshot-info"
      data-end-time-ps={s.fstSnapshot.endTimePs}
      data-halt-time-ps={s.fstSnapshot.haltTimePs}
      data-seq={s.fstSnapshot.seq}
      data-size-bytes={s.fstSnapshot.sizeBytes}
      data-note={s.fstSnapshot.note ?? ''}
      style={{
        color: s.fstSnapshot.note ? '#b71c1c' : '#555',
        whiteSpace: 'nowrap', overflow: 'hidden',
        textOverflow: 'ellipsis', minWidth: 0, flexShrink: 1,
      }}
    >
      {s.fstSnapshot.sizeBytes > 0 && (
        <>
          {(t('debug.fstSnapshotInfo') as string)
            .replace('{end}', String(s.fstSnapshot.endTimePs))
            .replace('{halt}', String(s.fstSnapshot.haltTimePs))
            .replace('{size}', String(s.fstSnapshot.sizeBytes))}
          {s.fstSnapshot.endTimePs < s.fstSnapshot.haltTimePs && (
            <> — {t('debug.fstSnapshotLag')}</>
          )}
        </>
      )}
      {s.fstSnapshot.note && (
        <span>
          {s.fstSnapshot.sizeBytes > 0
            ? ` ${s.fstSnapshot.note}`
            : (t('debug.fstSnapshotUnavailable') as string)
                .replace('{note}', s.fstSnapshot.note)}
        </span>
      )}
    </span>
  );

  // Paused/state info lives in the source panel header (replacing
  // the editor's file-name/save row there): state, location,
  // entry mode, slots-full fallback. Shown for every status so
  // running/terminal states stay named (grill 7).
  const sourceHeader = (
    <div
      data-testid="debug-source-header"
      style={{
        display: 'flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap',
        padding: '3px 8px', borderBottom: '1px solid #e0e0e0',
        fontSize: '12px', background: '#fafafa', flexShrink: 0,
      }}
    >
      <span data-testid="debug-state" style={{ fontWeight: 600 }}>{statusLabel}</span>
      <span data-testid="debug-location" data-stale={snapshotStale ? 'true' : 'false'} style={{ color: snapshotStale ? '#b71c1c' : '#555' }}>{stalePrefix}{locationText}</span>
      {s.entryMode && (
        <span style={{ color: '#888' }}>
          {s.entryMode === 'breakpoint'
            ? `${t('debug.entryBreakpoint')} ${s.entryPc !== null ? hex(s.entryPc) : ''}`
            : (t('debug.resetHalt') as string)}
        </span>
      )}
      {s.entryFallbackSlotsFull && (
        <span data-testid="debug-entry-fallback" style={{ color: '#b71c1c' }}>
          {(t('debug.entryFallbackSlotsFull') as string)
            .replace('{max}', String(MAX_ENABLED_BREAKPOINTS))}
        </span>
      )}
    </div>
  );

  return (
    <div
      ref={rootRef}
      className="debug-window"
      data-testid="debug-window"
      data-status={s.status}
      data-narrow={narrow ? 'true' : 'false'}
      style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}
    >
      <div
        data-testid="debug-picker"
        title={t('debug.pickerHint') as string}
        style={{
          display: 'flex', alignItems: 'center', gap: '4px', flexWrap: 'wrap',
          padding: '3px 8px', borderBottom: '1px solid #e0e0e0',
          fontSize: '12px', background: '#f5f5f5',
        }}
      >
        <label>
          {t('debug.design')}{' '}
          <select
            data-testid="debug-design-picker"
            value={props.designKey}
            disabled={live}
            onChange={(e) => props.onPickDesign(e.target.value)}
            style={{ fontSize: '12px', maxWidth: '150px' }}
          >
            {props.designOptions.map((o) => (
              <option key={o.key} value={o.key}>{o.label}</option>
            ))}
          </select>
        </label>
        <button
          data-testid="debug-design-upload-btn"
          disabled={live}
          onClick={() => designUploadRef.current?.click()}
          style={{ padding: '2px 8px', fontSize: '12px', cursor: live ? 'default' : 'pointer' }}
        >
          {t('debug.chooseFile')}
        </button>
        <input
          ref={designUploadRef}
          data-testid="debug-design-upload"
          type="file"
          accept=".vvp,.wasm"
          style={{ display: 'none' }}
          onChange={(e) => {
            const f = e.target.files?.[0];
            if (f) props.onUploadDesign(f);
            e.target.value = '';
          }}
        />
        <label>
          {t('debug.elf')}{' '}
          <select
            data-testid="debug-elf-picker"
            value={props.elfKey}
            disabled={live}
            onChange={(e) => props.onPickElf(e.target.value)}
            style={{ fontSize: '12px', maxWidth: '150px' }}
          >
            {props.elfOptions.map((o) => (
              <option key={o.key} value={o.key}>{o.label}</option>
            ))}
          </select>
        </label>
        <button
          data-testid="debug-elf-upload-btn"
          disabled={live}
          onClick={() => elfUploadRef.current?.click()}
          style={{ padding: '2px 8px', fontSize: '12px', cursor: live ? 'default' : 'pointer' }}
        >
          {t('debug.chooseFile')}
        </button>
        <input
          ref={elfUploadRef}
          data-testid="debug-elf-upload"
          type="file"
          accept=".elf"
          style={{ display: 'none' }}
          onChange={(e) => {
            const f = e.target.files?.[0];
            if (f) props.onUploadElf(f);
            e.target.value = '';
          }}
        />
        {s.elfMode && (
          <span data-testid="debug-elf-mode" style={{ color: '#555' }}>
            {t(`debug.elfMode.${s.elfMode}`)}
          </span>
        )}
        {fstCheckbox}
      </div>
      <div
        data-testid="debug-toolbar-buttons"
        style={{
          display: 'flex', alignItems: 'center', gap: '4px', flexWrap: 'wrap',
          padding: '3px 8px', borderBottom: '1px solid #e0e0e0',
          fontSize: '12px', background: '#f5f5f5',
        }}
      >
        {btn(t('debug.run') as string, 'debug-run', props.onRun, !paused)}
        {btn(t('debug.halt') as string, 'debug-halt', props.onHalt, !running)}
        {btn(t('debug.resume') as string, 'debug-resume', props.onResume, !paused)}
        {btn(t('debug.step') as string, 'debug-step', props.onStep, !paused)}
        {btn(t('debug.stepOver') as string, 'debug-step-over', props.onStepOver, !paused)}
        {btn(t('debug.stop') as string, 'debug-stop', props.onStop, !live)}
        {btn(t('debug.restart') as string, 'debug-restart', props.onRestart, s.status === 'idle')}
        <span style={{ flex: 1 }} />
        {fstSnapshotInfo}
      </div>
      {s.detail && (
        <div
          data-testid="debug-detail"
          style={{
            padding: '4px 10px', fontSize: '12px', color: '#b71c1c',
            background: '#fff3e0', borderBottom: '1px solid #e0e0e0',
            whiteSpace: 'pre-wrap', wordBreak: 'break-word',
          }}
        >
          {s.detail}
        </div>
      )}
      <div
        ref={mainRef}
        style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }}
      >
      <div
        ref={topRowRef}
        data-testid="debug-top-row"
        style={{
          display: 'flex', flexDirection: narrow ? 'column' : 'row', overflow: 'hidden',
          flex: `${props.proportions.topRatio} 1 0`, minHeight: 0,
        }}
      >
        <div data-testid="debug-source-pane" style={{ flex: narrow ? '1 1 0' : `${props.proportions.sourceRatio} 1 0`, minWidth: 0, minHeight: 0, overflow: 'hidden', display: 'flex', flexDirection: 'column' }}>
          {sourceHeader}
          {props.sourceView ?? (
            <div style={{ padding: '16px', color: '#888', fontSize: '12px' }}>
              {t('debug.noSource')}
              {snap ? ` (${hex(snap.pc)})` : ''}
            </div>
          )}
        </div>
        {!narrow && divider('source')}
        <div
          data-testid="debug-disasm-pane"
          style={{
            flex: narrow ? '1 1 0' : `${1 - props.proportions.sourceRatio} 1 0`, minWidth: 0, minHeight: 0,
            borderLeft: narrow ? undefined : '1px solid #e0e0e0',
            borderTop: narrow ? '1px solid #e0e0e0' : undefined,
            overflowY: 'auto', padding: '4px 8px', fontSize: '12px',
          }}
        >
          <div
            title={t('debug.disassemblyNote') as string}
            style={{ fontWeight: 600, marginBottom: '3px' }}
          >
            {t('debug.disassembly')}{' '}
            <span data-testid="debug-disasm-base" style={{ color: '#888', fontWeight: 400 }}>
              {s.disassembly ? hex(s.disassembly.base) : '—'}
            </span>
          </div>
          <div style={{ display: 'flex', gap: '4px', flexWrap: 'wrap', marginBottom: '3px' }}>
            <input
              data-testid="debug-disasm-address"
              value={disasmAddr}
              onChange={(e) => setDisasmAddr(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== 'Enter') return;
                const a = parseHex(disasmAddr);
                if (a === null) setDisasmInputError(t('debug.memoryInvalidAddress') as string);
                else { setDisasmInputError(''); props.onReadDisassembly(a); }
              }}
              placeholder={s.verilatorDebug ? '0x80000000' : '0x112f8'}
              style={{ width: '92px', fontSize: '12px', fontFamily: 'Consolas, Monaco, monospace' }}
            />
            <button
              data-testid="debug-disasm-go"
              onClick={() => {
                const a = parseHex(disasmAddr);
                if (a === null) setDisasmInputError(t('debug.memoryInvalidAddress') as string);
                else { setDisasmInputError(''); props.onReadDisassembly(a); }
              }}
              style={{ padding: '2px 8px', fontSize: '12px', cursor: 'pointer' }}
            >
              {t('debug.memoryGo')}
            </button>
            <button
              data-testid="debug-disasm-pc"
              title={t('debug.disassemblyFollowPc') as string}
              onClick={() => { setDisasmAddr(''); setDisasmInputError(''); props.onReadDisassembly(null); }}
              style={{
                padding: '2px 8px', fontSize: '12px', cursor: 'pointer',
                fontWeight: s.disassembly && !s.disassembly.followPc ? 700 : 400,
                border: s.disassembly && !s.disassembly.followPc
                  ? '1px solid #b71c1c' : undefined,
              }}
            >
              pc
            </button>
            {s.disassembly && !s.disassembly.followPc && (
              <span
                data-testid="debug-disasm-not-following"
                style={{ color: '#b71c1c', alignSelf: 'center' }}
              >
                {t('debug.disassemblyNotFollowing')}
              </span>
            )}
          </div>
          {disasmInputError && (
            <div
              data-testid="debug-disasm-input-error"
              style={{ padding: '4px 8px', marginBottom: '6px', color: '#b71c1c', background: '#fff3e0', border: '1px solid #ffe0b2' }}
            >
              {disasmInputError}
            </div>
          )}
          {!s.disassembly ? (
            <div data-testid="debug-disasm-unavailable" style={{ color: '#888' }}>
              {t('debug.disassemblyPausedOnly')}
            </div>
          ) : (
            <>
              {(s.disassembly.stale || !paused) && (
                <div data-testid="debug-disasm-stale" style={{ color: '#b71c1c', marginBottom: '4px' }}>
                  {(t('debug.disassemblyStale') as string).replace('{seq}', String(s.disassembly.pauseSeq))}
                </div>
              )}
              {s.disassembly.error && (
                <div
                  data-testid="debug-disasm-error"
                  data-sberror={s.disassembly.sberror ?? ''}
                  style={{ padding: '4px 8px', marginBottom: '6px', color: '#b71c1c', background: '#fff3e0', border: '1px solid #ffe0b2', wordBreak: 'break-word' }}
                >
                  {s.disassembly.error}
                </div>
              )}
              <div
                data-testid="debug-disasm-list"
                data-base={hex(s.disassembly.base)}
                data-pc={hex(s.disassembly.pc)}
                data-stale={s.disassembly.stale || !paused ? 'true' : 'false'}
                data-follow-pc={s.disassembly.followPc ? 'true' : 'false'}
                style={{
                  maxHeight: '320px', overflowY: 'auto',
                  fontFamily: 'Consolas, Monaco, monospace', fontSize: '11px',
                  lineHeight: 1.6, whiteSpace: 'nowrap',
                }}
              >
                {s.disassembly.rows.map((row) => {
                  const raw = row.word === null
                    ? '--------'
                    : row.word.toString(16).padStart(row.len === 2 ? 4 : 8, '0');
                  const text = row.text
                    ?? (row.error === 'unreadable'
                      ? (t('debug.disassemblyUnreadable') as string)
                      : `${row.len === 2 ? '.half' : '.word'} 0x${raw}`);
                  const errNote = row.error === 'illegal'
                    ? (t('debug.disassemblyIllegal') as string)
                    : row.error === 'needs-rv64'
                      ? (t('debug.disassemblyNeedsRv64') as string)
                      : row.error === 'only-rv32'
                        ? (t('debug.disassemblyOnlyRv32') as string)
                        : '';
                  const loc = row.location;
                  return (
                    <div key={row.address}>
                      {row.label && (
                        <div
                          data-testid="debug-disasm-label"
                          data-addr={hex(row.address)}
                          style={{ color: '#1565c0', fontWeight: 700 }}
                        >
                          {row.label}:
                        </div>
                      )}
                      <div
                        ref={row.current ? disasmCurrentRef : undefined}
                        data-testid="debug-disasm-row"
                        data-addr={hex(row.address)}
                        data-word={row.word === null ? '' : `0x${raw}`}
                        data-len={row.len}
                        data-mnemonic={row.mnemonic ?? ''}
                        data-text={row.text ?? ''}
                        data-error={row.error ?? ''}
                        data-current={row.current ? 'true' : 'false'}
                        data-substituted={row.substituted ? 'true' : 'false'}
                        data-label={row.label ?? ''}
                        data-file={loc?.file ?? ''}
                        data-line={loc?.line ?? ''}
                        style={{
                          padding: '0 4px',
                          background: row.current ? '#fff8e1' : undefined,
                          fontWeight: row.current ? 700 : 400,
                          color: row.error === 'unreadable' ? '#bbb' : undefined,
                        }}
                      >
                        <span style={{ color: '#b71c1c' }}>{row.current ? '▶ ' : '  '}</span>
                        <span style={{ color: '#888' }}>{hex(row.address)}</span>{'  '}
                        <span style={{ color: '#888' }}>{raw}</span>{'  '}
                        <span>{text}</span>
                        {errNote && <span style={{ color: '#b71c1c' }}> ({errNote})</span>}
                        {row.substituted && (
                          <span data-testid="debug-disasm-substituted" style={{ color: '#6a1b9a' }}>
                            {' '}({t('debug.disassemblySubstituted')})
                          </span>
                        )}
                        {loc?.file && loc.line !== null && (
                          <span style={{ color: '#888' }}> ; {loc.file}:{loc.line}</span>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            </>
          )}
        </div>
      </div>
      {divider('top')}
      <div
        data-testid="debug-bottom-row"
        style={{
          flex: `${1 - props.proportions.topRatio} 1 0`, minHeight: 0, display: 'flex',
          flexDirection: 'column', borderTop: '1px solid #e0e0e0', overflow: 'hidden',
        }}
      >
        <div
          data-testid="debug-bottom-tabs"
          style={{
            display: 'flex', gap: '2px', flexWrap: 'wrap', flexShrink: 0,
            padding: '3px 8px 0', borderBottom: '1px solid #e0e0e0',
            background: '#f5f5f5', fontSize: '12px',
          }}
        >
          {DEBUG_BOTTOM_TABS.map((tab) => {
            const label = tab === 'registers' ? t('debug.registers')
              : tab === 'call-stack' ? t('debug.callStack')
              : tab === 'breakpoints' ? t('debug.breakpoints')
              : tab === 'memory' ? t('debug.memory')
              : t('debug.watchpoint');
            const badge = (tab === 'breakpoints' && bpBadge)
              || (tab === 'watchpoint' && wpBadge);
            const active = props.bottomTab === tab;
            return (
              <button
                key={tab}
                data-testid={`debug-bottom-tab-${tab}`}
                data-active={active ? 'true' : 'false'}
                data-badge={badge ? 'true' : 'false'}
                onClick={() => selectBottomTab(tab)}
                style={{
                  padding: '3px 10px', fontSize: '12px', cursor: 'pointer',
                  border: '1px solid #e0e0e0', borderBottom: active ? '1px solid #fff' : undefined,
                  background: active ? '#fff' : '#eeeeee',
                  fontWeight: active ? 700 : 400,
                }}
              >
                {label}
                {badge && (
                  <span
                    data-testid={`debug-bottom-tab-${tab}-badge`}
                    style={{ color: '#b71c1c', fontWeight: 700, marginLeft: '6px' }}
                  >
                    ●
                  </span>
                )}
              </button>
            );
          })}
        </div>
        <div
          style={{
            flex: 1, minHeight: 0, overflowY: 'auto',
            padding: '5px 8px', fontSize: '12px',
          }}
        >
        {props.bottomTab === 'registers' && (
          <div data-testid="debug-bottom-pane-registers">
          <div style={{ fontWeight: 600, marginBottom: '6px' }}>{t('debug.registers')}</div>
          <div data-testid="debug-registers-location" data-stale={snapshotStale ? 'true' : 'false'} style={{ color: snapshotStale ? '#b71c1c' : '#555', marginBottom: '6px' }}>{stalePrefix}{locationText}</div>
          <div style={{ fontFamily: 'Consolas, Monaco, monospace', lineHeight: 1.7 }}>
            <div>
              pc{' '}
              <span data-testid="debug-pc">{snap ? hex(snap.pc) : '—'}</span>
              {'  '}
              {t('debug.causeLabel')}{' '}
              <span data-testid="debug-cause">{snap ? `${snap.cause} (${causeLabel})` : '—'}</span>
            </div>
            <div>
              {t('debug.countInstr')}{' '}
              <span data-testid="debug-count">{snap ? snap.countInstr : '—'}</span>
              {'  '}
              {t('debug.simTime')}{' '}
              <span data-testid="debug-time">{snap ? snap.timePs : '—'}</span>
            </div>
            <div
              style={{
                display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(160px, 1fr))',
                columnGap: '12px', marginTop: '6px',
              }}
            >
              {(snap?.regs ?? Array.from({ length: 32 }, () => 0)).map((v, i) => {
                // No snapshot yet (starting/building): placeholder
                // zeros at the session width -- RV64 sessions must
                // not show 32-bit registers (2026-12-16 photo).
                const valueText = snap?.regsHex?.[i]
                  ?? (snap ? hex(v)
                    : s.verilatorDebug ? '0x0000000000000000' : hex(v));
                const editable = paused && !!snap && i !== 0;
                return (
                <div key={i} data-testid={`debug-reg-x${i}`} data-value={valueText}>
                  x{i}{' '}
                  {editingReg === i ? (
                    <input
                      data-testid={`debug-reg-input-x${i}`}
                      value={editRegValue}
                      autoFocus
                      onFocus={(e) => e.target.select()}
                      onChange={(e) => setEditRegValue(e.target.value)}
                      onBlur={() => setEditingReg(null)}
                      onKeyDown={(e) => {
                        if (e.key === 'Escape') {
                          setEditingReg(null);
                          setRegInputError('');
                        } else if (e.key === 'Enter') {
                          const m = /^(?:0x)?([0-9a-fA-F]{1,16})$/
                            .exec(editRegValue.trim());
                          const parsed = m ? BigInt('0x' + m[1]) : null;
                          if (parsed === null ||
                              (!s.verilatorDebug && parsed > 0xffffffffn)) {
                            setRegInputError(
                              t('debug.registerInvalidValue') as string);
                            return;
                          }
                          setRegInputError('');
                          setEditingReg(null);
                          props.onWriteRegister(i, '0x' + parsed.toString(16));
                        }
                      }}
                      style={{
                        width: s.verilatorDebug ? '19ch' : '11ch',
                        fontSize: '12px', padding: '0 2px',
                        fontFamily: 'Consolas, Monaco, monospace',
                      }}
                    />
                  ) : editable ? (
                    <button
                      data-testid={`debug-reg-value-x${i}`}
                      title={t('debug.registerEditHint') as string}
                      onClick={() => {
                        setEditingReg(i);
                        setEditRegValue(valueText);
                        setRegInputError('');
                      }}
                      style={{
                        font: 'inherit', padding: '0 2px', cursor: 'pointer',
                        background: 'none', border: 'none',
                        borderBottom: '1px dotted #999', color: 'inherit',
                      }}
                    >
                      {valueText}
                    </button>
                  ) : (
                    <span
                      data-testid={`debug-reg-value-x${i}`}
                      data-disabled={i === 0 ? 'true' : undefined}
                      style={i === 0 ? { color: '#888' } : undefined}
                    >
                      {valueText}
                    </span>
                  )}
                </div>
                );
              })}
            </div>
            {(regInputError || s.registerWrite) && (
              <div
                data-testid={regInputError
                  ? 'debug-register-input-error'
                  : 'debug-register-write-result'}
                data-ok={!regInputError && s.registerWrite?.ok ? 'true' : 'false'}
                data-reg={s.registerWrite ? `x${s.registerWrite.reg}` : ''}
                data-value={s.registerWrite?.valueHex ?? ''}
                data-readback={s.registerWrite?.readbackHex ?? ''}
                style={{
                  padding: '2px 6px', marginTop: '4px',
                  color: !regInputError && s.registerWrite?.ok ? '#2e7d32' : '#b71c1c',
                  background: !regInputError && s.registerWrite?.ok ? '#e8f5e9' : '#fff3e0',
                  border: `1px solid ${!regInputError && s.registerWrite?.ok ? '#c8e6c9' : '#ffe0b2'}`,
                  wordBreak: 'break-word',
                }}
              >
                {regInputError
                  ? regInputError
                  : s.registerWrite!.ok
                    ? (t('debug.registerWriteOk') as string)
                        .replace('{reg}', `x${s.registerWrite!.reg}`)
                        .replace('{value}', s.registerWrite!.valueHex)
                        .replace('{readback}', s.registerWrite!.readbackHex ?? '—')
                    : (t('debug.registerWriteFailed') as string)
                        .replace('{error}', s.registerWrite!.error ?? '')}
              </div>
            )}
          </div>
          </div>
        )}
        {props.bottomTab === 'call-stack' && (
          <div data-testid="debug-bottom-pane-call-stack">
          <div style={{ fontWeight: 600, marginBottom: '6px' }}>
            {t('debug.callStack')}{' '}
            <span data-testid="debug-stack-count" style={{ color: '#888', fontWeight: 400 }}>
              {paused && snap?.callStack ? snap.callStack.frames.length : '—'}
            </span>
          </div>
          <div style={{ color: '#888', marginBottom: '6px' }}>
            {t('debug.callStackNote')}
          </div>
          {!paused || !snap?.callStack ? (
            <div data-testid="debug-stack-unavailable" style={{ color: '#888' }}>
              {t('debug.callStackPausedOnly')}
            </div>
          ) : (
            <>
              <div
                data-testid="debug-stack-list"
                style={{ maxHeight: '260px', overflowY: 'auto' }}
              >
                {snap.callStack.frames.map((frame) => {
                  const loc = frame.location;
                  const addr = frame.callSitePc ?? frame.pc;
                  // Honest per-mode rendering, same rule as the
                  // location line: file:line only with DWARF,
                  // function only with symbols, address otherwise.
                  const text = loc?.file && loc.line !== null
                    ? `${loc.function ? `${loc.function} — ` : ''}${loc.file}:${loc.line}`
                    : loc?.function
                      ? `${loc.function} @ ${hex(addr)}`
                      : hex(addr);
                  const selected = props.selectedFrameIndex === frame.index;
                  const navigable = !!(loc?.file && loc.line !== null);
                  return (
                    <div
                      key={frame.index}
                      data-testid="debug-stack-frame"
                      data-index={frame.index}
                      data-pc={hex(frame.pc)}
                      data-call-site={frame.callSitePc !== null ? hex(frame.callSitePc) : ''}
                      data-s0={hex(frame.s0)}
                      data-current={frame.current ? 'true' : 'false'}
                      data-selected={selected ? 'true' : 'false'}
                      data-file={loc?.file ?? ''}
                      data-line={loc?.line ?? ''}
                      data-function={loc?.function ?? ''}
                      onClick={navigable ? () => props.onSelectFrame(frame) : undefined}
                      title={navigable ? (t('debug.callStackGoToFrame') as string) : undefined}
                      style={{
                        display: 'flex', alignItems: 'baseline', gap: '6px',
                        padding: '2px 4px',
                        background: selected ? '#e3f2fd' : frame.current ? '#fff8e1' : undefined,
                        fontFamily: 'Consolas, Monaco, monospace',
                        fontWeight: frame.current ? 700 : 400,
                        cursor: navigable ? 'pointer' : 'default',
                      }}
                    >
                      <span style={{ color: '#888' }}>#{frame.index}</span>
                      <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {text}
                        {frame.current ? ` (${t('debug.callStackCurrent')})` : ''}
                      </span>
                      <span style={{ color: '#888' }}>s0={hex(frame.s0)}</span>
                    </div>
                  );
                })}
              </div>
              <div
                data-testid="debug-stack-end"
                data-end-reason={snap.callStack.endReason}
                style={{ color: '#888', marginTop: '4px' }}
              >
                {(t(`debug.stackEnd.${snap.callStack.endReason}`) as string)
                  .replace('{value}', snap.callStack.endValue !== null
                    ? (snap.callStack.endReason === 'depth-cap'
                        ? String(snap.callStack.endValue)
                        : hex(snap.callStack.endValue))
                    : '')}
              </div>
            </>
          )}
          </div>
        )}
        {props.bottomTab === 'breakpoints' && (
          <div data-testid="debug-bottom-pane-breakpoints">
          <div style={{ fontWeight: 600, marginBottom: '6px' }}>
            {t('debug.breakpoints')}{' '}
            <span data-testid="debug-breakpoint-count" style={{ color: '#888', fontWeight: 400 }}>
              {props.breakpoints.filter((b) => b.enabled).length}/{MAX_ENABLED_BREAKPOINTS}
            </span>
          </div>
          {bpNotice && (
            <div
              data-testid="debug-breakpoint-notice"
              style={{
                padding: '4px 8px', marginBottom: '6px', color: '#b71c1c',
                background: '#fff3e0', border: '1px solid #ffe0b2',
              }}
            >
              {bpNotice}
            </div>
          )}
          <div data-testid="debug-breakpoint-list">
            {props.breakpoints.length === 0 && (
              <div style={{ color: '#888' }}>{t('debug.noBreakpoints')}</div>
            )}
            {props.breakpoints.map((bp) => {
              const res = s.breakpointResolutions.find((r) => r.id === bp.id);
              const status = !res ? 'pending' : res.status;
              const hit = s.hitBreakpointIds.includes(bp.id);
              return (
                <div
                  key={bp.id}
                  data-testid="debug-breakpoint-row"
                  data-bp-id={bp.id}
                  data-enabled={bp.enabled ? 'true' : 'false'}
                  data-status={status}
                  data-hit={hit ? 'true' : 'false'}
                  style={{
                    display: 'flex', alignItems: 'center', gap: '6px',
                    padding: '2px 4px',
                    background: hit ? '#fff8e1' : undefined,
                    fontFamily: 'Consolas, Monaco, monospace',
                  }}
                >
                  <input
                    type="checkbox"
                    data-testid={`debug-breakpoint-toggle-${bp.id}`}
                    checked={bp.enabled}
                    onChange={(e) => {
                      const ok = props.onSetBreakpointEnabled(bp.id, e.target.checked);
                      setBpNotice(ok
                        ? ''
                        : (t('debug.breakpointLimit') as string)
                            .replace('{max}', String(MAX_ENABLED_BREAKPOINTS)));
                    }}
                  />
                  <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                    {bp.file}:{bp.line}
                    {res?.status === 'resolved' && res.actualLine !== null && res.actualLine !== bp.line
                      ? ` → ${res.actualLine}`
                      : ''}
                    {res?.status === 'resolved' && res.address !== null
                      ? ` @ ${hex(res.address)}`
                      : ''}
                    {status === 'unresolved' ? ` (${t('debug.breakpointUnresolved')})` : ''}
                    {status === 'pending' ? ` (${t('debug.breakpointPending')})` : ''}
                  </span>
                  {hit && (
                    <span data-testid="debug-breakpoint-hit" style={{ color: '#b71c1c', fontWeight: 700 }}>
                      {t('debug.breakpointHit')}
                    </span>
                  )}
                  <button
                    data-testid={`debug-breakpoint-remove-${bp.id}`}
                    aria-label={t('debug.removeBreakpoint') as string}
                    title={t('debug.removeBreakpoint') as string}
                    onClick={() => props.onRemoveBreakpoint(bp.id)}
                    style={{ padding: '0 6px', fontSize: '12px', cursor: 'pointer' }}
                  >
                    ×
                  </button>
                </div>
              );
            })}
          </div>
          </div>
        )}
        {props.bottomTab === 'memory' && (
          <div data-testid="debug-bottom-pane-memory">
          <div style={{ fontWeight: 600, marginBottom: '6px' }}>
            {t('debug.memory')}{' '}
            <span data-testid="debug-memory-base" style={{ color: '#888', fontWeight: 400 }}>
              {s.memory ? `${hex(s.memory.base)} +${s.memory.size}` : '—'}
            </span>
          </div>
          <div style={{ color: '#888', marginBottom: '6px' }}>
            {t('debug.memoryNote')}
          </div>
          {s.verilatorDebug && (
            <div
              data-testid="debug-memory-poke-caveat"
              style={{ color: '#b71c1c', marginBottom: '6px' }}
            >
              Verilator: memory writes poke the RAM array behind the
              core cache — a poked word under a cached line may not be
              seen by CPU loads until eviction. Readback is RAM truth,
              not necessarily what the core reads.
            </div>
          )}
          <div style={{ display: 'flex', gap: '4px', flexWrap: 'wrap', marginBottom: '6px' }}>
            <input
              data-testid="debug-memory-address"
              value={memAddr}
              onChange={(e) => setMemAddr(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== 'Enter') return;
                const a = parseHex(memAddr);
                if (a === null) setMemInputError(t('debug.memoryInvalidAddress') as string);
                else { setMemInputError(''); props.onReadMemory(a); }
              }}
              placeholder={s.verilatorDebug ? '0x80000000' : '0x123d0'}
              style={{ width: '92px', fontSize: '12px', fontFamily: 'Consolas, Monaco, monospace' }}
            />
            <button
              data-testid="debug-memory-go"
              onClick={() => {
                const a = parseHex(memAddr);
                if (a === null) setMemInputError(t('debug.memoryInvalidAddress') as string);
                else { setMemInputError(''); props.onReadMemory(a); }
              }}
              style={{ padding: '2px 8px', fontSize: '12px', cursor: 'pointer' }}
            >
              {t('debug.memoryGo')}
            </button>
            <button
              data-testid="debug-memory-refresh"
              disabled={!paused || !s.memory}
              onClick={() => { if (s.memory) props.onReadMemory(s.memory.base); }}
              style={{ padding: '2px 8px', fontSize: '12px', cursor: paused && s.memory ? 'pointer' : 'default' }}
            >
              {t('debug.memoryRefresh')}
            </button>
            {([['pc', snap?.pc],
              ['sp', snap?.regsHex?.[2] !== undefined
                ? parseHex(snap.regsHex[2]) ?? undefined
                : snap?.regs[2]],
              ['s0', snap?.regsHex?.[8] !== undefined
                ? parseHex(snap.regsHex[8]) ?? undefined
                : snap?.regs[8]]] as const).map(([name, v]) => (
              <button
                key={name}
                data-testid={`debug-memory-${name}`}
                disabled={v === undefined}
                onClick={() => {
                  if (v === undefined) return;
                  setMemAddr(hex(v));
                  setMemInputError('');
                  props.onReadMemory(s.verilatorDebug ? v : v >>> 0);
                }}
                style={{ padding: '2px 8px', fontSize: '12px', cursor: v === undefined ? 'default' : 'pointer' }}
              >
                {name}
              </button>
            ))}
          </div>
          {memInputError && (
            <div
              data-testid="debug-memory-input-error"
              style={{ padding: '4px 8px', marginBottom: '6px', color: '#b71c1c', background: '#fff3e0', border: '1px solid #ffe0b2' }}
            >
              {memInputError}
            </div>
          )}
          {!s.memory ? (
            <div data-testid="debug-memory-unavailable" style={{ color: '#888' }}>
              {t('debug.memoryPausedOnly')}
            </div>
          ) : (
            <>
              {(s.memory.stale || !paused) && (
                <div data-testid="debug-memory-stale" style={{ color: '#b71c1c', marginBottom: '4px' }}>
                  {(t('debug.memoryStale') as string).replace('{seq}', String(s.memory.pauseSeq))}
                </div>
              )}
              {s.memory.error && (
                <div
                  data-testid="debug-memory-error"
                  data-sberror={s.memory.sberror ?? ''}
                  style={{ padding: '4px 8px', marginBottom: '6px', color: '#b71c1c', background: '#fff3e0', border: '1px solid #ffe0b2', wordBreak: 'break-word' }}
                >
                  {s.memory.error}
                </div>
              )}
              <div
                data-testid="debug-memory-dump"
                data-base={hex(s.memory.base)}
                data-stale={s.memory.stale || !paused ? 'true' : 'false'}
                style={{
                  maxHeight: '300px', overflowY: 'auto',
                  fontFamily: 'Consolas, Monaco, monospace', fontSize: '11px',
                  lineHeight: 1.6, whiteSpace: 'nowrap',
                }}
              >
                {Array.from({ length: Math.ceil(s.memory.size / 8) }, (_, row) => {
                  const rowAddr = s.memory!.base + row * 8;
                  const cells = Array.from({ length: 8 }, (_, i) => row * 8 + i)
                    .filter((i) => i < s.memory!.size);
                  const ascii = cells.map((i) => {
                    const b = s.memory!.bytes[i];
                    if (b === null) return '?';
                    return b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : '.';
                  }).join('');
                  return (
                    <div key={row} data-testid="debug-memory-row" data-addr={hex(rowAddr)}>
                      <span style={{ color: '#888' }}>{hex(rowAddr)}</span>{'  '}
                      {cells.map((i) => {
                        const b = s.memory!.bytes[i];
                        const changed = s.memory!.changed.includes(i);
                        return (
                          <span
                            key={i}
                            data-testid="debug-memory-byte"
                            data-addr={hex(s.memory!.base + i)}
                            data-value={b === null ? '' : b.toString(16).padStart(2, '0')}
                            data-changed={changed ? 'true' : 'false'}
                            onClick={b === null ? undefined : () => {
                              setEditAddr(hex(s.memory!.base + i));
                              setEditValue(`0x${b.toString(16).padStart(2, '0')}`);
                              setEditSize(1);
                              setMemInputError('');
                            }}
                            style={{
                              padding: '0 2px',
                              background: changed ? '#fff59d' : undefined,
                              color: b === null ? '#bbb' : undefined,
                              cursor: b === null ? 'default' : 'pointer',
                            }}
                          >
                            {b === null ? '--' : b.toString(16).padStart(2, '0')}
                          </span>
                        );
                      })}
                      {'  '}
                      <span data-testid="debug-memory-ascii">{ascii}</span>
                    </div>
                  );
                })}
              </div>
            </>
          )}
          <div style={{ display: 'flex', gap: '4px', flexWrap: 'wrap', marginTop: '8px', alignItems: 'center' }}>
            <span style={{ color: '#888' }}>{t('debug.memoryEdit')}</span>
            <input
              data-testid="debug-memory-edit-address"
              value={editAddr}
              onChange={(e) => setEditAddr(e.target.value)}
              placeholder={s.verilatorDebug ? '0x80000000' : '0x123d0'}
              style={{ width: '92px', fontSize: '12px', fontFamily: 'Consolas, Monaco, monospace' }}
            />
            <input
              data-testid="debug-memory-edit-value"
              value={editValue}
              onChange={(e) => setEditValue(e.target.value)}
              placeholder="0x4a"
              style={{ width: '92px', fontSize: '12px', fontFamily: 'Consolas, Monaco, monospace' }}
            />
            <select
              data-testid="debug-memory-edit-size"
              value={editSize}
              onChange={(e) => setEditSize(Number(e.target.value) === 4 ? 4 : 1)}
              style={{ fontSize: '12px' }}
            >
              <option value={1}>{t('debug.memoryByte')}</option>
              <option value={4}>{t('debug.memoryWord')}</option>
            </select>
            <button
              data-testid="debug-memory-write"
              disabled={!paused}
              onClick={() => {
                const a = parseHex(editAddr);
                if (a === null) { setMemInputError(t('debug.memoryInvalidAddress') as string); return; }
                const v = parseHex(editValue);
                if (v === null || (editSize === 1 && v > 0xff)) {
                  setMemInputError(t('debug.memoryInvalidValue') as string);
                  return;
                }
                setMemInputError('');
                props.onWriteMemory(a, editSize, v);
              }}
              style={{ padding: '2px 8px', fontSize: '12px', cursor: paused ? 'pointer' : 'default' }}
            >
              {t('debug.memoryWrite')}
            </button>
          </div>
          {s.memoryWrite && (
            <div
              data-testid="debug-memory-write-result"
              data-ok={s.memoryWrite.ok ? 'true' : 'false'}
              data-address={hex(s.memoryWrite.address)}
              data-value={hex(s.memoryWrite.value)}
              data-readback={s.memoryWrite.readback === null ? '' : hex(s.memoryWrite.readback)}
              style={{
                padding: '4px 8px', marginTop: '6px',
                color: s.memoryWrite.ok ? '#2e7d32' : '#b71c1c',
                background: s.memoryWrite.ok ? '#e8f5e9' : '#fff3e0',
                border: `1px solid ${s.memoryWrite.ok ? '#c8e6c9' : '#ffe0b2'}`,
                wordBreak: 'break-word',
              }}
            >
              {s.memoryWrite.ok
                ? (t('debug.memoryWriteOk') as string)
                    .replace('{value}', hex(s.memoryWrite.value))
                    .replace('{address}', hex(s.memoryWrite.address))
                    .replace('{readback}', s.memoryWrite.readback === null ? '—' : hex(s.memoryWrite.readback))
                : (t('debug.memoryWriteFailed') as string)
                    .replace('{error}', s.memoryWrite.error ?? '')}
            </div>
          )}
          </div>
        )}
        {props.bottomTab === 'watchpoint' && (
          <div data-testid="debug-bottom-pane-watchpoint">
          <div style={{ fontWeight: 600, marginBottom: '6px' }}>
            {t('debug.watchpoint')}{' '}
            <span data-testid="debug-watchpoint-state" style={{ color: '#888', fontWeight: 400 }}>
              {props.watchpoint
                ? `${hex(props.watchpoint.address)}${props.watchpoint.enabled ? '' : ` (${t('debug.watchpointDisabled')})`}`
                : (t('debug.watchpointNone') as string)}
            </span>
          </div>
          <div style={{ color: '#888', marginBottom: '6px' }}>
            {t('debug.watchpointNote')}
          </div>
          {snap?.cause === 8 && snap.watchpointHit && (
            <div
              data-testid="debug-watchpoint-hit"
              data-address={hex(snap.watchpointHit.address)}
              data-data={hex(snap.watchpointHit.data)}
              style={{
                padding: '4px 8px', marginBottom: '6px', color: '#b71c1c',
                background: '#fff8e1', border: '1px solid #ffe082',
                fontFamily: 'Consolas, Monaco, monospace',
              }}
            >
              {(t('debug.watchpointHit') as string)
                .replace('{address}', hex(snap.watchpointHit.address))
                .replace('{data}', hex(snap.watchpointHit.data))}
            </div>
          )}
          {s.watchpointPending && (
            <div data-testid="debug-watchpoint-pending" style={{ color: '#b71c1c', marginBottom: '6px' }}>
              {t('debug.watchpointPending')}
            </div>
          )}
          <div style={{ display: 'flex', gap: '4px', flexWrap: 'wrap', alignItems: 'center' }}>
            <input
              data-testid="debug-watchpoint-address"
              value={wpAddr}
              onChange={(e) => setWpAddr(e.target.value)}
              onKeyDown={(e) => {
                if (e.key !== 'Enter') return;
                const a = parseHex(wpAddr);
                if (a === null) { setWpError(t('debug.memoryInvalidAddress') as string); return; }
                const refusal = watchpointRefusal(a, s.verilatorDebug);
                if (refusal) { setWpError(t(`debug.watchpointRefused.${refusal}`) as string); return; }
                setWpError('');
                props.onWatchpointChange({ address: a, enabled: true });
              }}
              placeholder="0x10000000"
              style={{ width: '92px', fontSize: '12px', fontFamily: 'Consolas, Monaco, monospace' }}
            />
            <button
              data-testid="debug-watchpoint-set"
              onClick={() => {
                const a = parseHex(wpAddr);
                if (a === null) { setWpError(t('debug.memoryInvalidAddress') as string); return; }
                const refusal = watchpointRefusal(a, s.verilatorDebug);
                if (refusal) { setWpError(t(`debug.watchpointRefused.${refusal}`) as string); return; }
                setWpError('');
                props.onWatchpointChange({ address: a, enabled: true });
              }}
              style={{ padding: '2px 8px', fontSize: '12px', cursor: 'pointer' }}
            >
              {t('debug.watchpointSet')}
            </button>
            {props.watchpoint && (
              <>
                <label style={{ display: 'flex', alignItems: 'center', gap: '4px' }}>
                  <input
                    type="checkbox"
                    data-testid="debug-watchpoint-enabled"
                    checked={props.watchpoint.enabled}
                    onChange={(e) => props.onWatchpointChange({
                      address: props.watchpoint!.address,
                      enabled: e.target.checked,
                    })}
                  />
                  {t('debug.watchpointEnabled')}
                </label>
                <button
                  data-testid="debug-watchpoint-clear"
                  onClick={() => { setWpError(''); props.onWatchpointChange(null); }}
                  style={{ padding: '2px 8px', fontSize: '12px', cursor: 'pointer' }}
                >
                  {t('debug.watchpointClear')}
                </button>
              </>
            )}
          </div>
          {wpError && (
            <div
              data-testid="debug-watchpoint-error"
              style={{ padding: '4px 8px', marginTop: '6px', color: '#b71c1c', background: '#fff3e0', border: '1px solid #ffe0b2' }}
            >
              {wpError}
            </div>
          )}
          <div style={{ color: '#888', marginTop: '8px' }}>
            {t('debug.design')}: {s.designPath}
            <br />
            {t('debug.elf')}: {s.elfPath}
          </div>
          </div>
        )}
        </div>
      </div>
      </div>
    </div>
  );
}
