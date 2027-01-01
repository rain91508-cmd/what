// ============================================
// WHAT Web Client - Main Application
// ============================================
//
// Layout (参考DVE风格):
// ┌─────────────────────────────────────────────────────────────────┐
// │  Menu Bar                                                       │
// ├─────────────────────────────────────────────────────────────────┤
// │  Tool Bar                                                       │
// ├──────────┬──────────┬───────────────────────────────────────────┤
// │          │          │                                           │
// │ Hierarchy│ Signal   │   Source/Waveform (Tab)                   │
// │ (Design  │ List     │   ┌─────────────────────────────────────┐ │
// │ Browser) │          │   │ Source Code / Waveform              │ │
// │          │          │   │                                     │ │
// │          │          │   │                                     │ │
// │          │          │   └─────────────────────────────────────┘ │
// │          │          │                                           │
// ├──────────┴──────────┴───────────────────────────────────────────┤
// │  Message Window                                                 │
// └─────────────────────────────────────────────────────────────────┘

import { useState, useEffect, useRef, useCallback, lazy, Suspense, type Dispatch, type SetStateAction } from 'react'
import './App.css'

// Core services
import { indexedDBManager } from './core/storage/indexedDB'
import { opfsManager } from './core/storage/opfs'
import { apiService } from './services/api'
import { isOpfsAvailable } from './utils/opfsUtils'

// Modules
import { kdbManager } from './modules/knowledge/kdbManager'
import { resolveHierarchySourceTarget, resolveParentInstanceSourceTarget } from './modules/knowledge/sourceNavigation'
import { traceManager } from './modules/knowledge/traceManager'
import { waveManager } from './modules/wSignal'
import { searchManager } from './modules/search/searchManager'
import { performHierarchySearch, CancelToken } from './modules/search/searchService'
import { waveformSearchService, type WaveformSearchType, type WaveformSearchDirection } from './modules/search/waveformSearchService'

// Utils
import { zoomIn, zoomOut } from './utils/zoomHelpers'
import { sanitizeTimeRange } from './utils/viewport'

// WASM
import { initWasm, updateProviderSettings, setOpfsEnabled, checkOpfsSupport, setMemoryCacheEnabled as setWasmMemoryCacheEnabled, buildWasmSignals } from './wasm/waveformProvider'

// Components
import { MenuBar } from './components/MenuBar'
import { ToolBar } from './components/ToolBar'
import { DesignBrowser } from './components/DesignBrowser'
import { SignalPanel } from './components/SignalPanel'
import { TabPanel } from './components/TabPanel'
import { WaveformWindow } from './components/WaveformWindow'
import { TableViewWindow } from './components/TableViewWindow'
import { MessageWindow } from './components/MessageWindow'
import { ConnectionDialog } from './components/ConnectionDialog'
import { KdbSelectionDialog } from './components/KdbSelectionDialog'
import { CachedKdbDialog } from './components/CachedKdbDialog'
import { WaveSelectionDialog } from './components/WaveSelectionDialog'
import { setWaveServedLocally, registerLocalBlobWave, importWaveFromUrl } from './modules/wSignal/localWaveStore'
import { setWaveFallbackListener, getWaveGeneration } from './modules/wSignal/localWaveCore'
import { buildFstSignalIndex, type FstSignalIndex } from './modules/wSignal/fstSignalBrowser'
import { opfsDeleteWaveCache } from './core/cache/opfsAccess'
import * as projectService from './modules/sim/projectService'
import * as projectStore from './modules/sim/projectStore'
import { isTextFilePrefix, TEXT_FILE_SNIFF_BYTES } from './modules/sim/fileContent'
import * as shellService from './modules/shell/shellService'
import { HexWindow } from './components/HexWindow'
import { DebugWindow, type DebugPickerOption } from './components/DebugWindow'
import {
  debugSession,
  type DebugArtifactSource,
  type DebugState,
} from './modules/debug/debugSession'
import { breakpointManager, normalizeBreakpointFile, MAX_ENABLED_BREAKPOINTS } from './modules/debug/breakpoints'
import { watchpointManager, type DebugWatchpoint } from './modules/debug/watchpoint'
import { fstSnapshotManager } from './modules/debug/fstSnapshot'
import { debugLayoutManager, type DebugBottomTab, type DebugLayoutProportions } from './modules/debug/layout'
import { normalizeDebugSourcePath, resolveDebugSourcePath } from './modules/debug/sourcePaths'
import { monacoLanguageFor } from './components/sourceLanguage'
import { setProjectMode as setProjectGuardMode, isProjectMode as isProjectModeGuard, projectKdbId as projectKdbIdOf, guardWaveLoad } from './modules/sim/projectGuard'
import { NewProjectDialog, OpenProjectDialog, ProjectSettingsDialog, DumpBlockDialog, RestoreConflictDialog, UnsavedChangesDialog } from './components/ProjectDialogs'
import { getLineDiff } from './modules/sim/diffService'
import { FileChangeDialog } from './components/FileChangeDialog'
import { MockDataDialog } from './components/MockDataDialog'
import { OpenKdbUrlDialog } from './components/OpenKdbUrlDialog'
import { OpenWaveUrlDialog } from './components/OpenWaveUrlDialog'
import { Splitter } from './components/ResizablePanel'
import { SessionDialog } from './components/SessionDialog'
import { SessionLoadingOverlay } from './components/SessionLoadingOverlay'

// Lazy load Monaco editor to reduce initial bundle size
const MonacoSourceCodeWindow = lazy(() => import('./components/MonacoSourceCodeWindow'))
const ProjectSourceWindow = lazy(() => import('./components/ProjectSourceWindow').then(m => ({ default: m.ProjectSourceWindow })))
import { getSourceViewState, seedSourceViewState } from './components/sourceViewState'

// Contexts
import { WaveformProviderProvider, useWaveformProvider } from './contexts/WaveformProviderContext'

// Bookmark
import { bookmarkManager, type Bookmark } from './types/bookmark'
import type { Wavemark } from './types/wavemark'
import type { SearchResultGroup, SearchResultItem } from './types/search'

// Session
import { sessionManager } from './modules/session/sessionManager'
import type { Session } from './types/session'
import { SESSION_VERSION } from './types/session'

// Types
import type { Signal } from './types/kdb'
import type { WaveformInfo, ColumnWidths, TimeConfig, Tab, NavigationHistoryEntry, SignalGroup } from './components/TabPanel'
import { BlockDiagramWindow } from './components/BlockDiagramWindow'
import { EMPTY_DIAGRAM, type DiagramState } from './modules/diagram/diagramTypes'
import { buildBlock as buildDiagramBlock, syncPinSeq, pinSeqValue } from './modules/diagram/diagramModel'
import { initTimeConfig, parseTimeUnitStr } from './components/TabPanel'
import type { SignalWithFormat, RawSignalValuesResult, WaveformProviderInterface } from './core/waveformProviderInterface'
import type { DisplayFormat } from './core/waveformProviderInterface'

// i18n
import { useT } from './i18n'

function debugProjectSourcePath(location: string, proj: projectService.OpenProject): string | null {
  return resolveDebugSourcePath(location, [
    ...proj.tree.filter(entry => entry.kind === 'file').map(entry => entry.path),
    ...proj.files.map(file => projectStore.srcRelPath(file.name)),
    ...proj.explorerFiles.map(file => file.path),
  ])
}

function debugLoadedSourceMatch(
  location: string,
  proj: projectService.OpenProject,
): { fileState?: projectService.ProjectFileState; explorerState?: projectService.ExplorerFileState } | null {
  const path = debugProjectSourcePath(location, proj)
  if (!path) return null
  const fileState = proj.files.find(file => normalizeDebugSourcePath(projectStore.srcRelPath(file.name)) === path)
  if (fileState) return { fileState }
  const explorerState = proj.explorerFiles.find(file => normalizeDebugSourcePath(file.path) === path)
  return explorerState ? { explorerState } : null
}

// 默认时间配置
// DisplayUnitPerLoD0Unit = 1 表示 1 DisplayUnit = 1 LoD0Unit
// 这样时间标尺上显示的数值就是 LoD0Unit 的值
const DEFAULT_TIME_CONFIG: TimeConfig = initTimeConfig(1);

// 默认列宽配置
const DEFAULT_COLUMN_WIDTHS: ColumnWidths = {
  hierarchy: 100,
  name: 150,
  value: 80,
  panel: 250,
};

// Shared progress logger for the worker-driven KDB loads (server URL / local
// file). Mirrors the live-updating progress lines produced by handleLoadKdb.
function reportKdbLoadProgress(
  setMessages: Dispatch<SetStateAction<string[]>>,
  downloaded: number,
  total: number,
  phase: string | undefined,
  message: string | undefined,
  state: { lastStorePercent: number; lastStoreStep: number }
): void {
  if (phase === 'storing') {
    // WASM step messages read "Step X/N: ..." and carry the step index in
    // `downloaded`. Surface each step so the user can see which stage of
    // unpacking to local storage is running.
    if (message && message.startsWith('Step') && total > 0) {
      const label = `Unpacking KDB: ${message}`;
      const step = downloaded;
      setMessages(prev => {
        const last = prev.length > 0 ? prev[prev.length - 1] : '';
        const isUnpack = last.includes('Unpacking KDB:');
        if (isUnpack && step === state.lastStoreStep) {
          const updated = prev.slice();
          updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] ${label}`;
          return updated;
        }
        const next = [...prev, `[${new Date().toLocaleTimeString()}] ${label}`];
        return next.length > 100 ? next.slice(-100) : next;
      });
      state.lastStoreStep = step;
    }
    return;
  }
  const percent = total > 0 ? Math.round((downloaded / total) * 100) : 0;
  if (percent !== state.lastStorePercent) {
    state.lastStorePercent = percent;
    setMessages(prev => {
      const last = prev.length > 0 ? prev[prev.length - 1] : '';
      if (last.includes('Downloading KDB:')) {
        const updated = prev.slice();
        updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] Downloading KDB: ${percent}%`;
        return updated;
      }
      const next = [...prev, `[${new Date().toLocaleTimeString()}] Downloading KDB: ${percent}%`];
      return next.length > 100 ? next.slice(-100) : next;
    });
  }
}

// Live-updating Messages-tab progress line for waveform (FST)
// downloads into OPFS — the local-serving import and the
// Open-Waveform-URL flow — mirroring the "Downloading KDB: NN%"
// lines above. When the server sends no Content-Length the line
// shows megabytes downloaded instead of a percent.
function reportWaveDownloadProgress(
  setMessages: Dispatch<SetStateAction<string[]>>,
  waveName: string,
  downloaded: number,
  total: number,
  state: { lastPercent: number; lastStep: number }
): void {
  let label: string
  if (total > 0) {
    const percent = Math.round((downloaded / total) * 100)
    if (percent === state.lastPercent) return
    state.lastPercent = percent
    label = `Downloading waveform ${waveName}: ${percent}%`
  } else {
    const step = Math.floor(downloaded / 262144)
    if (step === state.lastStep) return
    state.lastStep = step
    label = `Downloading waveform ${waveName}: ${(downloaded / 1048576).toFixed(1)} MB`
  }
  setMessages(prev => {
    const last = prev.length > 0 ? prev[prev.length - 1] : ''
    if (last.includes(`Downloading waveform ${waveName}:`)) {
      const updated = prev.slice()
      updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] ${label}`
      return updated
    }
    const next = [...prev, `[${new Date().toLocaleTimeString()}] ${label}`]
    return next.length > 100 ? next.slice(-100) : next
  })
}

function formatDownloadBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1048576) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1048576).toFixed(2)} MB`
}

// Live-updating Messages-tab progress line for project zip
// downloads, mirroring the "Downloading KDB: NN%" lines above,
// with bytes and average speed. Without a known total the line
// shows megabytes downloaded instead of a percent.
function reportProjectDownloadProgress(
  setMessages: Dispatch<SetStateAction<string[]>>,
  projectName: string,
  downloaded: number,
  total: number,
  state: { lastPercent: number; lastStep: number; startedAt: number }
): void {
  const elapsed = (Date.now() - state.startedAt) / 1000
  const speed = elapsed > 0.5 && downloaded > 0
    ? `, ${formatDownloadBytes(Math.round(downloaded / elapsed))}/s`
    : ''
  let label: string
  if (total > 0) {
    const percent = Math.min(100, Math.round((downloaded / total) * 100))
    if (percent === state.lastPercent && downloaded < total) return
    state.lastPercent = percent
    label = `Downloading project ${projectName}: ${percent}% (${formatDownloadBytes(downloaded)} / ${formatDownloadBytes(total)}${speed})`
  } else {
    const step = Math.floor(downloaded / 262144)
    if (step === state.lastStep && downloaded > 0) return
    state.lastStep = step
    label = `Downloading project ${projectName}: ${formatDownloadBytes(downloaded)}${speed ? ` (${speed.slice(2)})` : ''}`
  }
  setMessages(prev => {
    const last = prev.length > 0 ? prev[prev.length - 1] : ''
    if (last.includes(`Downloading project ${projectName}:`)) {
      const updated = prev.slice()
      updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] ${label}`
      return updated
    }
    const next = [...prev, `[${new Date().toLocaleTimeString()}] ${label}`]
    return next.length > 100 ? next.slice(-100) : next
  })
}

function App() {
  const { t } = useT()
  const [initialized, setInitialized] = useState(false)
  const proj = projectService.getCurrent()
  const [connected, setConnected] = useState(false)
  const [showConnectionDialog, setShowConnectionDialog] = useState(false)
  const [showKdbSelectionDialog, setShowKdbSelectionDialog] = useState(false)
  const [showCachedKdbDialog, setShowCachedKdbDialog] = useState(false)
  const [showKdbUrlDialog, setShowKdbUrlDialog] = useState(false)
  const [showWaveUrlDialog, setShowWaveUrlDialog] = useState(false)
  const [showWaveSelectionDialog, setShowWaveSelectionDialog] = useState(false)
  const localKdbInputRef = useRef<HTMLInputElement>(null)
  // Per-wave progress-line state for reportWaveDownloadProgress.
  const waveProgressRef = useRef(new Map<string, { lastPercent: number; lastStep: number }>())
  const handleWaveDownloadProgress = (name: string, downloaded: number, total: number) => {
    let st = waveProgressRef.current.get(name)
    if (!st) {
      st = { lastPercent: -1, lastStep: -1 }
      waveProgressRef.current.set(name, st)
    }
    reportWaveDownloadProgress(setMessages, name, downloaded, total, st)
  }
  // Per-project progress-line state for reportProjectDownloadProgress.
  const projectProgressRef = useRef(new Map<string, { lastPercent: number; lastStep: number; startedAt: number }>())
  const handleProjectDownloadProgress = (name: string, downloaded: number, total: number) => {
    let st = projectProgressRef.current.get(name)
    if (!st) {
      st = { lastPercent: -1, lastStep: -1, startedAt: Date.now() }
      projectProgressRef.current.set(name, st)
    }
    reportProjectDownloadProgress(setMessages, name, downloaded, total, st)
  }
  const localWaveInputRef = useRef<HTMLInputElement>(null)
  // ---- Local project mode (phase2-spec §3.9) ----
  const [projectVersion, setProjectVersion] = useState(0)
  const [showNewProjectDialog, setShowNewProjectDialog] = useState(false)
  const [showOpenProjectDialog, setShowOpenProjectDialog] = useState(false)
  const [showProjectSettings, setShowProjectSettings] = useState(false)
  const [showDumpBlockDialog, setShowDumpBlockDialog] = useState(false)
  const [showRestoreConflict, setShowRestoreConflict] = useState(false)
  const [projectMakeActionRunning, setProjectMakeActionRunning] = useState(false)
  const projectMakeActionAbortRef = useRef<AbortController | null>(null)
  const [projectStale, setProjectStale] = useState(false)
  const [consoleFocusNonce, setConsoleFocusNonce] = useState(0)
  const [debugState, setDebugState] = useState<DebugState>(() => debugSession.getState())
  useEffect(() => debugSession.subscribe(setDebugState), [])
  const debugConsolePartialRef = useRef<Record<'stdout' | 'stderr', string>>({ stdout: '', stderr: '' })
  const debugConsoleProjectRef = useRef<string | null>(null)
  const debugConsoleRunRef = useRef<number | null>(null)
  // Call-stack frame selection: navigation only, valid for the
  // pause it was made at (pauseSeq mismatch = stale, ignored).
  // It never moves the execution highlight or the registers.
  const [debugFrameSel, setDebugFrameSel] = useState<
    { pauseSeq: number; index: number; file: string; line: number } | null
  >(null)
  // Generic design/ELF picker (item 5.3): defaults are the project
  // compile outputs, so Debug stays one click; explicit choices
  // (other project files, uploads) apply on the next start/restart.
  const [debugDesignKey, setDebugDesignKey] = useState('project:build/sim.vvp')
  // Makefile text is not in the tree/explorer until opened; read
  // it on project open so the design picker can default a fresh
  // Verilator Makefile project to sim-debug.wasm pre-build.
  const [debugMakefileVerilator, setDebugMakefileVerilator] =
    useState<{ project: string; verilator: boolean } | null>(null)
  useEffect(() => {
    const name = proj?.name
    if (!name) { setDebugMakefileVerilator(null); return }
    let live = true
    void (async () => {
      const text = await projectStore.readProjectFile(name, 'Makefile')
        .catch(() => null) ?? await projectStore.readProjectFile(name, 'makefile')
        .catch(() => null)
      if (live) setDebugMakefileVerilator({
        project: name,
        verilator: text !== null &&
          /what-verilator|sim-debug\.wasm|build\/sim\.wasm/.test(text),
      })
    })()
    return () => { live = false }
  }, [proj?.name, projectVersion])
  const [debugElfKey, setDebugElfKey] = useState('project:build/hello.elf')
  // Picker keys are not per-project state: an explicit choice in
  // one project (e.g. build/sim.wasm) must not silently become
  // the selection in the next. Reset to the sentinel defaults on
  // project switch; debugSelection falls back to the
  // artifact-detected first option (sim-debug.wasm / sim.vvp).
  const debugPickerProjectRef = useRef<string | null>(null)
  useEffect(() => {
    const name = proj?.name ?? null
    if (debugPickerProjectRef.current !== name) {
      debugPickerProjectRef.current = name
      setDebugDesignKey('project:build/sim.vvp')
      setDebugElfKey('project:build/hello.elf')
    }
  }, [proj?.name])
  const [debugUploads, setDebugUploads] = useState<
    Array<{ key: string; name: string; bytes: Uint8Array; kind: 'design' | 'elf' }>
  >([])
  const [, setBreakpointVersion] = useState(0)
  useEffect(() => breakpointManager.subscribe(() => setBreakpointVersion(v => v + 1)), [])
  useEffect(() => watchpointManager.subscribe(() => setBreakpointVersion(v => v + 1)), [])
  useEffect(() => fstSnapshotManager.subscribe(() => setBreakpointVersion(v => v + 1)), [])
  useEffect(() => debugLayoutManager.subscribe(() => setBreakpointVersion(v => v + 1)), [])
  // Cache session resolutions for gutter display after the session
  // ends; cleared when the source is edited (re-resolved at the
  // next session start).
  useEffect(() => {
    if (debugState.projectName && debugState.breakpointResolutions.length > 0) {
      breakpointManager.setResolutions(debugState.projectName, debugState.breakpointResolutions)
    }
  }, [debugState.projectName, debugState.breakpointResolutions])
  useEffect(() => {
    debugSession.setWaveformHandler((fst, fstName, projectName) => {
      void projectStore.writeArtifact(projectName, 'dump.fst', fst).catch(() => undefined)
      if (projectService.getCurrent()?.name === projectName) {
        void projectHandlersRef.current?.registerWave(fst, fstName)
      }
    })
    return () => debugSession.setWaveformHandler(null)
  }, [])
  // Debug UART output belongs in the shared Console. Worker chunks are
  // line-buffered so split writes render as complete lines.
  useEffect(() => {
    debugSession.setConsoleHandler((e) => {
      if (e.type === 'start') {
        debugConsoleProjectRef.current = e.projectName
        debugConsolePartialRef.current = { stdout: '', stderr: '' }
        debugConsoleRunRef.current = projectService.beginDebugConsole(e.projectName)
        setConsoleFocusNonce(n => n + 1)
        return
      }
      if (debugConsoleProjectRef.current !== e.projectName || !e.text) return
      const parts = (debugConsolePartialRef.current[e.stream] + e.text).split('\n')
      debugConsolePartialRef.current[e.stream] = parts.pop() ?? ''
      const runId = debugConsoleRunRef.current
      if (runId !== null) {
        for (const text of parts) {
          projectService.appendDebugConsole(e.projectName, runId, {
            stream: e.stream, text: text.replace(/\r$/, ''),
          })
        }
      }
    })
    return () => debugSession.setConsoleHandler(null)
  }, [])
  // Flush trailing partial UART writes when execution ends.
  useEffect(() => {
    if (!debugState.projectName || debugConsoleProjectRef.current !== debugState.projectName ||
        ['idle', 'starting', 'running', 'paused', 'stopping'].includes(debugState.status)) return
    const runId = debugConsoleRunRef.current
    for (const stream of ['stdout', 'stderr'] as const) {
      const text = debugConsolePartialRef.current[stream]
      if (text && runId !== null) {
        projectService.appendDebugConsole(debugState.projectName, runId, {
          stream, text: text.replace(/\r$/, ''),
        })
      }
      debugConsolePartialRef.current[stream] = ''
    }
    debugConsoleRunRef.current = null
  }, [debugState.projectName, debugState.status])
  // Project switch/close ends a live debug session (grill 7); the
  // debug tab stays and names the terminal state.
  useEffect(() => {
    if (debugState.projectName && debugSession.isLive() &&
        proj?.name !== debugState.projectName) {
      void debugSession.stop('project-closed')
    }
  }, [proj?.name, debugState.projectName, debugState.status])
  const projectImportInputRef = useRef<HTMLInputElement>(null)
  const pendingRestoreNameRef = useRef<string | null>(null)
  const projectWaveBypassRef = useRef(false)
  const projectHandlersRef = useRef<{ registerKdb: (kdb: Uint8Array) => Promise<boolean>; clearKdb: () => Promise<void>; registerWave: (fst: Uint8Array, fstName: string) => Promise<void> } | null>(null)
  const projectKdbRegistrationRef = useRef<Promise<boolean> | null>(null)
  // Serializes registerProjectKdb: overlapping registrations hit
  // the loader's in-flight guard (spurious failure message) and a
  // stale closure can clear() mid-load.
  const projectKdbChainRef = useRef<Promise<unknown>>(Promise.resolve())
  const projectGateCompileActiveRef = useRef(false)
  const sessionConsoleLogsRef = useRef<projectService.ConsoleLogLine[] | null>(null)
  useEffect(() => projectService.subscribe(() => {
    setProjectVersion(v => v + 1)
    void projectService.isStale().then(setProjectStale)
  }), [])
  const debugSourceLoadsRef = useRef(new WeakMap<projectService.OpenProject, Set<string>>())
  useEffect(() => {
    const selectedFrame = debugFrameSel && debugFrameSel.pauseSeq === debugState.pauseSeq
      ? debugFrameSel : null
    const location = selectedFrame
      ? { file: selectedFrame.file, line: selectedFrame.line }
      : debugState.snapshot?.location
    if (!proj || !location?.file) return
    const locationFile = location.file

    if (debugLoadedSourceMatch(locationFile, proj)) return
    const path = debugProjectSourcePath(locationFile, proj)
    if (!path) return
    let loading = debugSourceLoadsRef.current.get(proj)
    if (!loading) {
      loading = new Set()
      debugSourceLoadsRef.current.set(proj, loading)
    }
    if (loading.has(path)) return
    loading.add(path)
    void projectService.openExplorerFile(path).catch(() => undefined).finally(() => loading!.delete(path))
  }, [debugFrameSel, debugState.pauseSeq, debugState.snapshot?.location?.file,
    debugState.snapshot?.location?.line, proj, projectVersion])
  useEffect(() => projectService.onEvent(e => {
    if (e.type === 'kdbReady') {
      // Gate Compile owns registration after Make finishes. Suppress watcher
      // events from intermediate artifacts while that action is active.
      if (projectGateCompileActiveRef.current) return
      const registration = projectHandlersRef.current?.registerKdb(e.kdb)
      if (registration) projectKdbRegistrationRef.current = registration
    }
    if (e.type === 'kdbCleared') {
      if (projectGateCompileActiveRef.current) return
      void projectHandlersRef.current?.clearKdb()
    }
    if (e.type === 'waveReady') void projectHandlersRef.current?.registerWave(e.fst, e.fstName)
  }), [])
  // Project-mode drag & drop (§3.9): data files are refused; source
  // files dropped anywhere are added to the project.
  useEffect(() => {
    const onDragOver = (e: DragEvent) => {
      if (isProjectModeGuard() && e.dataTransfer?.types.includes('Files')) e.preventDefault()
    }
    const onDrop = (e: DragEvent) => {
      if (!isProjectModeGuard() || !e.dataTransfer) return
      e.preventDefault()
      const proj = projectService.getCurrent()
      if (!proj) return
      for (const f of Array.from(e.dataTransfer.files)) {
        if (/\.(kdb|fst|vcd)$/i.test(f.name)) {
          addMessage(`Project mode: dropping ${f.name} is refused — external KDBs and waveforms cannot be opened while a project is open`)
        } else if (/\.(v|sv|vh|svh)$/i.test(f.name)) {
          void f.text().then(text => projectService.addFile(f.name, text))
        }
      }
    }
    window.addEventListener('dragover', onDragOver)
    window.addEventListener('drop', onDrop)
    return () => {
      window.removeEventListener('dragover', onDragOver)
      window.removeEventListener('drop', onDrop)
    }
  }, [])
  const [messages, setMessages] = useState<string[]>([])
  const [kdbLoaded, setKdbLoaded] = useState(false)
  const [, setWaveforms] = useState<WaveformInfo[]>([])
  const [, setCurrentWaveform] = useState<string | null>(null)
  
  // File change detection state
  const [serverUrl, setServerUrl] = useState<string>('')
  const [currentKdbName, setCurrentKdbName] = useState<string | null>(null)
  const [currentKdbChecksum, setCurrentKdbChecksum] = useState<string | null>(null)
  const [currentWaveName, setCurrentWaveName] = useState<string | null>(null)
  const [currentWaveChecksum, setCurrentWaveChecksum] = useState<string | null>(null)
  const [currentWaveTimeStamp, setCurrentWaveTimeStamp] = useState<number>(0)  // Waveform modification timestamp for CDN cache
  const [hasSourceWord, setHasSourceWord] = useState<boolean>(false)  // Editor cursor sits on a word (enables Find Driver/Definition)
  const [currentWaveSignalPrefix, setCurrentWaveSignalPrefix] = useState<string>('')  // Local signal prefix (removed from local signal name)
  const [currentWaveSignalServerPrefix, setCurrentWaveSignalServerPrefix] = useState<string>('')  // Server signal prefix (added to server signal name)
  const [currentWaveSignalSpaceBeforeBracket, setCurrentWaveSignalSpaceBeforeBracket] = useState<boolean>(false)  // Whether to add space before [msb:lsb]
  const [currentWaveTimeUnit, setCurrentWaveTimeUnit] = useState<number>(2)  // Waveform time unit enum (0=fs, 1=ps, 2=ns, etc.)
  const [currentWaveEndTime, setCurrentWaveEndTime] = useState<number>(1000000)  // Waveform end time in LoD0 units (time_unit)
  const [currentWaveDisplayUnitPerLoD0, setCurrentWaveDisplayUnitPerLoD0] = useState<number>(1)  // DisplayUnit per LoD0Unit
  const [currentWaveCustomRange, setCurrentWaveCustomRange] = useState<{ start: number; end: number } | undefined>(undefined)  // User custom time range
  const [selectedDisplayUnit, setSelectedDisplayUnit] = useState<'fs' | 'ps' | 'ns' | 'us' | 'ms' | 's'>('ns')  // Global display unit selection (shared across all tabs)
  const [tableViewRefreshTrigger, setTableViewRefreshTrigger] = useState<number>(0)  // Trigger TableView data refresh
  const [autoCheckEnabled, setAutoCheckEnabled] = useState(false)
  const autoCheckIntervalRef = useRef<NodeJS.Timeout | null>(null)
  
  // Health check interval ref
  const healthCheckIntervalRef = useRef<NodeJS.Timeout | null>(null)
  
  // File change dialog state
  const [showFileChangeDialog, setShowFileChangeDialog] = useState(false)
  const [pendingFileChanges, setPendingFileChanges] = useState<{ kdbChanged: boolean; waveChanged: boolean }>({ kdbChanged: false, waveChanged: false })

  // Mock data state for waveform when no real wave file is loaded
  const [useMockData, setUseMockData] = useState(false)

  const [showMockDataDialog, setShowMockDataDialog] = useState(false)
  const [pendingMockSignal, setPendingMockSignal] = useState<Signal | null>(null)

  // Signal not found dialog state
  const [showSignalNotFoundDialog, setShowSignalNotFoundDialog] = useState(false)
  const [signalNotFoundInfo, setSignalNotFoundInfo] = useState<{
    attempted: string;
    matched: string;
    prefix: string;  // local prefix
    serverPrefix: string;  // server prefix
    spaceBeforeBracket: boolean;  // whether there's a space before bracket
    firstAvailable: string;
    success: boolean;
    // Server's actual bit range when it differs from the local name (fallback match)
    correctedBitRange?: string;
    // For multiple server prefix selection
    allMatches?: Array<{
      serverPrefix: string;
      matchedNames: string[];
      localPrefix: string;
      spaceBeforeBracket: boolean;
      correctedBitRange?: string;
    }>;
    selectedMatchIndex?: number;
  } | null>(null)
  // Store pending signal to add after user confirms in dialog
  const [pendingSignalToAdd, setPendingSignalToAdd] = useState<Signal | null>(null)
  // Store the tab type for the pending signal (waveform or tableview)
  const [pendingSignalTabType, setPendingSignalTabType] = useState<'waveform' | 'tableview' | null>(null)

  // Session dialog state
  const [showSessionDialog, setShowSessionDialog] = useState(false)
  const [sessionDialogMode, setSessionDialogMode] = useState<'save' | 'restore'>('save')
  const [isSessionLoading, setIsSessionLoading] = useState(false)
  const [sessionLoadingMessage, setSessionLoadingMessage] = useState('')
  
  // Global selected module index for hierarchy/signal panel (1-based)
  const [selectedModuleIndex, setSelectedModuleIndex] = useState<number | null>(null)

  // FST-derived hierarchy/signals fallback when no KDB is loaded
  // but a waveform is (C910 C1: KDB refused over the 64 MiB cap).
  const [fstSignalIndex, setFstSignalIndex] = useState<FstSignalIndex | null>(null)
  const [fstSelectedScope, setFstSelectedScope] = useState<string | null>(null)
  
  // Expanded modules in hierarchy panel (1-based module indices)
  const [expandedModules, setExpandedModules] = useState<Set<number>>(new Set())

  // Pagination state for hierarchy panel: nodeId -> { startPosition, pageSize }
  const [hierarchyPagination, setHierarchyPagination] = useState<Map<number, { startPosition: number; pageSize: number }>>(new Map())

  // Pending signal to select in Signal Panel (from drag-drop)
  const [pendingSelectedSignal, setPendingSelectedSignal] = useState<number | null>(null)

  // Info text for MenuBar (full hierarchy name)
  const [menuBarInfoText, setMenuBarInfoText] = useState<string>('')
  
  // OPFS Cache enabled state
  const [opfsCacheEnabled, setOpfsCacheEnabled] = useState<boolean>(() => {
    // Check localStorage for saved preference, default to false
    const saved = localStorage.getItem('opfs_cache_enabled');
    return saved === 'true' && checkOpfsSupport();
  })

  // Memory LRU Cache enabled state
  const [memoryCacheEnabled, setMemoryCacheEnabled] = useState<boolean>(() => {
    // Check localStorage for saved preference, default to true
    const saved = localStorage.getItem('memory_cache_enabled');
    return saved !== 'false'; // Default to true if not set
  })

  // Waveform data prefetch enabled state
  const [prefetchEnabled, setPrefetchEnabled] = useState<boolean>(() => {
    // Check localStorage for saved preference, default to false (disabled)
    const saved = localStorage.getItem('prefetch_enabled');
    return saved === 'true'; // Default to false if not set
  })
  
  // Helper function to create default groups
  const createDefaultGroups = () => ({
    'root': {
      id: 'root',
      name: 'root',
      parentId: null as string | null,
      signals: [] as Array<Signal & { unique_id: number }>,
      expanded: true,
      children: ['group_1'],
    },
    'group_1': {
      id: 'group_1',
      name: 'Group_1',
      parentId: 'root' as string | null,
      signals: [] as Array<Signal & { unique_id: number }>,
      expanded: true,
      children: [] as string[],
    },
  });

  // Dynamic tabs state - each tab has its own data
  // Initialize with empty tabs - no default source or waveform tabs
  const [tabs, setTabs] = useState<Tab[]>([])

  // Block diagram states, one per diagram tab (round 16: multiple
  // diagram tabs, each seeded independently; a new tab on every
  // "Add Diagram Tab" click). Owned here so they ride the session
  // save/restore.
  const [diagramStates, setDiagramStates] = useState<Record<string, DiagramState>>({})
  const diagramStatesRef = useRef(diagramStates)
  useEffect(() => { diagramStatesRef.current = diagramStates }, [diagramStates])
  const setDiagramStateFor = useCallback((tabId: string, s: DiagramState) => {
    setDiagramStates(prev => ({ ...prev, [tabId]: s }))
  }, [])
  const diagramLeafName = (moduleId: number): string | null => {
    const name = kdbManager.getModuleById(moduleId)?.name
    return name ? (name.split('.').pop() ?? name) : null
  }
  const seedDiagramTab = useCallback(async (tabId: string) => {
    if (selectedModuleIndex == null) {
      addMessage('Select a module in the hierarchy first')
      setDiagramStates(prev => (prev[tabId] ? prev : { ...prev, [tabId]: EMPTY_DIAGRAM }))
      return
    }
    try {
      syncPinSeq(diagramStatesRef.current[tabId]?.nextPinSeq || 1)
      const block = await buildDiagramBlock(selectedModuleIndex, 80, 60, new Map())
      setDiagramStateFor(tabId, { blocks: [block], seedModuleId: selectedModuleIndex, nextPinSeq: pinSeqValue(), hiddenWires: [], wireNames: {}, blockStyles: {}, wireStyles: {}, wireRoutes: {}, shownConns: [], spotVersion: 2 })
      const leaf = diagramLeafName(selectedModuleIndex)
      if (leaf) {
        setTabs(prev => prev.map(t => (t.id === tabId ? { ...t, label: leaf } : t)))
      }
    } catch (err) {
      addMessage(`Failed to build diagram: ${err}`)
    }
  }, [selectedModuleIndex, setDiagramStateFor])
  const [activeTab, setActiveTab] = useState<string>('')
  // Ref that always mirrors activeTab. Used by addNavigationEntry (called from
  // setTimeout) to avoid stale-closure bugs.
  const activeTabRef = useRef(activeTab);
  useEffect(() => { activeTabRef.current = activeTab; }, [activeTab]);
  // Mirror of the tabs state for callbacks memoized with [] deps
  // (tryLiveJump): without it their tab searches see the initial
  // empty array forever and live jumps duplicate tabs (batch 2 #6).
  const tabsRef = useRef<Tab[]>([]);
  useEffect(() => { tabsRef.current = tabs; }, [tabs]);
  // Prefix mappings are per-tab; the waveform provider is a
  // singleton, so on switching to a waveform/tableview tab with
  // a confirmed mapping, point the provider (and the global
  // currentWaveSignal* cache, which now only mirrors the active
  // tab / auto-discovery suggestion) at THAT tab's mapping.
  // An unmapped tab leaves the auto-discovered suggestion in
  // place for rendering, but its first signal add still asks —
  // no mapping is inherited from another tab.
  useEffect(() => {
    const tab = tabsRef.current.find(t => t.id === activeTab)
    if (tab && (tab.type === 'waveform' || tab.type === 'tableview')
        && tab.signalPrefix !== undefined && tab.serverPrefix !== undefined) {
      setCurrentWaveSignalPrefix(tab.signalPrefix)
      setCurrentWaveSignalServerPrefix(tab.serverPrefix)
      setCurrentWaveSignalSpaceBeforeBracket(tab.spaceBeforeBracket ?? false)
      updateProviderSettings(tab.signalPrefix, tab.serverPrefix, tab.spaceBeforeBracket ?? false)
    }
  }, [activeTab])
  const currentWaveNameRef = useRef<string | null>(null);
  useEffect(() => { currentWaveNameRef.current = currentWaveName; }, [currentWaveName]);

  // No KDB + waveform loaded: derive hierarchy/signals from the
  // FST itself via the wave engine's signal list, so browsing
  // and Add Signal work without a KDB (identity prefix mapping).
  useEffect(() => {
    if (kdbLoaded || !currentWaveName) {
      setFstSignalIndex(null);
      setFstSelectedScope(null);
      return;
    }
    let cancelled = false;
    (async () => {
      try {
        const all: Array<{ handle: number; name: string; signalType: string; width: number }> = [];
        const PAGE = 50000;
        for (let offset = 0; ; offset += PAGE) {
          const resp = await apiService.getWaveformSignals(currentWaveName, { limit: PAGE, offset });
          const signals = (resp.data as any)?.signals ?? [];
          if (resp.status !== 'success' || signals.length === 0) break;
          all.push(...signals);
          if (signals.length < PAGE) break;
        }
        if (cancelled || all.length === 0) return;
        const index = buildFstSignalIndex(all);
        setFstSignalIndex(index);
        setFstSelectedScope(prev =>
          prev !== null && index.signalsByScope.has(prev)
            ? prev
            : (index.roots[0]?.path ?? null));
      } catch {
        /* wave not searchable yet; panels stay empty as before */
      }
    })();
    return () => { cancelled = true; };
  }, [kdbLoaded, currentWaveName, currentWaveTimeStamp]);
  const currentWaveTimeStampRef = useRef<number>(0);
  useEffect(() => { currentWaveTimeStampRef.current = currentWaveTimeStamp; }, [currentWaveTimeStamp]);
  // Separate counters for each tab type to ensure correct numbering
  const tabCounters = useRef({
    source: 1,
    waveform: 1,
    tableview: 1,
    diagram: 1,
  })
  
  // Global counter for waveform signal unique_id (starts from 1, increments forever)
  const nextWaveformSignalIdRef = useRef(1)

  // Ref for Monaco editor to get current cursor position
  const monacoEditorRef = useRef<any>(null)

  // Get current active tab data
  const activeTabData = tabs.find(t => t.id === activeTab)

  // The toolbar Save button serves the project file shown in the
  // currently selected source tab (ProjectSourceWindow no longer
  // carries its own Save button; its Ctrl+S command and this
  // toolbar action are the two entrances to the same save path).
  const activeProjectSource = (() => {
    if (!proj || activeTabData?.type !== 'source' || !activeTabData.projectFile ||
        activeTabData.projectFile.project !== proj.name) return null
    const path = activeTabData.projectFile.path
    const fileState = proj.files.find(f => f.name === path)
    const explorerState = fileState ? undefined : proj.explorerFiles.find(f => f.path === path)
    const state = fileState ?? explorerState
    if (!state) return null
    return {
      path,
      dirty: state.content !== state.savedContent,
      readOnly: proj.readOnly || (explorerState ? explorerState.readOnly : false),
    }
  })()
  const handleSaveActiveProjectSource = useCallback(() => {
    const currentProj = projectService.getCurrent()
    const tab = tabsRef.current.find(tb => tb.id === activeTabRef.current)
    if (!currentProj || tab?.type !== 'source' || !tab.projectFile ||
        tab.projectFile.project !== currentProj.name) return
    const path = tab.projectFile.path
    if (currentProj.files.some(f => f.name === path)) {
      void projectService.saveFile(path)
    } else if (currentProj.explorerFiles.some(f => f.path === path)) {
      void projectService.saveExplorerFile(path)
    }
  }, [])

  // App is the PARENT of <WaveformProviderProvider>, so it cannot read the live
  // provider from context (it would only get the default `null`). We therefore own a
  // ref that the provider populates when it is created, so the menu toggles below can
  // reach the live worker instance directly.
  const providerRef = useRef<WaveformProviderInterface | null>(null)
  const { isLoading: isProviderLoading } = useWaveformProvider()

  // Get last active waveform tab's cursor time
  const getLastActiveWaveformCursorTime = useCallback((): number | undefined => {
    // First, check if there's a currently active waveform tab
    const currentWaveformTab = tabs.find(t =>
      t.id === activeTab && t.type === 'waveform'
    )

    if (currentWaveformTab?.cursorPosition !== undefined) {
      return currentWaveformTab.cursorPosition
    }

    // If no current waveform tab, find the most recent one with cursorPosition
    // Sort by last access time or just find any waveform tab with cursorPosition
    for (let i = tabs.length - 1; i >= 0; i--) {
      const tab = tabs[i]
      if (tab.type === 'waveform' && tab.cursorPosition !== undefined) {
        return tab.cursorPosition
      }
    }

    return undefined
  }, [tabs, activeTab])

  // Build signal radix map from active waveform tab
  const getSignalRadixMap = useCallback((): Map<string, DisplayFormat> => {
    const radixMap = new Map<string, DisplayFormat>()

    // The annotation lives on a source tab, so the active tab is usually
    // NOT the waveform tab: use the active waveform tab when there is
    // one, else the most recent one (same fallback as the view range).
    let waveTab = tabs.find(t =>
      t.id === activeTab && t.type === 'waveform'
    )
    if (!waveTab) {
      for (let i = tabs.length - 1; i >= 0; i--) {
        if (tabs[i].type === 'waveform') { waveTab = tabs[i]; break }
      }
    }

    if (waveTab?.signalDisplayFormats) {
      const sigPrefix = waveTab.signalPrefix ?? ''
      const srvPrefix = waveTab.serverPrefix ?? ''
      const space = waveTab.spaceBeforeBracket ?? false
      // Iterate the tab's groups: tab.signals is a transient queue that
      // is empty in steady state (the P0 Remove-Signal trap).
      for (const signal of collectWaveformTabSignals(waveTab)) {
        const format = waveTab.signalDisplayFormats[signal.unique_id]
        if (format) {
          const fmt = format as DisplayFormat
          // Monaco looks the map up by the server-form name; keep the
          // local forms as fallbacks.
          radixMap.set(convertSignalNameForServer(signal.fullName, sigPrefix, srvPrefix, space), fmt)
          radixMap.set(signal.fullName, fmt)
          radixMap.set(signal.name, fmt)
        }
      }
    }

    return radixMap
  }, [tabs, activeTab, currentWaveSignalPrefix, currentWaveSignalServerPrefix, currentWaveSignalSpaceBeforeBracket])

  // Get view range from active waveform tab
  const getWaveformViewRange = useCallback((): { start: number; end: number } | undefined => {
    // Find active waveform tab
    const activeWaveformTab = tabs.find(t =>
      t.id === activeTab && t.type === 'waveform'
    )

    if (activeWaveformTab?.viewport) {
      return {
        start: activeWaveformTab.viewport.timeStart,
        end: activeWaveformTab.viewport.timeEnd
      }
    }

    // If no current waveform tab, find the most recent one with viewport
    for (let i = tabs.length - 1; i >= 0; i--) {
      const tab = tabs[i]
      if (tab.type === 'waveform' && tab.viewport) {
        return {
          start: tab.viewport.timeStart,
          end: tab.viewport.timeEnd
        }
      }
    }

    return undefined
  }, [tabs, activeTab])
  
  // Panel sizes
  const [hierarchyWidth, setHierarchyWidth] = useState(380)
  const [signalWidth, setSignalWidth] = useState(320)
  const [messageHeight, setMessageHeight] = useState(180)
  
  // Left panel visibility state
  const [isLeftPanelVisible, setIsLeftPanelVisible] = useState(true)
  const savedLeftPanelWidthRef = useRef(708) // Save total width of left panels (hierarchy + signal + splitters)
  
  // Ref for main content container to calculate available space
  const mainContentRef = useRef<HTMLDivElement>(null)
  
  // Refs for splitters to calculate signal panel width dynamically
  const hierarchySplitterRef = useRef<HTMLDivElement>(null)
  const signalSplitterRef = useRef<HTMLDivElement>(null)

  // Hierarchy Search state
  const [searchPattern, setSearchPattern] = useState('')
  const [searchHistory, setSearchHistory] = useState<string[]>([])
  const [isSearching, setIsSearching] = useState(false)
  const [searchSignals, setSearchSignals] = useState(false)
  const [searchResults, setSearchResults] = useState<SearchResultGroup[]>([])
  const cancelTokenRef = useRef<CancelToken | null>(null)

  // Waveform Search state
  const [waveformSearchType, setWaveformSearchType] = useState<WaveformSearchType>('value')
  const [waveformEdgeType, setWaveformEdgeType] = useState<'rising' | 'falling' | 'any'>('any')
  const [waveformFromValue, setWaveformFromValue] = useState('')
  const [waveformToValue, setWaveformToValue] = useState('')
  const [isWaveformSearching, setIsWaveformSearching] = useState(false)
  // Waveform search history
  const [waveformFromValueHistory, setWaveformFromValueHistory] = useState<string[]>([])
  const [waveformToValueHistory, setWaveformToValueHistory] = useState<string[]>([])

  // Track if OPFS warning has been shown (to prevent double alert in StrictMode)
  const opfsWarningShown = useRef(false)

  // Initialize application
  useEffect(() => {
    const init = async () => {
      try {
        // Check OPFS availability first (only show warning once)
        if (!isOpfsAvailable() && !opfsWarningShown.current) {
          opfsWarningShown.current = true
          console.warn('[App] OPFS not available - using memory fallback')
          
          // Detect browser language
          const userLang = navigator.language || navigator.languages[0] || 'en'
          const isChinese = userLang.startsWith('zh')
          
          // Show warning to user based on language
          const message = isChinese
            ? '⚠️ 本地存储(OPFS)不可用\n\n' +
              '当前访问方式无法使用本地缓存功能，大量数据将存储在内存中。\n\n' +
              '建议：\n' +
              '• 使用 https:// 协议访问\n' +
              '• 或使用 localhost 访问\n\n' +
              '点击"确定"继续使用，点击"取消"查看帮助。'
            : '⚠️ Local Storage (OPFS) Unavailable\n\n' +
              'Your current access method cannot use local cache. Large amounts of data will be stored in memory.\n\n' +
              'Recommendations:\n' +
              '• Use https:// protocol\n' +
              '• Or use localhost\n\n' +
              'Click "OK" to continue, or "Cancel" for help.'
          
          const useHttps = window.confirm(message)
          if (!useHttps) {
            window.open('https://developer.mozilla.org/en-US/docs/Web/API/File_System_API/Origin_private_file_system', '_blank')
          }
        }

        // Update loading progress
        const updateProgress = (progress: number, text: string) => {
          const progressEl = document.getElementById('loading-progress')
          const barEl = document.getElementById('progress-bar-fill')
          if (progressEl) progressEl.textContent = text
          if (barEl) barEl.style.width = `${progress}%`
        }

        // Initialize WASM module (30% of loading time)
        updateProgress(10, 'Loading WASM module...')
        await initWasm()
        console.log('[App] WASM initialized')
        
        // Initialize storage layers (60% of loading time)
        updateProgress(40, 'Initializing storage...')
        await indexedDBManager.initialize()
        if (opfsManager.isSupported()) {
          await opfsManager.initialize()
        }
        
        updateProgress(80, 'Preparing application...')

        // Initialize storage layers but don't auto-connect to server
        // Server starts in disconnected state - user must manually connect
        setConnected(false)
        addMessage(`${t('messages.appInitialized')} - ${t('messages.pleaseConnect')}`)

        // Don't restore previous connection automatically
        // User can manually connect via Connect button

        setInitialized(true)
        
        // Hide initial loader after React is ready
        const loader = document.getElementById('initial-loader')
        if (loader) {
          loader.classList.add('hidden')
          // Remove from DOM after transition
          setTimeout(() => {
            loader.remove()
          }, 500)
        }
        
        // Preload WASM files in background after main UI is ready
        preloadWasmFiles()
      } catch (error) {
        console.error('Initialization error:', error)
        addMessage(`Initialization error: ${error}`)
        setInitialized(true)
        
        // Hide loader even on error
        const loader = document.getElementById('initial-loader')
        if (loader) {
          loader.classList.add('hidden')
          setTimeout(() => {
            loader.remove()
          }, 500)
        }
      }
    }

    init()
  }, [])

  // Preload WASM files in background
  const preloadWasmFiles = useCallback(async () => {
    const base = import.meta.env.BASE_URL || '/'
    const wasmFiles = [
      `${base}wasm-pkg/hwda_wasm_bg.wasm`.replace(/\/+/g, '/'),
      `${base}wasm-pkg/hwda_wasm.js`.replace(/\/+/g, '/')
    ]
    
    console.log('[App] Preloading WASM files in background...')
    
    for (const file of wasmFiles) {
      try {
        const link = document.createElement('link')
        link.rel = 'prefetch'
        link.href = file
        link.as = file.endsWith('.wasm') ? 'fetch' : 'script'
        link.crossOrigin = 'anonymous'
        document.head.appendChild(link)
        console.log(`[App] Prefetching: ${file}`)
      } catch (error) {
        console.warn(`[App] Failed to prefetch ${file}:`, error)
      }
    }
  }, [])

  // Toggle OPFS cache
  const handleToggleOpfs = useCallback(() => {
    const newValue = !opfsCacheEnabled;
    setOpfsCacheEnabled(newValue);
    setOpfsEnabled(newValue);
    // Propagate to the live worker provider so the switch takes effect immediately
    // (worker calls init_with_opfs and honors self.enable_opfs for is_cache_enabled).
    providerRef.current?.setOpfsEnabled(newValue);
    localStorage.setItem('opfs_cache_enabled', newValue.toString());
    // Constraint: prefetch requires a backing cache, so disabling OPFS forces prefetch off.
    if (!newValue) {
      setPrefetchEnabled(false);
      providerRef.current?.setPrefetchEnabled(false);
      localStorage.setItem('prefetch_enabled', 'false');
      setTimeout(() => {
        addMessage('Waveform Prefetch disabled (OPFS cache off)');
      }, 0);
    }
    // Use setTimeout to avoid circular dependency with addMessage
    setTimeout(() => {
      addMessage(`OPFS Cache ${newValue ? 'enabled' : 'disabled'}`);
    }, 0);
  }, [opfsCacheEnabled]);

  const handleToggleMemoryCache = useCallback(() => {
    const newValue = !memoryCacheEnabled;
    setMemoryCacheEnabled(newValue);  // Update React state
    setWasmMemoryCacheEnabled(newValue);  // Call WASM function
    localStorage.setItem('memory_cache_enabled', newValue.toString());
    // Constraint: prefetch requires a backing cache, so disabling Memory cache forces prefetch off.
    if (!newValue) {
      setPrefetchEnabled(false);
      providerRef.current?.setPrefetchEnabled(false);
      localStorage.setItem('prefetch_enabled', 'false');
      setTimeout(() => {
        addMessage('Waveform Prefetch disabled (Memory cache off)');
      }, 0);
    }
    // Use setTimeout to avoid circular dependency with addMessage
    setTimeout(() => {
      addMessage(`Memory Cache ${newValue ? 'enabled' : 'disabled'}`);
    }, 0);
  }, [memoryCacheEnabled]);

  const handleTogglePrefetch = useCallback(() => {
    const desired = !prefetchEnabled;
    // Constraint: prefetch can only be ON when BOTH OPFS and Memory caches are ON.
    if (desired && (!opfsCacheEnabled || !memoryCacheEnabled)) {
      setTimeout(() => {
        addMessage('Waveform Prefetch requires both OPFS and Memory cache enabled');
      }, 0);
      return;
    }
    setPrefetchEnabled(desired);
    localStorage.setItem('prefetch_enabled', desired.toString());
    console.log(`[App] Toggle Prefetch -> ${desired} (provider type: ${providerRef.current?.constructor?.name ?? 'null'})`);
    // Propagate to the live worker provider so the switch takes effect immediately
    // without recreating the whole provider (worker handles SET_PREFETCH_ENABLED).
    providerRef.current?.setPrefetchEnabled(desired);
    // Use setTimeout to avoid circular dependency with addMessage
    setTimeout(() => {
      addMessage(`Waveform Prefetch ${desired ? 'enabled' : 'disabled'}`);
    }, 0);
  }, [prefetchEnabled, opfsCacheEnabled, memoryCacheEnabled]);

  // Constraint enforcement: if either OPFS or Memory cache is off, prefetch must be off.
  // Covers the case where the initial persisted state has prefetch on but a cache off.
  useEffect(() => {
    if (!opfsCacheEnabled || !memoryCacheEnabled) {
      if (prefetchEnabled) {
        setPrefetchEnabled(false);
        providerRef.current?.setPrefetchEnabled(false);
        localStorage.setItem('prefetch_enabled', 'false');
        setTimeout(() => {
          addMessage('Waveform Prefetch disabled (requires OPFS and Memory cache)');
        }, 0);
      }
    }
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opfsCacheEnabled, memoryCacheEnabled]);

  const addMessage = useCallback((msg: string) => {
    setMessages(prev => {
      const newMessages = [...prev, `[${new Date().toLocaleTimeString()}] ${msg}`]
      // Keep only the last 100 messages
      if (newMessages.length > 100) {
        return newMessages.slice(-100)
      }
      return newMessages
    })
  }, [])

  // Surface in-page wave fallback engagements in Messages (once per
  // wave): the fallback means the service worker is not serving
  // local wave data in this browser, which is otherwise silent.
  useEffect(() => {
    setWaveFallbackListener((wave) => {
      addMessage(`Waveform "${wave}": service worker is not serving local data \u2014 using the in-page wave engine (fallback)`)
    })
    return () => setWaveFallbackListener(null)
  }, [addMessage])

  // ============================================
  // Health Check Management
  // ============================================
  
  // Start periodic health check
  const startHealthCheck = useCallback(() => {
    if (healthCheckIntervalRef.current) {
      clearInterval(healthCheckIntervalRef.current);
    }
    
    healthCheckIntervalRef.current = setInterval(async () => {
      const isHealthy = await apiService.testConnection();
      
      if (!isHealthy && connected) {
        // Server disconnected
        setConnected(false);
        addMessage('⚠️ Server disconnected');
        // Clear API service configuration so requests fail
        apiService.clearConfig();
        // Note: the currently loaded KDB and waveform stay in memory and
        // IndexedDB/OPFS, so the user can keep exploring the design offline.
      } else if (isHealthy && !connected) {
        // Server reconnected
        setConnected(true);
        addMessage('✓ Server reconnected');
      }
    }, 20000); // Check every 20 seconds
  }, [connected, addMessage]);
  
  // Stop health check
  const stopHealthCheck = useCallback(() => {
    if (healthCheckIntervalRef.current) {
      clearInterval(healthCheckIntervalRef.current);
      healthCheckIntervalRef.current = null;
    }
  }, []);
  
  // Start/stop health check based on connection state
  useEffect(() => {
    if (connected) {
      startHealthCheck();
    } else {
      stopHealthCheck();
    }
    
    return () => {
      stopHealthCheck();
    };
  }, [connected, startHealthCheck, stopHealthCheck]);

  // ============================================
  // Source Navigation History Management
  // ============================================
  
  // Add a navigation entry to the active source tab.
  // Reads activeTab from a ref to avoid stale-closure bugs when called from
  // setTimeout (the ref always has the latest value).
  const addNavigationEntry = useCallback((fileId: number, line: number, displayModuleIndex?: number) => {
    const tabId = activeTabRef.current;
    setTabs(prev => prev.map(tab => {
      if (tab.id !== tabId || tab.type !== 'source') return tab;
      
      const history = tab.navigationHistory || [];
      const pointer = tab.navigationPointer || 0;
      
      // Create new entry
      const newEntry: NavigationHistoryEntry = {
        fileId,
        line,
        timestamp: Date.now(),
        displayModuleIndex  // Store display module for context restoration
      };
      
      // Remove entries after pointer (if any)
      const newHistory = history.slice(0, pointer);
      
      // Add new entry and increment pointer
      newHistory.push(newEntry);
      
      return {
        ...tab,
        navigationHistory: newHistory,
        navigationPointer: newHistory.length
      };
    }));
  }, []);  // Uses activeTabRef.current at call time, so no dependency needed

  // ============================================
  // Unified Source Display Function
  // ============================================
  
  interface SetSourceDisplayOptions {
    displayModuleId?: number;    // Display module ID (for range lookup)
    selectedModuleId?: number;   // Selected module ID (for MenuBar info)
    startFromLine?: number;      // Line to highlight/jump to
    fileId?: number;             // File ID (fallback if displayModuleId invalid)
    addToHistory?: boolean;      // Whether to add to navigation history
    forceNewTab?: boolean;       // Always create a new source tab instead of reusing one
    displayRangeOverride?: { fileId: number; startLine: number; endLine: number };
  }
  
  // Re-calibrated jump from a compile-time (snapshot) location in a
  // project file to the live file (phase2-spec §3.5). Returns true when
  // the live jump landed; false when it must fall back to the snapshot.
  const tryLiveJump = useCallback(async (
    fileId: number, snapshotLine: number, forceNewTab = false,
    sourceContext?: Tab['projectSourceContext'],
  ): Promise<boolean> => {
    const projNow = projectService.getCurrent()
    if (!projNow?.kdbFileMap) return false
    const projFile = projNow.kdbFileMap.get(fileId)
    if (!projFile) return false
    const live = projNow.files.find(f => f.name === projFile)
    let liveContent: string | undefined
    if (live) {
      liveContent = live.content
    } else {
      const opened = projNow.explorerFiles.find(f => f.path === projFile)
      if (opened) {
        liveContent = opened.content
      } else {
        try {
          liveContent = (await projectService.openExplorerFile(projFile)).content
        } catch {
          return false
        }
      }
    }
    const snapshot = await kdbManager.getSourceFileContent(fileId)
    if (snapshot === null) return false
    const diff = getLineDiff(projFile, snapshot, liveContent)
    const liveLine = diff.mapSnapshotLine(snapshotLine)
    if (liveLine === null) return false
    openProjectFileTab(projFile, liveLine, forceNewTab, sourceContext)
    return true
  }, [])

  // Unified function to set source display
  const setSourceDisplay = useCallback(async (options: SetSourceDisplayOptions) => {
    // Live jump (§3.5): in project mode, a jump whose target file is a
    // project file lands in the live tab at the diff-recalibrated line.
    // When the target line was edited or deleted, the jump falls through
    // to the snapshot tab below and a note is shown — never a guessed line.
    if (isProjectModeGuard()) {
      let fid = options.displayRangeOverride?.fileId ?? options.fileId
      if (!options.displayRangeOverride && options.displayModuleId) {
        fid = kdbManager.getDisplayRange(options.displayModuleId)?.fileId ?? fid
      }
      if (fid) {
        const landed = await tryLiveJump(
          fid, options.startFromLine ?? 1, options.forceNewTab,
          { moduleIndex: options.selectedModuleId ?? options.displayModuleId,
            displayModuleIndex: options.displayModuleId, fileId: fid },
        )
        if (landed) return
        const projNow = projectService.getCurrent()
        if (projNow?.kdbFileMap?.has(fid)) {
          addMessage(t('project.jumpEdited'))
        }
      }
    }
    const { 
      displayModuleId, 
      selectedModuleId, 
      startFromLine = 1, 
      fileId: fallbackFileId,
      addToHistory = true 
    } = options;
    
    // Try to get display range from displayModuleId
    let displayRange = options.displayRangeOverride ?? null;
    let effectiveFileId = options.displayRangeOverride?.fileId ?? fallbackFileId;
    
    if (displayModuleId && !options.displayRangeOverride) {
      displayRange = kdbManager.getDisplayRange(displayModuleId);
      if (displayRange) {
        effectiveFileId = displayRange.fileId;
      }
    }
    
    // If displayModuleId is 0 or invalid, but fileId is provided,
    // get the file's total lines to show entire file
    if (!displayRange && effectiveFileId) {
      // Use kdbManager to get total lines directly
      const totalLines = await kdbManager.getSourceFileTotalLines(effectiveFileId);
      if (totalLines > 0) {
        displayRange = {
          fileId: effectiveFileId,
          startLine: 1,
          endLine: totalLines
        };
      }
    }
    
    // Find or create source tab. Prefer the currently active source tab so a
    // hierarchy double-click lands in the tab the user is looking at, and only
    // fall back to the first source tab when no source tab is active.
    // Project (live) tabs are never reused for a snapshot jump: they show
    // the live file, not KDB content (§3.5).
    // Tab choice (fix 7): a jump to a file that is already open focuses
    // THAT tab; otherwise the active source tab is reused — unless it is
    // a freshly created empty tab (no file/module yet), which a jump
    // must not hijack; only then is a new tab created.
    const existingSourceTab = options.forceNewTab ? undefined : (
      (effectiveFileId
        ? tabs.find(t => t.type === 'source' && !t.projectFile && t.fileId === effectiveFileId)
        : undefined) ||
      tabs.find(t => t.type === 'source' && !t.projectFile && t.id === activeTab && (t.fileId != null || t.displayModuleIndex != null)) ||
      tabs.find(t => t.type === 'source' && !t.projectFile && t.fileId != null)
    );
    
    if (existingSourceTab) {
      // Update existing tab
      setTabs(prev => prev.map(tab => {
        if (tab.id !== existingSourceTab.id) return tab;
        const updated = {
          ...tab,
          // moduleIndex: use selectedModuleId if provided, otherwise
          // displayModuleId (can be 0). When neither is provided (a
          // fileId-only jump, e.g. a constant-driver jump), PRESERVE the
          // tab's existing module context — clearing it left moduleIndex
          // undefined, which silently disabled every later word click /
          // driver trace from this tab (handleWordClick returns early
          // when moduleIndex is unset).
          moduleIndex: selectedModuleId ?? displayModuleId ?? tab.moduleIndex,
          // displayModuleIndex: use displayModuleId (can be 0 for file
          // mode); preserve the existing one when not provided.
          displayModuleIndex: displayModuleId ?? tab.displayModuleIndex,
          // fileId: store for loading file directly when displayModuleIndex is 0
          fileId: effectiveFileId,
          signalDeclarationLine: startFromLine,
          jumpSeq: (tab.jumpSeq ?? 0) + 1,
          // If display range valid, use it; otherwise undefined (show entire file)
          moduleStartLine: displayRange?.startLine,
          moduleEndLine: displayRange?.endLine,
          startFromLine1: !displayRange,  // Start from line 1 if no range
        };
        // Add to history if requested. Record BOTH the location we are leaving
        // (origin) and the destination, so the "Previous Location" button has a
        // real entry to return to. Previously only the destination was stored,
        // which left pointer === 1 and disabled the back button after a jump.
        if (addToHistory && effectiveFileId) {
          const hist = tab.navigationHistory || [];
          const ptr = tab.navigationPointer || 0;
          const newHist = hist.slice(0, ptr);
          const originFileId = tab.fileId ?? 0;
          const originLine = tab.signalDeclarationLine ?? 1;
          const originModule = tab.displayModuleIndex;
          const last = newHist[newHist.length - 1];
          if (originFileId && (!last || last.fileId !== originFileId || last.line !== originLine)) {
            newHist.push({ fileId: originFileId, line: originLine, timestamp: Date.now(), displayModuleIndex: originModule ?? undefined });
          }
          newHist.push({ fileId: effectiveFileId, line: startFromLine, timestamp: Date.now(), displayModuleIndex: displayModuleId ?? undefined });
          updated.navigationHistory = newHist;
          updated.navigationPointer = newHist.length;
        }
        return updated;
      }));
      setActiveTab(existingSourceTab.id);
    } else {
      // Create new tab
      const sourceCounter = tabCounters.current.source++
      const newId = `source-${sourceCounter}`;
      const newTab: Tab = {
        id: newId,
        label: `Source ${sourceCounter}`,
        type: 'source',
        moduleIndex: selectedModuleId ?? displayModuleId,
        displayModuleIndex: displayModuleId,
        fileId: effectiveFileId,  // Store for loading file directly when displayModuleIndex is 0
        signalDeclarationLine: startFromLine,
        jumpSeq: 1,
        moduleStartLine: displayRange?.startLine,
        moduleEndLine: displayRange?.endLine,
        startFromLine1: !displayRange,
      };
      // A freshly created tab has no prior location; record only the destination.
      if (addToHistory && effectiveFileId) {
        newTab.navigationHistory = [{ fileId: effectiveFileId as number, line: startFromLine, timestamp: Date.now(), displayModuleIndex: displayModuleId ?? undefined }];
        newTab.navigationPointer = 1;
      }
      setTabs(prev => [...prev, newTab]);
      setActiveTab(newId);
    }
    
    return { displayRange, fileId: effectiveFileId };
  }, [activeTab, tabs, addNavigationEntry]);

  // Navigate to previous location in history
  const navigatePrevious = useCallback(async () => {
    const activeTabData = tabs.find(t => t.id === activeTab);
    if (!activeTabData || activeTabData.type !== 'source') return;
    
    const pointer = activeTabData.navigationPointer || 0;
    if (pointer <= 1) return; // Can't go back if at start
    
    const newPointer = pointer - 1;
    const history = activeTabData.navigationHistory || [];
    const entry = history[newPointer - 1]; // -1 because pointer is 1-based for next insertion
    
    if (!entry) return;
    
    // Use unified function to restore source display from history
    // Must provide fileId for navigation
    await setSourceDisplay({
      displayModuleId: entry.displayModuleIndex,
      startFromLine: entry.line,
      fileId: entry.fileId,      // Required for navigation
      addToHistory: false        // Don't add to history (already in history)
    });
    
    // Update navigation pointer
    setTabs(prev => prev.map(tab => 
      tab.id === activeTab 
        ? { ...tab, navigationPointer: newPointer }
        : tab
    ));
    
    addMessage(`Navigate back to line ${entry.line}`);
  }, [activeTab, tabs, setSourceDisplay, addMessage]);

  // Navigate to next location in history
  const navigateNext = useCallback(async () => {
    const activeTabData = tabs.find(t => t.id === activeTab);
    if (!activeTabData || activeTabData.type !== 'source') return;
    
    const pointer = activeTabData.navigationPointer || 0;
    const history = activeTabData.navigationHistory || [];
    
    if (pointer >= history.length) return; // Can't go forward if at end
    
    const newPointer = pointer + 1;
    const entry = history[newPointer - 1]; // -1 because pointer is 1-based for next insertion
    
    if (!entry) return;
    
    // Use unified function to restore source display from history
    // Must provide fileId for navigation
    await setSourceDisplay({
      displayModuleId: entry.displayModuleIndex,
      startFromLine: entry.line,
      fileId: entry.fileId,      // Required for navigation
      addToHistory: false        // Don't add to history (already in history)
    });
    
    // Update navigation pointer
    setTabs(prev => prev.map(tab => 
      tab.id === activeTab 
        ? { ...tab, navigationPointer: newPointer }
        : tab
    ));
    
    addMessage(`Navigate forward to line ${entry.line}`);
  }, [activeTab, tabs, setSourceDisplay, addMessage]);

  // Check if navigation is possible
  const canNavigatePrevious = useCallback(() => {
    const activeTabData = tabs.find(t => t.id === activeTab);
    if (!activeTabData || activeTabData.type !== 'source') return false;
    const pointer = activeTabData.navigationPointer || 0;
    return pointer > 1;
  }, [activeTab, tabs]);

  const canNavigateNext = useCallback(() => {
    const activeTabData = tabs.find(t => t.id === activeTab);
    if (!activeTabData || activeTabData.type !== 'source') return false;
    const pointer = activeTabData.navigationPointer || 0;
    const history = activeTabData.navigationHistory || [];
    return pointer < history.length;
  }, [activeTab, tabs]);
  const navigateToParentInstance = useCallback(async () => {
    const sourceTab = tabs.find(t => t.id === activeTab);
    if (!sourceTab || sourceTab.type !== 'source') return;
    const context = sourceTab.projectFile ? sourceTab.projectSourceContext : sourceTab;
    const target = resolveParentInstanceSourceTarget(context?.moduleIndex, context?.displayModuleIndex);
    if (!target || target.fileId == null) return;

    const fullName = kdbManager.calculateModuleFullName(target.displayModuleId);
    const totalLines = target.displayRange
      ? target.displayRange.endLine
      : await kdbManager.getSourceFileTotalLines(target.fileId);
    const displayRange = target.displayRange ?? {
      fileId: target.fileId,
      startLine: 1,
      endLine: Math.max(totalLines, target.highlightLine),
    };
    setSelectedModuleIndex(target.displayModuleId);
    setMenuBarInfoText(fullName);
    await setSourceDisplay({
      displayModuleId: target.displayModuleId,
      selectedModuleId: target.displayModuleId,
      fileId: target.fileId,
      startFromLine: target.highlightLine,
      displayRangeOverride: displayRange,
      addToHistory: true,
    });
    addMessage(`Go up one level to ${fullName}`);
  }, [activeTab, tabs, setSourceDisplay, addMessage]);

  // ============================================
  // Bookmark Management
  // ============================================
  
  // Add bookmark at current source position or wavemark at current waveform position
  const handleAddBookmark = useCallback(async () => {
    // Check if there's an active source tab
    const activeSourceTab = tabs.find(t => t.type === 'source' && t.id === activeTab);
    const activeWaveformTab = tabs.find(t => t.type === 'waveform' && t.id === activeTab);
    
    // Handle waveform tab - create wavemark
    if (activeWaveformTab) {
      // Get current cursor position
      const cursorPosition = activeWaveformTab.cursorPosition;
      if (cursorPosition === undefined) {
        addMessage('No cursor position to create wavemark');
        return;
      }
      
      // Get expanded groups
      const groups = activeWaveformTab.groups || {};
      const expandedGroups = Object.values(groups)
        .filter(g => g.expanded)
        .map(g => g.id);
      
      // Generate wavemark name (Wavemark N)
      const existingWavemarks = activeWaveformTab.wavemarks || [];
      const wavemarkNumber = existingWavemarks.length + 1;
      const wavemarkName = `Wavemark ${wavemarkNumber}`;
      
      // Create wavemark with default color
      const newWavemark: Wavemark = {
        id: `wavemark_${Date.now()}_${Math.random().toString(36).substr(2, 9)}`,
        name: wavemarkName,
        time: cursorPosition,
        createdAt: Date.now(),
        color: '#ff6600', // Default orange color
        expandedGroups: expandedGroups,
      };
      
      // Add to tab's wavemarks
      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          wavemarks: [...(tab.wavemarks || []), newWavemark],
        } : tab
      ));
      
      addMessage(`Added wavemark: ${newWavemark.name} at time ${cursorPosition}`);
      return;
    }
    
    // Handle source tab - create bookmark
    if (!activeSourceTab) {
      addMessage('No active source or waveform tab to bookmark');
      return;
    }
    
    // Get current line and content from Monaco editor
    let lineNumber = 1;
    let lineContent = '';
    
    if (monacoEditorRef.current) {
      const editor = monacoEditorRef.current;
      const position = editor.getPosition();
      if (position) {
        lineNumber = position.lineNumber;
        // Use Monaco Editor API to get line content directly
        const model = editor.getModel();
        if (model) {
          lineContent = model.getLineContent(lineNumber).trim();
        }
      }
    } else if (activeSourceTab.signalDeclarationLine) {
      lineNumber = activeSourceTab.signalDeclarationLine;
    }
    
    // Check if line is within display range (if range is defined)
    if (activeSourceTab.moduleStartLine && activeSourceTab.moduleEndLine) {
      if (lineNumber < activeSourceTab.moduleStartLine || lineNumber > activeSourceTab.moduleEndLine) {
        addMessage(`Cannot bookmark: line ${lineNumber} is outside the current display range (${activeSourceTab.moduleStartLine}-${activeSourceTab.moduleEndLine})`);
        return;
      }
    }
    
    // Determine the context for bookmark
    // Use displayModuleIndex if available (>0), otherwise use fileId (for file mode)
    const displayModuleIndex = activeSourceTab.displayModuleIndex;
    const fileId = activeSourceTab.fileId;
    
    if (!displayModuleIndex && !fileId) {
      addMessage('Cannot bookmark: no module or file loaded');
      return;
    }
    
    // Create bookmark (name will be auto-generated as "Mark N")
    // Store displayModuleIndex as the module context for this bookmark
    // If displayModuleIndex is 0 or undefined, store 0 and fileId (file mode bookmark)
    const bookmark = bookmarkManager.addBookmark({
      moduleIndex: displayModuleIndex ?? 0,  // Store display module (0 for file mode)
      fileId: (displayModuleIndex === 0 || displayModuleIndex === undefined) ? (fileId ?? undefined) : undefined,  // Store fileId for file mode
      lineNumber: lineNumber,
      lineContent: lineContent,
    });
    
    addMessage(`Added bookmark: ${bookmark.name}`);
  }, [activeTab, tabs, addMessage]);
  
  // Handle wavemark click - jump to waveform position and restore group expansion
  const handleWavemarkClick = useCallback((wavemark: Wavemark) => {
    const activeWaveformTab = tabs.find(t => t.type === 'waveform' && t.id === activeTab);
    if (!activeWaveformTab) return;
    
    // Center the viewport on the wavemark time
    const timeSpan = activeWaveformTab.viewport 
      ? activeWaveformTab.viewport.timeEnd - activeWaveformTab.viewport.timeStart 
      : 1000;
    const newViewport = {
      timeStart: wavemark.time - timeSpan / 2,
      timeEnd: wavemark.time + timeSpan / 2,
    };
    
    // Update groups expansion state
    const groups = activeWaveformTab.groups || {};
    const updatedGroups = Object.entries(groups).reduce((acc, [id, group]) => {
      acc[id] = {
        ...group,
        expanded: wavemark.expandedGroups.includes(id),
      };
      return acc;
    }, {} as Record<string, typeof groups[string]>);
    
    // Update tab with new viewport, cursor position, and group states
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? {
        ...tab,
        viewport: newViewport,
        cursorPosition: wavemark.time,
        groups: updatedGroups,
      } : tab
    ));
    
    addMessage(`Jump to wavemark: ${wavemark.name} at time ${wavemark.time}`);
  }, [activeTab, tabs, addMessage]);
  
  // Handle wavemark delete
  const handleWavemarkDelete = useCallback((wavemarkId: string) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? {
        ...tab,
        wavemarks: (tab.wavemarks || []).filter(w => w.id !== wavemarkId),
      } : tab
    ));
    addMessage('Wavemark deleted');
  }, [activeTab, addMessage]);
  
  // Handle wavemark rename
  const handleWavemarkRename = useCallback((wavemarkId: string, newName: string) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? {
        ...tab,
        wavemarks: (tab.wavemarks || []).map(w =>
          w.id === wavemarkId ? { ...w, name: newName } : w
        ),
      } : tab
    ));
  }, [activeTab]);
  
  // Handle wavemark color change
  const handleWavemarkColorChange = useCallback((wavemarkId: string, newColor: string) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? {
        ...tab,
        wavemarks: (tab.wavemarks || []).map(w =>
          w.id === wavemarkId ? { ...w, color: newColor as import('./types/wavemark').WavemarkColor } : w
        ),
      } : tab
    ));
  }, [activeTab]);
  
  // Handle wavemark expanded groups change
  const handleWavemarkGroupsChange = useCallback((wavemarkId: string, newGroups: string[]) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? {
        ...tab,
        wavemarks: (tab.wavemarks || []).map(w =>
          w.id === wavemarkId ? { ...w, expandedGroups: newGroups } : w
        ),
      } : tab
    ));
  }, [activeTab]);

  // ============================================
  // Search Functionality
  // ============================================

  // Subscribe to search manager updates
  useEffect(() => {
    const unsubscribe = searchManager.subscribe(() => {
      setSearchResults(searchManager.getSearchResults());
      setSearchHistory(searchManager.getSearchHistory().map(h => h.pattern));
    });

    return () => {
      unsubscribe();
    };
  }, []);

  // Execute search
  const handleSearchExecute = useCallback(async () => {
    if (!searchPattern.trim()) {
      addMessage('Please enter a search pattern');
      return;
    }

    // Check if in hierarchy search mode (no tabs or source tab active)
    const isHierarchyMode = tabs.length === 0 || activeTabData?.type === 'source';

    if (!isHierarchyMode) {
      addMessage('Hierarchy search is only available when no tabs are open or a source tab is active');
      return;
    }

    // Get selected hierarchy node as starting point
    const startModuleIndex = selectedModuleIndex || 0;

    if (startModuleIndex === 0) {
      addMessage('Please select a module in the hierarchy panel as the search starting point');
      return;
    }

    setIsSearching(true);

    // Create cancel token
    const cancelToken = new CancelToken();
    cancelTokenRef.current = cancelToken;

    try {
      addMessage(`Starting search for "${searchPattern}"...`);

      // Perform search with async batching
      const results = await performHierarchySearch({
        pattern: searchPattern,
        isSignalSearch: searchSignals,
        startModuleIndex,
        maxResults: 100,
        shouldCancel: () => cancelToken.isCancelled,
      });

      if (cancelToken.isCancelled) {
        addMessage('Search cancelled');
        setIsSearching(false);
        return;
      }

      // Create search result group
      const resultGroup = {
        id: `search_${Date.now()}`,
        pattern: searchPattern,
        timestamp: Date.now(),
        isSignalSearch: searchSignals,
        resultCount: results.length,
        results: results,
      };

      // Add to search manager
      searchManager.addSearchResult(resultGroup);
      searchManager.addToHistory(searchPattern, searchSignals);

      // Update state
      setSearchResults(searchManager.getSearchResults());
      setSearchHistory(searchManager.getSearchHistory().map(h => h.pattern));

      addMessage(`Search completed: found ${results.length} results for "${searchPattern}"`);
    } catch (error) {
      addMessage(`Search error: ${error instanceof Error ? error.message : 'Unknown error'}`);
    } finally {
      setIsSearching(false);
      cancelTokenRef.current = null;
    }
  }, [searchPattern, searchSignals, tabs.length, activeTabData?.type, selectedModuleIndex, addMessage]);

  // Cancel search
  const handleSearchCancel = useCallback(() => {
    cancelTokenRef.current?.cancel();
  }, []);

  // Handle search result click (double click)
  const handleSearchResultClick = useCallback(async (result: SearchResultItem) => {
    if (result.type === 'module') {
      // For instance: 
      // - displayModuleId = parent module (for grey out)
      // - selectedModuleId = result module
      // - startFromLine & fileId = result module's definition
      const moduleInfo = kdbManager.getModuleById(result.globalId);
      if (!moduleInfo) {
        addMessage(`Module not found: ${result.fullName}`);
        return;
      }

      const definition = moduleInfo.definition;
      const fileId = definition?.fileId;
      const lineNumber = definition?.startLine; // Use startLine for module definition start

      if (!fileId) {
        addMessage(`No definition file found for module: ${result.fullName}`);
        return;
      }

      // Set parent as display module, result as selected module
      await setSourceDisplay({
        displayModuleId: result.parentModuleIndex || result.globalId,
        selectedModuleId: result.globalId,
        startFromLine: lineNumber,
        fileId: fileId,
        addToHistory: true,
      });
      addMessage(`Jump to module: ${result.fullName} (line ${lineNumber})`);
    } else if (result.type === 'signal') {
      // For signal: 
      // - displayModuleId = parent module (correct)
      // - selectedModuleId = parent module (correct)
      // - startFromLine & fileId = from signal.declaration (same as driver)
      const signal = await kdbManager.buildSignal(result.globalId);
      if (!signal) {
        addMessage(`Signal not found: ${result.fullName}`);
        return;
      }

      // Get parent module info
      const parentModuleId = signal.parentModuleId;
      const parentModule = kdbManager.getModuleById(parentModuleId);

      if (!parentModule) {
        addMessage(`Parent module not found for signal: ${signal.name}`);
        return;
      }

      // Get file ID and line from signal.declaration (same as driver)
      const signalDef = signal.declaration;
      const fileId = signalDef?.fileId;
      const lineNumber = signalDef?.line;

      if (!fileId) {
        addMessage(`File not found for signal: ${signal.name}`);
        return;
      }

      // Set parent module as display module and jump to signal declaration
      await setSourceDisplay({
        displayModuleId: parentModuleId,
        selectedModuleId: parentModuleId,
        startFromLine: lineNumber,
        fileId: fileId,
        addToHistory: true,
      });
      addMessage(`Jump to signal: ${signal.name} (line ${lineNumber})`);
    }
  }, [setSourceDisplay, addMessage]);

  // Handle search result delete
  const handleSearchResultDelete = useCallback((searchId: string) => {
    searchManager.deleteSearchResult(searchId);
    setSearchResults(searchManager.getSearchResults());
  }, []);

  // Handle bookmark click - jump to source
  const handleBookmarkClick = useCallback(async (bookmark: Bookmark) => {
    // Use stored moduleIndex from bookmark as both selected and display module
    const moduleIndex = bookmark.moduleIndex;
    
    // If moduleIndex is 0, it's a file mode bookmark, use fileId
    const isFileMode = moduleIndex === 0;
    
    // Use unified function to set source display
    await setSourceDisplay({
      displayModuleId: moduleIndex,  // 0 for file mode
      selectedModuleId: moduleIndex,
      startFromLine: bookmark.lineNumber,
      fileId: isFileMode ? bookmark.fileId : undefined,  // Provide fileId for file mode
      addToHistory: true
    });
    
    addMessage(`Jump to bookmark: ${bookmark.name}`);
  }, [setSourceDisplay, addMessage]);

  // Handle driver click - jump to driver signal location
  const handleDriverClick = useCallback(async (driver: { signalGlobalId: number; line: number; fileId?: number }) => {
    // Constant/unknown driver (driverSignalGlobalId === 0, e.g. `sig <= '0`):
    // there is no driver signal — global id 0 is an unrelated real signal and
    // must not be resolved. The assignment lives in the target signal's own
    // file, which the caller supplies as fileId.
    if (driver.signalGlobalId === 0) {
      if (driver.fileId) {
        await setSourceDisplay({
          fileId: driver.fileId,
          startFromLine: driver.line,
          addToHistory: true
        });
        addMessage(`Jump to driver: constant assignment (line ${driver.line})`);
      } else {
        addMessage(`Driver is a constant assignment (line ${driver.line})`);
      }
      return;
    }
    // Build the driver signal to get its information
    const signal = await kdbManager.buildSignal(driver.signalGlobalId);
    if (!signal) {
      addMessage(`Driver signal not found: ${driver.signalGlobalId}`);
      return;
    }
    
    // Get the parent module of the driver signal
    const parentModuleId = signal.parentModuleId;
    const parentModule = kdbManager.getModuleById(parentModuleId);
    
    if (!parentModule) {
      addMessage(`Parent module not found for driver signal: ${signal.name}`);
      return;
    }
    
    // Get file ID from parent module or use provided fileId
    const fileId = driver.fileId || parentModule.definition?.fileId;
    
    if (!fileId) {
      addMessage(`File not found for driver signal: ${signal.name}`);
      return;
    }
    
    // Use unified function to set source display
    // Display module is the driver's parent module
    await setSourceDisplay({
      displayModuleId: parentModuleId,
      selectedModuleId: parentModuleId,
      startFromLine: driver.line,
      fileId: fileId,
      addToHistory: true
    });
    
    addMessage(`Jump to driver: ${signal.name} (line ${driver.line})`);
  }, [setSourceDisplay, addMessage]);

  // ============================================
  // File Change Detection
  // ============================================

  // Manual refresh check - check if current KDB or waveform has changed
  const handleRefreshCheck = useCallback(async () => {
    addMessage('Checking for file changes...');
    
    let kdbChanged = false;
    let waveChanged = false;
    
    // Check KDB
    if (currentKdbName && currentKdbChecksum) {
      const kdbResult = await apiService.checkKdbChanged(currentKdbName, currentKdbChecksum);
      if (kdbResult.status === 'changed') {
        addMessage(`⚠️ KDB "${currentKdbName}" has changed on server!`);
        kdbChanged = true;
      } else if (kdbResult.status === 'unchanged') {
        addMessage(`✓ KDB "${currentKdbName}" is up to date`);
      } else {
        addMessage(`⚠️ Could not verify KDB "${currentKdbName}" freshness (server unreachable?)`);
      }
    } else if (currentKdbName) {
      addMessage(`ℹ️ KDB "${currentKdbName}" loaded (no checksum stored)`);
    }
    
    // Check Waveform
    if (currentWaveName && currentWaveChecksum) {
      const waveResult = await apiService.checkWaveformChanged(currentWaveName, currentWaveChecksum);
      if (waveResult.status === 'changed') {
        addMessage(`⚠️ Waveform "${currentWaveName}" has changed on server!`);
        waveChanged = true;
      } else if (waveResult.status === 'unchanged') {
        addMessage(`✓ Waveform "${currentWaveName}" is up to date`);
      } else {
        addMessage(`⚠️ Could not verify waveform "${currentWaveName}" freshness (server unreachable?)`);
      }
    } else if (currentWaveName) {
      addMessage(`ℹ️ Waveform "${currentWaveName}" loaded (no checksum stored)`);
    }
    
    const hasChanges = kdbChanged || waveChanged;
    
    if (!currentKdbName && !currentWaveName) {
      addMessage('ℹ️ No KDB or waveform currently loaded');
    } else if (!hasChanges && (currentKdbName || currentWaveName)) {
      addMessage('✓ All files are up to date');
    }
    
    // Return detailed change info
    return { hasChanges, kdbChanged, waveChanged };
  }, [currentKdbName, currentKdbChecksum, currentWaveName, currentWaveChecksum, addMessage]);

  // Toggle auto check
  const handleToggleAutoCheck = useCallback(() => {
    setAutoCheckEnabled(prev => {
      const newValue = !prev;
      if (newValue) {
        addMessage('Auto check enabled (checking every 5 seconds)');
      } else {
        addMessage('Auto check disabled');
      }
      return newValue;
    });
  }, [addMessage]);

  // Auto check effect
  useEffect(() => {
    if (autoCheckEnabled) {
      // Start auto check interval (5 seconds)
      autoCheckIntervalRef.current = setInterval(async () => {
        const result = await handleRefreshCheck();
        if (result.hasChanges) {
          // Show confirmation dialog
          setPendingFileChanges({
            kdbChanged: result.kdbChanged,
            waveChanged: result.waveChanged,
          });
          setShowFileChangeDialog(true);
        }
      }, 5000); // 5 seconds
      
      return () => {
        if (autoCheckIntervalRef.current) {
          clearInterval(autoCheckIntervalRef.current);
          autoCheckIntervalRef.current = null;
        }
      };
    } else {
      // Clear interval when disabled
      if (autoCheckIntervalRef.current) {
        clearInterval(autoCheckIntervalRef.current);
        autoCheckIntervalRef.current = null;
      }
    }
  }, [autoCheckEnabled, handleRefreshCheck, addMessage, currentKdbName, currentWaveName]);

  // Manual refresh check wrapper - shows dialog if changes detected
  const handleManualRefreshCheck = useCallback(async () => {
    const result = await handleRefreshCheck();
    if (result.hasChanges) {
      setPendingFileChanges({
        kdbChanged: result.kdbChanged,
        waveChanged: result.waveChanged,
      });
      setShowFileChangeDialog(true);
    }
  }, [handleRefreshCheck]);

  // Handle reload KDB
  const handleReloadKdb = useCallback(async () => {
    setShowFileChangeDialog(false);
    if (currentKdbName) {
      addMessage(`Reloading KDB: ${currentKdbName}...`);
      // Clear current KDB data
      await kdbManager.clear();
      setKdbLoaded(false);
      setCurrentKdbChecksum(null);
      // Reload KDB (don't show wave dialog since this is a reload)
      await handleKdbSelect(currentKdbName, false);
    }
  }, [currentKdbName, addMessage]);

  // Handle reload waveform
  const handleReloadWave = useCallback(async () => {
    setShowFileChangeDialog(false);
    if (currentWaveName) {
      addMessage(`Reloading waveform: ${currentWaveName}...`);
      // Clear current waveform data
      waveManager.clear();
      setCurrentWaveform(null);
      setCurrentWaveChecksum(null);
      // Reload waveform
      await handleWaveSelect(currentWaveName);
    }
  }, [currentWaveName, addMessage]);

  // Handle reload both
  const handleReloadBoth = useCallback(async () => {
    setShowFileChangeDialog(false);
    if (currentKdbName) {
      await handleReloadKdb();
    }
    if (currentWaveName) {
      await handleReloadWave();
    }
  }, [currentKdbName, currentWaveName, handleReloadKdb, handleReloadWave]);

  // Load waveform list from server
  const loadWaveformList = async () => {
    const waves = await waveManager.fetchWaveformList()
    setWaveforms(waves)
    if (waves.length > 0) {
      const firstWaveName = waves[0].name
      // The waveform list does not include the FST timescale or end time.
      // Auto-selection must query the FST server for the newly selected file,
      // just like the explicit waveform-load path does.
      try {
        const infoResponse = await apiService.getWaveformInfo(firstWaveName)
        const waveInfo = infoResponse.status === 'success'
          ? infoResponse.data?.wave_info
          : undefined
        if (waveInfo && Number.isFinite(waveInfo.end_time)) {
          const parsed = parseTimeUnitStr(waveInfo.time_unit)
          setCurrentWaveTimeUnit(parsed.unitEnum)
          setCurrentWaveEndTime(waveInfo.end_time)
          setCurrentWaveDisplayUnitPerLoD0(1)
          console.log(`[App] Auto-selected waveform timing from server: ${waveInfo.time_unit}, end=${waveInfo.end_time}`)
        } else {
          console.warn(`[App] No timing metadata returned for auto-selected waveform "${firstWaveName}"`)
        }
      } catch (error) {
        console.error(`[App] Failed to fetch timing metadata for auto-selected waveform "${firstWaveName}":`, error)
      }
      waveManager.setCurrentWaveform(firstWaveName)
      setCurrentWaveform(firstWaveName)
      addMessage(`Loaded ${waves.length} waveform(s)`)
    }
  }

  const handleConnect = async (host: string, port: number) => {
    apiService.configure({ host, port, useHttps: false })
    const isConnected = await apiService.testConnection()
    setConnected(isConnected)

    if (isConnected) {
      setServerUrl(apiService.getBaseUrl())
      localStorage.setItem('serverConfig', JSON.stringify({ host, port, useHttps: false }))
      addMessage(`Connected to server at ${host}:${port}${apiService.isStaticMode() ? ' (static mode: waveforms are served locally)' : ''}`)

      // Load waveform list first
      await loadWaveformList()

      // Show KDB selection dialog
      setShowKdbSelectionDialog(true)
    } else {
      addMessage(`Failed to connect to ${host}:${port}`)
    }
  }

  // Handle KDB selection
  // Section 23.3: after a KDB load, keep only the bookmarks that still
  // match the newly loaded KDB (module exists, line inside the module's
  // display range, stored line content equals the new source line).
  // Delete the rest and warn in the MessageWindow.
  const validateBookmarksForCurrentKdb = async () => {
    const existing = bookmarkManager.getBookmarks()
    if (!existing.length) return
    const removed: string[] = []
    for (const b of existing) {
      let ok = false
      try {
        if (b.moduleIndex > 0) {
          const range = kdbManager.getDisplayRange(b.moduleIndex)
          if (range && b.lineNumber >= range.startLine && b.lineNumber <= range.endLine) {
            const content = await kdbManager.getSourceFileContent(range.fileId)
            const line = content?.split('\n')[b.lineNumber - 1]
            ok = line !== undefined && line.trim() === b.lineContent.trim()
          }
        } else if (b.fileId !== undefined) {
          const info = await kdbManager.getSourceFileInfo(b.fileId)
          if (info) {
            const content = await kdbManager.getSourceFileContent(b.fileId)
            const line = content?.split('\n')[b.lineNumber - 1]
            ok = line !== undefined && line.trim() === b.lineContent.trim()
          }
        }
      } catch { ok = false }
      if (!ok) {
        bookmarkManager.deleteBookmark(b.id)
        removed.push(b.name)
      }
    }
    if (removed.length) {
      addMessage(`Bookmarks removed (${removed.length}) - they do not match the newly loaded KDB: ${removed.join(', ')}`)
    }
  }

  const handleKdbSelect = async (kdbName: string, showWaveDialog: boolean = true) => {
    setShowKdbSelectionDialog(false)
    
    // If a KDB is already loaded, clear it first
    if (kdbLoaded || currentKdbName) {
      addMessage(`Closing previous KDB: ${currentKdbName || 'unknown'}...`);
      await kdbManager.clear();
      setKdbLoaded(false);
      setCurrentKdbName(null);
      setCurrentKdbChecksum(null);
      setSelectedModuleIndex(null);
      
      // Close all source and waveform tabs
      setTabs(prev => {
        const remainingTabs = prev.filter(tab => tab.type !== 'source' && tab.type !== 'waveform');
        if (remainingTabs.length > 0 && !remainingTabs.find(t => t.id === activeTab)) {
          setActiveTab(remainingTabs[0].id);
        } else if (remainingTabs.length === 0) {
          setActiveTab('');
        }
        return remainingTabs;
      });
      
      // Clear waveform state too
      waveManager.clear();
      setCurrentWaveform(null);
      setCurrentWaveName(null);
      setCurrentWaveChecksum(null);
      setWaveforms([]);
      
      addMessage('Previous KDB closed');
    }
    
    addMessage(`Loading KDB: ${kdbName}`)
    
    // Get KDB info first (basic info from server)
    const kdbInfo = await apiService.getKdbInfo(kdbName)
    if (kdbInfo.status === 'success' && kdbInfo.data?.kdb_info) {
      const info = kdbInfo.data.kdb_info
      addMessage(`KDB File: ${info.design_name}, Size: ${formatBytes(info.file_size)}`)
    }
    
    // Get checksum from list API
    const listResponse = await apiService.getKdbList()
    let kdbChecksum: string | null = null
    if (listResponse.status === 'success' && listResponse.data?.kdbs) {
      const serverKdb = listResponse.data.kdbs.find(k => k.name === kdbName)
      if (serverKdb) {
        kdbChecksum = serverKdb.checksum
      }
    }
    
    addMessage(`Starting KDB download...`)
    
    // Download KDB with progress
    let lastStorePercent = -1
    let lastStoreStep = -1
    const success = await kdbManager.downloadAndLoadKdb(
      kdbName,
      (downloaded, total, phase, message) => {
        // During the "storing"/unpacking phase, loaded/total are the discrete
        // step index / step count (e.g. 4 / 6) and message already reads
        // "Step X/N: ...". Surface each step so the user can see which stage of
        // unpacking to local storage is running.
        if (phase === 'storing') {
          // WASM step messages read "Step X/N: ..." and carry the step index in
          // `downloaded`. Ignore the worker's generic "Decompressing and
          // storing..." filler so we don't log duplicate lines.
          if (message && message.startsWith('Step') && total > 0) {
            const label = `Unpacking KDB: ${message}`
            const step = downloaded
            setMessages(prev => {
              const last = prev.length > 0 ? prev[prev.length - 1] : ''
              const isUnpack = last.includes('Unpacking KDB:')
              // Same step -> this is live sub-progress: replace the last line
              // in place so the user sees it advance without scrolling spam.
              if (isUnpack && step === lastStoreStep) {
                const updated = prev.slice()
                updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] ${label}`
                return updated
              }
              // Different step -> append a new line. Never rewrite the previous
              // step's line, so each "Unpacking KDB" step keeps its own message
              // and the steps don't overwrite each other. (Step 4's final "X/X"
              // count is emitted by the WASM at the end of its loop, so it
              // completes on its own without the next step touching it.)
              const next = [...prev, `[${new Date().toLocaleTimeString()}] ${label}`]
              return next.length > 100 ? next.slice(-100) : next
            })
            lastStoreStep = step
          }
          return
        }
        // Download phase: report by percent, updating a single line in place
        // so the user sees live progress without the log filling with one
        // line per 10%.
        const percent = Math.round((downloaded / total) * 100)
        if (percent !== lastStorePercent) {
          lastStorePercent = percent
          setMessages(prev => {
            const last = prev.length > 0 ? prev[prev.length - 1] : ''
            // Same dynamic download line -> replace it in place so it advances
            // live instead of appending a new line each tick.
            if (last.includes('Downloading KDB:')) {
              const updated = prev.slice()
              updated[updated.length - 1] = `[${new Date().toLocaleTimeString()}] Downloading KDB: ${percent}%`
              return updated
            }
            const next = [...prev, `[${new Date().toLocaleTimeString()}] Downloading KDB: ${percent}%`]
            return next.length > 100 ? next.slice(-100) : next
          })
        }
      }
    )
    
    if (success) {
      setKdbLoaded(true)
      setCurrentKdbName(kdbName)
      setCurrentKdbChecksum(kdbChecksum)
      localStorage.setItem('currentKdbId', kdbName)

      // 23.3: prune bookmarks that do not match the new KDB
      await validateBookmarksForCurrentKdb()
      
      // Get parsed KDB details (real data after WASM parsing)
      const designName = await kdbManager.getDesignName()
      const header = await kdbManager.getHeader()
      
      addMessage(`✓ KDB parsed successfully`)
      addMessage(`  Design Name: ${designName}`)
      if (header) {
        addMessage(`  Version: ${header.version}`)
        addMessage(`  Created: ${header.createdAt}`)
      }
      
      // Force refresh of components
      setSelectedModuleIndex(null)
      
      // Show waveform selection dialog only for initial load (not reload)
      if (showWaveDialog) {
        setShowWaveSelectionDialog(true)
      }
    } else {
      addMessage('✗ Failed to load KDB')
      addMessage('  Please check browser console for detailed error information')
    }
    return success
  }

  // Open a KDB that is already cached in local IDB/OPFS (no server download)
  const handleOpenCachedKdb = async (kdbId: string) => {
    setShowCachedKdbDialog(false)

    // Close any previously loaded KDB first (mirrors handleKdbSelect).
    if (kdbLoaded || currentKdbName) {
      addMessage(`Closing previous KDB: ${currentKdbName || 'unknown'}...`)
      await kdbManager.clear()
      setKdbLoaded(false)
      setCurrentKdbName(null)
      setCurrentKdbChecksum(null)
      setSelectedModuleIndex(null)
      setTabs(prev => {
        const remainingTabs = prev.filter(tab => tab.type !== 'source' && tab.type !== 'waveform')
        if (remainingTabs.length > 0 && !remainingTabs.find(t => t.id === activeTab)) {
          setActiveTab(remainingTabs[0].id)
        } else if (remainingTabs.length === 0) {
          setActiveTab('')
        }
        return remainingTabs
      })
      waveManager.clear()
      setCurrentWaveform(null)
      setCurrentWaveName(null)
      setCurrentWaveChecksum(null)
      setWaveforms([])
      addMessage('Previous KDB closed')
    }

    addMessage(`Opening cached KDB: ${kdbId}`)

    const success = await kdbManager.openCachedKdb(kdbId)

    if (success) {
      setKdbLoaded(true)

      // 23.3: prune bookmarks that do not match the new KDB
      await validateBookmarksForCurrentKdb()

      const designName = await kdbManager.getDesignName()
      const header = await kdbManager.getHeader()
      // Show the design name (project title) as the KDB name, falling back to
      // the id when no project name was recorded.
      setCurrentKdbName(designName && designName !== kdbId ? designName : kdbId)
      setCurrentKdbChecksum(null)
      localStorage.setItem('currentKdbId', kdbId)

      addMessage(`✓ Cached KDB opened successfully`)
      addMessage(`  Design Name: ${designName}`)
      if (header) {
        addMessage(`  Version: ${header.version}`)
        addMessage(`  Created: ${header.createdAt}`)
      }

      setSelectedModuleIndex(null)

      // Waveforms are server-side; offer the wave selection dialog on open.
      setShowWaveSelectionDialog(true)
    } else {
      addMessage('✗ Failed to open cached KDB')
      addMessage('  The KDB may not be stored locally — open it from the server instead')
    }
  }

  // Handle waveform selection
  // Supports optional custom time range from user
  // Load a waveform from a direct URL (mirrors the KDB URL
  // flow): download it into OPFS as a locally served wave, then
  // open it by name.
  const handleLoadWaveFromUrl = async (url: string) => {
    if (!guardWaveLoad({ projectOriginated: false })) {
      addMessage('Project mode: external waveforms cannot be opened while a project is open')
      setShowWaveUrlDialog(false)
      return
    }
    setShowWaveUrlDialog(false)
    try {
      const stem = await importWaveFromUrl(url, (d, t) =>
        handleWaveDownloadProgress(url.split('/').pop() || url, d, t))
      await handleWaveSelect(stem)
    } catch (err) {
      console.error('[App] Failed to load waveform from URL:', err)
      addMessage(`Failed to load waveform from URL: ${url}`)
    }
  }

  // Open a waveform from a local file picked from disk: the file
  // is registered as a Blob-sourced local wave (no copy is made)
  // and then opened by name like any other waveform.
  const handleOpenLocalWaveFile = async (file: File, projectOriginated = false) => {
    if (!guardWaveLoad({ projectOriginated })) {
      addMessage('Project mode: external waveforms cannot be opened while a project is open')
      return
    }
    try {
      const stem = await registerLocalBlobWave(file)
      projectWaveBypassRef.current = projectOriginated
      await handleWaveSelect(stem)
    } catch (err) {
      console.error('[App] Failed to open local waveform file:', err)
      addMessage(`Failed to open local waveform file: ${file.name}`)
      setShowWaveSelectionDialog(false)
    }
  }

  const handleWaveSelect = async (waveName: string, customRange?: { start: number; end: number }, serveLocally?: boolean) => {
    const originated = projectWaveBypassRef.current
    projectWaveBypassRef.current = false
    if (!guardWaveLoad({ projectOriginated: originated })) {
      addMessage('Project mode: external waveforms cannot be opened while a project is open')
      setShowWaveSelectionDialog(false)
      return
    }
    setShowWaveSelectionDialog(false)
    if (serveLocally !== undefined) {
      try {
        await setWaveServedLocally(waveName, serveLocally, (d, t) =>
          handleWaveDownloadProgress(waveName, d, t))
      } catch (err) {
        console.error('[App] Failed to set local wave serving:', err)
        addMessage(`Failed to import waveform ${waveName} for local serving; using the remote server`)
      }
    }
    waveManager.setCurrentWaveform(waveName)
    setCurrentWaveform(waveName)
    
    if (customRange) {
      addMessage(`Selected waveform: ${waveName} (custom range: ${customRange.start}-${customRange.end} fs)`)
    } else {
      addMessage(`Selected waveform: ${waveName}`)
    }

    // Get checksum and modified_time from list API
    const listResponse = await apiService.getWaveformList()
    let waveChecksum: string | null = null
    let waveTimeStamp = 0; // Default timestamp for CDN cache
    if (listResponse.status === 'success' && listResponse.data?.waves) {
      const serverWave = listResponse.data.waves.find(w => w.name === waveName)
      if (serverWave) {
        waveChecksum = serverWave.checksum
        waveTimeStamp = serverWave.modified_time || 0
        console.log(`[App] From list API: checksum=${waveChecksum}, modified_time=${waveTimeStamp}`)
      }
    }

    // Get waveform detailed info (time_unit, start_time, end_time)
    let waveTimeUnit = 2; // Default to ns
    let waveEndTime = 1000000; // Default max time
    let displayUnitPerLoD0Unit = 1; // Default

    try {
      const infoResponse = await apiService.getWaveformInfo(waveName)
      if (infoResponse.status === 'success' && infoResponse.data?.wave_info) {
        const waveInfo = infoResponse.data.wave_info
        console.log('[App] Waveform info:', waveInfo)

        // Parse time_unit to get unit enum
        const parsed = parseTimeUnitStr(waveInfo.time_unit)
        waveTimeUnit = parsed.unitEnum
        console.log(`[App] Time unit: ${waveInfo.time_unit} -> enum ${waveTimeUnit}`)

        // LoD0Unit = time_unit ( server's time unit )
        // waveInfo.end_time is already in time_unit units (LoD0 units)
        // No conversion needed - internal time is always in LoD0 units
        waveEndTime = waveInfo.end_time
        console.log(`[App] End time: ${waveEndTime} ${parsed.unit} (LoD0 units)`)

        // Set DisplayUnitPerLoD0Unit to 1
        // 1 DisplayUnit = 1 LoD0Unit = time_unit
        displayUnitPerLoD0Unit = 1
        console.log(`[App] DisplayUnitPerLoD0Unit: ${displayUnitPerLoD0Unit}`)
      }
    } catch (error) {
      console.error('[App] Failed to get waveform info:', error)
    }

    // A locally registered wave (picked file / fresh simulation)
    // has no server modified_time; use its registration
    // generation as the cache key so re-running a simulation
    // recreates the provider instead of serving cached tiles.
    const localGeneration = getWaveGeneration(waveName)
    if (localGeneration > 0) {
      waveTimeStamp = localGeneration
    }

    // Re-selecting the wave that is already open (a re-run
    // simulation, a manual reload) refreshes its data in place:
    // the waveform tabs stay open and re-render from the
    // recreated provider. Only a different wave closes them.
    const isRefresh = currentWaveNameRef.current === waveName
    if (!isRefresh) {
      // Close all waveform tabs before loading new waveform
      setTabs(prev => prev.filter(tab => tab.type !== 'waveform'))
      if (tabsRef.current.some(tab => tab.type === 'waveform')) {
        addMessage('Closed all waveform tabs for new waveform')
      }
    } else if (waveTimeStamp !== currentWaveTimeStampRef.current && waveTimeStamp !== 0) {
      // Same wave, new version: persisted tiles are keyed by
      // name only, so drop them before the new provider reads.
      void opfsDeleteWaveCache(waveName)
    }
    if (isRefresh && !customRange) {
      // The refreshed data may end earlier or later than the
      // version the open wave tabs were created against (debug
      // halt snapshot vs final dump). Their saved range must
      // follow the actual data end, or full-range view draws
      // the last value extended past the data. A viewport that
      // showed the full old range follows to the full new
      // range; a zoomed viewport keeps its span, clamped into
      // the new range; the cursor clamps likewise.
      setTabs(prev => prev.map(tab => {
        if (tab.type !== 'waveform' || !tab.waveformRange) return tab
        const oldRange = tab.waveformRange
        const newRange = { start: oldRange.start, end: waveEndTime }
        if (newRange.end === oldRange.end) return tab
        let viewport = tab.viewport
        if (viewport) {
          const span = viewport.timeEnd - viewport.timeStart
          const wasFull = viewport.timeStart <= oldRange.start + 1 &&
            viewport.timeEnd >= oldRange.end - 1
          if (wasFull) {
            viewport = { timeStart: newRange.start, timeEnd: newRange.end }
          } else if (viewport.timeEnd > newRange.end) {
            const timeEnd = newRange.end
            viewport = { timeStart: Math.max(newRange.start, timeEnd - span), timeEnd }
          } else if (viewport.timeStart < newRange.start) {
            viewport = { timeStart: newRange.start, timeEnd: Math.min(newRange.end, newRange.start + span) }
          }
        }
        const cursorPosition = tab.cursorPosition !== undefined
          ? Math.max(newRange.start, Math.min(newRange.end, tab.cursorPosition))
          : tab.cursorPosition
        return { ...tab, waveformRange: newRange, viewport, cursorPosition }
      }))
    }

    setCurrentWaveName(waveName)
    setCurrentWaveChecksum(waveChecksum)
    setCurrentWaveTimeStamp(waveTimeStamp)  // Set waveform modification timestamp
    setCurrentWaveSignalPrefix('')  // Clear previous local prefix
    setCurrentWaveSignalServerPrefix('')  // Clear previous server prefix
    setCurrentWaveSignalSpaceBeforeBracket(false)  // Clear previous space setting

    // Discover the server signal-name form once per waveform, so that
    // consumers which never add a signal to a waveform tab (source
    // annotation, waveform search) also fetch with the right names.
    // Previously this discovery happened only inside the add-signal
    // flow, and a cold annotation fetched raw local names -> the
    // server 404'd every tile and the expansion showed 'No data
    // fetched' (P2-K2). Best-effort: on failure the defaults stay and
    // the add-signal flow re-discovers as before.
    void (async () => {
      try {
        // No connection gate: for a locally served wave the
        // lookups below are answered by the in-page fallback, and
        // the discovered name form is exactly what the waveform
        // window needs to fetch tiles. (When truly unreachable
        // the lookups fail and the defaults stay, as before.)
        const tops = await kdbManager.getTopLevelModules()
        for (const top of tops) {
          const sigs = await kdbManager.getModuleSignals(top.id)
          if (!sigs.length) continue
          const sample = sigs.find(s => s.fullName.includes('[')) ?? sigs[0]
          const r = await tryFindSignalWithPrefixRemoval(waveName, sample.fullName)
          if (r.found && !r.multipleServerPrefixes && r.serverPrefix !== undefined) {
            setCurrentWaveSignalPrefix(r.localPrefix ?? '')
            setCurrentWaveSignalServerPrefix(r.serverPrefix)
            setCurrentWaveSignalSpaceBeforeBracket(r.spaceBeforeBracket ?? false)
          }
          return
        }
      } catch { /* best-effort discovery */ }
    })()
    setCurrentWaveTimeUnit(waveTimeUnit)  // Set time unit from waveform
    setCurrentWaveEndTime(waveEndTime)  // Set end time from waveform
    setCurrentWaveDisplayUnitPerLoD0(displayUnitPerLoD0Unit)  // Set display unit ratio
    setCurrentWaveCustomRange(customRange)  // Save user custom range (if any)

    // Reset mock data flag when loading real waveform
    if (useMockData) {
      setUseMockData(false)
      addMessage('Switched from mock data to real waveform data')
    }

    // Store waveform metadata for future use
    // This will be used when creating new waveform tabs
    console.log('[App] Storing waveform metadata:', {
      waveName,
      waveTimeUnit,
      waveEndTime,
      displayUnitPerLoD0Unit
    })

    addMessage(`Waveform "${waveName}" loaded. Open a waveform tab to add signals and review the waveform.`)
  }

  const handleDisconnect = async () => {
    setConnected(false)
    // Clear API service configuration so requests fail
    apiService.clearConfig()
    localStorage.removeItem('serverConfig')
    
    addMessage('Disconnected from server')
  }

  // Handle close KDB - clear KDB data and close source tabs
  const handleCloseKdb = async () => {
    addMessage('Closing KDB...')
    
    // Clear KDB data from storage
    await kdbManager.clear()
    
    // Clear KDB-related state
    setKdbLoaded(false)
    setCurrentKdbName(null)
    setCurrentKdbChecksum(null)
    setSelectedModuleIndex(null)
    
    // Close all source tabs
    setTabs(prev => {
      const remainingTabs = prev.filter(tab => tab.type !== 'source')
      // Update active tab if the active one was closed
      if (remainingTabs.length > 0 && !remainingTabs.find(t => t.id === activeTab)) {
        setActiveTab(remainingTabs[0].id)
      } else if (remainingTabs.length === 0) {
        setActiveTab('')
      }
      return remainingTabs
    })
    
    addMessage('KDB closed')
  }

  // Load a KDB from a direct URL (option A: a direct URL to a raw .kdb file).
  const handleLoadKdbFromUrl = useCallback(async (url: string) => {
    setShowKdbUrlDialog(false);

    // Close any previously loaded KDB first (mirrors handleKdbSelect).
    if (kdbLoaded || currentKdbName) {
      addMessage(`Closing previous KDB: ${currentKdbName || 'unknown'}...`);
      await handleCloseKdb();
    }

    addMessage(`Loading KDB from URL: ${url}`);

    const progressState = { lastStorePercent: -1, lastStoreStep: -1 };
    const success = await kdbManager.loadKdbFromUrl(
      url,
      (downloaded, total, phase, message) =>
        reportKdbLoadProgress(setMessages, downloaded, total, phase, message, progressState)
    );

    if (success) {
      setKdbLoaded(true);
      const kdbId = kdbManager.getCurrentKdbId() ?? url;
      const designName = await kdbManager.getDesignName();
      const header = await kdbManager.getHeader();
      setCurrentKdbName(designName && designName !== kdbId ? designName : kdbId);
      setCurrentKdbChecksum(null);
      localStorage.setItem('currentKdbId', kdbId);

      addMessage(`✓ KDB parsed successfully`);
      addMessage(`  Design Name: ${designName}`);
      if (header) {
        addMessage(`  Version: ${header.version}`);
        addMessage(`  Created: ${header.createdAt}`);
      }

      setSelectedModuleIndex(null);
      setShowWaveSelectionDialog(true);
    } else {
      addMessage('✗ Failed to load KDB from URL');
      addMessage('  Check the browser console / network; the host may block cross-origin requests (CORS)');
    }
  }, [kdbLoaded, currentKdbName, handleCloseKdb, setMessages]);

  // Load a KDB from a local file picked from disk.
  const handleLoadKdbFromLocalFile = useCallback(async (file: File) => {
    // Close any previously loaded KDB first.
    if (kdbLoaded || currentKdbName) {
      addMessage(`Closing previous KDB: ${currentKdbName || 'unknown'}...`);
      await handleCloseKdb();
    }

    addMessage(`Loading KDB from local file: ${file.name}`);

    const progressState = { lastStorePercent: -1, lastStoreStep: -1 };
    const success = await kdbManager.loadKdbFromLocalFile(
      file,
      (downloaded, total, phase, message) =>
        reportKdbLoadProgress(setMessages, downloaded, total, phase, message, progressState)
    );

    if (success) {
      setKdbLoaded(true);
      const kdbId = kdbManager.getCurrentKdbId() ?? file.name;
      const designName = await kdbManager.getDesignName();
      const header = await kdbManager.getHeader();
      setCurrentKdbName(designName && designName !== kdbId ? designName : kdbId);
      setCurrentKdbChecksum(null);
      localStorage.setItem('currentKdbId', kdbId);

      addMessage(`✓ KDB parsed successfully`);
      addMessage(`  Design Name: ${designName}`);
      if (header) {
        addMessage(`  Version: ${header.version}`);
        addMessage(`  Created: ${header.createdAt}`);
      }

      setSelectedModuleIndex(null);
      setShowWaveSelectionDialog(true);
    } else {
      addMessage('✗ Failed to load KDB from local file');
      addMessage('  The file may not be a valid .kdb; check the browser console for details');
    }
  }, [kdbLoaded, currentKdbName, handleCloseKdb, setMessages]);

  // ---- Local project flows (phase2-spec §3.9/§3.10) ----
  const projectCursorRef = useRef(new Map<string, { line: number; scrollTop: number }>())

  const buildProjectKdbFileMap = useCallback(async () => {
    const infos = await kdbManager.getAllSourceFileInfo()
    const proj = projectService.getCurrent()
    const projectPaths = new Set<string>()
    if (proj) {
      for (const entry of proj.tree) {
        if (entry.kind === 'file') projectPaths.add(entry.path)
      }
      for (const file of proj.files) projectPaths.add(projectStore.srcRelPath(file.name))
      for (const file of proj.explorerFiles) projectPaths.add(file.path)
    }
    const map = new Map<number, string>()
    for (const info of infos) {
      const path = info.path.replace(/^\/+/, '')
      if (path.startsWith('src/')) {
        const name = path.slice('src/'.length)
        if (!proj || projectPaths.has(path) || proj.files.some(f => f.name === name)) {
          map.set(info.id, name)
        }
      } else if (path.startsWith('include/') && (!proj || projectPaths.has(path))) {
        map.set(info.id, path)
      }
    }
    projectService.setKdbFileMap(map)
  }, [])

  const registerProjectKdbInner = useCallback(async (kdbBytes: Uint8Array) => {
    const proj = projectService.getCurrent()
    if (!proj) return false
    const fileName = projectKdbIdOf() ?? `local-${proj.name}.kdb`
    const file = new File([kdbBytes as unknown as BlobPart], fileName, { type: 'application/octet-stream' })
    if (kdbLoaded || currentKdbName) {
      // Light close: replace the KDB data without touching open tabs —
      // live project tabs must survive a recompile (§6.2 debug loop).
      // Their module IDs belong to the old KDB and must not be reused.
      setTabs(prev => prev.map(tab => tab.projectSourceContext
        ? { ...tab, projectSourceContext: undefined }
        : tab))
      await kdbManager.clear()
      setKdbLoaded(false)
      setCurrentKdbName(null)
      setCurrentKdbChecksum(null)
      setSelectedModuleIndex(null)
    }
    const success = await kdbManager.loadKdbFromLocalFile(file, undefined, { projectOriginated: true })
    if (!success) {
      addMessage('Project KDB failed to load')
      return false
    }
    setKdbLoaded(true)
    const kdbId = kdbManager.getCurrentKdbId() ?? fileName
    const designName = await kdbManager.getDesignName()
    setCurrentKdbName(designName && designName !== kdbId ? designName : kdbId)
    setCurrentKdbChecksum(null)
    localStorage.setItem('currentKdbId', kdbId)
    await buildProjectKdbFileMap()
    return true
  }, [kdbLoaded, currentKdbName, buildProjectKdbFileMap, setMessages])

  const registerProjectKdb = useCallback((kdbBytes: Uint8Array): Promise<boolean> => {
    const run = projectKdbChainRef.current.then(
      () => registerProjectKdbInner(kdbBytes),
      () => registerProjectKdbInner(kdbBytes),
    )
    projectKdbChainRef.current = run.catch(() => undefined)
    return run
  }, [registerProjectKdbInner])

  // build/design.kdb was deleted by a build (stale-KDB
  // invalidation, e.g. ratchet frontend compile after a model
  // edit): light-close like registerProjectKdbInner's replace
  // path — tabs survive, hierarchy falls back to FST browsing.
  const clearProjectKdb = useCallback((): Promise<void> => {
    const run = projectKdbChainRef.current.then(async () => {
      if (!kdbLoaded && !currentKdbName) return
      setTabs(prev => prev.map(tab => tab.projectSourceContext
        ? { ...tab, projectSourceContext: undefined }
        : tab))
      await kdbManager.clear()
      setKdbLoaded(false)
      setCurrentKdbName(null)
      setCurrentKdbChecksum(null)
      setSelectedModuleIndex(null)
      localStorage.removeItem('currentKdbId')
      addMessage('Design KDB cleared (build/design.kdb removed); hierarchy now from the waveform')
    })
    projectKdbChainRef.current = run.catch(() => undefined)
    return run
  }, [kdbLoaded, currentKdbName, setMessages])

  const registerProjectWave = useCallback(async (fst: Uint8Array, fstName: string) => {
    const file = new File([fst as unknown as BlobPart], fstName, { type: 'application/octet-stream' })
    await handleOpenLocalWaveFile(file, true)
  }, [])

  projectHandlersRef.current = { registerKdb: registerProjectKdb, clearKdb: clearProjectKdb, registerWave: registerProjectWave }

  const captureProjectState = useCallback((): unknown => {
    const proj = projectService.getCurrent()
    if (!proj) return null
    const sourceTabs = tabs.filter(tab => tab.type === 'source').map(tab => {
      if (tab.projectFile) {
        const cur = projectCursorRef.current.get(tab.id)
        return { kind: 'project' as const, id: tab.id, path: tab.projectFile.path, line: cur?.line ?? tab.projectLine ?? 1, scrollTop: cur?.scrollTop ?? 0, viewState: getSourceViewState(tab.id)?.viewState ?? null }
      }
      const hist = tab.navigationHistory
      const line = (hist && tab.navigationPointer ? hist[tab.navigationPointer - 1]?.line : undefined) ?? tab.signalDeclarationLine ?? 1
      return { kind: 'snapshot' as const, id: tab.id, fileId: tab.fileId ?? null, moduleIndex: tab.moduleIndex ?? null, displayModuleIndex: tab.displayModuleIndex ?? null, line }
    })
    return {
      version: 1,
      debugBreakpoints: breakpointManager.get(proj.name),
      debugWatchpoint: watchpointManager.get(proj.name),
      debugFstSnapshotOnHalt: fstSnapshotManager.get(proj.name),
      // Migration marker: pre-default-on state persisted false-by-
      // default indistinguishably from an explicit off; without
      // this marker the stored value is ignored (default on).
      debugFstSnapshotV2: true,
      debugBottomTab: debugLayoutManager.get(proj.name),
      debugLayoutProportions: debugLayoutManager.getProportions(proj.name),
      sourceTabs,
      activeTabId: activeTab,
      nextWaveformSignalId: nextWaveformSignalIdRef.current,
      waveformTabs: tabs.filter(tab => tab.type === 'waveform').map(tab => ({
        id: tab.id, label: tab.label, groups: tab.groups || {}, selectedGroup: tab.selectedGroup,
        viewport: tab.viewport, cursorPosition: tab.cursorPosition, waveformRange: tab.waveformRange,
        signalDisplayFormats: tab.signalDisplayFormats, signalHierarchySelections: tab.signalHierarchySelections,
        signalPrefix: tab.signalPrefix,
        serverPrefix: tab.serverPrefix,
        spaceBeforeBracket: tab.spaceBeforeBracket,
        wavemarks: tab.wavemarks || [],
      })),
      tableviewTabs: tabs.filter(tab => tab.type === 'tableview').map(tab => ({
        id: tab.id, label: tab.label,
        signals: (tab.tableSignals || []).map(sig => ({ globalId: sig.globalId, drawSigId: sig.drawSigId, name: sig.name, row: sig.row, width: sig.width, radix: sig.displayFormat || 'hex', enumLiterals: sig.enumLiterals, isSigned: sig.isSigned })),
        startTime: tab.tableStartTime || 0, endTime: tab.tableEndTime || 0, currentPage: tab.tableCurrentPage || 0,
        columnFilters: tab.tableColumnFilters || [], columnMetadataFilters: tab.tableColumnMetadataFilters || {}, columnRadix: tab.tableColumnRadix || {},
        signalPrefix: tab.signalPrefix,
        serverPrefix: tab.serverPrefix,
        spaceBeforeBracket: tab.spaceBeforeBracket,
      })),
      diagrams: tabs.filter(tab2 => tab2.type === 'diagram').map(tab2 => ({ id: tab2.id, label: tab2.label, state: diagramStatesRef.current[tab2.id] ?? EMPTY_DIAGRAM })),
      bookmarks: bookmarkManager.getBookmarks().map(b => ({ name: b.name, moduleIndex: b.moduleIndex, fileId: b.fileId, lineNumber: b.lineNumber, lineContent: b.lineContent })),
      hierarchy: {
        expandedModules: Array.from(expandedModules),
        selectedModule: selectedModuleIndex,
        pagination: Object.fromEntries(Array.from(hierarchyPagination.entries()).map(([id, st]) => [String(id), st])),
      },
    }
  }, [tabs, activeTab, expandedModules, selectedModuleIndex, hierarchyPagination, currentWaveSignalPrefix, currentWaveSignalServerPrefix, currentWaveSignalSpaceBeforeBracket])

  useEffect(() => {
    projectService.setStateCapture(() => captureProjectState())
  }, [captureProjectState])

  // Debounced auto-save of the project workspace (§3.10).
  useEffect(() => {
    if (!isProjectModeGuard()) return
    const h = setTimeout(() => { void projectService.persistState() }, 2000)
    return () => clearTimeout(h)
  })

  const restoreProjectWorkspace = useCallback(async (name: string) => {
    const state = await projectStore.readProjectState(name) as any
    if (!state || state.version !== 1) return
    const proj = projectService.getCurrent()
    if (!proj) return
    breakpointManager.setProject(name, state.debugBreakpoints ?? [])
    watchpointManager.setProject(name, state.debugWatchpoint ?? null)
    fstSnapshotManager.setProject(name,
      state.debugFstSnapshotV2 ? state.debugFstSnapshotOnHalt : undefined)
    debugLayoutManager.setProject(name, state.debugBottomTab)
    debugLayoutManager.setProportionsProject(name, state.debugLayoutProportions)
    try {
      const restoredTabs: Tab[] = []
      for (const st of state.sourceTabs ?? []) {
        if (st.kind === 'project') {
          if (!proj.files.some(f => f.name === st.path)) {
            try { await projectService.openExplorerFile(st.path) }
            catch { continue }
          }
          restoredTabs.push({
            id: st.id, label: st.path.split('/').pop() ?? st.path, type: 'source',
            projectFile: { project: name, path: st.path },
            projectLine: st.line ?? 1, projectJumpSeq: 1,
          })
          projectCursorRef.current.set(st.id, { line: st.line ?? 1, scrollTop: st.scrollTop ?? 0 })
          // Restored tab mounts with projectJumpSeq 1; seed the
          // saved range under that seq so it restores instead of
          // revealing the cursor line from scratch.
          seedSourceViewState(st.id, st.viewState, 1)
        } else if (st.kind === 'snapshot' && st.displayModuleIndex) {
          const module = kdbManager.getModuleById(st.displayModuleIndex)
          if (module) {
            restoredTabs.push({
              id: st.id, label: 'Source', type: 'source',
              moduleIndex: st.moduleIndex, displayModuleIndex: st.displayModuleIndex,
              fileId: st.fileId, signalDeclarationLine: st.line,
              moduleStartLine: module.definition?.startLine, moduleEndLine: module.definition?.endLine,
            })
          }
        } else if (st.kind === 'snapshot' && st.fileId) {
          restoredTabs.push({
            id: st.id, label: 'Source', type: 'source',
            fileId: st.fileId, signalDeclarationLine: st.line, startFromLine1: false,
          })
        }
      }
      if (state.nextWaveformSignalId) nextWaveformSignalIdRef.current = state.nextWaveformSignalId
      for (const waveTab of state.waveformTabs ?? []) {
        const restoredGroups: Record<string, SignalGroup> = {}
        for (const [groupId, group] of Object.entries<any>(waveTab.groups ?? {})) {
          const restoredSignals: Array<Signal & { unique_id: number }> = []
          for (const sig of group.signals ?? []) {
            const signal = await kdbManager.buildSignal(sig.globalId)
            if (signal) restoredSignals.push({ ...signal, unique_id: sig.unique_id })
          }
          restoredGroups[groupId] = { id: groupId, name: group.name, parentId: group.parentId, signals: restoredSignals, expanded: group.expanded, children: group.children || [] }
        }
        restoredTabs.push({
          id: waveTab.id, label: waveTab.label, type: 'waveform', groups: restoredGroups,
          selectedGroup: waveTab.selectedGroup, columnWidths: DEFAULT_COLUMN_WIDTHS, waveformTimeUnit: 2,
          viewport: waveTab.viewport, cursorPosition: waveTab.cursorPosition, waveformRange: waveTab.waveformRange,
          signalDisplayFormats: waveTab.signalDisplayFormats, signalHierarchySelections: waveTab.signalHierarchySelections,
          signalPrefix: waveTab.signalPrefix, serverPrefix: waveTab.serverPrefix, spaceBeforeBracket: waveTab.spaceBeforeBracket,
          wavemarks: (waveTab.wavemarks || []).map((w: any) => ({ id: w.id, name: w.name, time: w.time, createdAt: w.createdAt, expandedGroups: w.expandedGroups, color: '#ff6600' as import('./types/wavemark').WavemarkColor })),
        })
      }
      for (const tableTab of state.tableviewTabs ?? []) {
        restoredTabs.push({
          id: tableTab.id, label: tableTab.label, type: 'tableview',
          tableStartTime: tableTab.startTime, tableEndTime: tableTab.endTime,
          tableSignals: (tableTab.signals ?? []).map((sig: any) => ({ globalId: sig.globalId, name: sig.name, row: sig.row, width: sig.width, drawSigId: sig.drawSigId, displayFormat: sig.radix, enumLiterals: sig.enumLiterals, isSigned: sig.isSigned })),
          tableCurrentPage: tableTab.currentPage, tableColumnFilters: tableTab.columnFilters,
          tableColumnMetadataFilters: tableTab.columnMetadataFilters, tableColumnRadix: tableTab.columnRadix,
          signalPrefix: tableTab.signalPrefix, serverPrefix: tableTab.serverPrefix, spaceBeforeBracket: tableTab.spaceBeforeBracket,
        })
      }
      const restoredDiagramStates: Record<string, DiagramState> = {}
      for (const entry of state.diagrams ?? []) {
        if (!entry.state || !entry.state.blocks || entry.state.blocks.length === 0) continue
        restoredDiagramStates[entry.id] = entry.state
        syncPinSeq(entry.state.nextPinSeq || 1)
        restoredTabs.push({ id: entry.id, label: entry.label || 'Diagram', type: 'diagram' })
      }
      if (Object.keys(restoredDiagramStates).length > 0) setDiagramStates(restoredDiagramStates)
      const maxCounters = { source: 0, waveform: 0, tableview: 0, diagram: 0 }
      for (const tab of restoredTabs) {
        const match = tab.id.match(/^(source|waveform|tableview|diagram)-(\d+)$/)
        if (match) {
          const kind = match[1] as 'source' | 'waveform' | 'tableview' | 'diagram'
          const num = parseInt(match[2], 10)
          if (num > maxCounters[kind]) maxCounters[kind] = num
        }
      }
      tabCounters.current.source = maxCounters.source + 1
      tabCounters.current.waveform = maxCounters.waveform + 1
      tabCounters.current.tableview = maxCounters.tableview + 1
      tabCounters.current.diagram = maxCounters.diagram + 1
      setTabs(restoredTabs)
      if (state.activeTabId && restoredTabs.find(tb => tb.id === state.activeTabId)) {
        setActiveTab(state.activeTabId)
      } else if (restoredTabs.length > 0) {
        setActiveTab(restoredTabs[0].id)
      }
      bookmarkManager.clearAll()
      for (const b of state.bookmarks ?? []) {
        bookmarkManager.addBookmark({ moduleIndex: b.moduleIndex, fileId: b.fileId, lineNumber: b.lineNumber, lineContent: b.lineContent, name: b.name })
      }
      if (state.hierarchy) {
        setExpandedModules(new Set(state.hierarchy.expandedModules ?? []))
        setSelectedModuleIndex(state.hierarchy.selectedModule ?? null)
        if (state.hierarchy.pagination) {
          const paginationMap = new Map<number, { startPosition: number; pageSize: number }>()
          for (const [id, st] of Object.entries<any>(state.hierarchy.pagination)) {
            paginationMap.set(Number(id), { startPosition: st.startPosition, pageSize: st.pageSize })
          }
          setHierarchyPagination(paginationMap)
        }
      }
    } catch (err) {
      console.error('[App] Failed to restore project workspace:', err)
      addMessage('Project workspace restore failed for one or more items')
    }
  }, [])

  const handleProjectExport = useCallback(async () => {
    const cur = projectService.getCurrent()
    if (!cur) return
    try {
      const zip = await projectStore.exportProjectZip(cur.name)
      const url = URL.createObjectURL(new Blob([zip as unknown as BlobPart], { type: 'application/zip' }))
      const a = document.createElement('a')
      a.href = url
      a.download = `${cur.name}.zip`
      a.click()
      setTimeout(() => URL.revokeObjectURL(url), 5000)
    } catch (err) {
      console.error('[App] Project export failed:', err)
      addMessage('Project export failed')
    }
  }, [setMessages])

  // Fix 4: (re)load a build artifact from the Files tree.
  const exitProjectFlow = useCallback(async () => {
    const cur = projectService.getCurrent()
    if (cur && cur.consoleLog.length > 0) {
      sessionConsoleLogsRef.current = [...cur.consoleLog]
    }
    await projectService.exitProject()
    setProjectGuardMode(false)
    // Batch 2 #3: leaving a project also unloads its KDB and waveform,
    // so the hierarchy and Files panels clear with it (in project mode
    // only the project's own KDB/wave can be loaded).
    waveManager.clear()
    setCurrentWaveform(null)
    setCurrentWaveName(null)
    setCurrentWaveChecksum(null)
    setCurrentWaveSignalPrefix('')
    setCurrentWaveSignalServerPrefix('')
    setCurrentWaveSignalSpaceBeforeBracket(false)
    setWaveforms([])
    await kdbManager.clear()
    setKdbLoaded(false)
    setCurrentKdbName(null)
    setCurrentKdbChecksum(null)
    setSelectedModuleIndex(null)
    // Fix 1: closing a project closes every open tab with it.
    setTabs([])
    setActiveTab('')
    addMessage('Left project mode')
  }, [setMessages])

  // Fix 1: before exiting, unsaved project files get a save/discard/
  // cancel prompt. Resolves true when the exit may proceed.
  const pendingExitRef = useRef<((proceed: boolean) => void) | null>(null)
  const [unsavedFiles, setUnsavedFiles] = useState<string[] | null>(null)
  const requestExitProject = useCallback(async (): Promise<boolean> => {
    if (projectMakeActionAbortRef.current) {
      addMessage('Stop the active project action before closing or switching projects')
      return false
    }
    const cur = projectService.getCurrent()
    if (!cur) {
      await exitProjectFlow()
      return true
    }
    const dirty = cur.files.filter(f => f.content !== f.savedContent).map(f => f.name)
    if (dirty.length === 0) {
      await exitProjectFlow()
      return true
    }
    const proceed = await new Promise<boolean>((resolve) => {
      pendingExitRef.current = resolve
      setUnsavedFiles(dirty)
    })
    if (!proceed) return false
    await exitProjectFlow()
    return true
  }, [addMessage, exitProjectFlow])

  const handleUnsavedChoice = useCallback(async (choice: 'save' | 'discard' | 'cancel') => {
    const resolve = pendingExitRef.current
    pendingExitRef.current = null
    setUnsavedFiles(null)
    if (choice === 'cancel') {
      resolve?.(false)
      return
    }
    if (choice === 'save') {
      try { await projectService.saveAllFiles() } catch { /* exit proceeds; files stay dirty in OPFS memory only */ }
    }
    resolve?.(true)
  }, [])

  const enterProjectFlow = useCallback(async (name: string) => {
    try {
      const cur = projectService.getCurrent()
      if (cur && cur.name !== name) {
        const ok = await requestExitProject()
        if (!ok) return
      }
      setShowKdbSelectionDialog(false)
      setShowCachedKdbDialog(false)
      setShowKdbUrlDialog(false)
      setShowWaveSelectionDialog(false)
      setShowWaveUrlDialog(false)
      setShowSessionDialog(false)
      if (kdbLoaded || currentKdbName) {
        await handleCloseKdb()
        addMessage('Project mode: the external KDB was closed')
      }
      if (currentWaveName) {
        await handleCloseWave()
        addMessage('Project mode: the external waveform was closed')
      }
      setProjectGuardMode(true, name)
      await projectService.enterProject(name)
      const kdbBytes = await projectStore.readArtifact(name, 'design.kdb')
      if (kdbBytes) await registerProjectKdb(kdbBytes)
      const fst = await projectStore.readArtifact(name, 'dump.fst')
      if (fst) await registerProjectWave(fst, 'dump.fst')
      await restoreProjectWorkspace(name)
    } catch (err) {
      console.error('[App] Failed to enter project:', err)
      setProjectGuardMode(false)
      addMessage(`Could not open project: ${name}`)
    }
  }, [kdbLoaded, currentKdbName, currentWaveName, handleCloseKdb, registerProjectKdb, registerProjectWave, restoreProjectWorkspace, exitProjectFlow, requestExitProject, setMessages])

  const handleProjectCompile = useCallback(() => {
    setConsoleFocusNonce(n => n + 1)
    void projectService.compile()
  }, [])

  const runProjectMakeTarget = useCallback(async (
    target: string,
    actionName: string,
    successMessage: string,
    beforeStart?: () => Promise<void>,
    afterSuccess?: () => Promise<void>,
  ) => {
    const current = projectService.getCurrent()
    if (!current || current.readOnly || current.building || current.simulating || projectMakeActionAbortRef.current) return
    setConsoleFocusNonce(n => n + 1)
    const consoleRunId = projectService.beginToolbarConsole(current.name, actionName)
    if (shellService.isRunning()) {
      if (consoleRunId !== null) projectService.appendToolbarConsole(current.name, consoleRunId, {
        stream: 'stderr', text: 'The project shell is busy; finish its current command before running this action',
      })
      return
    }
    let outputCarry = ''
    const captureFlowOutput = (text: string) => {
      outputCarry += text
      const parts = outputCarry.split('\n')
      outputCarry = parts.pop() ?? ''
      for (const part of parts) {
        if (consoleRunId !== null) {
          projectService.appendToolbarConsole(current.name, consoleRunId, {
            stream: 'stdout', text: part.replace(/\r$/, ''),
          })
        }
      }
    }
    const controller = new AbortController()
    projectMakeActionAbortRef.current = controller
    setProjectMakeActionRunning(true)
    try {
      await projectService.persistState()
      await projectService.saveAllFiles()
      if (projectService.getCurrent()?.name !== current.name) {
        throw new Error('the open project changed before the action started')
      }
      await shellService.refreshProjectArtifacts()
      await beforeStart?.()
      const exitCode = await shellService.runLine(`make ${target}`, captureFlowOutput, controller.signal, {
        adoptKdbArtifacts: target !== 'compile-gates',
        showInShell: false,
      })
      if (outputCarry && consoleRunId !== null) {
        projectService.appendToolbarConsole(current.name, consoleRunId, {
          stream: 'stdout', text: outputCarry.replace(/\r$/, ''),
        })
      }
      if (exitCode === 0) {
        await afterSuccess?.()
        if (consoleRunId !== null) projectService.appendToolbarConsole(current.name, consoleRunId, { stream: 'stdout', text: successMessage })
      }
      else if (exitCode === 130 || controller.signal.aborted) {
        if (consoleRunId !== null) projectService.appendToolbarConsole(current.name, consoleRunId, { stream: 'stderr', text: `${actionName} stopped` })
      } else {
        if (consoleRunId !== null) projectService.appendToolbarConsole(current.name, consoleRunId, { stream: 'stderr', text: `${actionName} failed (exit code ${exitCode})` })
      }
    } catch (error) {
      const text = controller.signal.aborted
        ? `${actionName} stopped`
        : `${actionName} failed: ${(error as Error)?.message ?? String(error)}`
      if (consoleRunId !== null) projectService.appendToolbarConsole(current.name, consoleRunId, { stream: 'stderr', text })
    } finally {
      if (projectMakeActionAbortRef.current === controller) projectMakeActionAbortRef.current = null
      setProjectMakeActionRunning(false)
    }
  }, [])

  const handleProjectSynthesize = useCallback(() => {
    void runProjectMakeTarget('synth-gates', 'Synthesis', 'Synthesis complete: build/synth-gates.v')
  }, [runProjectMakeTarget])

  const handleProjectCompileGates = useCallback(() => {
    if (projectGateCompileActiveRef.current) return
    projectGateCompileActiveRef.current = true
    void runProjectMakeTarget(
      'compile-gates',
      'Gate-level testbench compilation',
      'Gate-level testbench compilation complete',
      async () => {
        await projectKdbRegistrationRef.current?.catch(() => undefined)
        if (kdbLoaded || currentKdbName || kdbManager.getCurrentKdbId()) {
          await kdbManager.clear()
          setKdbLoaded(false)
          setCurrentKdbName(null)
          setCurrentKdbChecksum(null)
          setSelectedModuleIndex(null)
        }
        projectKdbRegistrationRef.current = null
      },
      async () => {
        const current = projectService.getCurrent()
        const gateKdb = current ? await projectStore.readArtifact(current.name, 'gates.kdb') : null
        if (!gateKdb) throw new Error('build/gates.kdb was not produced by compile-gates')
        // Project reopen restores build/design.kdb. Keep that artifact in
        // sync with the KDB currently shown in the project so gate diagrams
        // still point at the same module graph after close/reopen.
        await projectStore.writeArtifact(current!.name, 'design.kdb', gateKdb)
        if (!await registerProjectKdb(gateKdb)) throw new Error('the generated gate-level KDB failed to load')
      },
    ).finally(() => {
      projectGateCompileActiveRef.current = false
      projectKdbRegistrationRef.current = null
    })
  }, [currentKdbName, kdbLoaded, registerProjectKdb, runProjectMakeTarget])

  const handleProjectSimulateGates = useCallback(() => {
    void runProjectMakeTarget('sim-gates', 'Gate-level simulation', 'Gate-level simulation complete')
  }, [runProjectMakeTarget])

  const handleProjectSimulate = useCallback(async () => {
    const proj = projectService.getCurrent()
    if (!proj) return
    const makefileDriven = await shellService.hasMakeSimulationTarget()
    if (projectService.getCurrent() !== proj) return
    const verilatorBackend = proj.manifest.backend === 'verilator' && !makefileDriven
    if (!makefileDriven && !verilatorBackend && !projectService.hasDumpfile()) {
      setShowDumpBlockDialog(true)
      return
    }
    setConsoleFocusNonce(n => n + 1)
    void projectService.simulate()
  }, [])

  const openDebugTab = useCallback(() => {
    const existing = tabsRef.current.find(tb => tb.type === 'debug')
    if (existing) {
      setActiveTab(existing.id)
      return
    }
    const newTab: Tab = {
      id: 'debug-1',
      label: t('debug.title') as string,
      type: 'debug',
    }
    setTabs(prev => [...prev, newTab])
    setActiveTab(newTab.id)
  }, [t])

  // ---- Breakpoints (item 5.2) ----
  const syncBreakpointsToSession = useCallback((projectName: string) => {
    debugSession.updateBreakpoints(breakpointManager.get(projectName))
    void projectService.persistState()
  }, [])

  const handleToggleBreakpoint = useCallback((file: string, line: number) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const normFile = normalizeBreakpointFile(file)
    // Clicking the resolved actual line removes the breakpoint
    // whose dot sits there, even if it was requested elsewhere.
    const resolutions = breakpointManager.getResolutions(projNow.name)
    const existing = breakpointManager.get(projNow.name).find(bp =>
      bp.file === normFile &&
      (bp.line === line ||
        resolutions.find(r => r.id === bp.id)?.actualLine === line))
    if (existing) {
      breakpointManager.remove(projNow.name, existing.id)
    } else {
      const r = breakpointManager.toggle(projNow.name, normFile, line)
      if (r.limitReached) {
        addMessage((t('debug.breakpointLimit') as string)
          .replace('{max}', String(MAX_ENABLED_BREAKPOINTS)))
      }
    }
    syncBreakpointsToSession(projNow.name)
  }, [addMessage, syncBreakpointsToSession, t])

  const handleSetBreakpointEnabled = useCallback((id: string, enabled: boolean): boolean => {
    const projNow = projectService.getCurrent()
    if (!projNow) return false
    const r = breakpointManager.setEnabled(projNow.name, id, enabled)
    if (r.ok) syncBreakpointsToSession(projNow.name)
    return r.ok
  }, [syncBreakpointsToSession])

  const handleRemoveBreakpoint = useCallback((id: string) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    breakpointManager.remove(projNow.name, id)
    syncBreakpointsToSession(projNow.name)
  }, [syncBreakpointsToSession])

  // Watchpoint (Phase 5 final item): one write watchpoint,
  // persisted per project like breakpoints; live changes go to
  // the session (queued while running, applied on resume).
  const handleWatchpointChange = useCallback((wp: DebugWatchpoint | null) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const r = watchpointManager.set(projNow.name, wp, debugSession.getState().verilatorDebug)
    if (!r.ok) return
    debugSession.updateWatchpoint(watchpointManager.get(projNow.name))
    void projectService.persistState()
  }, [])

  // Waveform snapshot on halt (auto-flush): persisted per
  // project; applied live via the options SAB, so a toggle
  // while live (even paused) applies at the next pause.
  const handleFstSnapshotChange = useCallback((enabled: boolean) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    fstSnapshotManager.set(projNow.name, enabled)
    debugSession.updateFstSnapshotOnHalt(enabled)
    void projectService.persistState()
  }, [])

  const handleDebugBottomTabChange = useCallback((tab: DebugBottomTab) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    debugLayoutManager.set(projNow.name, tab)
    void projectService.persistState()
  }, [])

  const handleDebugProportionsChange = useCallback(
    (p: DebugLayoutProportions, commit: boolean) => {
      const projNow = projectService.getCurrent()
      if (!projNow) return
      debugLayoutManager.setProportions(projNow.name, p)
      // Persist on drag end / double-click reset only; live drag
      // moves update the manager (and layout) without OPFS writes.
      if (commit) void projectService.persistState()
    }, [])

  const breakpointMarkersFor = useCallback((projectName: string, file: string) => {
    const normFile = normalizeBreakpointFile(file)
    const resolutions = breakpointManager.getResolutions(projectName)
    return breakpointManager.get(projectName)
      .filter(bp => bp.file === normFile)
      .map(bp => {
        const res = resolutions.find(r => r.id === bp.id)
        return {
          line: res?.status === 'resolved' && res.actualLine !== null ? res.actualLine : bp.line,
          state: (res?.status === 'unresolved'
            ? 'unresolved'
            : bp.enabled ? 'enabled' : 'disabled') as 'enabled' | 'disabled' | 'unresolved',
        }
      })
  }, [])

  // Picker candidates (item 5.3): compiled designs and ELFs
  // anywhere in the project tree (compile outputs first), explicit
  // uploads, and "(none)" for the ELF. The default design is
  // artifact-detected: a Verilator-shaped project (sim.wasm /
  // sim-debug.wasm / what-verilator seed in the tree, a Makefile
  // referencing them, or the Verilator backend setting) defaults
  // to build/sim-debug.wasm -- built on first Debug start, so it
  // is offered pre-build too -- and never to a build/sim.vvp that
  // does not exist there. Icarus projects keep build/sim.vvp.
  const debugPickerOptions = useCallback((): {
    design: DebugPickerOption[];
    elf: DebugPickerOption[];
  } => {
    const projNow = projectService.getCurrent()
    const files = (projNow?.tree ?? []).filter(e => e.kind === 'file')
    const paths = files.map(e => e.path)
    const makefileText = projNow?.explorerFiles.find(
      f => f.path === 'Makefile' || f.path === 'makefile')?.content ?? ''
    const verilatorShaped =
      paths.some(p => p === 'build/sim.wasm' || p === 'build/sim-debug.wasm' ||
        p === 'what-verilator' || p.startsWith('what-verilator/')) ||
      /what-verilator|sim-debug\.wasm|build\/sim\.wasm/.test(makefileText) ||
      (debugMakefileVerilator?.project === projNow?.name &&
        debugMakefileVerilator?.verilator) ||
      projNow?.manifest.backend === 'verilator' ||
      // Ratchet Makefile projects debug via build/sim-debug.wasm
      // too (ring v2, RV32); default the picker there as well.
      projNow?.manifest.backend === 'ratchet'
    const defaultDesign = verilatorShaped ? 'build/sim-debug.wasm' : 'build/sim.vvp'
    const byDefaultFirst = (def: string) => (a: string, b: string) =>
      a === def ? -1 : b === def ? 1 : a.localeCompare(b)
    const design: DebugPickerOption[] = paths
      .filter(p => /\.vvp$/i.test(p) || p === 'build/sim-debug.wasm' ||
        (verilatorShaped && p === 'build/sim.wasm'))
      .sort(byDefaultFirst(defaultDesign))
      .map(p => ({ key: `project:${p}`, label: p, source: { kind: 'project', path: p } as const }))
    // Always offer the default pre-build. In particular an
    // existing build/sim.wasm (Compile output, no debug build
    // yet) must not suppress build/sim-debug.wasm: the picker
    // showed sim.wasm for cva6-hello even though Debug builds
    // and runs sim-debug.wasm (user photo 2026-12-16).
    if (!design.some(o => o.key === `project:${defaultDesign}`)) {
      design.unshift({
        key: `project:${defaultDesign}`,
        label: defaultDesign,
        source: { kind: 'project', path: defaultDesign },
      })
    }
    const elf: DebugPickerOption[] = files
      .map(e => e.path)
      .filter(p => /\.elf$/i.test(p))
      .sort(byDefaultFirst('build/hello.elf'))
      .map(p => ({ key: `project:${p}`, label: p, source: { kind: 'project', path: p } as const }))
    if (!elf.some(o => o.key === 'project:build/hello.elf')) {
      elf.unshift({
        key: 'project:build/hello.elf',
        label: 'build/hello.elf',
        source: { kind: 'project', path: 'build/hello.elf' },
      })
    }
    for (const u of debugUploads) {
      const opt: DebugPickerOption = {
        key: u.key,
        label: `upload: ${u.name}`,
        source: { kind: 'upload', name: u.name, bytes: u.bytes },
      }
      if (u.kind === 'design') design.push(opt)
      else elf.push(opt)
    }
    elf.push({
      key: 'none',
      label: t('debug.elfNone') as string,
      source: { kind: 'none' },
    })
    return { design, elf }
  }, [debugUploads, t, debugMakefileVerilator])

  const debugSelection = useCallback((): {
    designSource: DebugArtifactSource;
    elfSource: DebugArtifactSource;
    selectionKey: string;
  } => {
    const opts = debugPickerOptions()
    const design = opts.design.find(o => o.key === debugDesignKey) ?? opts.design[0]
    const elf = opts.elf.find(o => o.key === debugElfKey) ?? opts.elf[0]
    return {
      designSource: design.source,
      elfSource: elf.source,
      selectionKey: `${design.key}|${elf.key}`,
    }
  }, [debugDesignKey, debugElfKey, debugPickerOptions])

  const handleDebugUpload = useCallback(async (kind: 'design' | 'elf', file: File) => {
    const bytes = new Uint8Array(await file.arrayBuffer())
    const key = `upload:${kind}:${file.name}:${bytes.length}:${Date.now()}`
    setDebugUploads(prev => [...prev.filter(u => u.key !== key),
      { key, name: file.name, bytes, kind }])
    if (kind === 'design') setDebugDesignKey(key)
    else setDebugElfKey(key)
  }, [])

  const handleProjectDebug = useCallback(() => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    openDebugTab()
    const st = debugSession.getState()
    // A live or terminal session for this project is reopened, not
    // restarted (close hides, Debug reopens; Restart is in the tab).
    if (st.projectName === projNow.name &&
        !['idle', 'stopped', 'error', 'project-closed'].includes(st.status)) {
      return
    }
    void debugSession.start({
      projectName: projNow.name,
      ...debugSelection(),
      breakpoints: breakpointManager.get(projNow.name),
      watchpoint: watchpointManager.get(projNow.name),
      fstSnapshotOnHalt: fstSnapshotManager.get(projNow.name),
    })
  }, [debugSelection, openDebugTab])

  const handleDebugRestart = useCallback(() => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const sel = debugSelection()
    // Unchanged selection: plain restart. Changed picker: fresh
    // session with the newly chosen artifacts.
    if (sel.selectionKey === debugSession.getState().selectionKey) {
      void debugSession.restart()
    } else {
      void debugSession.restart({
        projectName: projNow.name,
        ...sel,
        breakpoints: breakpointManager.get(projNow.name),
        watchpoint: watchpointManager.get(projNow.name),
        fstSnapshotOnHalt: fstSnapshotManager.get(projNow.name),
      })
    }
  }, [debugSelection])

  const handleProjectStop = useCallback(() => {
    if (debugSession.isLive()) void debugSession.stop()
    else if (projectMakeActionAbortRef.current) projectMakeActionAbortRef.current.abort()
    else projectService.stopCurrent()
  }, [])

  const appendDumpBlockAndSimulate = useCallback(() => {
    const proj = projectService.getCurrent()
    if (!proj) return
    setShowDumpBlockDialog(false)
    const top = proj.manifest.top
    const esc = top.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    const target =
      proj.files.find(f => new RegExp(`\\bmodule\\s+${esc}\\b`).test(f.content)) ??
      proj.files.find(f => f.name.replace(/\.(v|sv)$/i, '') === top) ??
      proj.files[0]
    if (target) {
      const block = `\n// Added by WHAT local simulation\ninitial begin\n  $dumpfile("dump.fst");\n  $dumpvars(0, ${top || 'top'});\nend\n`
      projectService.updateFileContent(target.name, target.content + block)
    }
    void projectService.simulate()
  }, [])

  // Handle close Waveform - clear wave data and close waveform tabs
  const handleCloseWave = async () => {
    addMessage('Closing Waveform...')
    
    // Clear waveform data
    waveManager.clear()
    setCurrentWaveform(null)
    setCurrentWaveName(null)
    setCurrentWaveChecksum(null)
    setCurrentWaveSignalPrefix('')  // Clear local signal prefix when closing waveform
    setCurrentWaveSignalServerPrefix('')  // Clear server signal prefix when closing waveform
    setCurrentWaveSignalSpaceBeforeBracket(false)  // Clear space flag when closing waveform
    setWaveforms([])
    
    // Close all waveform tabs
    setTabs(prev => {
      const remainingTabs = prev.filter(tab => tab.type !== 'waveform')
      // Update active tab if the active one was closed
      if (remainingTabs.length > 0 && !remainingTabs.find(t => t.id === activeTab)) {
        setActiveTab(remainingTabs[0].id)
      } else if (remainingTabs.length === 0) {
        setActiveTab('')
      }
      return remainingTabs
    })
    
    addMessage('Waveform closed')
  }



  // Format bytes to human readable string
  const formatBytes = (bytes: number): string => {
    if (bytes === 0) return '0 Bytes'
    const k = 1024
    const sizes = ['Bytes', 'KB', 'MB', 'GB']
    const i = Math.floor(Math.log(bytes) / Math.log(k))
    return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i]
  }

  const handleModuleSelect = (moduleIndex: number) => {
    // Update global selected module index for hierarchy/signal panel
    setSelectedModuleIndex(moduleIndex)
    // Calculate fullName on demand
    const fullName = kdbManager.calculateModuleFullName(moduleIndex)
    // Update MenuBar info text
    setMenuBarInfoText(fullName)
    addMessage(`Selected module: ${fullName}`)
  }

  const handleModuleDoubleClick = async (moduleIndex: number) => {
    console.log('[App] handleModuleDoubleClick called, moduleIndex:', moduleIndex);
    
    // Update global selected module index
    setSelectedModuleIndex(moduleIndex)
    
    const sourceTarget = resolveHierarchySourceTarget(moduleIndex);
    if (!sourceTarget) return;

    // Use unified function to set source display
    await setSourceDisplay({
      displayModuleId: sourceTarget.displayModuleId,
      selectedModuleId: moduleIndex,
      fileId: sourceTarget.fileId,
      startFromLine: sourceTarget.highlightLine,
      displayRangeOverride: sourceTarget.displayRange ?? undefined,
      addToHistory: true
    });
    
    // Calculate fullName on demand
    const fullName = kdbManager.calculateModuleFullName(moduleIndex)
    addMessage(`Open source for: ${fullName}`)
  }

  const handleDiagramBlockDoubleClick = async (moduleId: number) => {
    const module = kdbManager.getModuleById(moduleId)
    if (!module) return
    const location = module.definition
    const fullName = kdbManager.calculateModuleFullName(moduleId)
    if (!location?.fileId || !location.startLine) {
      addMessage(`No source location recorded for: ${fullName}`)
      return
    }

    const totalLines = await kdbManager.getSourceFileTotalLines(location.fileId)
    setSelectedModuleIndex(moduleId)
    await setSourceDisplay({
      displayModuleId: moduleId,
      selectedModuleId: moduleId,
      fileId: location.fileId,
      startFromLine: location.startLine,
      displayRangeOverride: {
        fileId: location.fileId,
        startLine: 1,
        endLine: totalLines || location.endLine || location.startLine,
      },
      forceNewTab: true,
    })
    addMessage(`Open instance source for: ${fullName}`)
  }

  // Open (or focus) the live editor tab for a project file (§3.5).
  const openProjectFileTab = useCallback((
    name: string, line?: number, forceNewTab = false,
    sourceContext?: Tab['projectSourceContext'],
  ) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const existing = forceNewTab ? undefined
      : tabsRef.current.find(tb => tb.type === 'source' && tb.projectFile?.path === name)
    if (existing) {
      setActiveTab(existing.id)
      if (line !== undefined) {
        setTabs(prev => prev.map(tb => tb.id === existing.id
          ? { ...tb, projectLine: line, projectJumpSeq: (tb.projectJumpSeq ?? 0) + 1, projectSourceContext: sourceContext }
          : tb))
      }
      return
    }
    const sourceCounter = tabCounters.current.source++
    const newTab: Tab = {
      id: `source-${sourceCounter}`,
      label: forceNewTab ? `${name} (${sourceCounter})` : name,
      type: 'source',
      projectFile: { project: projNow.name, path: name },
      projectLine: line ?? 1,
      projectJumpSeq: 1,
      projectSourceContext: sourceContext,
    }
    setTabs(prev => [...prev, newTab])
    setActiveTab(newTab.id)
  }, [])


  // ---- File explorer (explorer grill, 2026-12-08) ----

  const openExplorerTab = useCallback((path: string) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const existing = tabsRef.current.find(
      tb => tb.type === 'source' && tb.projectFile?.path === path)
    if (existing) { setActiveTab(existing.id); return }
    const counter = tabCounters.current.source++
    const newTab: Tab = {
      id: `source-${counter}`,
      label: path.split('/').pop() ?? path,
      type: 'source',
      projectFile: { project: projNow.name, path },
      projectLine: 1,
      projectJumpSeq: 1,
    }
    setTabs(prev => [...prev, newTab])
    setActiveTab(newTab.id)
  }, [])

  const openHexTab = useCallback((path: string) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const existing = tabsRef.current.find(
      tb => tb.type === 'hex' && tb.hexFile?.path === path)
    if (existing) { setActiveTab(existing.id); return }
    const counter = tabCounters.current.source++
    const newTab: Tab = {
      id: `hex-${counter}`,
      label: path.split('/').pop() ?? path,
      type: 'hex',
      hexFile: { project: projNow.name, path },
    }
    setTabs(prev => [...prev, newTab])
    setActiveTab(newTab.id)
  }, [])

  const handleOpenEntry = useCallback(async (path: string) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const base = path.split('/').pop() ?? path
    const ext = base.includes('.') ? base.split('.').pop()!.toLowerCase() : ''
    if (ext === 'kdb') {
      const bytes = await projectStore.readProjectBytes(projNow.name, path)
      if (bytes) {
        await registerProjectKdb(bytes)
        addMessage(path === 'build/design.kdb'
          ? 'Reloaded design.kdb'
          : `Loaded ${path} as the design`)
      }
      return
    }
    if (ext === 'fst' || ext === 'vcd') {
      const bytes = await projectStore.readProjectBytes(projNow.name, path)
      if (bytes) {
        await registerProjectWave(bytes, base)
        addMessage(path === 'build/dump.fst'
          ? 'Reloaded dump.fst'
          : `Loaded ${path} as the waveform`)
      }
      return
    }
    // A manifest source opens its name-keyed live tab.
    if (path.startsWith('src/') && !path.slice(4).includes('/') &&
        projNow.manifest.files.includes(path.slice(4))) {
      openProjectFileTab(path.slice(4))
      return
    }
    const prefix = await projectStore.readProjectFilePrefix(
      projNow.name, path, TEXT_FILE_SNIFF_BYTES)
    if (prefix !== null && isTextFilePrefix(prefix)) {
      try {
        await projectService.openExplorerFile(path)
        openExplorerTab(path)
      } catch (err) {
        addMessage(String((err as Error)?.message ?? err))
        openHexTab(path)
      }
      return
    }
    openHexTab(path)
  }, [openProjectFileTab, openExplorerTab, openHexTab,
      registerProjectKdb, registerProjectWave, setMessages])

  const retargetProjectTabs = useCallback((fn: (path: string) => string) => {
    setTabs(prev => prev.map(tb => {
      if (tb.type === 'source' && tb.projectFile) {
        const np = fn(tb.projectFile.path)
        return np === tb.projectFile.path ? tb
          : { ...tb, projectFile: { ...tb.projectFile, path: np },
              label: np.split('/').pop() ?? np }
      }
      if (tb.type === 'hex' && tb.hexFile) {
        const np = fn(tb.hexFile.path)
        return np === tb.hexFile.path ? tb
          : { ...tb, hexFile: { ...tb.hexFile, path: np },
              label: np.split('/').pop() ?? np }
      }
      return tb
    }))
  }, [])

  const handleRenameEntry = useCallback((oldPath: string, newPath: string) => {
    void projectService.renameExplorerEntry(oldPath, newPath).then(() => {
      const oldMember = oldPath.startsWith('src/') && !oldPath.slice(4).includes('/')
        ? oldPath.slice(4) : null
      const newMember = newPath.startsWith('src/') && !newPath.slice(4).includes('/')
        ? newPath.slice(4) : null
      retargetProjectTabs((p) => {
        if (oldMember && p === oldMember) return newMember ?? newPath
        if (p === oldPath) return newPath
        if (p.startsWith(oldPath + '/')) return newPath + p.slice(oldPath.length)
        return p
      })
    }).catch(err => addMessage(String((err as Error)?.message ?? err)))
  }, [retargetProjectTabs, setMessages])

  const handleDeleteEntry = useCallback((path: string) => {
    const projNow = projectService.getCurrent()
    if (!projNow) return
    const isDir = projNow.tree.find(e => e.path === path)?.kind === 'dir'
    const memberNames = path === 'src'
      ? new Set(projNow.manifest.files)
      : new Set<string>()
    void projectService.deleteExplorerEntry(path).then(() => {
      setTabs(prev => prev.filter(tb => {
        const p = tb.projectFile?.path ?? tb.hexFile?.path
        if (!p) return true
        if (p === path) return false
        if (path.startsWith('src/') && !path.slice(4).includes('/') &&
            p === path.slice(4)) return false
        if (memberNames.has(p)) return false
        if (isDir && p.startsWith(path + '/')) return false
        return true
      }))
    }).catch(err => addMessage(String((err as Error)?.message ?? err)))
  }, [setMessages])

  const handleAddToProject = useCallback((path: string) => {
    void projectService.addToProject(path).then(() => {
      if (path.startsWith('src/') && !path.slice(4).includes('/')) {
        const name = path.slice(4)
        retargetProjectTabs((p) => (p === path ? name : p))
      }
    }).catch(err => addMessage(String((err as Error)?.message ?? err)))
  }, [retargetProjectTabs, setMessages])

  const handleRemoveFromProject = useCallback((path: string) => {
    void projectService.removeFromProject(path).then(() => {
      if (path.startsWith('src/') && !path.slice(4).includes('/')) {
        const name = path.slice(4)
        retargetProjectTabs((p) => (p === name ? path : p))
      }
    }).catch(err => addMessage(String((err as Error)?.message ?? err)))
  }, [retargetProjectTabs, setMessages])

  const handleFileDoubleClick = async (fileId: number) => {
    console.log('[App] handleFileDoubleClick called, fileId:', fileId);
    
    // Open file directly - find a module that uses this file
    // and open it from line 1 (not from module's start line)
    const modules = kdbManager.getAllModules();
    const moduleIndex = modules.findIndex(m => m.definition?.fileId === fileId);
    
    if (moduleIndex >= 0) {
      const moduleIdx = moduleIndex + 1; // Convert to 1-based index
      
      // Update global selected module index
      setSelectedModuleIndex(moduleIdx)
      
      // Use unified function to set source display
      // displayModuleId: 0 (invalid) to show entire file
      await setSourceDisplay({
        displayModuleId: 0,        // Invalid ID, show entire file
        selectedModuleId: moduleIdx,
        startFromLine: 1,
        fileId: fileId,            // Must provide fileId
        addToHistory: true
      });
      
      addMessage(`Open file from line 1`)
    }
  }

  const handleSignalDoubleClick = async (signal: Signal, moduleIndex: number, options?: { traceLoads?: boolean }) => {
    // Alt+double-click in the signal panel: trace loads instead of the
    // declaration jump. Adds a Loads-tab group and jumps to the first
    // load's assignment.
    if (options?.traceLoads) {
      const gid = signal.globalId;
      if (!gid) {
        addMessage(`No globalId for signal: ${signal.name}`);
        return;
      }
      const loadLocations = await kdbManager.getLoadsBySignalId(gid);
      if (!loadLocations || loadLocations.length === 0) {
        addMessage(`No loads found for signal: ${signal.name}`);
        return;
      }
      const fullSignal = await kdbManager.buildSignal(gid);
      const { loadManager } = await import('./modules/knowledge/loadManager');
      let clickFileName = '';
      const declFileId = fullSignal?.declaration?.fileId || signal.declaration?.fileId || 0;
      if (declFileId) {
        const fileInfo = await kdbManager.getFileInfo(declFileId);
        if (fileInfo) clickFileName = fileInfo.fullName;
      }
      loadManager.addLoadGroup({
        sourceSignal: {
          globalId: gid,
          fullName: fullSignal?.fullName || signal.fullName || signal.name,
          parentModuleId: signal.parentModuleId,
        },
        clickLocation: {
          fileId: declFileId,
          lineNumber: fullSignal?.declaration?.line || signal.declaration?.line || 0,
          fileName: clickFileName || 'Unknown',
        },
        loads: loadLocations.map(d => ({ loadSignalGlobalId: d.loadSignalGlobalId, line: d.line, kind: d.kind, edgeTriggered: d.edgeTriggered })),
      });
      addMessage(`Added ${loadLocations.length} load(s) for signal: ${signal.name}`);
      const firstLoad = loadLocations[0];
      await handleDriverClick({
        signalGlobalId: firstLoad.loadSignalGlobalId,
        line: firstLoad.line,
      });
      return;
    }
    console.log('[App] handleSignalDoubleClick called, signal:', signal.name, 'declaration:', signal.declaration, 'moduleIndex:', moduleIndex, 'parentModuleId:', signal.parentModuleId)
    
    if (!signal.declaration) {
      addMessage(`No declaration info for ${signal.name}`)
      return
    }
    
    const line = signal.declaration.line;
    const fileId = signal.declaration.fileId;
    
    // Determine display range based on signal's parent module
    // Use the same logic as hierarchy double click
    let displayStartLine: number | undefined;
    let displayEndLine: number | undefined;
    let displayModuleIndex = moduleIndex;
    
    // Get the parent module of this signal
    const parentModuleId = signal.parentModuleId;
    if (parentModuleId > 0) {
      const parentModule = kdbManager.getModuleById(parentModuleId);
      displayModuleIndex = parentModuleId;
      
      if (parentModule) {
        if (!parentModule.isInstance) {
          // Parent is a module definition, use its range
          displayStartLine = parentModule.definition?.startLine;
          displayEndLine = parentModule.definition?.endLine;
        } else {
          // Parent is an instance, find the def_module_id
          const defModuleId = parentModule.defModuleId;
          if (defModuleId > 0) {
            const defModule = kdbManager.getModuleById(defModuleId);
            displayStartLine = defModule?.definition?.startLine;
            displayEndLine = defModule?.definition?.endLine;
          }
        }
      }
    }
    
    console.log('[App] Signal display range:', displayStartLine, '-', displayEndLine, 'for parentModuleId:', parentModuleId);

    // Cross-file declaration (e.g. a package parameter imported into this
    // module): the declaration lives in a different file than the parent
    // module's definition, so forcing the module display would land on the
    // declaration's line number in the WRONG file. Show the declaration's
    // own file instead (file mode), keeping the parent module as context.
    const defRange = displayModuleIndex > 0 ? kdbManager.getDisplayRange(displayModuleIndex) : null;
    if (fileId && defRange && defRange.fileId !== fileId) {
      await setSourceDisplay({
        displayModuleId: 0,
        selectedModuleId: displayModuleIndex,
        startFromLine: line,
        fileId,
        addToHistory: true
      });
      addMessage(`Jump to ${signal.name} declaration (line ${line})`);
      return;
    }

    // Route through setSourceDisplay (fix 5): it performs the project
    // live jump when the declaration is in a project file and otherwise
    // focuses/updates the right snapshot tab. The old hand-rolled path
    // wrote snapshot-tab fields onto whatever tab was active — for a
    // live project tab that silently did nothing (no scroll, no
    // current line shown).
    await setSourceDisplay({
      displayModuleId: displayModuleIndex,
      selectedModuleId: displayModuleIndex,
      startFromLine: line,
      fileId,
      addToHistory: true
    });
    addMessage(`Jump to ${signal.name} declaration (line ${line})`)
  }

  // Handle double-click on signal in waveform window
  // Uses globalId to build full signal info and jump to declaration
  const handleWaveformSignalDoubleClick = async (signal: Signal & { unique_id: number }) => {
    if (signal.fstDerived) {
      addMessage(`No declaration info for ${signal.name} (FST-derived, no KDB)`);
      return;
    }
    console.log('[App] handleWaveformSignalDoubleClick called, signal:', signal.name, 'globalId:', signal.globalId);

    // Use kdbManager to build full signal info from globalId.
    // Pass the signal's short name so buildSignal can use name-based
    // lookup instead of index-based (fixes wrong source jump when the
    // FST signal ordering differs from the Verilog source declaration order).
    const fullSignal = await kdbManager.buildSignal(signal.globalId, signal.name);
    if (!fullSignal) {
      addMessage(`Cannot find signal info for ${signal.name}`);
      return;
    }
    
    if (!fullSignal.declaration) {
      addMessage(`No declaration info for ${signal.name}`);
      return;
    }
    
    const line = fullSignal.declaration.line;
    const fileId = fullSignal.declaration.fileId;
    
    // Determine display range based on signal's parent module
    let displayStartLine: number | undefined;
    let displayEndLine: number | undefined;
    let displayModuleIndex = fullSignal.parentModuleId;
    
    // Get the parent module of this signal
    const parentModuleId = fullSignal.parentModuleId;
    if (parentModuleId > 0) {
      const parentModule = kdbManager.getModuleById(parentModuleId);
      
      if (parentModule) {
        if (!parentModule.isInstance) {
          // Parent is a module definition, use its range
          displayStartLine = parentModule.definition?.startLine;
          displayEndLine = parentModule.definition?.endLine;
        } else {
          // Parent is an instance, find the def_module_id
          const defModuleId = parentModule.defModuleId;
          if (defModuleId > 0) {
            const defModule = kdbManager.getModuleById(defModuleId);
            displayStartLine = defModule?.definition?.startLine;
            displayEndLine = defModule?.definition?.endLine;
          }
        }
      }
    }
    
    console.log('[App] Waveform signal display range:', displayStartLine, '-', displayEndLine, 'for parentModuleId:', parentModuleId);

    // Cross-file declaration: same wrong-file trap as the panel jump —
    // show the declaration's own file (file mode) instead of the parent
    // module's file at the declaration's line number.
    const wfDefRange = displayModuleIndex > 0 ? kdbManager.getDisplayRange(displayModuleIndex) : null;
    if (fileId && wfDefRange && wfDefRange.fileId !== fileId) {
      await setSourceDisplay({
        displayModuleId: 0,
        selectedModuleId: displayModuleIndex,
        startFromLine: line,
        fileId,
        addToHistory: true
      });
      addMessage(`Open source at ${signal.name} declaration (line ${line})`);
      return;
    }

    // Route through setSourceDisplay (fixes 5/7): the old code always
    // created a new tab here, and never set its fileId/jumpSeq.
    await setSourceDisplay({
      displayModuleId: displayModuleIndex,
      selectedModuleId: displayModuleIndex,
      startFromLine: line,
      fileId,
      addToHistory: true
    });
    addMessage(`Open source at ${signal.name} declaration (line ${line})`)
  };

  // Trace drivers of a signal (mirrors double-click on a signal in the source
  // tab). Opens a NEW source tab and jumps to the first driver. If the signal
  // has no drivers, does nothing.
  const handleWaveformSignalTraceDriver = async (signal: Signal & { unique_id: number }) => {
    console.log('[App] handleWaveformSignalTraceDriver called, signal:', signal.name, 'globalId:', signal.globalId);

    const signalGlobalId = signal.globalId;
    if (!signalGlobalId) {
      addMessage(`No globalId for signal: ${signal.name}`);
      return;
    }

    // Get drivers for this signal
    const driverLocations = await kdbManager.getDriverBySignalId(signalGlobalId);
    console.log('[App] driverLocations:', driverLocations);

    // If there is no driver, do nothing.
    if (!driverLocations || driverLocations.length === 0) {
      return;
    }

    // Build the target signal info (for the driver group label).
    const fullSignal = await kdbManager.buildSignal(signalGlobalId);
    if (!fullSignal) {
      addMessage(`Cannot find signal info for ${signal.name}`);
      return;
    }

    // Add a driver group so it shows up in the Drivers tab.
    const { driverManager } = await import('./modules/knowledge/driverManager');
    const driversWithDeclaration = await Promise.all(driverLocations.map(async (d) => {
      const driverSignal = d.driverSignalGlobalId === 0 ? null : await kdbManager.buildSignal(d.driverSignalGlobalId);
      return {
        driverSignalGlobalId: d.driverSignalGlobalId,
        line: d.line,
        driverDeclarationLine: driverSignal?.declaration?.line,
        kind: d.kind,
        edgeTriggered: d.edgeTriggered,
      };
    }));

    // Click location = the target signal's own declaration (where the user
    // "clicked" from the waveform).
    let clickFileId = fullSignal.declaration?.fileId || 0;
    let clickFileName = '';
    if (clickFileId) {
      const fileInfo = await kdbManager.getFileInfo(clickFileId);
      if (fileInfo) clickFileName = fileInfo.fullName;
    }

    driverManager.addDriverGroup({
      targetSignal: {
        globalId: signalGlobalId,
        fullName: fullSignal.fullName,
        parentModuleId: fullSignal.parentModuleId,
      },
      clickLocation: {
        fileId: clickFileId || 0,
        lineNumber: fullSignal.declaration?.line || 0,
        fileName: clickFileName || 'Unknown',
      },
      drivers: driversWithDeclaration,
    });

    addMessage(`Added ${driverLocations.length} driver(s) for signal: ${signal.name}`);

    // Jump to the FIRST driver in a NEW source tab.
    const firstDriver = driverLocations[0];
    // A constant driver (global id 0) has no driver signal: the assignment
    // lives in the target signal's own module, so resolve the jump through
    // the target signal instead of the unrelated signal with global id 0.
    const isConstDriver = firstDriver.driverSignalGlobalId === 0;
    const driverSignal = isConstDriver
      ? fullSignal
      : await kdbManager.buildSignal(firstDriver.driverSignalGlobalId);
    if (!driverSignal) {
      addMessage(`Driver signal not found: ${firstDriver.driverSignalGlobalId}`);
      return;
    }

    const driverModuleId = driverSignal.parentModuleId;
    const driverModule = kdbManager.getModuleById(driverModuleId);
    if (!driverModule) {
      addMessage(`Parent module not found for driver signal: ${driverSignal.name}`);
      return;
    }

    const driverFileId = driverModule.definition?.fileId;
    if (!driverFileId) {
      addMessage(`File not found for driver signal: ${driverSignal.name}`);
      return;
    }

    // Route through setSourceDisplay (batch 2 #6): a trace jump
    // reuses the open source tab like every other jump — this handler
    // used to unconditionally open a new tab.
    await setSourceDisplay({
      displayModuleId: driverModuleId,
      selectedModuleId: driverModuleId,
      startFromLine: firstDriver.line,
      fileId: driverFileId,
      addToHistory: true
    });
    addMessage(isConstDriver
      ? `Jump to driver: constant assignment (line ${firstDriver.line})`
      : `Jump to driver: ${driverSignal.name} (line ${firstDriver.line})`);
  };

  // Trace loads from the waveform (Alt+double-click on a signal name):
  // the dual of handleWaveformSignalTraceDriver. Adds a group to the
  // Loads tab and jumps to the first load's assignment.
  const handleWaveformSignalTraceLoads = async (signal: Signal & { unique_id: number }) => {
    const signalGlobalId = signal.globalId;
    if (!signalGlobalId) {
      addMessage(`No globalId for signal: ${signal.name}`);
      return;
    }

    const loadLocations = await kdbManager.getLoadsBySignalId(signalGlobalId);
    if (!loadLocations || loadLocations.length === 0) {
      addMessage(`No loads found for signal: ${signal.name}`);
      return;
    }

    const fullSignal = await kdbManager.buildSignal(signalGlobalId);
    if (!fullSignal) {
      addMessage(`Cannot find signal info for ${signal.name}`);
      return;
    }

    const { loadManager } = await import('./modules/knowledge/loadManager');
    // Declaration lines / names are resolved lazily by the Loads tab
    // itself (chunked), so a five-figure fanout stays cheap here.
    let clickFileName = '';
    if (fullSignal.declaration?.fileId) {
      const fileInfo = await kdbManager.getFileInfo(fullSignal.declaration.fileId);
      if (fileInfo) clickFileName = fileInfo.fullName;
    }

    loadManager.addLoadGroup({
      sourceSignal: {
        globalId: signalGlobalId,
        fullName: fullSignal.fullName,
        parentModuleId: fullSignal.parentModuleId,
      },
      clickLocation: {
        fileId: fullSignal.declaration?.fileId || 0,
        lineNumber: fullSignal.declaration?.line || 0,
        fileName: clickFileName || 'Unknown',
      },
      loads: loadLocations.map(d => ({ loadSignalGlobalId: d.loadSignalGlobalId, line: d.line, kind: d.kind, edgeTriggered: d.edgeTriggered })),
    });

    addMessage(`Added ${loadLocations.length} load(s) for signal: ${signal.name}`);

    // Jump to the FIRST load's assignment (its line lives in the load
    // signal's def-module file; handleDriverClick resolves it).
    const firstLoad = loadLocations[0];
    await handleDriverClick({
      signalGlobalId: firstLoad.loadSignalGlobalId,
      line: firstLoad.line,
    });
  };

  // Calculate module chain from root to target module
  const getModuleChain = (targetModuleId: number): number[] => {
    const chain: number[] = [];
    let currentId = targetModuleId;

    while (currentId > 0) {
      chain.unshift(currentId); // Add to beginning to maintain root -> child order
      const module = kdbManager.getModuleById(currentId);
      currentId = module?.parentModuleId || 0;
    }

    return chain; // [rootModule, childModule, ..., targetModule]
  };

  // Expand hierarchy to target module (reuses session manager mechanism)
  const expandHierarchyToModule = useCallback((targetModuleId: number) => {
    console.log('[App] Expanding hierarchy to module:', targetModuleId);

    // 1. Calculate all modules to expand (from root to target)
    const chain = getModuleChain(targetModuleId);
    console.log('[App] Module chain:', chain);

    // 2. Update expandedModules (triggers DesignBrowser useEffect)
    setExpandedModules(prev => {
      const newExpanded = new Set(prev);
      chain.forEach(id => newExpanded.add(id));
      return newExpanded;
    });

    // 3. Set selected module
    setSelectedModuleIndex(targetModuleId);
  }, []);

  // Handle signal drop from waveform to signal panel
  const handleSignalDropFromWaveform = useCallback((signalData: {
    globalId: number;
    parentModuleId: number;
    name: string;
    fullName: string;
  }) => {
    console.log('[App] Signal dropped from waveform:', signalData);

    if (!kdbManager.isLoaded()) {
      addMessage('KDB not loaded, cannot navigate to signal');
      return;
    }

    // 1. Expand hierarchy to signal's parent module
    if (signalData.parentModuleId > 0) {
      expandHierarchyToModule(signalData.parentModuleId);
    }

    // 2. Set pending signal to select (for SignalPanel highlight)
    setPendingSelectedSignal(signalData.globalId);
  }, [expandHierarchyToModule]);

  const handleSignalSelect = async (signal: Signal) => {
    console.log('[App] handleSignalSelect called:', signal?.name, 'activeTab:', activeTab);

    // Update MenuBar info text with signal's full hierarchy name
    setMenuBarInfoText(signal.fullName)

    // Store selected signal in active tab for waveform search
    const currentTab = tabs.find(t => t.id === activeTab)
    console.log('[App] Current tab:', currentTab?.type, currentTab?.id);

    if (currentTab?.type === 'waveform') {
      console.log('[App] Storing selected signal in tab:', signal.name);
      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          selectedSignal: signal
        } : tab
      ))
    } else if (currentTab?.type === 'tableview') {
      // For tableview, only select the signal on click (add is on double-click via onSignalAddToTableView)
      console.log('[App] Tableview tab selected signal:', signal.name);
    } else {
      console.log('[App] Not a waveform/tableview tab, skipping selectedSignal storage');
    }
  }

  // Convert local signal name to server signal name (similar to WASM local_to_server_name)
  const convertSignalNameForServer = (
    localName: string,
    signalPrefix: string,
    serverPrefix: string,
    spaceBeforeBracket: boolean
  ): string => {
    // Step 1: Remove local prefix (e.g., "work@tb_top.u_dut.signal" -> "tb_top.u_dut.signal")
    let serverName = localName
    if (signalPrefix && localName.startsWith(signalPrefix)) {
      serverName = localName.slice(signalPrefix.length)
    }
    
    // Step 2: Add server prefix (e.g., "tb_top.u_dut.signal" -> "server@tb_top.u_dut.signal")
    if (serverPrefix) {
      serverName = serverPrefix + serverName
    }
    
    // Step 3: Add space before bracket if needed (e.g., "signal[7:0]" -> "signal [7:0]")
    if (spaceBeforeBracket) {
      serverName = serverName.replace(/\[/g, ' [').replace(/\]\]/g, ']')
    }
    
    return serverName
  }

  // Confirmed wave prefix mappings are scoped PER TAB: each
  // waveform/tableview tab stores its own confirmed mapping in
  // its signalPrefix/serverPrefix/spaceBeforeBracket fields
  // (persisted with the tab in workspace/session state), and a
  // new tab starts unmapped — its first add asks, even if
  // another tab on the same waveform already confirmed a
  // mapping, so two tabs can hold different mappings. Only a
  // user-confirmed mapping is stored on the tab — the
  // auto-discovered currentWaveSignal* form is not, so the
  // first add in each tab still asks. A mapping is a pair of
  // strings where either side may legitimately be '' (CVA6:
  // local '' -> server 'soc.'); presence is therefore tested
  // with !== undefined, never truthiness — the old
  // `signalPrefix !== ''` check is exactly why every CVA6 add
  // re-asked.
  type WavePrefixMapping = {
    localPrefix: string
    serverPrefix: string
    spaceBeforeBracket: boolean
  }
  const getTabWavePrefixMapping = (
    tab: { signalPrefix?: string; serverPrefix?: string; spaceBeforeBracket?: boolean } | undefined
  ): WavePrefixMapping | null => {
    if (tab && tab.signalPrefix !== undefined && tab.serverPrefix !== undefined) {
      return {
        localPrefix: tab.signalPrefix,
        serverPrefix: tab.serverPrefix,
        spaceBeforeBracket: tab.spaceBeforeBracket ?? false,
      }
    }
    return null
  }
  // FST-derived signal (no KDB): fullName is already the exact
  // FST path, so the tab mapping is identity '' -> '' and no
  // prefix discovery/dialog applies.
  const stampIdentityMapping = (signal: Signal) => {
    const spaceBeforeBracket = / \[\d+(?::\d+)?\]$/.test(signal.fullName)
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, signalPrefix: '', serverPrefix: '', spaceBeforeBracket } : tab
    ))
    setCurrentWaveSignalPrefix('')
    setCurrentWaveSignalServerPrefix('')
    setCurrentWaveSignalSpaceBeforeBracket(spaceBeforeBracket)
    updateProviderSettings('', '', spaceBeforeBracket)
  }
  // The unique matched name consistent with a remembered mapping,
  // or null when none / more than one distinct name is consistent
  // (new, ambiguous, or conflicting mapping -> ask again).
  const consistentMatchedName = (
    signal: Signal,
    mapping: WavePrefixMapping,
    result: { matchedNames?: string[]; correctedBitRange?: string }
  ): string | null => {
    if (!result.matchedNames?.length) return null
    let shared = mapping.localPrefix && signal.fullName.startsWith(mapping.localPrefix)
      ? signal.fullName.slice(mapping.localPrefix.length)
      : signal.fullName
    if (result.correctedBitRange) {
      shared = shared.replace(/\s*\[\d+(?::\d+)?\]$/, '') + result.correctedBitRange
    }
    const base = shared.replace(/\s*\[\d+(?::\d+)?\]$/, '')
    const expected = new Set([
      mapping.serverPrefix + shared,
      mapping.serverPrefix + shared.replace(/\[/g, ' [').replace(/\]\]/g, ']'),
      mapping.serverPrefix + base,
    ])
    const consistent = Array.from(new Set(result.matchedNames.filter(n => expected.has(n))))
    return consistent.length === 1 ? consistent[0] : null
  }

  // Add signal to TableView tab directly (after user confirms in dialog)
  const addSignalToTableViewDirect = (signal: Signal) => {
    // Generate unique_id for this signal instance
    const unique_id = nextWaveformSignalIdRef.current++

    // Add signal to the active tableview tab
    // Store original signal name (not converted), WASM will handle conversion using prefix settings
    setTabs(prev => prev.map(tab => {
      if (tab.id === activeTab && tab.type === 'tableview') {
        const currentSignals = tab.tableSignals || []
        // Check if signal already exists (by original full name)
        const exists = currentSignals.some(s => s.name === signal.fullName)
        if (!exists) {
          // Create SignalWithFormat for TableView
          // Store original name, WASM will convert using tab's prefix settings
          const newSignal = {
            globalId: signal.globalId,
            name: signal.fullName, // Store original name, WASM will convert
            row: currentSignals.length,
            width: Math.abs(signal.msb - signal.lsb) + 1,
            drawSigId: signal.globalId, // Will be updated by buildWasmSignals
            // Enum signals default to literal display, like the waveform view
            displayFormat: (signal.enumLiterals && signal.enumLiterals.length > 0)
              ? 'enum' as const
              : 'hex' as const,
            enumLiterals: signal.enumLiterals,
            isSigned: signal.isSigned,
          }
          return { ...tab, tableSignals: [...currentSignals, newSignal] }
        }
      }
      return tab
    }))

    addMessage(`Added signal to tableview: ${signal.name} (ID: ${unique_id})`)
  }

  // Handle signal add to TableView with dialog (similar to handleSignalAddToWaveform)
  const handleSignalAddToTableView = async (signal: Signal) => {
    if (!currentWaveName) {
      addMessage('No waveform loaded')
      return
    }
    if (signal.fstDerived) {
      stampIdentityMapping(signal)
      addSignalToTableViewDirect(signal)
      return
    }

    // Confirmed prefix mapping for this tab/waveform, if any
    // (either side may be '' — presence is !== undefined).
    const activeTabData = tabs.find(t => t.id === activeTab && t.type === 'tableview')
    const rememberedMapping = getTabWavePrefixMapping(activeTabData)

    // Verify signal exists when the wave is searchable: server
    // waves need a connection, locally served waves (project
    // simulation output) are answered by the in-page fallback
    // even with no server — without this, Verilator FST names
    // (top-module instance prefix) never get prefix discovery
    // and signals add blind with names that match nothing.
    if (currentWaveName && (apiService.isConnected() || getWaveGeneration(currentWaveName) > 0)) {
      try {
        // A previously confirmed mapping auto-applies when this
        // signal's match is uniquely consistent with it — no
        // dialog. Ambiguous/conflicting/not-found falls through
        // to discovery and asks again.
        if (rememberedMapping) {
          const result = await searchSignalOnServer(currentWaveName, signal.fullName, rememberedMapping.localPrefix)
          if (result.found && consistentMatchedName(signal, rememberedMapping, result)) {
            const signalHasBitWidth = signal.fullName.includes('[') || !!result.correctedBitRange
            const spaceBeforeBracket = signalHasBitWidth && result.spaceBeforeBracket !== undefined
              ? result.spaceBeforeBracket
              : rememberedMapping.spaceBeforeBracket
            // Stamp the mapping onto this tab (fresh tab / reload)
            // so provider settings and workspace persistence agree.
            setTabs(prev => prev.map(tab =>
              tab.id === activeTab ? {
                ...tab,
                signalPrefix: rememberedMapping.localPrefix,
                serverPrefix: rememberedMapping.serverPrefix,
                spaceBeforeBracket,
              } : tab
            ))
            addSignalToTableViewDirect(applyCorrectedBitRange(signal, result.correctedBitRange))
            return
          }
        }

        // Try to find signal with prefix removal
        const result = await tryFindSignalWithPrefixRemoval(currentWaveName, signal.fullName)

        if (result.found) {
          // Check if multiple server prefixes found - need user selection
          if (result.multipleServerPrefixes && result.allMatches && result.allMatches.length > 1) {

            // Show selection dialog with all matches
            const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
              limit: 1
            })
            const firstSignalName = firstSignalResponse.status === 'success' &&
              firstSignalResponse.data &&
              firstSignalResponse.data.signals.length > 0
              ? firstSignalResponse.data.signals[0].name
              : 'N/A'

            const allMatchesForDialog = result.allMatches.map((match, index) => ({
              index,
              name: match.matchedNames[0] || '',
              localPrefix: match.localPrefix,
              serverPrefix: match.serverPrefix,
              spaceBeforeBracket: match.spaceBeforeBracket,
              matchedNames: match.matchedNames,
              correctedBitRange: match.correctedBitRange
            }))

            setSignalNotFoundInfo({
              attempted: signal.fullName,
              matched: result.matchedNames?.[0] || '',
              prefix: '',  // Will be set after user selection
              serverPrefix: '',  // Will be set after user selection
              spaceBeforeBracket: false,  // Will be set after user selection
              firstAvailable: firstSignalName,
              success: true,
              allMatches: allMatchesForDialog,
              selectedMatchIndex: undefined  // User needs to select
            })
            setPendingSignalToAdd(signal)
            setPendingSignalTabType('tableview')
            setShowSignalNotFoundDialog(true)

            // Wait for user selection in the dialog, then add signal
            return
          }

          // Signal found with single server prefix - always show dialog for user confirmation
          const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
            limit: 1
          })
          const firstSignalName = firstSignalResponse.status === 'success' &&
            firstSignalResponse.data &&
            firstSignalResponse.data.signals.length > 0
            ? firstSignalResponse.data.signals[0].name
            : 'N/A'

          setSignalNotFoundInfo({
            attempted: signal.fullName,
            matched: result.matchedNames?.[0] || '',
            prefix: result.localPrefix || '',
            serverPrefix: result.serverPrefix || '',
            spaceBeforeBracket: result.spaceBeforeBracket ?? false,
            firstAvailable: firstSignalName,
            success: true,
            correctedBitRange: result.correctedBitRange
          })
          setPendingSignalToAdd(signal)
          setPendingSignalTabType('tableview')
          setShowSignalNotFoundDialog(true)
          return
        }

        // Signal not found - show error dialog
        const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
          limit: 1
        })
        const firstSignalName = firstSignalResponse.status === 'success' &&
          firstSignalResponse.data &&
          firstSignalResponse.data.signals.length > 0
          ? firstSignalResponse.data.signals[0].name
          : 'N/A'

        setSignalNotFoundInfo({
          attempted: signal.fullName,
          matched: '',
          prefix: '',
          serverPrefix: '',
          spaceBeforeBracket: false,
          firstAvailable: firstSignalName,
          success: false
        })
        setPendingSignalToAdd(signal)
        setPendingSignalTabType('tableview')
        setShowSignalNotFoundDialog(true)
        return

      } catch (error) {
        addMessage(`Error searching signal: ${signal.name}`)
        return
      }
    }

    // If using mock data or not connected, just add the signal directly
    addSignalToTableViewDirect(signal)
  }

  // Handle word click in source code editor
  // Best-effort: locate the source line where a struct/union/type `name` is
  // defined (typedef ... name / struct name / union name). Returns the file id
  // and 1-based line, or null. Searches the current file first, then falls back
  // to all source files. The KDB does not currently store typedef source
  // locations, so this is a heuristic text search (good enough for jumping).
  const findTypeDefinition = async (
    name: string,
    preferFileId?: number,
  ): Promise<{ fileId: number; line: number } | null> => {
    const esc = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(
      `(?:typedef[\\s\\S]{0,400}?\\b${esc}\\b)` +
      `|(?:\\b(struct|union|class|interface\\s+class)\\b[\\s\\S]{0,200}?\\b${esc}\\b)`,
      'i',
    );
    const lineOf = (text: string): number => {
      const m = re.exec(text);
      if (!m) return 0;
      return text.slice(0, m.index).split('\n').length;
    };
    if (preferFileId) {
      const content = await kdbManager.getSourceFileContent(preferFileId);
      if (content) {
        const line = lineOf(content);
        if (line > 0) return { fileId: preferFileId, line };
      }
    }
    const files = await kdbManager.getAllSourceFileInfo();
    for (const f of files) {
      if (f.id === preferFileId) continue;
      const content = await kdbManager.getSourceFileContent(f.id);
      if (!content) continue;
      const line = lineOf(content);
      if (line > 0) return { fileId: f.id, line };
    }
    return null;
  };

  // Source editor context menu: add the right-clicked signal as a
  // Trace tab endpoint. Resolution mirrors handleWordClick's preamble
  // (active source tab's displayed module scope).
  const handleAddToTrace = async (which: 'from' | 'to', word: string, lineNumber: number) => {
    const activeTabData = tabs.find(t => t.id === activeTab && t.type === 'source');
    if (!activeTabData) return;
    let lookupModuleIndex = activeTabData.displayModuleIndex || activeTabData.moduleIndex;
    if (!lookupModuleIndex && activeTabData.fileId) {
      // File-mode tab (fileId only): resolve the module at the line.
      lookupModuleIndex = kdbManager.findModuleIdAtLocation(activeTabData.fileId, lineNumber) ?? undefined;
    }
    if (!lookupModuleIndex) return;
    if (activeTabData.moduleStartLine && activeTabData.moduleEndLine) {
      if (lineNumber < activeTabData.moduleStartLine || lineNumber > activeTabData.moduleEndLine) return;
    }
    const gid = await kdbManager.findSignalByName(lookupModuleIndex, word);
    if (!gid) {
      addMessage(`'${word}' is not a signal in this module - cannot add to trace`);
      return;
    }
    const sig = await kdbManager.buildSignal(gid);
    if (!sig) return;
    traceManager.setTraceEndpoint(which, gid, sig.fullName);
    addMessage(`Trace ${which === 'from' ? 'From' : 'To'}: ${sig.fullName}`);
  };

  // Shared word-trace machinery: given a resolved module context
  // and a word in KDB (snapshot) coordinates, trace instances,
  // types and signals (drivers on double-click, loads on
  // Alt+double-click). Used by snapshot source tabs
  // (handleWordClick) and by live project tabs
  // (handleProjectWordClick), which first map the click back into
  // snapshot coordinates.
  const traceWordInModule = async (ctx: {
    word: string;
    lineNumber: number;
    isDoubleClick: boolean;
    isAltKey: boolean;
    lookupModuleIndex: number;
    originFileId?: number;
    originDisplayModuleIndex?: number;
  }) => {
    const { word, lineNumber, isDoubleClick, isAltKey, lookupModuleIndex } = ctx;
    const originFileId = ctx.originFileId;
    const originDisplayModuleIndex = ctx.originDisplayModuleIndex;
    // Try to find instance first (batch search) in the displayed module
    console.log('[App] Looking for instance:', word);
    const instanceId = await kdbManager.findInstanceByName(lookupModuleIndex, word);
    console.log('[App] instanceId:', instanceId);
    if (instanceId) {
      const instance = kdbManager.getModuleById(instanceId);
      if (instance) {
        const fullName = kdbManager.calculateModuleFullName(instanceId);
        setMenuBarInfoText(fullName);

        if (isDoubleClick) {
          // Use getDisplayRange to get the display range for the found instance
          const displayRange = kdbManager.getDisplayRange(instanceId);
          if (displayRange) {
            // Update global selected module index to the clicked instance (not def_module)
            // This is the "selected instance" for MenuBar info
            setSelectedModuleIndex(instanceId);
            
            // Use unified function to set source display
            // For Monaco double-click:
            // - displayModule = clicked instance (for lookup context)
            // - highlightLine = def_module's startLine (from getDisplayRange)
            // - moduleIndex unchanged - keep the previously selected instance context
            await setSourceDisplay({
              displayModuleId: instanceId,      // Displayed instance (clicked instance)
              selectedModuleId: undefined,      // Keep existing moduleIndex unchanged
              startFromLine: displayRange.startLine,  // Highlight def_module's startLine
              addToHistory: true
            });
            
            addMessage(`Jump to instance ${instance.name} definition (line ${displayRange.startLine})`);
          }
        }
        return;
      }
    }

    // Double-click on a known struct/union/custom TYPE NAME -> jump to its
    // definition. Check this BEFORE the signal branch. Alt+double-click is
    // reserved for load tracing, so it never takes this branch.
    if (isDoubleClick && !isAltKey) {
      const td = kdbManager.getTypeDefinition(word);
      if (td && td.fileId > 0) {
        addMessage(`Jump to type '${word}' definition (line ${td.startLine})`);
        await setSourceDisplay({
          fileId: td.fileId,
          startFromLine: td.startLine,
          addToHistory: true,
        });
        return;
      }
      // Fallback: heuristic text search across sources (legacy KDBs without a
      // type_definitions table, or types the interpreter could not resolve).
      // Signal precedence: if the word IS a signal in the displayed module,
      // the double-click means "trace driver" (the signal branch below) and
      // the heuristic must not hijack it - its regex matches any word that
      // appears within 400 chars after any 'typedef', even inside string
      // literals (e.g. a $display format string), which covers most signal
      // names in real files.
      const wordSignalId = await kdbManager.findSignalByName(lookupModuleIndex, word);
      const def = wordSignalId
        ? null
        : await findTypeDefinition(word, originFileId ?? undefined);
      if (def) {
        addMessage(`Jump to type '${word}' definition (line ${def.line})`);
        await setSourceDisplay({
          fileId: def.fileId,
          startFromLine: def.line,
          addToHistory: true,
        });
        return;
      }
    }

    // Try to find signal (batch search) in the displayed module
    console.log('[App] Looking for signal:', word);
    const signalGlobalId = await kdbManager.findSignalByName(lookupModuleIndex, word);
    console.log('[App] signalGlobalId:', signalGlobalId);
    if (signalGlobalId) {
      const signal = await kdbManager.buildSignal(signalGlobalId);
      console.log('[App] built signal:', signal?.name, 'isDoubleClick:', isDoubleClick);
      if (signal) {
        setMenuBarInfoText(signal.fullName);
        
        // For double-click on signal, add to Drivers tab; Alt+double-click
        // traces loads instead (Loads tab), mirroring the panel/waveform
        // entries.
        if (isDoubleClick && isAltKey) {
          const loadLocations = await kdbManager.getLoadsBySignalId(signalGlobalId);
          if (loadLocations && loadLocations.length > 0) {
            // clickLocation = where the user clicked (same convention as
            // the driver branch below).
            let fileId = originFileId;
            let fileName = '';
            if (!fileId && originDisplayModuleIndex) {
              const displayModule = kdbManager.getModuleById(originDisplayModuleIndex);
              if (displayModule?.definition?.fileId) {
                fileId = displayModule.definition.fileId;
              }
            }
            if (fileId) {
              const fileInfo = await kdbManager.getFileInfo(fileId);
              if (fileInfo) {
                fileName = fileInfo.fullName;
              }
            }

            const { loadManager } = await import('./modules/knowledge/loadManager');
            loadManager.addLoadGroup({
              sourceSignal: {
                globalId: signalGlobalId,
                fullName: signal.fullName,
                parentModuleId: signal.parentModuleId,
              },
              clickLocation: {
                fileId: fileId || 0,
                lineNumber: lineNumber,
                fileName: fileName || 'Unknown',
              },
              loads: loadLocations.map(d => ({ loadSignalGlobalId: d.loadSignalGlobalId, line: d.line, kind: d.kind, edgeTriggered: d.edgeTriggered })),
            });

            addMessage(`Added ${loadLocations.length} load(s) for signal: ${signal.name}`);

            // Jump to the FIRST load's assignment. No fileId: the line
            // lives in the load signal's def-module file, which
            // handleDriverClick resolves from the signal itself.
            const firstLoad = loadLocations[0];
            await handleDriverClick({
              signalGlobalId: firstLoad.loadSignalGlobalId,
              line: firstLoad.line,
            });
          } else {
            addMessage(`No loads found for signal: ${signal.name}`);
          }
        } else if (isDoubleClick) {
          console.log('[App] Getting drivers for signal:', signalGlobalId);
          // Get driver information for this signal
          const driverLocations = await kdbManager.getDriverBySignalId(signalGlobalId);
          console.log('[App] driverLocations:', driverLocations);
          console.log('[App] driverLocations detailed:', driverLocations.map((d: any) => ({ 
            driverSignalGlobalId: d.driverSignalGlobalId, 
            line: d.line,
            raw: d 
          })));
          
          if (driverLocations && driverLocations.length > 0) {
            // Get current file info
            let fileId = originFileId;
            let fileName = '';
            
            if (!fileId && originDisplayModuleIndex) {
              const displayModule = kdbManager.getModuleById(originDisplayModuleIndex);
              if (displayModule?.definition?.fileId) {
                fileId = displayModule.definition.fileId;
              }
            }
            
            // Get file name
            if (fileId) {
              const fileInfo = await kdbManager.getFileInfo(fileId);
              if (fileInfo) {
                fileName = fileInfo.fullName;
              }
            }
            
            // Import driverManager dynamically to avoid circular dependency
            const { driverManager } = await import('./modules/knowledge/driverManager');
            
            // Get driver declaration lines for each driver
            const driversWithDeclaration = await Promise.all(driverLocations.map(async (d) => {
              const driverSignal = d.driverSignalGlobalId === 0 ? null : await kdbManager.buildSignal(d.driverSignalGlobalId);
              return {
                driverSignalGlobalId: d.driverSignalGlobalId,
                line: d.line,
                driverDeclarationLine: driverSignal?.declaration?.line,
                kind: d.kind,
                edgeTriggered: d.edgeTriggered,
              };
            }));
            
            // Add driver group
            driverManager.addDriverGroup({
              targetSignal: {
                globalId: signalGlobalId,
                fullName: signal.fullName,
                parentModuleId: signal.parentModuleId,
              },
              clickLocation: {
                fileId: fileId || 0,
                lineNumber: lineNumber,
                fileName: fileName || 'Unknown',
              },
              drivers: driversWithDeclaration,
            });

            addMessage(`Added ${driverLocations.length} driver(s) for signal: ${signal.name}`);

            // Also jump the source tab to the driver location with highlight.
            // For a single driver this is unambiguous; for multiple drivers we
            // jump to the first one and the user can pick the others via
            // double-click in the Drivers tab (which calls handleDriverClick too).
            const firstDriver = driverLocations[0];
            await handleDriverClick({
              signalGlobalId: firstDriver.driverSignalGlobalId,
              line: firstDriver.line,
              fileId: fileId || undefined,
            });
          } else {
            addMessage(`No drivers found for signal: ${signal.name}`);
          }
        }
        return;
      }
    }

    // (The type-name jump for double-click is now handled above, before the
    // signal branch, so a type name is never mis-resolved as a spurious signal.)
    console.log('[App] Word not found as instance or signal:', word);
  }

  const handleWordClick = async (word: string, lineNumber: number, isDoubleClick: boolean, isAltKey?: boolean) => {
    console.log('[App] handleWordClick:', word, 'line:', lineNumber, 'double:', isDoubleClick, 'alt:', !!isAltKey);

    // Get current active source tab
    const activeTabData = tabs.find(t => t.id === activeTab && t.type === 'source');
    if (!activeTabData) return;

    // Use displayModuleIndex for lookups (the currently displayed module)
    // If not set, fall back to moduleIndex. File-mode tabs (opened by
    // fileId only, e.g. a compile-error click) carry neither: resolve
    // the module containing the clicked line, or every word click from
    // such a tab would be silently dead.
    let lookupModuleIndex = activeTabData.displayModuleIndex || activeTabData.moduleIndex;
    if (!lookupModuleIndex && activeTabData.fileId) {
      lookupModuleIndex = kdbManager.findModuleIdAtLocation(activeTabData.fileId, lineNumber) ?? undefined;
    }
    if (!lookupModuleIndex) return;
    const module = kdbManager.getModuleById(lookupModuleIndex);
    if (!module) return;

    // Check if line is within module range. The Monaco editor should already
    // have blocked clicks outside the range, but double-check here too.
    if (activeTabData.moduleStartLine && activeTabData.moduleEndLine) {
      if (lineNumber < activeTabData.moduleStartLine || lineNumber > activeTabData.moduleEndLine) {
        console.log('[App] Click outside module range, ignoring');
        return;
      }
    }

    return traceWordInModule({
      word, lineNumber, isDoubleClick, isAltKey: !!isAltKey,
      lookupModuleIndex,
      originFileId: activeTabData.fileId ?? undefined,
      originDisplayModuleIndex: activeTabData.displayModuleIndex ?? undefined,
    });
  }

  // Word double-click in a LIVE project tab: the tab carries no
  // KDB context of its own, so resolve the click against the
  // compiled snapshot — map the live line back to a snapshot line
  // (identity when the file is unedited; an inserted/changed line
  // is not mappable and fails safe with a note), find the module
  // containing it, then run the shared trace machinery. The
  // resulting jump lands back in the live tab via tryLiveJump.
  const handleProjectWordClick = async (snapshotFileId: number | null, path: string, word: string, liveLine: number, isDoubleClick: boolean, isAltKey?: boolean) => {
    if (!isDoubleClick) return;
    if (snapshotFileId == null) {
      addMessage('Compile the project before tracing drivers from its sources');
      return;
    }
    const proj = projectService.getCurrent();
    const fileState = proj?.files.find(f => f.name === path);
    if (!proj || !fileState) return;
    const snapshotText = await kdbManager.getSourceFileContent(snapshotFileId);
    if (snapshotText == null) return;
    const diff = getLineDiff(`${proj.name}/${path}`, snapshotText, fileState.content);
    let snapshotLine: number | null = null;
    if (diff.identical) {
      snapshotLine = liveLine;
    } else {
      const total = snapshotText.split('\n').length;
      for (let sl = 1; sl <= total; sl++) {
        if (diff.mapSnapshotLine(sl) === liveLine) { snapshotLine = sl; break; }
      }
    }
    if (snapshotLine == null) {
      addMessage('That line changed since the last compile — recompile to trace from it');
      return;
    }
    const moduleId = kdbManager.findModuleIdAtLocation(snapshotFileId, snapshotLine);
    if (!moduleId) return;
    await traceWordInModule({
      word, lineNumber: snapshotLine, isDoubleClick, isAltKey: !!isAltKey,
      lookupModuleIndex: moduleId,
      originFileId: snapshotFileId, originDisplayModuleIndex: undefined,
    });
  }

  // Helper function to escape regex special characters
  const escapeRegex = (str: string): string => {
    return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  }

  // Helper function to search signal on server with prefix removal and bit width handling
  // Inputs:
  //   - fullName: full hierarchical name (e.g., "tb_top.u_dut.mem_arid[7:0]")
  //   - localPrefix: local prefix to remove (e.g., "tb_top.u_dut.")
  // Returns: { found, matchedNames?, localPrefix?, serverPrefix?, spaceBeforeBracket?, multipleServerPrefixes? }
  // Note: Now uses $ (end of line) matching to allow server signals with different prefixes
  const searchSignalOnServer = async (
    waveName: string,
    fullName: string,
    localPrefix: string = ''
  ): Promise<{
    found: boolean;
    matchedNames?: string[];  // All matching server signal names
    localPrefix?: string;     // The local prefix that was removed
    serverPrefix?: string;    // The server prefix extracted from matches
    spaceBeforeBracket?: boolean;
    multipleServerPrefixes?: boolean;  // True if multiple different server prefixes found
    serverPrefixes?: string[];  // All distinct server prefixes found (for multi-select)
    correctedBitRange?: string;  // Server's actual bit range (e.g. "[3:0]") when it differs from the local name
  }> => {
    // Remove local prefix if provided
    let sharedName = localPrefix && fullName.startsWith(localPrefix)
      ? fullName.substring(localPrefix.length)
      : fullName

    // Try with bit width first (no space) - match end of line only
    // Use .* prefix to match any server prefix
    let escapedName = escapeRegex(sharedName)

    let response = await apiService.getWaveformSignals(waveName, {
      nameRegex: `.*${escapedName}$`
      // Note: No limit, get all matches
    })

    const signalCount = (response.data as any)?.signal_count ?? 0

    // Check if signal has bit width - if so, we need to also try with space
    const hasBitWidth = sharedName.includes('[')
    
    if (response.status === 'success' && signalCount > 0) {
      const signals = (response.data as any)?.signals ?? []
      const matchedNames = signals.map((s: any) => s.name as string)

      // Extract server prefixes from matched names
      const serverPrefixes = new Set<string>()
      for (const matchedName of matchedNames) {
        if (matchedName.endsWith(sharedName)) {
          const serverPrefix = matchedName.substring(0, matchedName.length - sharedName.length)
          serverPrefixes.add(serverPrefix)
        }
      }

      // If signal has bit width, also try with space
      if (hasBitWidth) {
        const bracketIndex = sharedName.indexOf('[')
        const nameWithSpace = sharedName.substring(0, bracketIndex) + ' ' + sharedName.substring(bracketIndex)
        const escapedNameWithSpace = escapeRegex(nameWithSpace)

        const responseWithSpace = await apiService.getWaveformSignals(waveName, {
          nameRegex: `.*${escapedNameWithSpace}$`
        })

        const signalCountWithSpace = (responseWithSpace.data as any)?.signal_count ?? 0

        if (responseWithSpace.status === 'success' && signalCountWithSpace > 0) {
          const signalsWithSpace = (responseWithSpace.data as any)?.signals ?? []
          const matchedNamesWithSpace = signalsWithSpace.map((s: any) => s.name as string)

          // Extract server prefixes
          const serverPrefixesWithSpace = new Set<string>()
          for (const matchedName of matchedNamesWithSpace) {
            if (matchedName.endsWith(nameWithSpace)) {
              const serverPrefix = matchedName.substring(0, matchedName.length - nameWithSpace.length)
              serverPrefixesWithSpace.add(serverPrefix)
            }
          }

          // Return with space = true
          return {
            found: true,
            matchedNames: matchedNamesWithSpace,
            localPrefix,
            serverPrefix: serverPrefixesWithSpace.size === 1 ? Array.from(serverPrefixesWithSpace)[0] : undefined,
          spaceBeforeBracket: true,
          multipleServerPrefixes: serverPrefixesWithSpace.size > 1,
          serverPrefixes: Array.from(serverPrefixesWithSpace)
        }
        }
      }

      // Return with space = false (either no bit width, or no match with space)
      return {
        found: true,
        matchedNames,
        localPrefix,
        serverPrefix: serverPrefixes.size === 1 ? Array.from(serverPrefixes)[0] : undefined,
        spaceBeforeBracket: false,
        multipleServerPrefixes: serverPrefixes.size > 1,
        serverPrefixes: Array.from(serverPrefixes)
      }
    }

    // If not found with bit width, and has bit width, try without bit width or with space
    if (hasBitWidth) {
      const bracketIndex = sharedName.indexOf('[')
      const nameWithoutBitWidth = sharedName.substring(0, bracketIndex)
      escapedName = escapeRegex(nameWithoutBitWidth)

      response = await apiService.getWaveformSignals(waveName, {
        nameRegex: `.*${escapedName}$`
      })

      const signalCountNoWidth = (response.data as any)?.signal_count ?? 0

      // Don't return immediately - continue to try with space
      // Store result for later use
      let foundWithoutBitWidth = false
      let matchedNamesWithoutBitWidth: string[] = []
      let serverPrefixesWithoutBitWidth = new Set<string>()
      
      if (response.status === 'success' && signalCountNoWidth > 0) {
        const signals = (response.data as any)?.signals ?? []
        matchedNamesWithoutBitWidth = signals.map((s: any) => s.name as string)

        // Extract server prefixes
        for (const matchedName of matchedNamesWithoutBitWidth) {
          if (matchedName.endsWith(nameWithoutBitWidth)) {
            const serverPrefix = matchedName.substring(0, matchedName.length - nameWithoutBitWidth.length)
            serverPrefixesWithoutBitWidth.add(serverPrefix)
          }
        }
        foundWithoutBitWidth = true
      }

      // Try with space before bracket (e.g., "mem_arid [7:0]")
      const nameWithSpace = sharedName.substring(0, bracketIndex) + ' ' + sharedName.substring(bracketIndex)
      escapedName = escapeRegex(nameWithSpace)

      response = await apiService.getWaveformSignals(waveName, {
        nameRegex: `.*${escapedName}$`
      })

      const signalCountWithSpace = (response.data as any)?.signal_count ?? 0

      if (response.status === 'success' && signalCountWithSpace > 0) {
        const signals = (response.data as any)?.signals ?? []
        const matchedNames = signals.map((s: any) => s.name as string)

        // Extract server prefixes
        const serverPrefixes = new Set<string>()
        for (const matchedName of matchedNames) {
          if (matchedName.endsWith(nameWithSpace)) {
            const serverPrefix = matchedName.substring(0, matchedName.length - nameWithSpace.length)
            serverPrefixes.add(serverPrefix)
          }
        }

        return {
          found: true,
          matchedNames,
          localPrefix,
          serverPrefix: serverPrefixes.size === 1 ? Array.from(serverPrefixes)[0] : undefined,
          spaceBeforeBracket: true,
          multipleServerPrefixes: serverPrefixes.size > 1,
          serverPrefixes: Array.from(serverPrefixes)
        }
      }

      // If no match with space, return result without bit width
      if (foundWithoutBitWidth) {
        return {
          found: true,
          matchedNames: matchedNamesWithoutBitWidth,
          localPrefix,
          serverPrefix: serverPrefixesWithoutBitWidth.size === 1 ? Array.from(serverPrefixesWithoutBitWidth)[0] : undefined,
          spaceBeforeBracket: false,
          multipleServerPrefixes: serverPrefixesWithoutBitWidth.size > 1,
          serverPrefixes: Array.from(serverPrefixesWithoutBitWidth)
        }
      }
    }

    // Final fallback: the KDB may store no bit range (scalar) or a wrong
    // element-only bit range while the FST flattens the signal to
    // `name[N:M]` (e.g. packed arrays whose dimensions Surelog cannot
    // const-fold, like `CVA6Cfg.INSTR_PER_FETCH-1`). Retry matching the
    // base name followed by ANY bit range (with or without a space) and
    // report the server's actual range back via `correctedBitRange` so the
    // caller can fix up the local signal name to match exactly.
    {
      const bracketIdx = sharedName.indexOf('[')
      const baseName = (bracketIdx >= 0 ? sharedName.substring(0, bracketIdx) : sharedName).trimEnd()
      if (baseName.length > 0) {
        const escapedBase = escapeRegex(baseName)
        const wildcardResponse = await apiService.getWaveformSignals(waveName, {
          nameRegex: `.*${escapedBase} ?\\[\\d+(:\\d+)?\\]$`
        })
        const wildcardCount = (wildcardResponse.data as any)?.signal_count ?? 0
        if (wildcardResponse.status === 'success' && wildcardCount > 0) {
          const signals = (wildcardResponse.data as any)?.signals ?? []
          const matchedNames = signals.map((s: any) => s.name as string)
          // Parse each match into: (server prefix)(base)( space?)(bit range)
          const tailRe = new RegExp(`^(.*?)${escapedBase}( ?)(\\[\\d+(?::\\d+)?\\])$`)
          const serverPrefixes = new Set<string>()
          let spaceBeforeBracket = false
          let correctedBitRange: string | undefined
          for (const matchedName of matchedNames) {
            const m = matchedName.match(tailRe)
            if (m) {
              serverPrefixes.add(m[1])
              if (m[2] === ' ') spaceBeforeBracket = true
              if (correctedBitRange === undefined) correctedBitRange = m[3]
            }
          }
          if (serverPrefixes.size > 0) {
            return {
              found: true,
              matchedNames,
              localPrefix,
              serverPrefix: serverPrefixes.size === 1 ? Array.from(serverPrefixes)[0] : undefined,
              spaceBeforeBracket,
              multipleServerPrefixes: serverPrefixes.size > 1,
              serverPrefixes: Array.from(serverPrefixes),
              correctedBitRange
            }
          }
        }
      }
    }

    return { found: false }
  }

  // Rewrites a signal's name/fullName/msb/lsb to the server's actual bit
  // range (from searchSignalOnServer's correctedBitRange fallback) so the
  // WASM local->server name conversion produces an exact waveform match.
  const applyCorrectedBitRange = (signal: Signal, correctedBitRange?: string): Signal => {
    if (!correctedBitRange) return signal
    const m = correctedBitRange.match(/^\[(\d+)(?::(\d+))?\]$/)
    if (!m) return signal
    const msb = parseInt(m[1], 10)
    const lsb = m[2] !== undefined ? parseInt(m[2], 10) : msb
    const rewrite = (s: string) => s.replace(/\s*\[\d+(?::\d+)?\]$/, '') + correctedBitRange
    return { ...signal, name: rewrite(signal.name), fullName: rewrite(signal.fullName), msb, lsb }
  }

  // Helper function to try finding signal with prefix removal
  // Returns all matching results for user selection if multiple server prefixes found
  const tryFindSignalWithPrefixRemoval = async (
    waveName: string,
    signalName: string
  ): Promise<{
    found: boolean;
    matchedNames?: string[];
    localPrefix?: string;
    serverPrefix?: string;
    spaceBeforeBracket?: boolean;
    multipleServerPrefixes?: boolean;
    correctedBitRange?: string;
    allMatches?: Array<{
      serverPrefix: string;
      matchedNames: string[];
      localPrefix: string;
      spaceBeforeBracket: boolean;
      correctedBitRange?: string;
    }>;
  }> => {
    // Collect all successful matches with different prefixes
    const allMatches: Array<{
      serverPrefix: string;
      matchedNames: string[];
      localPrefix: string;
      spaceBeforeBracket: boolean;
      correctedBitRange?: string;
    }> = []

    // Try hierarchical prefix removal
    // Start with empty prefix and progressively remove hierarchical levels
    // Both '.' and '@' are treated as hierarchical separators
    let currentName = signalName
    let removedHierarchicalPrefix = ''

    while (currentName.length > 0) {
      const fullLocalPrefix = removedHierarchicalPrefix

      const result = await searchSignalOnServer(waveName, signalName, fullLocalPrefix)
      if (result.found && result.matchedNames) {
        // Compute the shared (tail) name so we can re-group matches by server prefix
        const sharedName = fullLocalPrefix && signalName.startsWith(fullLocalPrefix)
          ? signalName.substring(fullLocalPrefix.length)
          : signalName

        if (result.multipleServerPrefixes && result.serverPrefixes && result.serverPrefixes.length > 0) {
          // Multiple distinct server prefixes: record one entry per prefix so the
          // user can choose which hierarchy the local signal maps to.
          // When the match came from the corrected-bit-range fallback, the
          // matched names end with the SERVER's bit range, not sharedName's.
          const baseShared = sharedName.replace(/\s*\[\d+(?::\d+)?\]$/, '')
          for (const sp of result.serverPrefixes) {
            const namesForPrefix = result.matchedNames.filter(n =>
              n === sp + sharedName ||
              (result.correctedBitRange !== undefined &&
                (n === sp + baseShared + result.correctedBitRange ||
                 n === sp + baseShared + ' ' + result.correctedBitRange)))
            if (namesForPrefix.length > 0) {
              allMatches.push({
                serverPrefix: sp,
                matchedNames: namesForPrefix,
                localPrefix: fullLocalPrefix,
                spaceBeforeBracket: result.spaceBeforeBracket ?? false,
                correctedBitRange: result.correctedBitRange
              })
            }
          }
          // Do NOT return immediately; let the loop continue and the end-of-loop
          // grouping surface the multi-prefix selection dialog.
        } else if (result.serverPrefix !== undefined) {
          // Single server prefix - add to matches
          allMatches.push({
            serverPrefix: result.serverPrefix,
            matchedNames: result.matchedNames,
            localPrefix: fullLocalPrefix,
            spaceBeforeBracket: result.spaceBeforeBracket ?? false,
            correctedBitRange: result.correctedBitRange
          })

          // If only one server prefix found, return immediately
          if (!result.multipleServerPrefixes) {
            return {
              found: true,
              matchedNames: result.matchedNames,
              localPrefix: fullLocalPrefix,
              serverPrefix: result.serverPrefix,
              spaceBeforeBracket: result.spaceBeforeBracket,
              correctedBitRange: result.correctedBitRange
            }
          }
        }
      }

      // Remove next hierarchical level (find first separator: '.' or '@')
      const dotIndex = currentName.indexOf('.')
      const atIndex = currentName.indexOf('@')
      
      // Find the earliest separator
      let separatorIndex = -1
      if (dotIndex !== -1 && atIndex !== -1) {
        separatorIndex = Math.min(dotIndex, atIndex)
      } else if (dotIndex !== -1) {
        separatorIndex = dotIndex
      } else if (atIndex !== -1) {
        separatorIndex = atIndex
      }
      
      if (separatorIndex === -1) break

      removedHierarchicalPrefix = removedHierarchicalPrefix + currentName.substring(0, separatorIndex + 1)
      currentName = currentName.substring(separatorIndex + 1)
    }

    // If we found matches but need user to select server prefix
    if (allMatches.length > 0) {
      // Group matches by server prefix
      const groupedByServerPrefix = new Map<string, typeof allMatches[0]>()
      for (const match of allMatches) {
        if (!groupedByServerPrefix.has(match.serverPrefix)) {
          groupedByServerPrefix.set(match.serverPrefix, match)
        }
      }

      if (groupedByServerPrefix.size === 1) {
        // Only one unique server prefix across all matches
        const match = Array.from(groupedByServerPrefix.values())[0]
        return {
          found: true,
          matchedNames: match.matchedNames,
          localPrefix: match.localPrefix,
          serverPrefix: match.serverPrefix,
          spaceBeforeBracket: match.spaceBeforeBracket,
          correctedBitRange: match.correctedBitRange
        }
      } else {
        // Multiple server prefixes - need user selection
        return {
          found: true,
          multipleServerPrefixes: true,
          allMatches: Array.from(groupedByServerPrefix.values())
        }
      }
    }

    return { found: false }
  }

  const handleSignalAddToWaveform = async (signal: Signal) => {
    // If no waveform loaded and not already using mock data, ask user
    if (!currentWaveName && !useMockData) {
      setPendingMockSignal(signal)
      setShowMockDataDialog(true)
      return
    }
    if (signal.fstDerived && currentWaveName) {
      stampIdentityMapping(signal)
      addSignalToWaveform(signal, signal.fullName)
      return
    }

    // Confirmed prefix mapping for this tab/waveform, if any
    // (either side may be '' — presence is !== undefined).
    const activeTabData = tabs.find(t => t.id === activeTab && t.type === 'waveform')
    const rememberedMapping = currentWaveName
      ? getTabWavePrefixMapping(activeTabData)
      : null
    const hasTabPrefixSettings = rememberedMapping !== null

    // Verify signal exists when the wave is searchable: server
    // waves need a connection, locally served waves (project
    // simulation output) are answered by the in-page fallback
    // even with no server — without this, Verilator FST names
    // (top-module instance prefix) never get prefix discovery
    // and signals add blind with names that match nothing.
    if (currentWaveName && (apiService.isConnected() || getWaveGeneration(currentWaveName) > 0)) {
      try {
        // A previously confirmed mapping auto-applies when this
        // signal's match is uniquely consistent with it — no
        // dialog. Ambiguous/conflicting/not-found falls through
        // to discovery and asks again.
        if (rememberedMapping) {
          const result = await searchSignalOnServer(currentWaveName, signal.fullName, rememberedMapping.localPrefix)
          const matchedName = result.found
            ? consistentMatchedName(signal, rememberedMapping, result)
            : null
          if (matchedName) {
            // Only update spaceBeforeBracket if the SERVER name has a bit width.
            // That is the case when the local name has '[' OR when the search
            // resolved via the wildcard fallback (correctedBitRange set): a
            // struct/array's KDB name has no bracket, but the server stores it
            // as `name [64:0]` / `name[64:0]`, and applyCorrectedBitRange will
            // append that range below — so the detected spaceBeforeBracket MUST
            // be applied or the WASM builds the wrong server name (404 loop).
            const signalHasBitWidth = signal.fullName.includes('[') || !!result.correctedBitRange
            const spaceBeforeBracket = signalHasBitWidth && result.spaceBeforeBracket !== undefined
              ? result.spaceBeforeBracket
              : rememberedMapping.spaceBeforeBracket
            // Stamp the mapping onto this tab (fresh tab / reload)
            // so provider settings and workspace persistence agree.
            setTabs(prev => prev.map(tab =>
              tab.id === activeTab ? {
                ...tab,
                signalPrefix: rememberedMapping.localPrefix,
                serverPrefix: rememberedMapping.serverPrefix,
                spaceBeforeBracket,
              } : tab
            ))
            setCurrentWaveSignalPrefix(rememberedMapping.localPrefix)
            setCurrentWaveSignalServerPrefix(rememberedMapping.serverPrefix)
            setCurrentWaveSignalSpaceBeforeBracket(spaceBeforeBracket)
            updateProviderSettings(rememberedMapping.localPrefix, rememberedMapping.serverPrefix, spaceBeforeBracket)
            addSignalToWaveform(
              applyCorrectedBitRange(signal, result.correctedBitRange),
              matchedName
            )
            return
          }
        }

        // Try to find signal with prefix removal
        const result = await tryFindSignalWithPrefixRemoval(currentWaveName, signal.fullName)

        if (result.found) {
          // Check if multiple server prefixes found - need user selection
          if (result.multipleServerPrefixes && result.allMatches && result.allMatches.length > 1) {

            // Show selection dialog with all matches
            const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
              limit: 1
            })
            const firstSignalName = firstSignalResponse.status === 'success' &&
              firstSignalResponse.data &&
              firstSignalResponse.data.signals.length > 0
              ? firstSignalResponse.data.signals[0].name
              : 'N/A'

            setSignalNotFoundInfo({
              attempted: signal.fullName,
              matched: result.matchedNames?.[0] || '',
              prefix: '',  // Will be set after user selection
              serverPrefix: '',  // Will be set after user selection
              spaceBeforeBracket: false,  // Will be set after user selection
              firstAvailable: firstSignalName,
              success: true,
              allMatches: result.allMatches,
              selectedMatchIndex: undefined  // User needs to select
            })
            setPendingSignalToAdd(signal)  // Store signal to add after user confirms
            setPendingSignalTabType('waveform')  // Set tab type for waveform
            setShowSignalNotFoundDialog(true)

            // Wait for user selection in the dialog, then add signal
            return
          }

          // Signal found with single server prefix - always show dialog for user confirmation
          const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
            limit: 1
          })
          const firstSignalName = firstSignalResponse.status === 'success' &&
            firstSignalResponse.data &&
            firstSignalResponse.data.signals.length > 0
            ? firstSignalResponse.data.signals[0].name
            : 'N/A'

          setSignalNotFoundInfo({
            attempted: signal.fullName,
            matched: result.matchedNames?.[0] || '',
            prefix: result.localPrefix || '',
            serverPrefix: result.serverPrefix || '',
            spaceBeforeBracket: result.spaceBeforeBracket ?? false,
            firstAvailable: firstSignalName,
            success: true,
            correctedBitRange: result.correctedBitRange
          })
          setPendingSignalToAdd(signal)  // Store signal to add after user confirms
          setPendingSignalTabType('waveform')  // Set tab type for waveform
          setShowSignalNotFoundDialog(true)
          return
        } else {
          // Unpacked-array fallback: the signal's own name may have no
          // waveform because it is an unpacked array whose elements are
          // separate server signals (`name[i]`) — Surelog's UHDM drops the
          // dimension for variable-declared unpacked arrays, so the KDB
          // cannot carry it. If indexed elements exist, add the signal as
          // an unpacked array (the waveform view expands it into the real
          // element signals) instead of reporting it as not found.
          {
            const localBase = signal.fullName.replace(/\[\d+:\d+\]$/, '')
            const atPos = localBase.indexOf('@')
            const base = atPos >= 0 ? localBase.slice(atPos + 1) : localBase
            const esc = base.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
            try {
              const elemResp = await apiService.getWaveformSignals(currentWaveName, {
                nameRegex: `${esc}\\[\\d+\\]`
              })
              const re = new RegExp(`${esc}\\[(\\d+)\\]`)
              const idx: number[] = []
              let firstElemName = ''
              for (const s of elemResp.data?.signals ?? []) {
                const m = s.name.match(re)
                if (m) {
                  idx.push(parseInt(m[1], 10))
                  if (!firstElemName) firstElemName = s.name
                }
              }
              if (idx.length > 0) {
                const lo = Math.min(...idx)
                const hi = Math.max(...idx)
                // Establish the tab's prefix settings from the discovered
                // element name when the tab does not have them yet — the
                // same settings the prefix-adjustment dialog produces for
                // a directly-found signal. Without them the provider
                // builds server names from the raw local names and every
                // element fetch 404s.
                if (!hasTabPrefixSettings && firstElemName) {
                  const pos = firstElemName.indexOf(base)
                  if (pos >= 0) {
                    const derivedServerPrefix = firstElemName.slice(0, pos)
                    const derivedLocalPrefix = atPos >= 0 ? localBase.slice(0, atPos + 1) : ''
                    const after = firstElemName.slice(pos + base.length)
                    const derivedSpace = /^\[\d+\]\s\[/.test(after)
                    setTabs(prev => prev.map(tab =>
                      tab.id === activeTab ? {
                        ...tab,
                        signalPrefix: derivedLocalPrefix,
                        serverPrefix: derivedServerPrefix,
                        spaceBeforeBracket: derivedSpace,
                      } : tab
                    ))
                    setCurrentWaveSignalPrefix(derivedLocalPrefix)
                    setCurrentWaveSignalServerPrefix(derivedServerPrefix)
                    setCurrentWaveSignalSpaceBeforeBracket(derivedSpace)
                    updateProviderSettings(derivedLocalPrefix, derivedServerPrefix, derivedSpace)
                  }
                }
                addSignalToWaveform({
                  ...signal,
                  unpackedArray: true,
                  arrayDims: [{ msb: hi, lsb: lo, size: hi - lo + 1 }],
                })
                return
              }
            } catch {
              // probe failed: fall through to the not-found dialog
            }
          }

          // Signal not found even after prefix removal
          const firstSignalResponse = await apiService.getWaveformSignals(currentWaveName, {
            limit: 1
          })

          const firstSignalName = firstSignalResponse.status === 'success' &&
            firstSignalResponse.data &&
            firstSignalResponse.data.signals.length > 0
            ? firstSignalResponse.data.signals[0].name
            : 'N/A'

          // Show dialog with info
          setSignalNotFoundInfo({
            attempted: signal.fullName,
            matched: '',
            prefix: '',
            serverPrefix: '',
            spaceBeforeBracket: false,
            firstAvailable: firstSignalName,
            success: false
          })
          setShowSignalNotFoundDialog(true)
        }
      } catch (error) {
        console.error('Error checking signal on server:', error)
        // If API call fails, still add the signal (fallback behavior)
        addSignalToWaveform(signal)
      }
    } else {
      // No server connection or no waveform loaded, add directly
      addSignalToWaveform(signal)
    }
  }
  
  const addSignalToWaveform = (signal: Signal, resolvedWaveName?: string) => {
    // Generate unique_id for this signal instance
    const unique_id = nextWaveformSignalIdRef.current++

    // Create waveform signal with unique_id. Keep the resolved
    // waveform path (when prefix discovery matched one) on the
    // signal so waveform search looks up the name that actually
    // exists in the FST/server instead of rebuilding it from tab
    // prefix settings.
    const waveformSignal: Signal & { unique_id: number } = {
      ...signal,
      ...(resolvedWaveName ? { waveSignalName: resolvedWaveName } : {}),
      unique_id,
    }
    
    // Add signal to the active waveform tab
    setTabs(prev => prev.map(tab => {
      if (tab.id === activeTab && tab.type === 'waveform') {
        const currentSignals = tab.signals || []
        // Check if signal already exists (by fullName)
        const exists = currentSignals.some(s => s.fullName === signal.fullName)
        if (!exists) {
          return { ...tab, signals: [...currentSignals, waveformSignal] }
        }
      }
      return tab
    }))
    
    addMessage(`Added signal to waveform: ${signal.name} (ID: ${unique_id})`)

    // Enrich width/dimension from the waveform (FST). Surelog/UHDM cannot
    // resolve parameter-typed struct/array member widths (e.g. a
    // `logic [CVA6Cfg.VLEN-1:0]` field inside a `localparam type` struct), so the
    // KDB stores msb===lsb===0. The true flattened width lives in the waveform;
    // pulling it here lets signalExpansion.ts synthesize the correct array
    // dimension and struct field bit-ranges when the signal is later expanded.
    if (currentWaveName && waveformSignal.msb === waveformSignal.lsb) {
      const waveName = currentWaveName
      const myId = unique_id
      const signalName = signal.fullName
      waveManager
        .getSignalWidth(waveName, signalName)
        .then((width) => {
          if (!width || width <= 1) return
          setTabs((prev) =>
            prev.map((tab) => {
              if (tab.id === activeTab && tab.type === 'waveform') {
                const currentSignals = tab.signals || []
                return {
                  ...tab,
                  signals: currentSignals.map((s) =>
                    s.unique_id === myId ? { ...s, msb: width - 1, lsb: 0 } : s,
                  ),
                }
              }
              return tab
            }),
          )
        })
        .catch(() => {
          /* leave KDB width as-is if the server is unavailable */
        })
    }
  }
  
  const handleMockDataConfirm = () => {
    setShowMockDataDialog(false)
    setUseMockData(true)
    addMessage('Using mock data for waveform display')
    
    // Add the pending signal
    if (pendingMockSignal) {
      addSignalToWaveform(pendingMockSignal)
      setPendingMockSignal(null)
    }
  }
  
  const handleMockDataCancel = () => {
    setShowMockDataDialog(false)
    setPendingMockSignal(null)
    addMessage('Please load a waveform file to view signal data')
  }

  // Every signal currently on a waveform tab. The display list lives in
  // tab.groups: tab.signals is only a transient queue that WaveformWindow
  // drains via handleSignalsProcessed once a signal lands in a group, so
  // in steady state tab.signals is empty even when the tab shows signals.
  const collectWaveformTabSignals = (tab: Tab): Array<Signal & { unique_id: number }> => {
    const collected: Array<Signal & { unique_id: number }> = []
    if (tab.groups) {
      for (const group of Object.values(tab.groups)) {
        collected.push(...(group.signals as Array<Signal & { unique_id: number }>))
      }
    }
    collected.push(...((tab.signals || []) as Array<Signal & { unique_id: number }>))
    return collected
  }

  const handleSignalRemove = (signal: Signal & { unique_id: number }) => {
    // Remove signal from the active waveform tab
    setTabs(prev => prev.map(tab => {
      if (tab.id === activeTab && tab.type === 'waveform') {
        const currentSignals = tab.signals || []
        // 使用 unique_id 精确删除指定的信号实例
        const remainingSignals = currentSignals.filter(s => s.unique_id !== signal.unique_id)
        // The waveform display list is built from tab.groups, so the signal
        // must be removed from every group as well (mirrors the removal in
        // WaveformWindow.handleRemoveSignal). Without this, the Waveform
        // menu's Remove Signal dropped the signal from tab.signals only and
        // it stayed rendered via its group.
        let remainingGroups = tab.groups
        let groupsChanged = false
        if (remainingGroups) {
          const nextGroups: typeof remainingGroups = {}
          for (const [groupId, group] of Object.entries(remainingGroups)) {
            const filtered = group.signals.filter(s => s.unique_id !== signal.unique_id)
            if (filtered.length !== group.signals.length) {
              groupsChanged = true
              nextGroups[groupId] = { ...group, signals: filtered }
            } else {
              nextGroups[groupId] = group
            }
          }
          if (groupsChanged) remainingGroups = nextGroups
        }
        if (remainingSignals.length !== currentSignals.length || groupsChanged) {
          return { ...tab, signals: remainingSignals, groups: remainingGroups }
        }
      }
      return tab
    }))
    addMessage(`Removed signal from waveform: ${signal.name}`)
  }

  // Surfaces the existing "Signal Not Found" dialog when a signal that was
  // added to the waveform tab turns out to not exist on the server (detected
  // during render, then auto-removed). Mirrors the not-found UX of the
  // search/add flow.
  const handleSignalNotFoundFromRender = useCallback(async (attempted: string) => {
    let firstAvailable = 'N/A'
    if (currentWaveName) {
      try {
        const resp = await apiService.getWaveformSignals(currentWaveName, { limit: 1 })
        if (resp.status === 'success' && resp.data && resp.data.signals.length > 0) {
          firstAvailable = resp.data.signals[0].name
        }
      } catch {
        // best-effort; fall back to 'N/A'
      }
    }
    setSignalNotFoundInfo({
      attempted,
      matched: '',
      prefix: '',
      serverPrefix: '',
      spaceBeforeBracket: false,
      firstAvailable,
      success: false,
    })
    setShowSignalNotFoundDialog(true)
  }, [currentWaveName])

  // Tab management functions
  // For waveform tabs, optional customRange can be provided by user
  const handleAddTab = (type: 'source' | 'waveform' | 'tableview' | 'diagram', customRange?: { start: number; end: number }) => {
    // Get the counter for this tab type and increment it
    const counter = tabCounters.current[type]++
    const newId = `${type}-${counter}`

    // For waveform tabs, use current waveform's time settings
    const isWaveform = type === 'waveform'
    const isTableView = type === 'tableview'
    // Note: timeConfig is now global only, no longer stored per-tab
    // All waveform and tableview tabs use currentWaveDisplayUnitPerLoD0

    // Determine waveform total range:
    // - If user provides customRange, use that
    // - Otherwise use saved custom range from waveform selection
    // - Otherwise use server returned range (currentWaveEndTime)
    // This range will be saved for viewport sanity checks
    const waveformRange = isWaveform
      ? (customRange ?? currentWaveCustomRange ?? { start: 0, end: currentWaveEndTime })
      : undefined

    // Set viewport end time to waveform's range (with validation)
    let viewport = undefined
    if (isWaveform && waveformRange) {
      const sanitized = sanitizeTimeRange(waveformRange.start, waveformRange.end, waveformRange)
      viewport = { timeStart: sanitized.timeStart, timeEnd: sanitized.timeEnd }
    }

    // Check if current active tab is waveform and we're creating a tableview
    // If so, inherit viewport time range and signals from expanded groups
    let tableStartTime: number | undefined = undefined
    let tableEndTime: number | undefined = undefined
    let tableSignals: SignalWithFormat[] | undefined = undefined
    let tableSignalPrefix: string | undefined = undefined
    let tableServerPrefix: string | undefined = undefined
    let tableSpaceBeforeBracket: boolean | undefined = undefined
    let tableColumnRadix: Record<string, 'hex' | 'bin' | 'oct' | 'dec' | 'enum'> | undefined = undefined

    if (isTableView) {
      const activeWaveformTab = tabs.find(t => t.type === 'waveform' && t.id === activeTab)
      if (activeWaveformTab) {
        // Inherit viewport time range from waveform
        if (activeWaveformTab.viewport) {
          tableStartTime = activeWaveformTab.viewport.timeStart
          tableEndTime = activeWaveformTab.viewport.timeEnd
        }

        // Seed prefix settings from the source waveform tab
        // (its signals are carried over); from here the table
        // tab's mapping is its own and can diverge.
        tableSignalPrefix = activeWaveformTab.signalPrefix
        tableServerPrefix = activeWaveformTab.serverPrefix
        tableSpaceBeforeBracket = activeWaveformTab.spaceBeforeBracket

        // Extract signals from expanded groups
        const groups = activeWaveformTab.groups || {}
        const signalDisplayFormats = activeWaveformTab.signalDisplayFormats || {}
        const extractedSignals: SignalWithFormat[] = []
        const columnRadixMap: Record<string, 'hex' | 'bin' | 'oct' | 'dec' | 'enum'> = {}
        let rowCounter = 0

        Object.values(groups).forEach(group => {
          if (group.expanded && group.signals) {
            group.signals.forEach(signal => {
              // Get the display format for this signal from waveform tab.
              // With no explicit format, an enum signal defaults to 'enum'
              // (the same defaulting the wave view and the panel-add path
              // apply); anything else falls back to 'hex'.
              const displayFormat = signalDisplayFormats[signal.unique_id]
                || ((signal.enumLiterals && signal.enumLiterals.length > 0) ? 'enum' : 'hex')

              extractedSignals.push({
                globalId: signal.globalId,
                name: signal.fullName, // Use full name, WASM will handle prefix conversion
                row: rowCounter++,
                width: Math.abs(signal.msb - signal.lsb) + 1,
                drawSigId: signal.globalId,
                displayFormat: displayFormat as 'hex' | 'bin' | 'oct' | 'dec' | 'enum',
                enumLiterals: signal.enumLiterals,
                isSigned: signal.isSigned,
              })

              // Also populate columnRadix for the dropdown menu
              columnRadixMap[signal.fullName] = displayFormat as 'hex' | 'bin' | 'oct' | 'dec' | 'enum'
            })
          }
        })

        if (extractedSignals.length > 0) {
          tableSignals = extractedSignals
          tableColumnRadix = columnRadixMap
        }

        addMessage(`${t('messages.createdTableView')}: ${extractedSignals.length} ${t('messages.signals')}, ${t('messages.timeRange')} ${tableStartTime}-${tableEndTime}`)
      }
    }

    const newTab: Tab = {
      id: newId,
      label: type === 'source' ? `Source ${counter}` :
             type === 'waveform' ? `Waveform ${counter}` :
             type === 'tableview' ? `Table ${counter}` :
             'Diagram',
      type,
      moduleIndex: type === 'source' ? null : undefined,
      signals: isWaveform ? [] : undefined,
      groups: isWaveform ? createDefaultGroups() : undefined,
      selectedGroup: isWaveform ? 'group_1' : undefined,
      // Note: timeConfig is now global only, removed from tab-level storage
      viewport,
      cursorPosition: isWaveform && waveformRange
        ? Math.floor((waveformRange.start + waveformRange.end) / 2)
        : undefined, // Default cursor at middle of range
      waveformTimeUnit: isWaveform ? currentWaveTimeUnit : undefined,
      waveformRange, // Save the total range for sanity checks
      // TableView specific
      tableStartTime: isTableView ? (tableStartTime ?? 0) : undefined,
      tableEndTime: isTableView ? (tableEndTime ?? 0) : undefined,
      tableSignals: isTableView ? (tableSignals ?? []) : undefined,
      tableData: undefined,
      tableCurrentPage: isTableView ? 0 : undefined,
      // Inherit column radix from waveform signals
      tableColumnRadix: isTableView ? tableColumnRadix : undefined,
      // Inherit prefix settings from waveform if available
      signalPrefix: isTableView ? tableSignalPrefix : undefined,
      serverPrefix: isTableView ? tableServerPrefix : undefined,
      spaceBeforeBracket: isTableView ? tableSpaceBeforeBracket : undefined,
    }
    setTabs(prev => [...prev, newTab])
    setActiveTab(newId)
    if (type === 'diagram') {
      // Round 16 (ruling b): every click opens a fresh diagram
      // tab, seeded from the current selection.
      void seedDiagramTab(newId)
    }
    addMessage(`Added new ${type} tab` + (customRange ? ` (custom range: ${customRange.start}-${customRange.end})` : ''))
  }

  // Update time configuration - global only, all tabs share the same timeConfig
  const handleTimeConfigChange = (tabId: string, timeConfig: TimeConfig) => {
    console.log('[App] handleTimeConfigChange called', { tabId, timeConfig });
    // Only update the global currentWaveDisplayUnitPerLoD0
    // All waveform and tableview tabs will use this global value
    setCurrentWaveDisplayUnitPerLoD0(timeConfig.DisplayUnitPerLoD0Unit);
  }

  // Handle viewport start time change from toolbar
  const handleViewportStartChange = (newStart: number) => {
    const currentTab = tabs.find(t => t.id === activeTab)
    if (currentTab?.type === 'waveform' && currentTab.viewport) {
      const timeSpan = currentTab.viewport.timeEnd - currentTab.viewport.timeStart
      const newEnd = newStart + timeSpan
      
      // Sanity check
      if (newStart < 0 || newEnd > currentWaveEndTime) {
        console.log('[App] Invalid viewport range:', newStart, newEnd)
        return
      }
      
      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          viewport: { timeStart: newStart, timeEnd: newEnd }
        } : tab
      ))
      console.log(`[App] Viewport start changed to ${newStart}, end ${newEnd}`)
    }
  }

  // Handle cursor position change from toolbar
  const handleCursorPositionChange = (newPosition: number) => {
    const currentTab = tabs.find(t => t.id === activeTab)
    if (currentTab?.type === 'waveform' && currentTab.viewport) {
      // Clamp to valid range
      const clampedPosition = Math.max(0, Math.min(currentWaveEndTime, newPosition))
      
      // Center the new cursor position in the viewport (keep time span constant)
      const timeSpan = currentTab.viewport.timeEnd - currentTab.viewport.timeStart
      const halfSpan = timeSpan / 2
      let newStart = clampedPosition - halfSpan
      let newEnd = clampedPosition + halfSpan
      
      // Use sanitizeTimeRange to validate the new viewport
      const sanitized = sanitizeTimeRange(
        newStart,
        newEnd,
        currentTab.waveformRange,
        { minRange: 1 }
      )
      
      // If sanitization changed the range significantly, don't center (keep original viewport)
      const sanitizedSpan = sanitized.timeEnd - sanitized.timeStart
      if (Math.abs(sanitizedSpan - timeSpan) > 1) {
        // Range was adjusted significantly, only update cursor position
        setTabs(prev => prev.map(tab =>
          tab.id === activeTab ? {
            ...tab,
            cursorPosition: clampedPosition
          } : tab
        ))
        console.log(`[App] Cursor position changed to ${clampedPosition} (viewport unchanged due to boundary constraints)`)
      } else {
        // Use sanitized viewport
        setTabs(prev => prev.map(tab =>
          tab.id === activeTab ? {
            ...tab,
            cursorPosition: clampedPosition,
            viewport: { timeStart: sanitized.timeStart, timeEnd: sanitized.timeEnd }
          } : tab
        ))
      }
    }
  }

  // ============================================
  // TableView Functionality
  // ============================================

  // Handle TableView start time change
  const handleTableStartTimeChange = (newStart: number) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, tableStartTime: newStart } : tab
    ))
  }

  // Handle TableView end time change
  const handleTableEndTimeChange = (newEnd: number) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, tableEndTime: newEnd } : tab
    ))
  }

  // Handle TableView start time change with span preservation
  const handleTableStartTimeChangeWithSpan = (newStart: number, newEnd: number) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, tableStartTime: newStart, tableEndTime: newEnd } : tab
    ))
  }

  // Handle TableView page change
  const handleTablePageChange = (newPage: number) => {
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, tableCurrentPage: newPage } : tab
    ))
  }

  // Fetch TableView data from WASM
  // Note: This is now handled by TableViewWindow itself using adapter
  // This function is called as a callback when data is fetched
  const handleFetchTableData = useCallback((data: RawSignalValuesResult) => {
    // Update tab with fetched data
    setTabs(prev => prev.map(tab =>
      tab.id === activeTab ? { ...tab, tableData: data, tableCurrentPage: 0 } : tab
    ))
    addMessage(`Fetched ${data.data.length} rows for TableView`)
  }, [activeTab, addMessage])

  // Ref to trigger TableView data fetch from Toolbar
  const tableViewFetchRef = useRef<() => void>()

  // Handle TableView Apply button click from Toolbar
  const handleTableTimeApply = useCallback(() => {
    // Increment refresh trigger to notify TableViewWindow to fetch data
    setTableViewRefreshTrigger(prev => prev + 1)
  }, [])

  // ============================================
  // Waveform Search Functionality
  // ============================================

  // Perform waveform pattern search
  const handleWaveformSearch = useCallback(async (direction: WaveformSearchDirection) => {
    // Check if active tab is waveform
    if (activeTabData?.type !== 'waveform') {
      addMessage('Waveform search is only available in waveform tabs');
      return;
    }

    // Validate input based on search type
    if (waveformSearchType === 'value' && !searchPattern.trim()) {
      addMessage('Please enter a search pattern');
      return;
    }
    if (waveformSearchType === 'transition' && (!waveformFromValue.trim() || !waveformToValue.trim())) {
      addMessage('Please enter both From and To values');
      return;
    }

    // Get selected signal from Signal Panel or use first signal in waveform
    let selectedSignal = activeTabData.selectedSignal as (Signal & { unique_id?: number }) | undefined;

    // If no selected signal, try to get first signal from waveform
    if (!selectedSignal && activeTabData.signals && activeTabData.signals.length > 0) {
      selectedSignal = activeTabData.signals[0] as Signal & { unique_id?: number };
    }
    
    if (!selectedSignal) {
      addMessage('Please select a signal in the Signal Panel');
      return;
    }

    // Get waveform name from global state
    const waveformName = currentWaveName;
    if (!waveformName) {
      addMessage('No waveform loaded');
      return;
    }

    // Get current cursor position as start time
    const cursorPosition = activeTabData.cursorPosition || 0;

    // Get signal radix (display format)
    // signalDisplayFormats is a Record<number, SignalDisplayFormat>, not a Map
    const signalFormatKey = (selectedSignal as Signal & { unique_id?: number }).unique_id || selectedSignal.globalId;
    const signalFormat = signalFormatKey !== undefined ? activeTabData.signalDisplayFormats?.[signalFormatKey] : undefined;
    
    // Determine default format based on signal bit width
    // Single bit: binary, Multi-bit: hex
    const isSingleBit = selectedSignal.msb === selectedSignal.lsb;
    const defaultFormat = isSingleBit ? 'bin' : 'hex';
    
    // Convert display format to API radix format
    // Display: 'bin' | 'hex' | 'oct' | 'dec'
    // API: 'binary' | 'hex' | 'octal' | 'decimal'
    const radixMap: Record<string, string> = {
      'bin': 'binary',
      'hex': 'hex',
      'oct': 'octal',
      'dec': 'decimal',
    };
    const radix = radixMap[signalFormat || defaultFormat] || 'binary';

    setIsWaveformSearching(true);

    try {
      // Build server signal name from fullName and prefixes
      // fullName is like "work@picorv32_wb.pcpi_insn[31:0]"
      // We need to convert it to server signal name like "testbench.top.uut.pcpi_insn[31:0]"
      const localPrefix = activeTabData.signalPrefix ?? '';
      const serverPrefix = activeTabData.serverPrefix ?? '';
      const spaceBeforeBracket = activeTabData.spaceBeforeBracket ?? false;
      
      // Prefer the resolved waveform path stored on the signal when
      // it was added (prefix discovery matched e.g. KDB
      // `soc.dut.clk_i` to FST `soc.soc.dut.clk_i`). Otherwise
      // convert via tab prefixes — server prefix must be prepended
      // even when the local prefix is empty, which the previous
      // hand-rolled conversion skipped, so search looked up the
      // unmatched KDB name and reported signal-not-found.
      let serverSignalName = selectedSignal.waveSignalName
        ?? convertSignalNameForServer(selectedSignal.fullName, localPrefix ?? '', serverPrefix ?? '', false);
      
      // Handle space before bracket for multi-bit signals
      // Local name: "pcpi_insn[31:0]" or "pcpi_insn [31:0]"
      // Server name may need space: "testbench.top.uut.pcpi_insn[31:0]" or "testbench.top.uut.pcpi_insn [31:0]"
      if (!selectedSignal.waveSignalName && spaceBeforeBracket && serverSignalName.includes('[') && !serverSignalName.includes(' [')) {
        // Add space before bracket if needed
        serverSignalName = serverSignalName.replace('[', ' [');
      } else if (!selectedSignal.waveSignalName && !spaceBeforeBracket && serverSignalName.includes(' [')) {
        // Remove space before bracket if not needed
        serverSignalName = serverSignalName.replace(' [', '[');
      }

      const searchParams: import('./modules/search/waveformSearchService').WaveformSearchParams = {
        signalName: serverSignalName,
        searchType: waveformSearchType,
        radix: radix,
      };

      // Set type-specific parameters
      if (waveformSearchType === 'value') {
        searchParams.valuePattern = searchPattern;
        searchParams.radix = radix;
        addMessage(`Searching ${direction} for "${searchPattern}" in ${selectedSignal.name}...`);
      } else if (waveformSearchType === 'edge') {
        searchParams.edgeType = waveformEdgeType;
        // Edge mode doesn't need radix
        addMessage(`Searching ${direction} for ${waveformEdgeType} edge in ${selectedSignal.name}...`);
      } else if (waveformSearchType === 'transition') {
        searchParams.fromValue = waveformFromValue;
        searchParams.toValue = waveformToValue;
        searchParams.radix = radix;
        addMessage(`Searching ${direction} for ${waveformFromValue}→${waveformToValue} in ${selectedSignal.name}...`);
      }

      // Perform search. If the name does not resolve (signal added
      // before resolved paths were stored, restored session, stale
      // prefix settings), run the same prefix discovery used when
      // adding a signal and retry once with the matched waveform
      // path, storing it on the tab's signal for later searches.
      let results;
      try {
        results = await waveformSearchService.search(
          waveformName,
          searchParams,
          cursorPosition,
          direction,
          100
        );
      } catch (searchError) {
        const msg = searchError instanceof Error ? searchError.message : String(searchError);
        const notFound = /未找到信号|Signal not found|not found|404/i.test(msg);
        if (!notFound) throw searchError;
        const discovered = await tryFindSignalWithPrefixRemoval(waveformName, selectedSignal.fullName);
        const matched = discovered.found
          ? (discovered.matchedNames?.find(n => discovered.serverPrefix ? n.startsWith(discovered.serverPrefix) : true)
            ?? discovered.matchedNames?.[0]
            ?? discovered.allMatches?.[0]?.matchedNames?.[0])
          : undefined;
        if (!matched || matched === searchParams.signalName) throw searchError;
        searchParams.signalName = matched;
        setTabs(prev => prev.map(tab =>
          tab.id === activeTab && tab.type === 'waveform'
            ? {
                ...tab,
                signals: (tab.signals || []).map(s =>
                  s.fullName === selectedSignal!.fullName ? { ...s, waveSignalName: matched } : s),
              }
            : tab
        ));
        results = await waveformSearchService.search(
          waveformName,
          searchParams,
          cursorPosition,
          direction,
          100
        );
      }

      if (results.length === 0) {
        addMessage(`No matches found for "${searchPattern}"`);
        setIsWaveformSearching(false);
        return;
      }

      // Find closest result to cursor
      const closestResult = waveformSearchService.findClosestResult(
        results,
        cursorPosition,
        direction
      );

      if (!closestResult) {
        addMessage(`No ${direction} matches found from current position`);
        setIsWaveformSearching(false);
        return;
      }

      // Move cursor and viewport to the result
      const newTime = closestResult.time;

      // Update cursor position
      handleCursorPositionChange(newTime);

      // Center viewport on the result
      const viewport = activeTabData.viewport;
      if (viewport) {
        const viewportWidth = viewport.timeEnd - viewport.timeStart;
        const newStart = newTime - viewportWidth / 2;
        const newEnd = newTime + viewportWidth / 2;

        setTabs(prev => prev.map(tab =>
          tab.id === activeTab ? {
            ...tab,
            viewport: {
              ...viewport,
              timeStart: newStart,
              timeEnd: newEnd,
            }
          } : tab
        ));
      }

      addMessage(`Found match at time ${newTime}: ${closestResult.value}`);

      // Add to search history based on search type
      if (waveformSearchType === 'value' && searchPattern) {
        searchManager.addToHistory(searchPattern, false);
      } else if (waveformSearchType === 'transition') {
        if (waveformFromValue) {
          setWaveformFromValueHistory(prev => {
            const newHistory = [waveformFromValue, ...prev.filter(v => v !== waveformFromValue)].slice(0, 10);
            return newHistory;
          });
        }
        if (waveformToValue) {
          setWaveformToValueHistory(prev => {
            const newHistory = [waveformToValue, ...prev.filter(v => v !== waveformToValue)].slice(0, 10);
            return newHistory;
          });
        }
      }
    } catch (error) {
      console.error('[WaveformSearch] Error:', error);
      
      // Extract error message from API response
      let errorMessage = 'Unknown error';
      if (error instanceof Error) {
        // error.message might be an object string like "[object Object]"
        // Try to get detailed error info
        const msg = error.message;
        if (msg === '[object Object]') {
          // Try to stringify the error object itself
          try {
            const errorStr = JSON.stringify(error);
            const errorData = JSON.parse(errorStr);
            if (errorData.error && errorData.error.message) {
              errorMessage = errorData.error.message;
            } else if (errorData.message) {
              errorMessage = errorData.message;
            } else {
              errorMessage = 'Request failed';
            }
          } catch {
            errorMessage = 'Request failed';
          }
        } else {
          errorMessage = msg;
          // Try to parse JSON error response
          try {
            const errorData = JSON.parse(msg);
            if (errorData.error && errorData.error.message) {
              errorMessage = errorData.error.message;
            } else if (errorData.message) {
              errorMessage = errorData.message;
            }
          } catch {
            // Not JSON, use original message
          }
        }
      }
      
      addMessage(`Search failed: ${errorMessage}`);
    } finally {
      setIsWaveformSearching(false);
    }
  }, [activeTabData, searchPattern, waveformSearchType, waveformEdgeType, waveformFromValue, waveformToValue, currentWaveName, currentWaveSignalPrefix, currentWaveSignalServerPrefix, currentWaveSignalSpaceBeforeBracket, addMessage, activeTab, setTabs]);

  // Zoom in: move timeStart and timeEnd towards cursor (half distance)
  const handleZoomIn = () => {
    const currentTab = tabs.find(t => t.id === activeTab)
    if (currentTab?.type === 'waveform' && currentTab.viewport) {
      // Use the tab's saved waveformRange for zoom in
      const newViewport = zoomIn(currentTab.viewport, currentTab.cursorPosition, currentTab.waveformRange)
      
      if (!newViewport) {
        console.log('[Zoom In] Already at maximum zoom')
        addMessage('Already at maximum zoom')
        return
      }
      
      console.log(`[Zoom In] After: start=${newViewport.timeStart}, end=${newViewport.timeEnd}`)
      
      // Clamp cursor to new viewport range to ensure it stays visible
      const cursorPos = currentTab.cursorPosition ?? ((currentTab.viewport.timeStart + currentTab.viewport.timeEnd) / 2)
      const newCursorPos = Math.max(newViewport.timeStart, Math.min(newViewport.timeEnd, cursorPos))

      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          viewport: newViewport,
          cursorPosition: Math.floor(newCursorPos),
        } : tab
      ))
      // Zoom range + current LOD is reported by WaveformWindow's onMessage handler
    }
  }

  // Zoom out: move timeStart and timeEnd away from cursor (double distance)
  const handleZoomOut = () => {
    const currentTab = tabs.find(t => t.id === activeTab)
    if (currentTab?.type === 'waveform' && currentTab.viewport) {
      // Use the tab's saved waveformRange for zoom out
      const newViewport = zoomOut(currentTab.viewport, currentTab.cursorPosition, currentTab.waveformRange)

      if (!newViewport) {
        console.log('[Zoom Out] Already at minimum zoom')
        addMessage('Already at minimum zoom (max time range reached)')
        return
      }

      console.log(`[Zoom Out] After: start=${newViewport.timeStart}, end=${newViewport.timeEnd}`)

      // Clamp cursor to new viewport range to ensure it stays visible
      const cursorPos = currentTab.cursorPosition ?? ((currentTab.viewport.timeStart + currentTab.viewport.timeEnd) / 2)
      const newCursorPos = Math.max(newViewport.timeStart, Math.min(newViewport.timeEnd, cursorPos))
      
      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          viewport: newViewport,
          cursorPosition: newCursorPos,
        } : tab
      ))
      // Zoom range + current LOD is reported by WaveformWindow's onMessage handler
    }
  }

  // Zoom full - set viewport to show entire waveform range
  const handleZoomFull = () => {
    const currentTab = tabs.find(t => t.id === activeTab)
    if (currentTab?.type === 'waveform' && currentTab.viewport) {
      // Use the tab's saved waveformRange for zoom full
      const sanitized = sanitizeTimeRange(
        currentTab.waveformRange?.start ?? 0,
        currentTab.waveformRange?.end ?? currentWaveEndTime,
        currentTab.waveformRange
      )

      setTabs(prev => prev.map(tab =>
        tab.id === activeTab ? {
          ...tab,
          viewport: {
            ...tab.viewport!,
            timeStart: sanitized.timeStart,
            timeEnd: sanitized.timeEnd,
          },
        } : tab
      ))
      // Zoom range + current LOD is reported by WaveformWindow's onMessage handler
    }
  }

  // Update groups for a specific tab
  const handleGroupsUpdate = (tabId: string, groups: any) => {
    setTabs(prev => prev.map(tab => {
      if (tab.id !== tabId) return tab;
      
      // Check if any groups were removed
      const oldGroupIds = tab.groups ? Object.keys(tab.groups) : [];
      const newGroupIds = groups ? Object.keys(groups) : [];
      const removedGroupIds = oldGroupIds.filter(id => !newGroupIds.includes(id));
      
      // If groups were removed, update wavemarks to remove references to deleted groups
      let updatedWavemarks = tab.wavemarks;
      if (removedGroupIds.length > 0 && tab.wavemarks) {
        updatedWavemarks = tab.wavemarks.map(wavemark => ({
          ...wavemark,
          expandedGroups: wavemark.expandedGroups.filter(id => !removedGroupIds.includes(id))
        }));
      }
      
      return { 
        ...tab, 
        groups,
        wavemarks: updatedWavemarks
      };
    }));
  }

  // Update selected group for a specific tab
  const handleSelectedGroupUpdate = (tabId: string, selectedGroup: string) => {
    setTabs(prev => prev.map(tab =>
      tab.id === tabId ? { ...tab, selectedGroup } : tab
    ))
  }

  // 处理已添加到 group 的信号 - 从 signals 队列中删除
  const handleSignalsProcessed = (tabId: string, processedIds: number[]) => {
    setTabs(prev => prev.map(tab => {
      if (tab.id === tabId && tab.type === 'waveform') {
        const currentSignals = tab.signals || []
        // 过滤掉已处理的信号
        const remainingSignals = currentSignals.filter(s => !processedIds.includes(s.unique_id))
        return { ...tab, signals: remainingSignals }
      }
      return tab
    }))
  }

  // 更新列宽配置
  const handleColumnWidthsChange = (tabId: string, columnWidths: ColumnWidths) => {
    setTabs(prev => prev.map(tab =>
      tab.id === tabId ? { ...tab, columnWidths } : tab
    ))
  }

  const handleCloseTab = (tabId: string) => {
    setDiagramStates(prev => {
      if (!(tabId in prev)) return prev
      const next = { ...prev }
      delete next[tabId]
      return next
    })
    setTabs(prev => {
      const newTabs = prev.filter(t => t.id !== tabId)
      // If closing active tab, switch to another tab
      if (activeTab === tabId && newTabs.length > 0) {
        setActiveTab(newTabs[0].id)
      }
      return newTabs
    })
  }

  const handleRenameTab = (tabId: string, newLabel: string) => {
    const tab = tabs.find(t => t.id === tabId)
    const projPath = tab?.projectFile?.path
    if (tab && projPath && newLabel && newLabel !== projPath) {
      // Batch 2 #4: a project tab's title IS the file name — renaming
      // the title renames the file in the project.
      const proj = projectService.getCurrent()
      if (proj?.files.some(f => f.name === newLabel)) {
        addMessage(`Cannot rename: ${newLabel} already exists in the project`)
        return
      }
      void projectService.renameFile(projPath, newLabel)
        .then(() => {
          setTabs(prev => prev.map(t => (t.id === tabId
            ? { ...t, label: newLabel, projectFile: t.projectFile ? { ...t.projectFile, path: newLabel } : t.projectFile }
            : t)))
        })
        .catch(err => addMessage(`Rename failed: ${String((err as Error)?.message ?? err)}`))
      return
    }
    setTabs(prev => prev.map(t =>
      t.id === tabId ? { ...t, label: newLabel } : t
    ))
  }

  // ============================================
  // Session Save/Restore Functions
  // ============================================

  const handleSaveSession = async (name: string) => {
    setIsSessionLoading(true)
    setSessionLoadingMessage('Saving session...')

    try {
      // Get server info from apiService
      const serverUrl = apiService.getBaseUrl()
      const serverMatch = serverUrl.match(/http:\/\/([^:]+):(\d+)/)
      const server = serverMatch
        ? { host: serverMatch[1], port: parseInt(serverMatch[2]) }
        : { host: 'localhost', port: 8080 }

      // Build source tabs data
      const sourceTabsData = tabs
        .filter(tab => tab.type === 'source')
        .map(tab => ({
          id: tab.id,
          moduleIndex: tab.moduleIndex ?? null,
          displayModuleIndex: tab.displayModuleIndex ?? null,
          signalDeclarationLine: tab.signalDeclarationLine,
        }))

      // Build waveform tabs data (without nextSignalUniqueId - it's now global)
      const waveformTabsData = tabs
        .filter(tab => tab.type === 'waveform')
        .map(tab => ({
          id: tab.id,
          label: tab.label,
          groups: tab.groups || {},
          selectedGroup: tab.selectedGroup,
          viewport: tab.viewport,
          cursorPosition: tab.cursorPosition,
          waveformRange: tab.waveformRange,
          signalDisplayFormats: tab.signalDisplayFormats as Record<number, 'hex' | 'bin' | 'oct' | 'dec'> | undefined,
          signalHierarchySelections: tab.signalHierarchySelections,
          // Per-tab prefix settings (fallback to global settings for backward compatibility)
          signalPrefix: tab.signalPrefix,
          serverPrefix: tab.serverPrefix,
          spaceBeforeBracket: tab.spaceBeforeBracket,
          // Wavemarks
          wavemarks: tab.wavemarks || [],
          // Note: timeConfig is now global only, no longer saved per-tab
        }))

      // Build tableview tabs data
      const tableviewTabsData = tabs
        .filter(tab => tab.type === 'tableview')
        .map(tab => ({
          id: tab.id,
          label: tab.label,
          signals: (tab.tableSignals || []).map(s => ({
            globalId: s.globalId,
            drawSigId: s.drawSigId,
            name: s.name,
            row: s.row,
            width: s.width,
            radix: s.displayFormat || 'hex',
            enumLiterals: s.enumLiterals,
            isSigned: s.isSigned,
          })),
          startTime: tab.tableStartTime || 0,
          endTime: tab.tableEndTime || 0,
          currentPage: tab.tableCurrentPage || 0,
          columnFilters: tab.tableColumnFilters || [],
          columnMetadataFilters: tab.tableColumnMetadataFilters || {},
          columnRadix: tab.tableColumnRadix || {},
          // Per-tab prefix settings
          signalPrefix: tab.signalPrefix,
          serverPrefix: tab.serverPrefix,
          spaceBeforeBracket: tab.spaceBeforeBracket,
          // Note: timeConfig is now global only, no longer saved per-tab
        }))

      // Get bookmarks
      const bookmarksData = bookmarkManager.getBookmarks().map(b => ({
        name: b.name,
        moduleIndex: b.moduleIndex,
        fileId: b.fileId,
        lineNumber: b.lineNumber,
        lineContent: b.lineContent,
      }))

      const session: Session = {
        version: SESSION_VERSION,
        name,
        createdAt: Date.now(),
        updatedAt: Date.now(),
        server,
        kdb: {
          name: currentKdbName || '',
        },
        waveform: currentWaveName
          ? {
              name: currentWaveName,
              useMockData,
            }
          : undefined,
        sourceTabs: sourceTabsData,
        activeSourceTabId: activeTab,
        nextWaveformSignalId: nextWaveformSignalIdRef.current,
        waveformTabs: waveformTabsData,
        activeWaveformTabId: activeTab,
        tableviewTabs: tableviewTabsData,
        activeTableviewTabId: activeTab,
        diagrams: tabs.filter(t => t.type === 'diagram').map(t => ({
          id: t.id,
          label: t.label,
          state: diagramStatesRef.current[t.id] ?? EMPTY_DIAGRAM,
        })),
        bookmarks: bookmarksData,
        hierarchy: {
          expandedModules: Array.from(expandedModules),
          selectedModule: selectedModuleIndex,
          pagination: Object.fromEntries(
            Array.from(hierarchyPagination.entries()).map(([id, state]) => [
              id,
              { startPosition: state.startPosition, pageSize: state.pageSize }
            ])
          ),
        },
      }

      sessionManager.saveSession(session)
      addMessage(`Session "${name}" saved successfully`)
    } catch (error) {
      console.error('[App] Failed to save session:', error)
      addMessage(`Failed to save session: ${error}`)
    } finally {
      setIsSessionLoading(false)
      setShowSessionDialog(false)
    }
  }

  const handleRestoreSession = async (name: string) => {
    if (isProjectModeGuard()) {
      pendingRestoreNameRef.current = name
      setShowSessionDialog(false)
      setShowRestoreConflict(true)
      return
    }
    setIsSessionLoading(true)
    setSessionLoadingMessage('Restoring session...')

    try {
      const session = sessionManager.getSession(name)
      if (!session) {
        addMessage(`Session "${name}" not found`)
        return
      }

      // Step 1: Close current state
      setSessionLoadingMessage('Closing current state...')
      await handleCloseKdb()
      await handleCloseWave()
      setTabs([])
      setActiveTab('')
      bookmarkManager.clearAll()

      // Step 2: Connect to server
      setSessionLoadingMessage('Connecting to server...')
      const { host, port } = session.server
      apiService.configure({ host, port, useHttps: false })
      
      // Update serverUrl state for WaveformProvider
      const newServerUrl = apiService.getBaseUrl()
      setServerUrl(newServerUrl)
      
      const isConnected = await apiService.testConnection()
      setConnected(isConnected)
      
      if (!isConnected) {
        setShowConnectionDialog(true)
        addMessage('Failed to connect to server. Please enter server address.')
        return
      }

      // Step 3: Load KDB (auto-load without confirmation)
      if (session.kdb.name) {
        setSessionLoadingMessage(`Loading KDB: ${session.kdb.name}...`)
        let kdbOk = false
        try {
          kdbOk = await handleKdbSelect(session.kdb.name, false)
        } catch (error) {
          kdbOk = false
        }
        if (!kdbOk) {
          // Without the session's KDB nothing else in the session can be
          // restored (source tabs, waveform signals and bookmarks all
          // reference it), so abort instead of marching on to a false
          // "restored successfully".
          addMessage(`Failed to load KDB "${session.kdb.name}". Session restore aborted.`)
          return
        }
      }

      // Step 4: Load Waveform (auto-load without confirmation)
      if (session.waveform) {
        if (session.waveform.useMockData) {
          setUseMockData(true)
          addMessage('Using mock data for waveform')
        } else if (session.waveform.name) {
          setSessionLoadingMessage(`Loading waveform: ${session.waveform.name}...`)
          try {
            await handleWaveSelect(session.waveform.name)
          } catch (error) {
            addMessage(`Failed to load waveform "${session.waveform.name}". Please load waveform manually.`)
            // Continue without waveform, user can load manually
          }
        }
      }

      // Step 5: Restore source tabs
      setSessionLoadingMessage('Restoring source tabs...')
      const restoredTabs: Tab[] = []
      for (const sourceTab of session.sourceTabs) {
        if (sourceTab.displayModuleIndex) {
          const module = kdbManager.getModuleById(sourceTab.displayModuleIndex)
          if (module) {
            const newTab: Tab = {
              id: sourceTab.id,
              label: 'Source',
              type: 'source',
              moduleIndex: sourceTab.moduleIndex,
              displayModuleIndex: sourceTab.displayModuleIndex,
              signalDeclarationLine: sourceTab.signalDeclarationLine,
              moduleStartLine: module.definition?.startLine,
              moduleEndLine: module.definition?.endLine,
            }
            restoredTabs.push(newTab)
          }
        }
      }

      // Step 6: Restore waveform tabs
      setSessionLoadingMessage('Restoring waveform tabs...')
      
      // Restore global signal ID counter
      nextWaveformSignalIdRef.current = session.nextWaveformSignalId
      
      for (const waveTab of session.waveformTabs) {
        // Rebuild signals from globalIds
        const restoredGroups: Record<string, SignalGroup> = {}
        for (const [groupId, group] of Object.entries(waveTab.groups)) {
          const restoredSignals: Array<Signal & { unique_id: number }> = []
          for (const sig of group.signals) {
            const signal = await kdbManager.buildSignal(sig.globalId)
            if (signal) {
              restoredSignals.push({
                ...signal,
                unique_id: sig.unique_id,
              })
            }
          }
          restoredGroups[groupId] = {
            id: groupId,
            name: group.name,
            parentId: group.parentId,
            signals: restoredSignals,
            expanded: group.expanded,
            children: group.children || [],
          }
        }

        const newTab: Tab = {
          id: waveTab.id,
          label: waveTab.label,
          type: 'waveform',
          groups: restoredGroups,
          selectedGroup: waveTab.selectedGroup,
          columnWidths: DEFAULT_COLUMN_WIDTHS,
          // Note: timeConfig is now global only, use global currentWaveDisplayUnitPerLoD0
          waveformTimeUnit: 2, // Default to ns
          viewport: waveTab.viewport,
          cursorPosition: waveTab.cursorPosition,
          waveformRange: waveTab.waveformRange,
          signalDisplayFormats: waveTab.signalDisplayFormats,
          signalHierarchySelections: waveTab.signalHierarchySelections,
          // Restore per-tab prefix settings
          signalPrefix: waveTab.signalPrefix,
          serverPrefix: waveTab.serverPrefix,
          spaceBeforeBracket: waveTab.spaceBeforeBracket,
          // Restore wavemarks
          wavemarks: (waveTab.wavemarks || []).map(w => ({
            id: w.id,
            name: w.name,
            time: w.time,
            createdAt: w.createdAt,
            expandedGroups: w.expandedGroups,
            color: '#ff6600' as import('./types/wavemark').WavemarkColor,
          })),
        }
        
        restoredTabs.push(newTab)
      }

      // Step 6b: Restore tableview tabs
      setSessionLoadingMessage('Restoring tableview tabs...')
      for (const tableTab of session.tableviewTabs || []) {
        // Rebuild signals from saved data
        const restoredSignals: SignalWithFormat[] = tableTab.signals.map(sig => ({
          globalId: sig.globalId,
          name: sig.name,
          row: sig.row,
          width: sig.width,
          drawSigId: sig.drawSigId,
          displayFormat: sig.radix,
          enumLiterals: (sig as any).enumLiterals,
          isSigned: (sig as any).isSigned,
        }))

        const newTab: Tab = {
          id: tableTab.id,
          label: tableTab.label,
          type: 'tableview',
          // Note: timeConfig is now global only, use global currentWaveDisplayUnitPerLoD0
          tableStartTime: tableTab.startTime,
          tableEndTime: tableTab.endTime,
          tableSignals: restoredSignals,
          tableCurrentPage: tableTab.currentPage,
          tableColumnFilters: tableTab.columnFilters,
          tableColumnMetadataFilters: tableTab.columnMetadataFilters,
          tableColumnRadix: tableTab.columnRadix,
          // Restore per-tab prefix settings
          signalPrefix: tableTab.signalPrefix,
          serverPrefix: tableTab.serverPrefix,
          spaceBeforeBracket: tableTab.spaceBeforeBracket,
        }

        restoredTabs.push(newTab)
      }

      // Step 6c: Restore the block diagrams (saved with the
      // session). Round 16 sessions carry a diagrams list; older
      // sessions carry a single diagram, migrated to one tab.
      const diagEntries: { id: string; label: string; state: DiagramState }[] =
        Array.isArray(session.diagrams) && session.diagrams.length > 0
          ? session.diagrams
          : (session.diagram && session.diagram.blocks && session.diagram.blocks.length > 0
              ? [{ id: 'diagram-1', label: 'Diagram', state: session.diagram }]
              : [])
      const restoredDiagramStates: Record<string, DiagramState> = {}
      for (const entry of diagEntries) {
        if (!entry.state || !entry.state.blocks || entry.state.blocks.length === 0) continue
        restoredDiagramStates[entry.id] = entry.state
        syncPinSeq(entry.state.nextPinSeq || 1)
        restoredTabs.push({ id: entry.id, label: entry.label || 'Diagram', type: 'diagram' })
      }
      setDiagramStates(restoredDiagramStates)

      // Update tab counters based on restored tab IDs
      // Extract the maximum counter value from each tab type
      const maxCounters = { source: 0, waveform: 0, tableview: 0, diagram: 0 }
      for (const tab of restoredTabs) {
        const match = tab.id.match(/^(source|waveform|tableview|diagram)-(\d+)$/)
        if (match) {
          const type = match[1] as 'source' | 'waveform' | 'tableview' | 'diagram'
          const num = parseInt(match[2], 10)
          if (num > maxCounters[type]) {
            maxCounters[type] = num
          }
        }
      }
      // Set counters to max + 1 for next new tab
      tabCounters.current.source = maxCounters.source + 1
      tabCounters.current.waveform = maxCounters.waveform + 1
      tabCounters.current.tableview = maxCounters.tableview + 1
      tabCounters.current.diagram = maxCounters.diagram + 1
      console.log('[App] Restored tab counters:', tabCounters.current)

      setTabs(restoredTabs)

      // Step 7: Restore active tab
      const activeTabId = session.activeSourceTabId || session.activeWaveformTabId || session.activeTableviewTabId
      if (activeTabId && restoredTabs.find(t => t.id === activeTabId)) {
        setActiveTab(activeTabId)
      } else if (restoredTabs.length > 0) {
        setActiveTab(restoredTabs[0].id)
      }

      // Step 8: Restore bookmarks
      setSessionLoadingMessage('Restoring bookmarks...')
      for (const bookmark of session.bookmarks) {
        bookmarkManager.addBookmark({
          moduleIndex: bookmark.moduleIndex,
          fileId: bookmark.fileId,
          lineNumber: bookmark.lineNumber,
          lineContent: bookmark.lineContent,
          name: bookmark.name,
        })
      }

      // Step 9: Restore hierarchy panel state
      if (session.hierarchy) {
        setExpandedModules(new Set(session.hierarchy.expandedModules))
        setSelectedModuleIndex(session.hierarchy.selectedModule)
        // Restore pagination state
        if (session.hierarchy.pagination) {
          const paginationMap = new Map<number, { startPosition: number; pageSize: number }>()
          for (const [id, state] of Object.entries(session.hierarchy.pagination)) {
            paginationMap.set(Number(id), { startPosition: state.startPosition, pageSize: state.pageSize })
          }
          setHierarchyPagination(paginationMap)
        }
      }

      console.log('[Session] Session restored successfully:', name)
      addMessage(`Session "${name}" restored successfully`)
    } catch (error) {
      console.error('[App] Failed to restore session:', error)
      addMessage(`Failed to restore session: ${error}`)
    } finally {
      setIsSessionLoading(false)
      setShowSessionDialog(false)
    }
  }

  // Use refs to store start values during resize
  const hierarchyStartWidthRef = useRef(hierarchyWidth)
  const signalStartWidthRef = useRef(signalWidth)
  const messageStartHeightRef = useRef(messageHeight)
  const isMessageDraggingRef = useRef(false)
  const isSignalPanelDraggingRef = useRef(false)
  const isHierarchyDraggingRef = useRef(false)

  // Keep refs in sync with state only when NOT dragging
  useEffect(() => {
    if (!isMessageDraggingRef.current) {
      messageStartHeightRef.current = messageHeight
    }
  }, [messageHeight])

  useEffect(() => {
    if (!isSignalPanelDraggingRef.current) {
      signalStartWidthRef.current = signalWidth
    }
  }, [signalWidth])

  useEffect(() => {
    if (!isHierarchyDraggingRef.current) {
      hierarchyStartWidthRef.current = hierarchyWidth
    }
  }, [hierarchyWidth])

  const handleMessageResizeStart = () => {
    isMessageDraggingRef.current = true
    messageStartHeightRef.current = messageHeight
  }

  const handleMessageResizeEnd = () => {
    isMessageDraggingRef.current = false
  }

  const handleSignalPanelResizeStart = () => {
    isSignalPanelDraggingRef.current = true
    signalStartWidthRef.current = signalWidth
  }

  const handleSignalPanelResizeEnd = () => {
    isSignalPanelDraggingRef.current = false
  }

  const handleHierarchyResizeEnd = () => {
    isHierarchyDraggingRef.current = false
  }

  // Ref to store the initial right splitter position when dragging hierarchy splitter
  const rightSplitterInitialXRef = useRef<number>(0)

  const handleHierarchyResizeStart = () => {
    isHierarchyDraggingRef.current = true
    hierarchyStartWidthRef.current = hierarchyWidth
    
    // Record the initial X position of the right splitter (signal splitter)
    const signalSplitter = signalSplitterRef.current
    if (signalSplitter) {
      const rect = signalSplitter.getBoundingClientRect()
      rightSplitterInitialXRef.current = rect.left
    }
  }

  const handleHierarchyResize = (delta: number) => {
    // Calculate new hierarchy width
    const newHierarchyWidth = Math.max(100, hierarchyStartWidthRef.current + delta)
    
    // Calculate signal width based on right splitter's fixed position
    const signalSplitter = signalSplitterRef.current
    if (signalSplitter && rightSplitterInitialXRef.current > 0) {
      // Get the left side container's position
      const mainContent = mainContentRef.current
      if (mainContent) {
        const mainRect = mainContent.getBoundingClientRect()
        
        // Calculate hierarchy's right edge position relative to main content
        const hierarchyRightEdge = newHierarchyWidth + 8 // +8 for the splitter width
        
        // Signal width = right splitter position - hierarchy right edge
        const rightSplitterX = rightSplitterInitialXRef.current - mainRect.left
        const newSignalWidth = rightSplitterX - hierarchyRightEdge
        
        // Ensure minimum width
        if (newSignalWidth >= 100) {
          setHierarchyWidth(newHierarchyWidth)
          setSignalWidth(newSignalWidth)
        } else {
          // Signal panel is at its minimum: let the left side
          // grow past the old right edge instead of capping the
          // hierarchy panel, so widening the left panels also
          // widens the message panel below them (its tab strip
          // refills from the overflow menu).
          setHierarchyWidth(newHierarchyWidth)
          setSignalWidth(100)
        }
      }
    } else {
      // Fallback: just update hierarchy width
      setHierarchyWidth(newHierarchyWidth)
    }
  }

  const handleSignalPanelResize = (delta: number) => {
    // 使用 delta 计算新的 signal 宽度
    const newSignalWidth = signalStartWidthRef.current + delta
    
    // 只保留最小宽度限制
    setSignalWidth(Math.max(100, newSignalWidth))
  }

  const handleMessageResize = (delta: number) => {
    setMessageHeight(Math.max(60, messageStartHeightRef.current - delta))
  }

  // Toggle left panel visibility
  const handleToggleLeftPanel = useCallback(() => {
    setIsLeftPanelVisible(prev => {
      if (prev) {
        // Currently visible, save current width and hide
        const currentTotalWidth = hierarchyWidth + signalWidth + 8 // 8px for splitter
        savedLeftPanelWidthRef.current = Math.max(200, currentTotalWidth)
        return false
      } else {
        // Currently hidden, restore
        return true
      }
    })
  }, [hierarchyWidth, signalWidth])

  if (!initialized) {
    return (
      <div className="loading-screen">
        <div className="loading-spinner"></div>
        <p>Initializing WHAT...</p>
      </div>
    )
  }

  const debugLive = ['starting', 'running', 'paused', 'stopping'].includes(debugState.status)
  const projectRunning = !!proj && (proj.building || proj.simulating || debugLive || projectMakeActionRunning)

  return (
    <WaveformProviderProvider
      providerRef={providerRef}
      serverUrl={serverUrl || window.location.origin}
      waveformName={currentWaveName || ''}
      signalPrefix={currentWaveSignalPrefix}
      serverPrefix={currentWaveSignalServerPrefix}
      spaceBeforeBracket={currentWaveSignalSpaceBeforeBracket}
      timeStamp={currentWaveTimeStamp}
      enableOpfs={opfsCacheEnabled}
      enableMemoryCache={memoryCacheEnabled}
      enablePrefetch={prefetchEnabled}
    >
    <div className="app">
      {/* Menu Bar */}
      <MenuBar
        connected={connected}
        onConnect={() => setShowConnectionDialog(true)}
        onDisconnect={handleDisconnect}
        onOpenKdbList={() => setShowKdbSelectionDialog(true)}
        onOpenCachedKdb={() => setShowCachedKdbDialog(true)}
        onOpenKdbUrl={() => setShowKdbUrlDialog(true)}
        onOpenLocalKdb={() => localKdbInputRef.current?.click()}
        onOpenLocalWaveform={() => localWaveInputRef.current?.click()}
        onOpenWaveUrl={() => setShowWaveUrlDialog(true)}
        onOpenWaveList={() => setShowWaveSelectionDialog(true)}
        onCloseKdb={handleCloseKdb}
        onCloseWave={handleCloseWave}
        projectMode={!!proj}
        projectName={proj?.name}
        onNewProject={() => setShowNewProjectDialog(true)}
        onOpenProject={() => setShowOpenProjectDialog(true)}
        onImportProject={() => projectImportInputRef.current?.click()}
        onExportProject={handleProjectExport}
        onCloseProject={() => void requestExitProject()}
        onProjectCompile={handleProjectCompile}
        onProjectSimulate={handleProjectSimulate}
        onProjectDebug={handleProjectDebug}
        projectDebugLive={debugLive}
        onProjectStop={handleProjectStop}
        onProjectSettings={() => setShowProjectSettings(true)}
        projectRunning={projectRunning}
        projectReadOnly={!!proj?.readOnly}
        hasKdbLoaded={kdbLoaded}
        hasWaveLoaded={!!currentWaveName}
        infoText={menuBarInfoText}
        onOpenDebugTool={() => window.open('/test-drivers.html', '_blank', 'width=1200,height=800')}
        onSaveSession={() => {
          setSessionDialogMode('save')
          setShowSessionDialog(true)
        }}
        onRestoreSession={() => {
          setSessionDialogMode('restore')
          setShowSessionDialog(true)
        }}
        opfsEnabled={opfsCacheEnabled}
        onToggleOpfs={handleToggleOpfs}
        memoryCacheEnabled={memoryCacheEnabled}
        onToggleMemoryCache={handleToggleMemoryCache}
        prefetchEnabled={prefetchEnabled}
        prefetchDisabled={!opfsCacheEnabled || !memoryCacheEnabled}
        onTogglePrefetch={handleTogglePrefetch}
        // View menu
        onZoomIn={handleZoomIn}
        onZoomOut={handleZoomOut}
        onZoomFull={handleZoomFull}
        canZoom={activeTabData?.type === 'waveform' && !!currentWaveName}
        // Navigate menu
        onHistoryBack={navigatePrevious}
        onHistoryForward={navigateNext}
        canGoBack={canNavigatePrevious()}
        canGoForward={canNavigateNext()}
        onAddBookmark={handleAddBookmark}
        onFindDriver={() => addMessage('Find Driver: Please double-click a signal in source code view')}
        onFindDefinition={() => addMessage('Find Definition: Please double-click an instance in source code view')}
        hasSelectedWord={activeTabData?.type === 'source' && hasSourceWord}
        // Waveform menu
        onAddSignal={() => {
          if (activeTabData?.type === 'waveform') {
            addMessage('Add Signal: Please double-click a signal in the Signal Panel')
          } else {
            addMessage('Please open a waveform tab first')
          }
        }}
        onRemoveSignal={() => {
          if (activeTabData?.type === 'waveform') {
            const allSignals = collectWaveformTabSignals(activeTabData)
            if (allSignals.length > 0) {
              handleSignalRemove(allSignals[allSignals.length - 1])
              return
            }
          }
          addMessage('No signal to remove')
        }}
        canAddSignal={activeTabData?.type === 'waveform' && !!currentWaveName}
        canRemoveSignal={!!activeTabData && activeTabData.type === 'waveform' && collectWaveformTabSignals(activeTabData).length > 0}
      />

      {/* Tool Bar */}
      <ToolBar
        onZoomIn={handleZoomIn}
        onZoomOut={handleZoomOut}
        onZoomFull={handleZoomFull}
        onSearch={() => {}}
        onAddSourceTab={() => handleAddTab('source')}
        onAddWaveformTab={() => handleAddTab('waveform')}
        onNavigatePrevious={navigatePrevious}
        onNavigateNext={navigateNext}
        onNavigateToParentInstance={navigateToParentInstance}
        canNavigatePrevious={canNavigatePrevious()}
        canNavigateNext={canNavigateNext()}
        canNavigateToParentInstance={activeTabData?.type === 'source' && (() => {
          const context = activeTabData.projectFile ? activeTabData.projectSourceContext : activeTabData;
          return !!resolveParentInstanceSourceTarget(context?.moduleIndex, context?.displayModuleIndex);
        })()}
        timeConfig={initTimeConfig(currentWaveDisplayUnitPerLoD0)}
        onTimeConfigChange={(config) => handleTimeConfigChange(activeTab, config)}
        waveformTimeUnit={activeTabData?.waveformTimeUnit ?? currentWaveTimeUnit} // Use tab's or current waveform's time unit
        maxWaveformTimeLod0={currentWaveEndTime}
        onConnect={() => setShowConnectionDialog(true)}
        onOpenKdb={() => setShowKdbSelectionDialog(true)}
        onOpenWaveform={() => setShowWaveSelectionDialog(true)}
        projectMode={!!proj}
        projectRunning={projectRunning}
        projectReadOnly={!!proj?.readOnly}
        projectStale={projectStale}
        onProjectNew={() => setShowNewProjectDialog(true)}
        onProjectOpen={() => setShowOpenProjectDialog(true)}
        onProjectClose={() => void requestExitProject()}
        onProjectCompile={handleProjectCompile}
        onProjectSynthesize={handleProjectSynthesize}
        onProjectCompileGates={handleProjectCompileGates}
        onProjectSimulateGates={handleProjectSimulateGates}
        onProjectSimulate={handleProjectSimulate}
        onProjectDebug={handleProjectDebug}
        projectDebugLive={debugLive}
        onProjectStop={handleProjectStop}
        activeSourceFileName={activeProjectSource?.path}
        activeSourceDirty={activeProjectSource?.dirty ?? false}
        activeSourceReadOnly={activeProjectSource?.readOnly ?? false}
        onSaveActiveSource={activeProjectSource ? handleSaveActiveProjectSource : undefined}
        connected={connected}
        onRefreshCheck={handleManualRefreshCheck}
        onToggleAutoCheck={handleToggleAutoCheck}
        autoCheckEnabled={autoCheckEnabled}
        onAddBookmark={handleAddBookmark}
        onAddTableViewTab={() => handleAddTab('tableview')}
        onAddDiagramTab={() => handleAddTab('diagram')}
        currentTabType={activeTabData?.type || 'source'}
        currentWaveDisplayUnitPerLoD0={currentWaveDisplayUnitPerLoD0}
        selectedDisplayUnit={selectedDisplayUnit}
        onDisplayUnitChange={setSelectedDisplayUnit}
        // TableView time range
        tableStartTime={activeTabData?.type === 'tableview' ? activeTabData.tableStartTime : undefined}
        tableEndTime={activeTabData?.type === 'tableview' ? activeTabData.tableEndTime : undefined}
        onTableStartTimeChange={handleTableStartTimeChange}
        onTableEndTimeChange={handleTableEndTimeChange}
        onTableStartTimeChangeWithSpan={handleTableStartTimeChangeWithSpan}
        onTableTimeApply={handleTableTimeApply}
        viewportStart={activeTabData?.viewport?.timeStart}
        viewportEnd={activeTabData?.viewport?.timeEnd}
        cursorPosition={activeTabData?.cursorPosition}
        onViewportStartChange={handleViewportStartChange}
        onCursorPositionChange={handleCursorPositionChange}
        // Search functionality
        searchPattern={searchPattern}
        onSearchPatternChange={setSearchPattern}
        onSearchExecute={handleSearchExecute}
        onSearchCancel={handleSearchCancel}
        isSearching={isSearching}
        searchHistory={searchHistory}
        isHierarchySearchMode={tabs.length === 0 || activeTabData?.type === 'source'}
        searchSignals={searchSignals}
        onSearchSignalsChange={setSearchSignals}
        // Waveform search functionality
        isWaveformSearchMode={activeTabData?.type === 'waveform'}
        waveformSearchType={waveformSearchType}
        onWaveformSearchTypeChange={setWaveformSearchType}
        waveformEdgeType={waveformEdgeType}
        onWaveformEdgeTypeChange={setWaveformEdgeType}
        waveformFromValue={waveformFromValue}
        onWaveformFromValueChange={setWaveformFromValue}
        waveformToValue={waveformToValue}
        onWaveformToValueChange={setWaveformToValue}
        onWaveformSearchForward={() => handleWaveformSearch('forward')}
        onWaveformSearchBackward={() => handleWaveformSearch('backward')}
        // Waveform search history
        waveformSearchHistory={searchHistory}
        waveformFromValueHistory={waveformFromValueHistory}
        waveformToValueHistory={waveformToValueHistory}
      />

      {/* Main Content */}
      <div className="main-content" ref={mainContentRef}>
        {/* Left Side Container - Hierarchy + Signal + Bottom Panel */}
        {isLeftPanelVisible && (
        <div
          className="left-side-container"
          style={{ width: hierarchyWidth + signalWidth + 8 }}
        >
          {/* Left Panels Container - Hierarchy + Signal */}
          <div className="left-panels">
            {/* Left Panel - Design Browser (Hierarchy) */}
            <div
              className="left-panel hierarchy-panel"
              style={{ width: hierarchyWidth, minWidth: 100 }}
            >
              <DesignBrowser
                key={kdbLoaded ? 'kdb-loaded' : 'no-kdb'}
                onModuleSelect={handleModuleSelect}
                onModuleDoubleClick={handleModuleDoubleClick}
                onFileDoubleClick={handleFileDoubleClick}
                selectedModuleIndex={selectedModuleIndex}
                kdbLoaded={kdbLoaded}
                fstHierarchy={!kdbLoaded && fstSignalIndex ? {
                  roots: fstSignalIndex.roots,
                  selectedScope: fstSelectedScope,
                  onScopeSelect: setFstSelectedScope,
                } : null}
                expandedModules={expandedModules}
                onExpandedModulesChange={setExpandedModules}
                paginationMap={hierarchyPagination}
                onPaginationChange={setHierarchyPagination}
                project={proj ? {
                  name: proj.name,
                  readOnly: proj.readOnly,
                  files: proj.files.map(f => ({ name: f.name, dirty: f.content !== f.savedContent })),
                  tree: proj.tree,
                  includePaths: proj.manifest.includeFiles.map(i => `include/${i.dir}/${i.name}`),
                  explorerFiles: proj.explorerFiles.map(f => ({ path: f.path, dirty: f.content !== f.savedContent })),
                  stale: projectStale,
                  building: proj.building,
                  simulating: proj.simulating,
                  buildNonce: proj.lastOutcome?.nonce ?? 0,
                  onOpenEntry: (path: string) => { void handleOpenEntry(path) },
                  onRefresh: () => { void projectService.refreshTree() },
                  onCreateEntry: (path: string, kind: 'file' | 'dir') => {
                    const op = kind === 'dir'
                      ? projectService.createExplorerDir(path)
                      : projectService.createExplorerFile(path)
                    void op.catch(err => addMessage(String((err as Error)?.message ?? err)))
                  },
                  onRenameEntry: handleRenameEntry,
                  onDeleteEntry: handleDeleteEntry,
                  onAddToProject: handleAddToProject,
                  onRemoveFromProject: handleRemoveFromProject,
                  onAddFiles: (list: FileList) => {
                    void (async () => {
                      for (const f of Array.from(list)) {
                        try {
                          await projectService.addFile(f.name, await f.text())
                        } catch { /* duplicate name etc. — skip */ }
                      }
                    })()
                  },
                  onMoveFile: (name: string, delta: -1 | 1) => { void projectService.moveFile(name, delta) },
                } : null}
                projectBar={{
                  onNewProject: () => setShowNewProjectDialog(true),
                  onOpenProject: () => setShowOpenProjectDialog(true),
                  onImportProject: () => projectImportInputRef.current?.click(),
                }}
              />
            </div>

            {/* Splitter between hierarchy and signal panel */}
            <Splitter direction="horizontal" onDrag={handleHierarchyResize} onDragStart={handleHierarchyResizeStart} onDragEnd={handleHierarchyResizeEnd} splitterRef={hierarchySplitterRef} />

            {/* Middle Panel - Signal Panel */}
            <div
              className="signal-panel"
              style={{ width: signalWidth, minWidth: 100 }}
            >
              <SignalPanel
                selectedModuleIndex={selectedModuleIndex}
                fstSignals={!kdbLoaded && fstSignalIndex && fstSelectedScope !== null
                  ? (fstSignalIndex.signalsByScope.get(fstSelectedScope) ?? [])
                  : null}
                onSignalAddToWaveform={handleSignalAddToWaveform}
                onSignalAddToTableView={handleSignalAddToTableView}
                onSignalDoubleClick={handleSignalDoubleClick}
                onSignalSelect={handleSignalSelect}
                activeTabType={tabs.find(t => t.id === activeTab)?.type}
                onSignalDrop={handleSignalDropFromWaveform}
                pendingSelectedSignal={pendingSelectedSignal}
              />
            </div>
          </div>

          {/* Splitter between left panels and bottom panel */}
          <Splitter direction="vertical" onDrag={handleMessageResize} onDragStart={handleMessageResizeStart} onDragEnd={handleMessageResizeEnd} />

          {/* Bottom Panel - Messages (only under left panels) */}
          <div
            className="bottom-panel"
            style={{ height: messageHeight, minHeight: 60 }}
          >
            <MessageWindow
              messages={messages}
              onBookmarkClick={handleBookmarkClick}
              onDriverClick={handleDriverClick}
              wavemarks={activeTabData?.wavemarks || []}
              onWavemarkClick={handleWavemarkClick}
              onWavemarkDelete={handleWavemarkDelete}
              onWavemarkRename={handleWavemarkRename}
              onWavemarkColorChange={handleWavemarkColorChange}
              onWavemarkGroupsChange={handleWavemarkGroupsChange}
              availableGroups={activeTabData?.type === 'waveform'
                ? Object.values(activeTabData.groups || {}).map(g => ({ id: g.id, name: g.name }))
                : []
              }
              searchResults={searchResults}
              onSearchResultClick={handleSearchResultClick}
              onSearchResultDelete={handleSearchResultDelete}
              consoleLogs={proj?.consoleLog ?? sessionConsoleLogsRef.current}
              consoleLogsKey={proj?.name}
              consoleRaise={proj?.lastOutcome ?? null}
              consoleFocusNonce={consoleFocusNonce}
              onConsoleLineClick={(kind, text) => {
                if (kind === 'toolbar' || kind === 'debug') return
                const m = text.match(/^\/?(?:src|include\/[^/\s:]+)\/([^\s:]+):(\d+):/)
                if (!m) return
                const name = m[1]
                const line = parseInt(m[2], 10)
                const projNow = projectService.getCurrent()
                const rev = projNow?.kdbFileMap
                  ? Array.from(projNow.kdbFileMap.entries()).find(([, n]) => n === name)
                  : undefined
                if (rev) {
                  void tryLiveJump(rev[0], line).then(landed => {
                    if (!landed) void setSourceDisplay({ fileId: rev[0], startFromLine: line })
                  })
                } else {
                  openProjectFileTab(name, line)
                }
              }}
            />
          </div>
        </div>
        )}

        {/* Splitter between left side and right panel */}
        <Splitter
          direction="horizontal"
          onDrag={handleSignalPanelResize}
          onDragStart={handleSignalPanelResizeStart}
          onDragEnd={handleSignalPanelResizeEnd}
          onDoubleClick={handleToggleLeftPanel}
          tooltip={isLeftPanelVisible ? (t('panel.splitter.hideLeftPanel') as string) : (t('panel.splitter.showLeftPanel') as string)}
          splitterRef={signalSplitterRef}
        />

        {/* Right Panel - Tab Panel (Source/Waveform) - extends to bottom */}
        <div className="right-panel">
          <TabPanel
            activeTab={activeTab}
            onTabChange={setActiveTab}
            tabs={tabs}
            onTabClose={handleCloseTab}
            onTabRename={handleRenameTab}
            onTabsReorder={setTabs}
          >
            {activeTabData?.type === 'debug' ? (
              <DebugWindow
                key={activeTabData.id}
                state={debugState}
                breakpoints={proj ? breakpointManager.get(proj.name) : []}
                designOptions={debugPickerOptions().design}
                elfOptions={debugPickerOptions().elf}
                designKey={debugPickerOptions().design.some(o => o.key === debugDesignKey)
                  ? debugDesignKey : debugPickerOptions().design[0]?.key ?? debugDesignKey}
                elfKey={debugPickerOptions().elf.some(o => o.key === debugElfKey)
                  ? debugElfKey : debugPickerOptions().elf[0]?.key ?? debugElfKey}
                onPickDesign={setDebugDesignKey}
                onPickElf={setDebugElfKey}
                onUploadDesign={(f) => void handleDebugUpload('design', f)}
                onUploadElf={(f) => void handleDebugUpload('elf', f)}
                onSetBreakpointEnabled={handleSetBreakpointEnabled}
                onRemoveBreakpoint={handleRemoveBreakpoint}
                watchpoint={proj ? watchpointManager.get(proj.name) : null}
                onWatchpointChange={handleWatchpointChange}
                fstSnapshotOnHalt={proj ? fstSnapshotManager.get(proj.name) : true}
                onFstSnapshotChange={handleFstSnapshotChange}
                bottomTab={proj ? debugLayoutManager.get(proj.name) : 'registers'}
                onBottomTabChange={handleDebugBottomTabChange}
                proportions={proj ? debugLayoutManager.getProportions(proj.name)
                  : { sourceRatio: 0.6, topRatio: 0.65 }}
                onProportionsChange={handleDebugProportionsChange}
                selectedFrameIndex={
                  debugFrameSel && debugFrameSel.pauseSeq === debugState.pauseSeq
                    ? debugFrameSel.index : null
                }
                onSelectFrame={(frame) => {
                  if (frame.location?.file && frame.location.line !== null) {
                    setDebugFrameSel({
                      pauseSeq: debugState.pauseSeq,
                      index: frame.index,
                      file: frame.location.file,
                      line: frame.location.line,
                    })
                  }
                }}
                sourceView={(() => {
                  const execLoc = debugState.snapshot?.location
                  const sel = debugFrameSel && debugFrameSel.pauseSeq === debugState.pauseSeq
                    ? debugFrameSel : null
                  const loc = sel
                    ? { file: sel.file, line: sel.line }
                    : execLoc
                  if (!proj || !loc?.file || !loc.line) return null
                  const loadedSource = debugLoadedSourceMatch(loc.file, proj)
                  if (!loadedSource) return null
                  const fileState = loadedSource.fileState
                  const explorerState = loadedSource.explorerState
                  if (!fileState && !explorerState) return null
                  const path = fileState?.name ?? explorerState!.path
                  const selectedSourcePath = debugProjectSourcePath(loc.file, proj)
                  const executionSourcePath = execLoc?.file ? debugProjectSourcePath(execLoc.file, proj) : null
                  const isExecutionSource = !!selectedSourcePath && selectedSourcePath === executionSourcePath
                  const snapshotFid = explorerState ? null : (proj.kdbFileMap
                    ? (Array.from(proj.kdbFileMap.entries()).find(([, n]) => n === path)?.[0] ?? null)
                    : null)
                  return (
                    <div
                      data-testid="debug-source-view"
                      data-file={path}
                      data-line={loc.line}
                      data-exec-line={
                        execLoc?.file && execLoc.line !== null &&
                        isExecutionSource
                          ? execLoc.line : ''
                      }
                      data-selected-frame={sel ? sel.index : ''}
                      style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}
                    >
                    <Suspense fallback={<div style={{ padding: '20px', color: '#888' }}>Loading editor...</div>}>
                      <ProjectSourceWindow
                        key={`${activeTabData.id}-${path}`}
                        tabId={`${activeTabData.id}-${path}`}
                        fileName={path}
                        modelScope={proj.name}
                        content={fileState?.content ?? explorerState?.content ?? ''}
                        savedContent={fileState?.savedContent ?? explorerState?.savedContent ?? ''}
                        readOnly
                        hideHeader
                        language={monacoLanguageFor(path)}
                        jumpLine={loc.line}
                        jumpSeq={debugState.pauseSeq * 1000 + (sel ? sel.index + 1 : 0)}
                        executionLine={
                          execLoc?.file && execLoc.line !== null &&
                          isExecutionSource
                            ? execLoc.line : undefined
                        }
                        snapshotFileId={snapshotFid}
                        snapshotVersion={proj.lastOutcome?.nonce ?? 0}
                        breakpointMarkers={breakpointMarkersFor(proj.name, path)}
                        onToggleBreakpoint={(line) => handleToggleBreakpoint(path, line)}
                        onChange={() => {}}
                        onSave={() => {}}
                        onCursor={() => {}}
                      />
                    </Suspense>
                    </div>
                  )
                })()}
                onRun={() => debugSession.resume()}
                onHalt={() => debugSession.halt()}
                onResume={() => debugSession.resume()}
                onStep={() => debugSession.step()}
                onStepOver={() => debugSession.stepOver()}
                onReadMemory={(address) => debugSession.readMemory(address)}
                onWriteMemory={(address, size, value) =>
                  debugSession.writeMemory(address, size, value)}
                onWriteRegister={(reg, valueHex) =>
                  debugSession.writeRegister(reg, valueHex)}
                onReadDisassembly={(address) =>
                  debugSession.readDisassembly(address)}
                onStop={() => void debugSession.stop()}
                onRestart={handleDebugRestart}
              />
            ) : activeTabData?.type === 'hex' && activeTabData.hexFile ? (
              <HexWindow
                key={activeTabData.id}
                project={activeTabData.hexFile.project}
                path={activeTabData.hexFile.path}
              />
            ) : activeTabData?.type === 'source' && activeTabData.projectFile && proj ? (
              <Suspense fallback={<div style={{ padding: '20px', color: '#888' }}>Loading editor...</div>}>
                {(() => {
                  const path = activeTabData.projectFile!.path
                  const fileState = proj.files.find(f => f.name === path)
                  const explorerState = fileState
                    ? undefined
                    : proj.explorerFiles.find(f => f.path === path)
                  const snapshotFid = explorerState ? null : (proj.kdbFileMap
                    ? (Array.from(proj.kdbFileMap.entries()).find(([, n]) => n === path)?.[0] ?? null)
                    : null)
                  const language = monacoLanguageFor(path)
                  return (
                    <ProjectSourceWindow
                      key={activeTabData.id}
                      tabId={activeTabData.id}
                      fileName={path}
                      modelScope={proj.name}
                      content={fileState?.content ?? explorerState?.content ?? ''}
                      savedContent={fileState?.savedContent ?? explorerState?.savedContent ?? ''}
                      readOnly={proj.readOnly || (explorerState ? explorerState.readOnly : false)}
                      language={language}
                      jumpLine={activeTabData.projectLine}
                      jumpSeq={activeTabData.projectJumpSeq}
                      snapshotFileId={snapshotFid}
                      snapshotVersion={proj.lastOutcome?.nonce ?? 0}
                      breakpointMarkers={breakpointMarkersFor(proj.name, path)}
                      onToggleBreakpoint={(line) => handleToggleBreakpoint(path, line)}
                      onChange={(c) => {
                        if (!debugSession.isLive()) breakpointManager.clearResolutions(proj.name)
                        if (explorerState) projectService.updateExplorerContent(path, c)
                        else projectService.updateFileContent(path, c)
                      }}
                      onSave={() => {
                        if (explorerState) { void projectService.saveExplorerFile(path) }
                        else { void projectService.saveFile(path) }
                      }}
                      onCursor={(line, scrollTop) => projectCursorRef.current.set(activeTabData.id, { line, scrollTop })}
                      onWordClick={language === 'verilog'
                        ? (w, l, d, a) => { void handleProjectWordClick(snapshotFid, path, w, l, d, a) }
                        : undefined}
                      currentTime={getLastActiveWaveformCursorTime()}
                      signalRadixMap={getSignalRadixMap()}
                      signalPrefix={currentWaveSignalPrefix}
                      serverPrefix={currentWaveSignalServerPrefix}
                      spaceBeforeBracket={currentWaveSignalSpaceBeforeBracket}
                    />
                  )
                })()}
              </Suspense>
            ) : activeTabData?.type === 'source' ? (
              <div style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
                {proj && activeTabData.fileId && proj.kdbFileMap?.has(activeTabData.fileId) && (
                  <div
                    className="snapshot-live-bar"
                    style={{ display: 'flex', alignItems: 'center', gap: '10px', padding: '3px 10px', borderBottom: '1px solid #e0e0e0', fontSize: '12px', background: '#fff8e1' }}
                  >
                    <span style={{ color: '#666' }}>{t('project.jumpEdited')}</span>
                    <button
                      className="snapshot-open-live"
                      style={{ padding: '1px 8px', fontSize: '11px', cursor: 'pointer' }}
                      onClick={() => {
                        const fid = activeTabData.fileId!
                        const line = activeTabData.signalDeclarationLine ?? 1
                        void tryLiveJump(fid, line).then(ok => {
                          if (!ok) {
                            const name = proj.kdbFileMap!.get(fid)
                            if (name) openProjectFileTab(name)
                          }
                        })
                      }}
                    >
                      {t('project.openLiveFile')}
                    </button>
                  </div>
                )}
                <div style={{ flex: 1, minHeight: 0 }}>
              <Suspense fallback={<div style={{ padding: '20px', color: '#888' }}>Loading editor...</div>}>
                <MonacoSourceCodeWindow
                  key={activeTabData.id}
                  tabId={activeTabData.id}
                  moduleIndex={activeTabData.moduleIndex || null}
                  displayModuleIndex={activeTabData.displayModuleIndex || null}
                  fileId={activeTabData.fileId || null}
                  startFromLine1={activeTabData.startFromLine1}
                  signalDeclarationLine={activeTabData.signalDeclarationLine}
                  jumpSeq={activeTabData.jumpSeq}
                  moduleStartLine={activeTabData.moduleStartLine}
                  moduleEndLine={activeTabData.moduleEndLine}
                  moduleFullName={activeTabData.displayModuleIndex ? kdbManager.calculateModuleFullName(activeTabData.displayModuleIndex) :
                    activeTabData.moduleIndex ? kdbManager.calculateModuleFullName(activeTabData.moduleIndex) : undefined}
                  editorRef={monacoEditorRef}
                  onWordClick={handleWordClick}
                  onAddToTrace={handleAddToTrace}
                  onWordSelectionChange={setHasSourceWord}
                  currentTime={getLastActiveWaveformCursorTime()}
                  signalRadixMap={getSignalRadixMap()}

                  signalPrefix={activeTabData.signalPrefix ?? ''}
                  serverPrefix={activeTabData.serverPrefix ?? ''}
                  spaceBeforeBracket={activeTabData.spaceBeforeBracket ?? false}
                />
              </Suspense>
                </div>
              </div>
            ) : activeTabData?.type === 'tableview' ? (
              <TableViewWindow
                key={activeTabData.id}
                tabId={activeTabData.id}
                signals={activeTabData.tableSignals || []}
                startTime={activeTabData.tableStartTime || 0}
                endTime={activeTabData.tableEndTime || 0}
                data={activeTabData.tableData || null}
                timeConfig={initTimeConfig(currentWaveDisplayUnitPerLoD0)}
                onSignalsChange={(signals) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, tableSignals: signals } : tab
                  ))
                }}
                onStartTimeChange={handleTableStartTimeChange}
                onEndTimeChange={handleTableEndTimeChange}
                onFetchData={handleFetchTableData}
                currentPage={activeTabData.tableCurrentPage || 0}
                onPageChange={handleTablePageChange}
                signalPrefix={activeTabData.signalPrefix ?? ''}
                serverPrefix={activeTabData.serverPrefix ?? ''}
                spaceBeforeBracket={activeTabData.spaceBeforeBracket ?? false}
                waveformName={currentWaveName || ''}
                refreshTrigger={tableViewRefreshTrigger}
                displayUnitPerLoD0Unit={currentWaveDisplayUnitPerLoD0}
                enableOpfs={opfsCacheEnabled}
                enableMemoryCache={memoryCacheEnabled}
                // Session restore props
                initialColumnFilters={activeTabData.tableColumnFilters}
                initialColumnMetadataFilters={activeTabData.tableColumnMetadataFilters}
                initialColumnRadix={activeTabData.tableColumnRadix}
                onColumnFiltersChange={(filters) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, tableColumnFilters: filters } : tab
                  ))
                }}
                onColumnMetadataFiltersChange={(filters) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, tableColumnMetadataFilters: filters } : tab
                  ))
                }}
                onColumnRadixChange={(radix) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, tableColumnRadix: radix } : tab
                  ))
                }}
              />
            ) : activeTabData?.type === 'diagram' ? (
              <BlockDiagramWindow
                key={activeTabData.id}
                storeKey={activeTabData.id}
                state={diagramStates[activeTabData.id] ?? EMPTY_DIAGRAM}
                onChange={(s) => setDiagramStateFor(activeTabData.id, s)}
                selectedModuleId={selectedModuleIndex}
                onReseed={() => void seedDiagramTab(activeTabData.id)}
                onMessage={addMessage}
                onBlockDoubleClick={(moduleId) => { void handleDiagramBlockDoubleClick(moduleId) }}
              />
            ) : activeTabData ? (
              <WaveformWindow
                key={activeTabData.id}
                activeTabId={activeTab}
                signals={activeTabData.signals || []}
                groups={activeTabData.groups || createDefaultGroups()}
                selectedGroup={activeTabData.selectedGroup || 'group_1'}
                columnWidths={activeTabData.columnWidths}
                timeConfig={initTimeConfig(currentWaveDisplayUnitPerLoD0)}
                viewport={activeTabData.viewport}
                onViewportChange={(viewport) => {
                  // Validate viewport time range before updating
                  // Use the tab's saved waveformRange for validation
                  const sanitized = sanitizeTimeRange(
                    viewport.timeStart,
                    viewport.timeEnd,
                    activeTabData.waveformRange
                  )
                  const validatedViewport = {
                    ...viewport,
                    timeStart: sanitized.timeStart,
                    timeEnd: sanitized.timeEnd,
                  }
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, viewport: validatedViewport } : tab
                  ))
                }}
                cursorPosition={activeTabData.cursorPosition}
                onCursorPositionChange={(position) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { ...tab, cursorPosition: position } : tab
                  ))
                }}
                onSignalRemove={handleSignalRemove}
                onGroupsUpdate={(groups) => handleGroupsUpdate(activeTabData.id, groups)}
                onSelectedGroupUpdate={(selectedGroup) => handleSelectedGroupUpdate(activeTabData.id, selectedGroup)}
                onSignalsProcessed={(processedIds) => handleSignalsProcessed(activeTabData.id, processedIds)}
                onColumnWidthsChange={(widths) => handleColumnWidthsChange(activeTabData.id, widths)}
                useMockData={useMockData}
                serverUrl={serverUrl || window.location.origin}
                waveformName={currentWaveName || ''}
                signalPrefix={activeTabData.signalPrefix ?? ''}
                serverPrefix={activeTabData.serverPrefix ?? ''}
                spaceBeforeBracket={activeTabData.spaceBeforeBracket ?? false}
                waveformRange={activeTabData.waveformRange}
                initialSignalDisplayFormats={activeTabData.signalDisplayFormats}
                initialSignalHierarchySelections={activeTabData.signalHierarchySelections}
                onSignalSettingsChange={(settings) => {
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTabData.id ? { 
                      ...tab, 
                      signalDisplayFormats: settings.signalDisplayFormats,
                      signalHierarchySelections: settings.signalHierarchySelections,
                    } : tab
                  ))
                }}
                wavemarks={activeTabData.wavemarks || []}
                onSignalSelect={(signal) => {
                  // Store selected signal in active tab for waveform search
                  setTabs(prev => prev.map(tab =>
                    tab.id === activeTab ? {
                      ...tab,
                      selectedSignal: signal
                    } : tab
                  ));
                }}
                onSignalDoubleClick={handleWaveformSignalDoubleClick}
                onSignalTraceDriver={handleWaveformSignalTraceDriver}
                onSignalTraceLoads={handleWaveformSignalTraceLoads}
                onMessage={addMessage}
                onSignalNotFound={handleSignalNotFoundFromRender}
              />
            ) : null}
          </TabPanel>
        </div>
      </div>

      {/* Connection Dialog */}
      {showConnectionDialog && (
        <ConnectionDialog
          onConnect={handleConnect}
          onClose={() => setShowConnectionDialog(false)}
        />
      )}

      {/* KDB Selection Dialog */}
      {showKdbSelectionDialog && (
        <KdbSelectionDialog
          onSelect={handleKdbSelect}
          onCancel={() => setShowKdbSelectionDialog(false)}
          onSelectProject={(name, path, size) => {
            void (async () => {
              try {
                projectProgressRef.current.delete(name)
                handleProjectDownloadProgress(name, 0, size ?? 0)
                const bytes = await apiService.downloadStaticFile(
                  path,
                  (downloaded, total) => handleProjectDownloadProgress(name, downloaded, total),
                  size)
                handleProjectDownloadProgress(name, bytes.byteLength, size ?? bytes.byteLength)
                addMessage(`Project download complete: ${name} (${formatDownloadBytes(bytes.byteLength)}), importing...`)
                const result = await projectStore.importProjectZip(
                  bytes, name.replace(/\.zip$/i, ''), 'WHAT local simulation')
                await enterProjectFlow(result.name)
                if (!result.hasManifest) setShowProjectSettings(true)
                addMessage(`Project downloaded and imported: ${result.name}`)
              } catch (err) {
                addMessage(`Project download failed: ${err instanceof Error ? err.message : err}`)
              } finally {
                projectProgressRef.current.delete(name)
              }
            })()
          }}
        />
      )}

      {/* Cached (local IDB/OPFS) KDB Selection Dialog */}
      {showCachedKdbDialog && (
        <CachedKdbDialog
          onSelect={handleOpenCachedKdb}
          onCancel={() => setShowCachedKdbDialog(false)}
          onlyKdbId={proj ? projectKdbIdOf() : null}
        />
      )}

      {/* Open KDB from URL Dialog */}
      {showKdbUrlDialog && (
        <OpenKdbUrlDialog
          onConfirm={handleLoadKdbFromUrl}
          onCancel={() => setShowKdbUrlDialog(false)}
        />
      )}

      {/* Hidden file input for "Open Local KDB" */}
      <input
        ref={localKdbInputRef}
        type="file"
        accept=".kdb"
        style={{ display: 'none' }}
        onChange={(e) => {
          const file = e.target.files && e.target.files[0];
          // Reset so selecting the same file again re-triggers onChange.
          e.target.value = '';
          if (file) {
            handleLoadKdbFromLocalFile(file);
          }
        }}
      />

      {/* Open Waveform from URL Dialog */}
      {showWaveUrlDialog && (
        <OpenWaveUrlDialog
          onConfirm={handleLoadWaveFromUrl}
          onCancel={() => setShowWaveUrlDialog(false)}
        />
      )}

      {/* Hidden file input for "Open Local Waveform" (File menu) */}
      <input
        ref={localWaveInputRef}
        type="file"
        accept=".fst"
        style={{ display: 'none' }}
        onChange={(e) => {
          const file = e.target.files && e.target.files[0];
          // Reset so selecting the same file again re-triggers onChange.
          e.target.value = '';
          if (file) {
            handleOpenLocalWaveFile(file);
          }
        }}
      />

      {/* Local project dialogs */}
      {showNewProjectDialog && (
        <NewProjectDialog
          onConfirm={(name) => {
            setShowNewProjectDialog(false)
            void (async () => {
              try {
                await projectStore.createProject(name, 'WHAT local simulation')
                await enterProjectFlow(name)
              } catch (err) {
                addMessage(`Could not create project: ${err instanceof Error ? err.message : err}`)
              }
            })()
          }}
          onCancel={() => setShowNewProjectDialog(false)}
        />
      )}
      {showOpenProjectDialog && (
        <OpenProjectDialog
          onOpen={(name) => { setShowOpenProjectDialog(false); void enterProjectFlow(name) }}
          onDelete={(name) => projectStore.deleteProject(name)}
          onCancel={() => setShowOpenProjectDialog(false)}
        />
      )}
      {showProjectSettings && proj && (
        <ProjectSettingsDialog
          top={proj.manifest.top}
          generation={proj.manifest.generation}
          backend={proj.manifest.backend}
          verilator={proj.manifest.verilator}
          hasMakefile={proj.tree.some(e => e.path === 'Makefile' || e.path === 'makefile')}
          defines={proj.manifest.defines}
          includeDirs={proj.manifest.includeDirs}
          moduleNames={Array.from(new Set(proj.files.flatMap(f => Array.from(f.content.matchAll(/^\s*module\s+([A-Za-z_]\w*)/gm)).map(m => m[1]))))}
          onSave={(patch) => { setShowProjectSettings(false); void projectService.updateSettings(patch) }}
          onCancel={() => setShowProjectSettings(false)}
        />
      )}
      {unsavedFiles && (
        <UnsavedChangesDialog
          files={unsavedFiles}
          onSaveAll={() => void handleUnsavedChoice('save')}
          onDiscard={() => void handleUnsavedChoice('discard')}
          onCancel={() => void handleUnsavedChoice('cancel')}
        />
      )}
      {showDumpBlockDialog && (
        <DumpBlockDialog
          top={proj?.manifest.top ?? ''}
          onAppend={appendDumpBlockAndSimulate}
          onAnyway={() => { setShowDumpBlockDialog(false); void projectService.simulate() }}
          onCancel={() => setShowDumpBlockDialog(false)}
        />
      )}
      {showRestoreConflict && (
        <RestoreConflictDialog
          onExitAndRestore={() => {
            setShowRestoreConflict(false)
            const n = pendingRestoreNameRef.current
            pendingRestoreNameRef.current = null
            void (async () => { const ok = await requestExitProject(); if (ok && n) await handleRestoreSession(n) })()
          }}
          onCancel={() => setShowRestoreConflict(false)}
        />
      )}
      <input
        ref={projectImportInputRef}
        type="file"
        accept=".zip"
        style={{ display: 'none' }}
        onChange={(e) => {
          const file = e.target.files && e.target.files[0]
          e.target.value = ''
          if (!file) return
          void (async () => {
            try {
              const bytes = new Uint8Array(await file.arrayBuffer())
              const result = await projectStore.importProjectZip(bytes, file.name.replace(/\.zip$/i, ''), 'WHAT local simulation')
              await enterProjectFlow(result.name)
              if (!result.hasManifest) setShowProjectSettings(true)
            } catch (err) {
              addMessage(`Project import failed: ${err instanceof Error ? err.message : err}`)
            }
          })()
        }}
      />

      {/* Waveform Selection Dialog */}
      {showWaveSelectionDialog && (
        <WaveSelectionDialog
          onSelect={handleWaveSelect}
          onCancel={() => setShowWaveSelectionDialog(false)}
          onOpenLocalFile={handleOpenLocalWaveFile}
          onWaveDownloadProgress={handleWaveDownloadProgress}
        />
      )}
      
      {/* File Change Confirmation Dialog */}
      {showFileChangeDialog && (
        <FileChangeDialog
          kdbChanged={pendingFileChanges.kdbChanged}
          waveChanged={pendingFileChanges.waveChanged}
          kdbName={currentKdbName}
          waveName={currentWaveName}
          onReloadKdb={handleReloadKdb}
          onReloadWave={handleReloadWave}
          onReloadBoth={handleReloadBoth}
          onCancel={() => setShowFileChangeDialog(false)}
        />
      )}
      
      {/* Mock Data Confirmation Dialog */}
      {showMockDataDialog && (
        <MockDataDialog
          onConfirm={handleMockDataConfirm}
          onCancel={handleMockDataCancel}
        />
      )}

      {/* Signal Not Found Dialog */}
      {showSignalNotFoundDialog && signalNotFoundInfo && (
        <div className="dialog-overlay" onClick={() => setShowSignalNotFoundDialog(false)}>
          <div className="dialog" onClick={e => e.stopPropagation()}>
            <div className="dialog-header">
              <span className="dialog-title">
                {signalNotFoundInfo.success
                  ? (signalNotFoundInfo.allMatches && signalNotFoundInfo.allMatches.length > 1
                    ? 'Select Server Signal'
                    : 'Signal Found with Prefix Adjustment')
                  : 'Signal Not Found'}
              </span>
              <button className="dialog-close" onClick={() => setShowSignalNotFoundDialog(false)}>×</button>
            </div>
            <div className="dialog-body">
              {signalNotFoundInfo.success ? (
                <>
                  {signalNotFoundInfo.allMatches && signalNotFoundInfo.allMatches.length > 1 ? (
                    // Multiple server prefixes - show selection list
                    <>
                      <p>Multiple server signals matched. Please select the correct one:</p>
                      <div className="form-group">
                        <label className="form-label">Original Signal</label>
                        <input type="text" className="form-input" value={signalNotFoundInfo.attempted} readOnly />
                      </div>
                      <div className="form-group">
                        <label className="form-label">Select Matched Server Signal</label>
                        <div style={{ maxHeight: '200px', overflowY: 'auto', border: '1px solid #ddd', borderRadius: '4px' }}>
                          {signalNotFoundInfo.allMatches.map((match, index) => (
                            <div
                              key={index}
                              onClick={() => setSignalNotFoundInfo({ ...signalNotFoundInfo, selectedMatchIndex: index })}
                              style={{
                                padding: '10px 12px',
                                cursor: 'pointer',
                                borderBottom: index < signalNotFoundInfo.allMatches!.length - 1 ? '1px solid #eee' : 'none',
                                backgroundColor: signalNotFoundInfo.selectedMatchIndex === index ? '#e3f2fd' : 'transparent',
                                display: 'flex',
                                alignItems: 'center',
                                gap: '8px'
                              }}
                            >
                              <input
                                type="radio"
                                name="serverPrefix"
                                checked={signalNotFoundInfo.selectedMatchIndex === index}
                                onChange={() => setSignalNotFoundInfo({ ...signalNotFoundInfo, selectedMatchIndex: index })}
                              />
                              <div style={{ flex: 1 }}>
                                <div style={{ fontWeight: 500 }}>{match.matchedNames[0]}</div>
                              </div>
                            </div>
                          ))}
                        </div>
                      </div>
                      {signalNotFoundInfo.selectedMatchIndex !== undefined && (
                        <div className="form-group" style={{ marginTop: '12px', padding: '10px', backgroundColor: '#f5f5f5', borderRadius: '4px' }}>
                          <label className="form-label">Selected Configuration</label>
                          <div style={{ fontSize: '12px', color: '#333' }}>
                            <div>Server Prefix: "{signalNotFoundInfo.allMatches[signalNotFoundInfo.selectedMatchIndex].serverPrefix}"</div>
                            <div>Local Prefix: "{signalNotFoundInfo.allMatches[signalNotFoundInfo.selectedMatchIndex].localPrefix}"</div>
                            <div>Space Before Bracket: {signalNotFoundInfo.allMatches[signalNotFoundInfo.selectedMatchIndex].spaceBeforeBracket ? 'Yes' : 'No'}</div>
                          </div>
                        </div>
                      )}
                    </>
                  ) : (
                    // Single match - show simple info
                    <>
                      <p>The signal was found after removing the prefix:</p>
                      <div className="form-group">
                        <label className="form-label">Original Signal</label>
                        <input type="text" className="form-input" value={signalNotFoundInfo.attempted} readOnly />
                      </div>
                      <div className="form-group">
                        <label className="form-label">Matched Signal</label>
                        <input type="text" className="form-input" value={signalNotFoundInfo.matched} readOnly />
                      </div>
                      <div className="form-group">
                        <label className="form-label">Local Prefix (removed from local name)</label>
                        <input type="text" className="form-input" value={signalNotFoundInfo.prefix} readOnly />
                      </div>
                      <div className="form-group">
                        <label className="form-label">Server Prefix (added to server name)</label>
                        <input type="text" className="form-input" value={signalNotFoundInfo.serverPrefix} readOnly />
                      </div>
                    </>
                  )}
                </>
              ) : (
                <>
                  <p>The signal does not exist on the server:</p>
                  <div className="form-group">
                    <label className="form-label">Attempted Signal</label>
                    <input type="text" className="form-input" value={signalNotFoundInfo.attempted} readOnly />
                  </div>
                  <div className="form-group">
                    <label className="form-label">First Available Signal on Server</label>
                    <input type="text" className="form-input" value={signalNotFoundInfo.firstAvailable} readOnly />
                  </div>
                </>
              )}
            </div>
            <div className="dialog-footer">
              <button className="btn" onClick={() => setShowSignalNotFoundDialog(false)}>
                Cancel
              </button>
              {signalNotFoundInfo.success && (
                <button
                  className="btn btn-primary"
                  onClick={() => {
                    // Handle confirm action
                    // Update current tab's prefix settings instead of global settings
                    const updateTabPrefixSettings = (localPrefix: string, serverPrefix: string, spaceBeforeBracket: boolean) => {
                      // Check if current active tab is a waveform or tableview tab
                      const activeTabData = tabs.find(t => t.id === activeTab && (t.type === 'waveform' || t.type === 'tableview'))
                      if (activeTabData) {
                        // Update tab's settings
                        setTabs(prev => prev.map(tab =>
                          tab.id === activeTab ? {
                            ...tab,
                            signalPrefix: localPrefix,
                            serverPrefix: serverPrefix,
                            spaceBeforeBracket: spaceBeforeBracket,
                          } : tab
                        ))
                      }
                      // The confirmed mapping lives on this tab
                      // only: later consistent adds in THIS tab
                      // auto-apply it without asking again; other
                      // tabs keep their own (or none).
                      setCurrentWaveSignalPrefix(localPrefix);
                      setCurrentWaveSignalServerPrefix(serverPrefix);
                      setCurrentWaveSignalSpaceBeforeBracket(spaceBeforeBracket);
                      updateProviderSettings(localPrefix, serverPrefix, spaceBeforeBracket);
                    }

                    if (signalNotFoundInfo.allMatches && signalNotFoundInfo.allMatches.length > 1) {
                      // Multiple matches - use selected one
                      if (signalNotFoundInfo.selectedMatchIndex !== undefined) {
                        const selectedMatch = signalNotFoundInfo.allMatches[signalNotFoundInfo.selectedMatchIndex];
                        updateTabPrefixSettings(selectedMatch.localPrefix, selectedMatch.serverPrefix, selectedMatch.spaceBeforeBracket);
                        // Add the pending signal to the appropriate tab type
                        if (pendingSignalToAdd) {
                          const signalToAdd = applyCorrectedBitRange(pendingSignalToAdd, selectedMatch.correctedBitRange);
                          if (pendingSignalTabType === 'tableview') {
                            addSignalToTableViewDirect(signalToAdd);
                          } else {
                            addSignalToWaveform(signalToAdd, selectedMatch.matchedNames[0]);
                          }
                          setPendingSignalToAdd(null);
                          setPendingSignalTabType(null);
                        }
                      }
                    } else {
                      // Single match - use the info directly
                      updateTabPrefixSettings(signalNotFoundInfo.prefix, signalNotFoundInfo.serverPrefix, signalNotFoundInfo.spaceBeforeBracket);
                      // Add the pending signal to the appropriate tab type
                      if (pendingSignalToAdd) {
                        const signalToAdd = applyCorrectedBitRange(pendingSignalToAdd, signalNotFoundInfo.correctedBitRange);
                        if (pendingSignalTabType === 'tableview') {
                          addSignalToTableViewDirect(signalToAdd);
                        } else {
                          addSignalToWaveform(signalToAdd, signalNotFoundInfo.matched || undefined);
                        }
                        setPendingSignalToAdd(null);
                        setPendingSignalTabType(null);
                      }
                    }
                    setShowSignalNotFoundDialog(false);
                  }}
                  disabled={signalNotFoundInfo.allMatches && signalNotFoundInfo.allMatches.length > 1 && signalNotFoundInfo.selectedMatchIndex === undefined}
                >
                  Confirm
                </button>
              )}
              {!signalNotFoundInfo.success && (
                <button className="btn btn-primary" onClick={() => setShowSignalNotFoundDialog(false)}>
                  OK
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      {/* Session Dialog */}
      <SessionDialog
        mode={sessionDialogMode}
        isOpen={showSessionDialog}
        onClose={() => setShowSessionDialog(false)}
        onSave={handleSaveSession}
        onRestore={handleRestoreSession}
      />

      {/* Session Loading Overlay */}
      <SessionLoadingOverlay
        isVisible={isSessionLoading}
        message={sessionLoadingMessage}
      />
    </div>
    </WaveformProviderProvider>
  )
}

export default App
