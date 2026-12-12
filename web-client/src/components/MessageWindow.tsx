import { useRef, useEffect, useState, type ReactNode, type CSSProperties } from 'react';
import { bookmarkManager, type Bookmark } from '../types/bookmark';
import { driverManager } from '../modules/knowledge/driverManager';
import { loadManager } from '../modules/knowledge/loadManager';
import { traceManager } from '../modules/knowledge/traceManager';
import type { TraceGroup, TraceTrieNode } from '../types/trace';
import { kdbManager } from '../modules/knowledge/kdbManager';
import type { DriverGroup, DriverEntry } from '../types/driver';
import type { LoadGroup, LoadEntry } from '../types/load';
import type { Wavemark } from '../types/wavemark';
import { WAVEMARK_COLORS } from '../types/wavemark';
import type { SearchResultGroup, SearchResultItem } from '../types/search';
import ShellPane from './ShellPane';
import { useT } from '../i18n';

interface MessageWindowProps {
  messages: string[];
  onBookmarkClick?: (bookmark: Bookmark) => void;
  onDriverClick?: (driver: {
    signalGlobalId: number;
    line: number;
    fileId?: number;
  }) => void;
  // Wavemarks props
  wavemarks?: Wavemark[];
  onWavemarkClick?: (wavemark: Wavemark) => void;
  onWavemarkDelete?: (wavemarkId: string) => void;
  onWavemarkRename?: (wavemarkId: string, newName: string) => void;
  onWavemarkColorChange?: (wavemarkId: string, newColor: string) => void;
  onWavemarkGroupsChange?: (wavemarkId: string, newGroups: string[]) => void;
  // Available groups for editing
  availableGroups?: Array<{ id: string; name: string }>;
  // Search results props
  searchResults?: SearchResultGroup[];
  onSearchResultClick?: (result: SearchResultItem) => void;
  onSearchResultDelete?: (searchId: string) => void;
  // Local simulation output tabs (phase2-spec §3.7)
  simLogs?: { compile: SimLogLine[]; simulate: SimLogLine[] } | null;
  /** Identity of the log owner (project name): switching projects
   * re-baselines unread counts instead of counting the other
   * project's existing lines as new. */
  simLogsKey?: string;
  simRaise?: { kind: 'compile' | 'simulate'; ok: boolean; nonce: number } | null;
  onSimLineClick?: (kind: 'compile' | 'simulate', text: string, index: number) => void;
}

// Component to display file name from module index or fileId
function FileNameCell({ moduleIndex, fileId, width }: { moduleIndex: number; fileId?: number; width: number }) {
  const [fileName, setFileName] = useState<string>('');
  
  useEffect(() => {
    const loadFileName = async () => {
      let targetFileId: number | null = null;
      
      if (moduleIndex === 0 && fileId) {
        targetFileId = fileId;
      } else if (moduleIndex > 0) {
        targetFileId = await kdbManager.getModuleFileId(moduleIndex);
      }
      
      if (targetFileId) {
        const fileInfo = await kdbManager.getFileInfo(targetFileId);
        if (fileInfo) {
          setFileName(fileInfo.fullName);
        }
      }
    };
    loadFileName();
  }, [moduleIndex, fileId]);
  
  return (
    <div
      style={{ 
        width, 
        minWidth: 50, 
        paddingRight: '4px', 
        color: '#666',
        overflow: 'hidden',
        textOverflow: 'ellipsis',
        whiteSpace: 'nowrap',
        textAlign: 'right',
        direction: 'rtl',
      }}
      title={fileName}
    >
      {fileName}
    </div>
  );
}

// Component to display driver file name
function DriverFileNameCell({ fileId, width }: { fileId?: number; width: number }) {
  const [fileName, setFileName] = useState<string>('');
  
  useEffect(() => {
    const loadFileName = async () => {
      if (!fileId) return;
      const fileInfo = await kdbManager.getFileInfo(fileId);
      if (fileInfo) {
        setFileName(fileInfo.fullName);
      }
    };
    loadFileName();
  }, [fileId]);
  
  return (
    <div
      style={{ 
        width, 
        minWidth: 50, 
        paddingRight: '4px', 
        color: '#666',
        overflow: 'hidden',
        textOverflow: 'ellipsis',
        whiteSpace: 'nowrap',
        textAlign: 'right',
        direction: 'rtl',
      }}
      title={fileName}
    >
      {fileName}
    </div>
  );
}

type TabType = 'messages' | 'bookmarks' | 'wavemarks' | 'search' | 'drivers' | 'loads' | 'trace' | 'compile' | 'simulate' | 'shell';

export interface SimLogLine {
  stream: 'stdout' | 'stderr';
  text: string;
}

function SimLogPane({
  lines,
  kind,
  selectedLine,
  onLineClick,
}: {
  lines: SimLogLine[];
  kind: 'compile' | 'simulate';
  selectedLine: number;
  onLineClick?: (kind: 'compile' | 'simulate', text: string, index: number) => void;
}) {
  const selRef = useRef<HTMLDivElement | null>(null);
  const paneRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  useEffect(() => {
    selRef.current?.scrollIntoView({ block: 'nearest' });
  }, [selectedLine]);
  // Live append (debug UART output): follow the tail only when
  // the reader is already at the bottom; never yank the view
  // away from someone reading earlier output.
  useEffect(() => {
    const el = paneRef.current;
    if (el && stickToBottomRef.current) el.scrollTop = el.scrollHeight;
  }, [lines.length]);
  return (
    <div
      ref={paneRef}
      data-testid={`sim-log-${kind}`}
      onScroll={() => {
        const el = paneRef.current;
        if (el) {
          stickToBottomRef.current =
            el.scrollHeight - el.scrollTop - el.clientHeight < 24;
        }
      }}
      className={`sim-log-pane sim-log-${kind}`} style={{ flex: 1, overflow: 'auto', fontFamily: 'monospace', fontSize: '11px', padding: '4px 0' }}>
      {lines.map((l, i) => (
        <div
          key={i}
          ref={i === selectedLine ? selRef : undefined}
          className="sim-log-line"
          onClick={() => onLineClick?.(kind, l.text, i)}
          style={{
            padding: '1px 8px',
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-all',
            cursor: onLineClick ? 'pointer' : 'default',
            color: l.stream === 'stderr' ? '#c62828' : '#222',
            background: i === selectedLine ? '#fff3e0' : 'transparent',
          }}
        >
          {l.text}
        </div>
      ))}
    </div>
  );
}

// Default column widths for bookmarks
const DEFAULT_BOOKMARK_COL_WIDTHS = {
  name: 80,
  file: 150,
  line: 60,
  content: 300,
};

// Default column widths for drivers
const DEFAULT_DRIVER_COL_WIDTHS = {
  signal: 200,
  file: 150,
  line: 60,
};

// Default column widths for wavemarks
const DEFAULT_WAVEMARK_COL_WIDTHS = {
  color: 30,
  name: 120,
  time: 100,
  groups: 100,
  action: 40,
};

export function MessageWindow({ messages, onBookmarkClick, onDriverClick, wavemarks = [], onWavemarkClick, onWavemarkDelete, onWavemarkRename, onWavemarkColorChange, onWavemarkGroupsChange, availableGroups = [], searchResults = [], onSearchResultClick, onSearchResultDelete, simLogs, simLogsKey, simRaise, onSimLineClick }: MessageWindowProps) {
  const { t } = useT();
  const scrollRef = useRef<HTMLDivElement>(null);
  const [activeTab, setActiveTab] = useState<TabType>('messages');
  const [tabMenuOpen, setTabMenuOpen] = useState(false);
  const tabMenuRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!tabMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (tabMenuRef.current && !tabMenuRef.current.contains(e.target as Node)) setTabMenuOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [tabMenuOpen]);
  const [simSelected, setSimSelected] = useState<{ compile: number; simulate: number }>({ compile: -1, simulate: -1 });
  // Unread-lines indicator for the Compile/Simulate tabs: lines
  // appended while the tab is not active count; viewing the tab
  // clears. Counting lives here because this component owns the
  // active tab. A log reset replaces the array (compile/simulate/
  // debug-session start), so a new array identity while inactive
  // counts its lines from zero; appends mutate the same array.
  // The debug log's 10k-line cap splices the front, so a same-size
  // array with a new tail still counts the appended lines.
  const [simUnread, setSimUnread] = useState<{ compile: number; simulate: number }>({ compile: 0, simulate: 0 });
  const simSeenRef = useRef<{
    key: string | undefined;
    compile: { lines: SimLogLine[]; len: number; last: SimLogLine | undefined } | null;
    simulate: { lines: SimLogLine[]; len: number; last: SimLogLine | undefined } | null;
  }>({ key: undefined, compile: null, simulate: null });
  useEffect(() => {
    const seen = simSeenRef.current;
    if (!simLogs) {
      seen.compile = null;
      seen.simulate = null;
      seen.key = simLogsKey;
      return;
    }
    const rebaseline = seen.key !== simLogsKey;
    seen.key = simLogsKey;
    let next: { compile: number; simulate: number } | null = null;
    for (const kind of ['compile', 'simulate'] as const) {
      const lines = simLogs[kind];
      const len = lines.length;
      const last = len > 0 ? lines[len - 1] : undefined;
      const prev = seen[kind];
      seen[kind] = { lines, len, last };
      if (activeTab === kind) {
        if (simUnread[kind] !== 0) {
          next = next ?? { ...simUnread };
          next[kind] = 0;
        }
        continue;
      }
      if (!prev || rebaseline) {
        // First sight / project switch: baseline, not unread.
        if (rebaseline && simUnread[kind] !== 0) {
          next = next ?? { ...simUnread };
          next[kind] = 0;
        }
        continue;
      }
      let added = 0;
      if (lines !== prev.lines) {
        // Reset (new run/session): count the new log's lines from 0.
        next = next ?? { ...simUnread };
        next[kind] = len;
        continue;
      }
      if (len > prev.len) added = len - prev.len;
      else if (last !== prev.last && prev.last) {
        const idx = lines.lastIndexOf(prev.last);
        added = idx >= 0 ? len - idx - 1 : 1;
      }
      if (added > 0) {
        next = next ?? { ...simUnread };
        next[kind] = (next[kind] ?? simUnread[kind]) + added;
      }
    }
    if (next) setSimUnread(next);
  });
  const unreadSuffix = (n: number) => (n > 0 ? ` (${n > 999 ? '999+' : n})` : '');
  const lastSimRaiseNonce = useRef(0);
  useEffect(() => {
    if (!simRaise || simRaise.nonce === lastSimRaiseNonce.current) return;
    lastSimRaiseNonce.current = simRaise.nonce;
    if (!simRaise.ok) {
      setActiveTab(simRaise.kind);
      setTabOrder(prev => [simRaise.kind, ...prev.filter(id => id !== simRaise.kind)]);
      const lines = simRaise.kind === 'compile' ? simLogs?.compile : simLogs?.simulate;
      const firstErr = (lines ?? []).findIndex(l => l.stream === 'stderr');
      setSimSelected(prev => ({ ...prev, [simRaise.kind]: firstErr }));
    }
  }, [simRaise, simLogs]);
  const [bookmarks, setBookmarks] = useState<Bookmark[]>([]);
  const [driverGroups, setDriverGroups] = useState<DriverGroup[]>([]);
  const [loadGroups, setLoadGroups] = useState<LoadGroup[]>([]);
  const [editingName, setEditingName] = useState<string | null>(null);
  const [editValue, setEditValue] = useState('');
  const [editingWavemark, setEditingWavemark] = useState<string | null>(null);
  const [editWavemarkValue, setEditWavemarkValue] = useState('');
  // Color picker state
  const [showColorPicker, setShowColorPicker] = useState<string | null>(null);
  // Group selector state
  const [showGroupSelector, setShowGroupSelector] = useState<string | null>(null);
  const [selectedGroups, setSelectedGroups] = useState<string[]>([]);
  
  // Column widths state
  const [bookmarkColWidths, setBookmarkColWidths] = useState(DEFAULT_BOOKMARK_COL_WIDTHS);
  const [driverColWidths, setDriverColWidths] = useState(DEFAULT_DRIVER_COL_WIDTHS);
  const [wavemarkColWidths, setWavemarkColWidths] = useState(DEFAULT_WAVEMARK_COL_WIDTHS);
  const [resizing, setResizing] = useState<{ tab: TabType; col: string } | null>(null);
  const resizeStartX = useRef(0);
  const resizeStartWidth = useRef(0);

  // Subscribe to bookmark changes
  useEffect(() => {
    const unsubscribe = bookmarkManager.subscribe(() => {
      setBookmarks(bookmarkManager.getBookmarks());
    });
    setBookmarks(bookmarkManager.getBookmarks());
    return unsubscribe;
  }, []);

  // Subscribe to driver changes
  useEffect(() => {
    const unsubscribe = driverManager.subscribe(() => {
      setDriverGroups(driverManager.getDriverGroups());
    });
    setDriverGroups(driverManager.getDriverGroups());
    return unsubscribe;
  }, []);

  // Subscribe to load changes
  useEffect(() => {
    const unsubscribe = loadManager.subscribe(() => {
      setLoadGroups(loadManager.getLoadGroups());
    });
    setLoadGroups(loadManager.getLoadGroups());
    return unsubscribe;
  }, []);

  // Trace tab state
  const [traceGroups, setTraceGroups] = useState<TraceGroup[]>([]);
  // Tab strip state (batch 2 #5): display order (persisted), how many
  // tabs fit the strip width, and the tab being dragged.
  const ALL_MSG_TABS: TabType[] = ['messages', 'bookmarks', 'wavemarks', 'search', 'drivers', 'loads', 'trace', 'compile', 'simulate', 'shell'];
  const [tabOrder, setTabOrder] = useState<TabType[]>(() => {
    try {
      const saved = JSON.parse(localStorage.getItem('what-msg-tab-order') || '[]') as string[];
      const valid = saved.filter((x): x is TabType => (ALL_MSG_TABS as string[]).includes(x));
      return [...valid, ...ALL_MSG_TABS.filter(id => !valid.includes(id))];
    } catch { return [...ALL_MSG_TABS]; }
  });
  useEffect(() => {
    try { localStorage.setItem('what-msg-tab-order', JSON.stringify(tabOrder)); } catch { /* storage unavailable */ }
  }, [tabOrder]);
  const orderedIds = tabOrder.filter(id => (id === 'compile' || id === 'simulate') ? !!simLogs : true);
  const stripRef = useRef<HTMLDivElement>(null);
  const measureRefs = useRef<Partial<Record<TabType, HTMLDivElement | null>>>({});
  const dragTabRef = useRef<TabType | null>(null);
  const [visibleCount, setVisibleCount] = useState(ALL_MSG_TABS.length);
  useEffect(() => {
    const compute = () => {
      const strip = stripRef.current;
      if (!strip) return;
      const avail = strip.clientWidth - 44; // the ☰ button + margins
      let used = 0;
      let n = 0;
      for (const id of orderedIds) {
        const w = (measureRefs.current[id]?.offsetWidth ?? 90) + 2;
        if (n > 0 && used + w > avail) break;
        used += w;
        n++;
      }
      setVisibleCount(Math.max(1, n));
    };
    compute();
    const ro = new ResizeObserver(compute);
    if (stripRef.current) ro.observe(stripRef.current);
    return () => ro.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [orderedIds.join(','), messages.length, bookmarks.length, wavemarks.length, searchResults.length, driverGroups.length, loadGroups.length, traceGroups.length, simLogs?.compile.length, simLogs?.simulate.length, simUnread.compile, simUnread.simulate]);
  const [traceFrom, setTraceFrom] = useState('');
  const [traceTo, setTraceTo] = useState('');
  const [traceStages, setTraceStages] = useState(1);
  const [traceMode, setTraceMode] = useState<'shortest' | 'all'>('all');
  const [traceBusy, setTraceBusy] = useState(false);
  const [traceError, setTraceError] = useState<string | null>(null);

  // Subscribe to trace changes; a pending endpoint (source editor
  // context menu) fills the field and activates this tab.
  useEffect(() => {
    const unsubscribe = traceManager.subscribe(() => {
      setTraceGroups(traceManager.getTraceGroups());
      const pending = traceManager.getPendingEndpoint();
      if (pending) {
        if (pending.which === 'from') setTraceFrom(pending.name);
        else setTraceTo(pending.name);
        setActiveTab('trace');
        traceManager.clearPendingEndpoint(pending.nonce);
      }
    });
    setTraceGroups(traceManager.getTraceGroups());
    return unsubscribe;
  }, []);

  const handleRunTrace = async () => {
    setTraceError(null);
    const from = traceFrom.trim();
    const to = traceTo.trim();
    if (!from || !to) { setTraceError(t('dialog.tracePath.empty')); return; }
    setTraceBusy(true);
    try {
      const fromId = await kdbManager.resolveSignalByFullName(from);
      if (fromId === null) { setTraceError(`${t('dialog.tracePath.resolveError')}: ${from}`); return; }
      const toId = await kdbManager.resolveSignalByFullName(to);
      if (toId === null) { setTraceError(`${t('dialog.tracePath.resolveError')}: ${to}`); return; }
      const r = await kdbManager.traceSignalPath(fromId, toId, traceStages, traceMode);
      if (!r) { setTraceError(t('dialog.tracePath.unavailable')); return; }
      traceManager.addTraceGroup({
        fromGid: fromId, toGid: toId, fromName: from, toName: to,
        maxStages: traceStages, mode: traceMode,
        found: r.found, pathCount: r.pathCount, truncated: r.truncated,
        exploredNodes: r.exploredNodes, stagesCrossed: r.stagesCrossed,
        trie: r.trie, boundary: r.boundary, loops: r.loopNames,
        sawKindData: r.sawKindData,
      });
    } finally {
      setTraceBusy(false);
    }
  };

  // Auto scroll to bottom when new messages arrive (only in messages tab)
  useEffect(() => {
    if (activeTab === 'messages' && scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [messages, activeTab]);

  // Close color picker and group selector when clicking outside
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      const target = e.target as HTMLElement;
      // Check if click is inside color picker or group selector
      const isInsideColorPicker = target.closest('[data-color-picker]');
      const isInsideGroupSelector = target.closest('[data-group-selector]');
      const isColorIndicator = target.closest('[data-color-indicator]');
      const isGroupCount = target.closest('[data-group-count]');
      
      if (!isInsideColorPicker && !isColorIndicator) {
        setShowColorPicker(null);
      }
      if (!isInsideGroupSelector && !isGroupCount) {
        setShowGroupSelector(null);
      }
    };
    
    document.addEventListener('mousedown', handleClickOutside);
    return () => document.removeEventListener('mousedown', handleClickOutside);
  }, []);

  // Resize handlers
  const handleResizeStart = (e: React.MouseEvent, tab: TabType, col: string) => {
    e.preventDefault();
    setResizing({ tab, col });
    resizeStartX.current = e.clientX;
    let widths;
    if (tab === 'drivers' || tab === 'loads') {
      widths = driverColWidths;
    } else if (tab === 'wavemarks') {
      widths = wavemarkColWidths;
    } else {
      widths = bookmarkColWidths;
    }
    resizeStartWidth.current = widths[col as keyof typeof widths] || 100;
  };

  const handleResizeMove = (e: MouseEvent) => {
    if (!resizing) return;
    const delta = e.clientX - resizeStartX.current;
    const newWidth = Math.max(50, resizeStartWidth.current + delta);
    
    if (resizing.tab === 'drivers' || resizing.tab === 'loads') {
      setDriverColWidths(prev => ({ ...prev, [resizing.col]: newWidth }));
    } else if (resizing.tab === 'wavemarks') {
      setWavemarkColWidths(prev => ({ ...prev, [resizing.col]: newWidth }));
    } else {
      setBookmarkColWidths(prev => ({ ...prev, [resizing.col]: newWidth }));
    }
  };

  const handleResizeEnd = () => {
    setResizing(null);
  };

  useEffect(() => {
    if (resizing) {
      document.addEventListener('mousemove', handleResizeMove);
      document.addEventListener('mouseup', handleResizeEnd);
      return () => {
        document.removeEventListener('mousemove', handleResizeMove);
        document.removeEventListener('mouseup', handleResizeEnd);
      };
    }
  }, [resizing]);

  // Bookmark handlers
  const handleDeleteBookmark = (e: React.MouseEvent, id: string) => {
    e.stopPropagation();
    bookmarkManager.deleteBookmark(id);
  };

  const handleStartEditName = (e: React.MouseEvent, bookmark: Bookmark) => {
    e.stopPropagation();
    setEditingName(bookmark.id);
    setEditValue(bookmark.name);
  };

  const handleSaveName = () => {
    if (editingName) {
      bookmarkManager.updateBookmarkName(editingName, editValue);
      setEditingName(null);
    }
  };

  const handleCancelEdit = () => {
    setEditingName(null);
  };

  const handleBookmarkDoubleClick = (bookmark: Bookmark) => {
    if (onBookmarkClick) {
      onBookmarkClick(bookmark);
    }
  };

  // Driver handlers
  const handleDeleteDriverGroup = (e: React.MouseEvent, id: string) => {
    e.stopPropagation();
    driverManager.deleteDriverGroup(id);
  };

  const handleToggleGroup = (id: string) => {
    driverManager.toggleGroupExpanded(id);
  };

  const handleDriverDoubleClick = (driver: DriverEntry, group?: DriverGroup) => {
    if (onDriverClick) {
      onDriverClick({
        signalGlobalId: driver.driverSignalGlobalId,
        line: driver.line,
        // A constant driver (global id 0) has no file of its own; its
        // assignment is in the target signal's file (the group's click
        // location).
        fileId: driver.fileId ?? (driver.driverSignalGlobalId === 0 ? group?.clickLocation.fileId : undefined),
      });
    }
  };

  // Load driver signal info (full name, file id)
  useEffect(() => {
    const loadDriverInfo = async () => {
      for (const group of driverGroups) {
        for (let i = 0; i < group.drivers.length; i++) {
          const driver = group.drivers[i];
          if (!driver.driverFullName) {
            if (driver.driverSignalGlobalId === 0) {
              // Constant driver (e.g. `sig <= '0`): there is no driver
              // signal. Global id 0 is an unrelated real signal and must
              // never be resolved for name/file — the assignment lives in
              // the target signal's file (the group's click location).
              driverManager.updateDriverFullName(group.id, i, '(constant assignment)');
              if (group.clickLocation.fileId) {
                driverManager.updateDriverFileId(group.id, i, group.clickLocation.fileId);
              }
              continue;
            }
            const signal = await kdbManager.buildSignal(driver.driverSignalGlobalId);
            if (signal) {
              driverManager.updateDriverFullName(group.id, i, signal.fullName);
              // Use the driver signal's OWN declaration file. The interpreter
              // guarantees DriverLocation.line lives in this file (driver's
              // defModule), so file + line are always consistent without any
              // hierarchy guessing.
              if (signal.declaration?.fileId) {
                driverManager.updateDriverFileId(group.id, i, signal.declaration.fileId);
              }
            }
          }
        }
      }
    };
    loadDriverInfo();
  }, [driverGroups]);

  // ---- Load tracing (dual of the driver handlers above) ----

  const handleDeleteLoadGroup = (e: React.MouseEvent, id: string) => {
    e.stopPropagation();
    loadManager.deleteLoadGroup(id);
  };

  const handleToggleLoadGroup = (id: string) => {
    loadManager.toggleGroupExpanded(id);
  };

  const handleLoadDoubleClick = (load: LoadEntry) => {
    if (onDriverClick) {
      onDriverClick({
        signalGlobalId: load.loadSignalGlobalId,
        line: load.line,
        // The load record's line lives in the load signal's own
        // declaration file (resolved into load.fileId below), the dual
        // of the driver convention.
        fileId: load.fileId,
      });
    }
  };

  // Cross-tracing: from any row, trace that signal's drivers or loads
  // without going back to the signal panel. Adds the group and switches
  // to the corresponding tab; no source jump (the user picks a row).
  const traceDriversForSignal = async (gid: number) => {
    if (gid === 0) return;
    const driverLocations = await kdbManager.getDriverBySignalId(gid);
    const sig = await kdbManager.buildSignal(gid);
    if (!sig) return;
    let clickFileName = '';
    if (sig.declaration?.fileId) {
      const fi = await kdbManager.getFileInfo(sig.declaration.fileId);
      if (fi) clickFileName = fi.fullName;
    }
    driverManager.addDriverGroup({
      targetSignal: { globalId: gid, fullName: sig.fullName, parentModuleId: sig.parentModuleId },
      clickLocation: {
        fileId: sig.declaration?.fileId || 0,
        lineNumber: sig.declaration?.line || 0,
        fileName: clickFileName || 'Unknown',
      },
      drivers: driverLocations.map(d => ({ driverSignalGlobalId: d.driverSignalGlobalId, line: d.line, kind: d.kind, edgeTriggered: d.edgeTriggered })),
    });
    setActiveTab('drivers');
  };

  const traceLoadsForSignal = async (gid: number) => {
    if (gid === 0) return;
    const loadLocations = await kdbManager.getLoadsBySignalId(gid);
    const sig = await kdbManager.buildSignal(gid);
    if (!sig) return;
    let clickFileName = '';
    if (sig.declaration?.fileId) {
      const fi = await kdbManager.getFileInfo(sig.declaration.fileId);
      if (fi) clickFileName = fi.fullName;
    }
    loadManager.addLoadGroup({
      sourceSignal: { globalId: gid, fullName: sig.fullName, parentModuleId: sig.parentModuleId },
      clickLocation: {
        fileId: sig.declaration?.fileId || 0,
        lineNumber: sig.declaration?.line || 0,
        fileName: clickFileName || 'Unknown',
      },
      loads: loadLocations.map(d => ({ loadSignalGlobalId: d.loadSignalGlobalId, line: d.line, kind: d.kind, edgeTriggered: d.edgeTriggered })),
    });
    setActiveTab('loads');
  };

  // Resolve load signal info (full name, file id, parent module) in
  // chunks. Fanout lists can hold thousands of entries, so resolution
  // is batched: 200 entries per chunk, one manager update per chunk.
  const loadResolvingRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    const resolveLoadInfo = async () => {
      for (const group of loadGroups) {
        if (loadResolvingRef.current.has(group.id)) continue;
        const pending: number[] = [];
        for (let i = 0; i < group.loads.length; i++) {
          if (!group.loads[i].loadFullName) pending.push(i);
        }
        if (pending.length === 0) continue;
        loadResolvingRef.current.add(group.id);
        try {
          for (let c = 0; c < pending.length; c += 200) {
            const chunk = pending.slice(c, c + 200);
            const updates = [] as Array<{ index: number; fullName?: string; fileId?: number; parentModuleId?: number; declarationLine?: number }>;
            for (const i of chunk) {
              const entry = group.loads[i];
              const signal = await kdbManager.buildSignal(entry.loadSignalGlobalId);
              if (signal) {
                updates.push({
                  index: i,
                  fullName: signal.fullName,
                  fileId: signal.declaration?.fileId,
                  parentModuleId: signal.parentModuleId,
                  declarationLine: signal.declaration?.line,
                });
              } else {
                updates.push({ index: i, fullName: `Signal ${entry.loadSignalGlobalId}` });
              }
            }
            loadManager.updateLoadEntries(group.id, updates);
            // Yield so a huge group does not starve rendering.
            await new Promise(r => setTimeout(r, 0));
          }
        } finally {
          loadResolvingRef.current.delete(group.id);
        }
      }
    };
    resolveLoadInfo();
  }, [loadGroups]);

  // Fix 9: the views the selector menu can bring front. Labels keep
  // their counts/badges from the old tab strip.
  const compileBadge = (() => {
    if (!simLogs) return null;
    const errs = simLogs.compile.filter(l => /error/i.test(l.text)).length;
    const warns = simLogs.compile.filter(l => /warning/i.test(l.text)).length;
    return errs + warns > 0 ? (
      <span style={{ color: errs > 0 ? '#c62828' : '#fb8c00' }}> ({errs > 0 ? `E${errs}` : ''}{errs > 0 && warns > 0 ? '/' : ''}{warns > 0 ? `W${warns}` : ''})</span>
    ) : null;
  })();
  const tabDefs: { id: TabType; label: ReactNode; title?: string; className?: string; unread?: number }[] = [
    { id: 'messages', label: `${t('panel.message.title')} (${messages.length})` },
    { id: 'bookmarks', label: `${t('messageTabs.bookmarks')} (${bookmarks.length})` },
    { id: 'wavemarks', label: `${t('messageTabs.wavemarks')} (${wavemarks.length})` },
    { id: 'search', label: `${t('messageTabs.search')} (${searchResults.length})` },
    { id: 'drivers', label: `${t('messageTabs.drivers')} (${driverGroups.length})`, title: 'Double-click a signal (signal panel, source, or waveform) to trace its drivers' },
    { id: 'loads', label: `${t('messageTabs.loads')} (${loadGroups.length})`, title: 'Alt+double-click a signal (signal panel, source, or waveform) to trace its loads' },
    { id: 'trace', label: `${t('messageTabs.trace')} (${traceGroups.length})`, title: 'Trace a signal path (stops at flop boundaries, detects combinational loops)' },
    { id: 'shell', label: t('messageTabs.shell') },
    ...(simLogs ? [
      { id: 'compile' as TabType, label: <>{t('project.compile')}{unreadSuffix(simUnread.compile)}{compileBadge}</>, className: 'sim-tab-compile', unread: simUnread.compile },
      { id: 'simulate' as TabType, label: `${t('project.simulate')}${unreadSuffix(simUnread.simulate)}`, className: 'sim-tab-simulate', unread: simUnread.simulate },
    ] : []),
  ];
  const tabBtnStyle = (active: boolean): CSSProperties => ({
    padding: '2px 10px', fontSize: '11px', cursor: 'pointer', whiteSpace: 'nowrap',
    display: 'flex', alignItems: 'center', userSelect: 'none',
    borderRight: '1px solid #a0b0c0',
    backgroundColor: active ? '#fff' : 'transparent',
    color: active ? '#1976d2' : '#333',
    fontWeight: active ? 600 : 400,
  });
  const defById = new Map(tabDefs.map(d => [d.id, d]));
  const orderedDefs = orderedIds.map(id => defById.get(id)).filter((d): d is (typeof tabDefs)[number] => !!d);
  const visibleDefs = orderedDefs.slice(0, visibleCount);
  const overflowDefs = orderedDefs.slice(visibleCount);
  const bringToFront = (id: TabType) => setTabOrder(prev => [id, ...prev.filter(x => x !== id)]);

  return (
    <div style={{ height: '100%', display: 'flex', flexDirection: 'column' }}>
      {/* Tab strip (batch 2 #5): real tabs fill the strip; tabs that
          do not fit move to the ☰ dropdown, and picking one there
          brings it to the first position. Tabs drag to reorder. */}
      <div
        ref={stripRef}
        className="message-tab-strip"
        style={{
          position: 'relative',
          display: 'flex',
          borderBottom: '1px solid #a0b0c0',
          background: 'linear-gradient(to bottom, #e0e8f0, #c0d0e0)',
          height: '24px',
          alignItems: 'stretch',
        }}
      >
        {visibleDefs.map(d => (
          <div
            key={d.id}
            className={`message-tab-btn ${d.className ?? ''}`}
            data-tab={d.id}
            data-unread={d.unread ?? 0}
            title={d.title}
            draggable
            onDragStart={(e) => {
              dragTabRef.current = d.id;
              e.dataTransfer.effectAllowed = 'move';
              try { e.dataTransfer.setData('text/plain', d.id); } catch { /* noop */ }
            }}
            onDragOver={(e) => {
              e.preventDefault();
              const from = dragTabRef.current;
              if (from && from !== d.id) {
                const rect = (e.currentTarget as HTMLDivElement).getBoundingClientRect();
                const after = (e.clientX - rect.left) > rect.width / 2;
                setTabOrder(prev => {
                  const arr = prev.filter(x => x !== from);
                  const idx = arr.indexOf(d.id);
                  arr.splice(after ? idx + 1 : idx, 0, from);
                  return arr;
                });
              }
            }}
            onDragEnd={() => { dragTabRef.current = null; }}
            onClick={() => setActiveTab(d.id)}
            style={tabBtnStyle(activeTab === d.id)}
          >
            {d.label}
          </div>
        ))}
        <div ref={tabMenuRef} style={{ position: 'relative', marginLeft: 'auto', display: 'flex', alignItems: 'center' }}>
          <button
            className="message-tab-menu-btn"
            onClick={() => setTabMenuOpen(o => !o)}
            style={{
              padding: '2px 8px', margin: '0 4px', border: '1px solid #a0b0c0',
              borderRadius: '2px', background: '#f0f0f0', cursor: 'pointer', fontSize: '11px',
            }}
            title="More views"
          >
            ☰
          </button>
          {tabMenuOpen && overflowDefs.length > 0 && (
            <div
              className="message-tab-menu"
              style={{
                position: 'absolute', top: '100%', right: 0, backgroundColor: '#fff',
                border: '1px solid #c0c0c0', boxShadow: '2px 2px 4px rgba(0,0,0,0.15)',
                zIndex: 1000, minWidth: '180px',
              }}
            >
              {overflowDefs.map(d => (
                <div
                  key={d.id}
                  className={`message-tab-menu-item ${d.className ?? ''}`}
                  data-tab={d.id}
                  data-unread={d.unread ?? 0}
                  title={d.title}
                  onClick={() => { bringToFront(d.id); setActiveTab(d.id); setTabMenuOpen(false); }}
                  style={{
                    padding: '6px 12px', fontSize: '11px', cursor: 'pointer', whiteSpace: 'nowrap',
                    backgroundColor: activeTab === d.id ? '#e3f2fd' : 'transparent',
                    fontWeight: activeTab === d.id ? 600 : 400,
                  }}
                >
                  {d.label}
                </div>
              ))}
            </div>
          )}
        </div>
        {/* Hidden measuring row: the same buttons, used to compute
            how many tabs fit the strip width. */}
        <div aria-hidden style={{ position: 'absolute', left: 0, top: 0, visibility: 'hidden', display: 'flex', pointerEvents: 'none' }}>
          {orderedDefs.map(d => (
            <div key={d.id} ref={(el) => { measureRefs.current[d.id] = el; }} style={tabBtnStyle(false)}>
              {d.label}
            </div>
          ))}
        </div>
      </div>

      {/* Content */}
      <div style={{ flex: 1, overflow: 'hidden', display: 'flex', flexDirection: 'column' }}>
        {activeTab === 'messages' ? (
          // Messages Tab
          <div ref={scrollRef} className="message-window" style={{ flex: 1, overflow: 'auto' }}>
            {messages.length === 0 ? (
              <div style={{ color: '#999', padding: '8px' }}>{t('panel.message.title')}</div>
            ) : (
              messages.map((msg, index) => (
                <div key={index} className="message-item">
                  {msg}
                </div>
              ))
            )}
          </div>
        ) : activeTab === 'bookmarks' ? (
          // Bookmarks Tab
          <div style={{ padding: '4px' }}>
            {/* Header row with resize handles */}
            <div style={{ 
              display: 'flex', 
              borderBottom: '2px solid #ddd',
              fontWeight: 'bold',
              fontSize: '11px',
              padding: '4px 0',
              marginBottom: '4px',
            }}>
              <div style={{ width: bookmarkColWidths.name, minWidth: 50, paddingRight: '4px' }}>{t('panel.signal.name')}</div>
              <div 
                style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                onMouseDown={(e) => handleResizeStart(e, 'bookmarks', 'name')}
              />
              <div style={{ width: bookmarkColWidths.file, minWidth: 50, paddingRight: '4px' }}>{t('panel.source.title')}</div>
              <div 
                style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                onMouseDown={(e) => handleResizeStart(e, 'bookmarks', 'file')}
              />
              <div style={{ width: bookmarkColWidths.line, minWidth: 40, paddingRight: '4px', textAlign: 'center' }}>{t('panel.source.line')}</div>
              <div 
                style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                onMouseDown={(e) => handleResizeStart(e, 'bookmarks', 'line')}
              />
              <div style={{ flex: 1, paddingRight: '4px' }}>{t('panel.signal.value')}</div>
              <div style={{ width: '30px' }}></div>
            </div>
            
            {bookmarks.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('panel.hierarchy.noResults')}
              </div>
            ) : (
              bookmarks.map((bookmark) => (
                <div
                  key={bookmark.id}
                  onDoubleClick={() => handleBookmarkDoubleClick(bookmark)}
                  onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = '#f5f5f5'; }}
                  onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'transparent'; }}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    padding: '4px 0',
                    borderBottom: '1px solid #f0f0f0',
                    fontSize: '11px',
                    cursor: 'pointer',
                  }}
                  title={`${t('panel.source.line')} ${bookmark.lineNumber}\n${bookmark.lineContent}`}
                >
                  {/* Name (editable) */}
                  <div
                    style={{ width: bookmarkColWidths.name, minWidth: 50, paddingRight: '4px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
                    onClick={(e) => handleStartEditName(e, bookmark)}
                  >
                    {editingName === bookmark.id ? (
                      <input
                        type="text"
                        value={editValue}
                        onChange={(e) => setEditValue(e.target.value)}
                        onBlur={handleSaveName}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') handleSaveName();
                          if (e.key === 'Escape') handleCancelEdit();
                        }}
                        onClick={(e) => e.stopPropagation()}
                        autoFocus
                        style={{
                          width: '100%',
                          padding: '2px 4px',
                          fontSize: '11px',
                          border: '1px solid #1976d2',
                          borderRadius: '2px',
                        }}
                      />
                    ) : (
                      <span
                        style={{
                          fontWeight: 'bold',
                          color: '#333',
                          cursor: 'text',
                          borderBottom: '1px dotted #ccc',
                        }}
                        title="Click to edit name"
                      >
                        {bookmark.name || t('panel.signal.noSignals')}
                      </span>
                    )}
                  </div>

                  {/* Spacer */}
                  <div style={{ width: '4px' }} />

                  {/* File - right aligned */}
                  <FileNameCell 
                    moduleIndex={bookmark.moduleIndex}
                    fileId={bookmark.fileId}
                    width={bookmarkColWidths.file}
                  />

                  {/* Spacer */}
                  <div style={{ width: '4px' }} />

                  {/* Line */}
                  <div
                    style={{ 
                      width: bookmarkColWidths.line, 
                      minWidth: 40, 
                      paddingRight: '4px', 
                      color: '#1976d2',
                      textAlign: 'center',
                    }}
                  >
                    {bookmark.lineNumber}
                  </div>

                  {/* Spacer */}
                  <div style={{ width: '4px' }} />

                  {/* Line Content */}
                  <div
                    style={{
                      flex: 1,
                      color: '#999',
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                      fontFamily: 'monospace',
                      fontSize: '10px',
                      paddingRight: '4px',
                    }}
                    title={bookmark.lineContent}
                  >
                    {bookmark.lineContent}
                  </div>

                  {/* Delete Button */}
                  <button
                    onClick={(e) => handleDeleteBookmark(e, bookmark.id)}
                    style={{
                      width: '30px',
                      padding: '2px 6px',
                      fontSize: '10px',
                      border: '1px solid #ddd',
                      borderRadius: '2px',
                      background: '#fff',
                      cursor: 'pointer',
                      color: '#d32f2f',
                    }}
                    title="Delete bookmark"
                  >
                    ✕
                  </button>
                </div>
              ))
            )}
          </div>
        ) : activeTab === 'wavemarks' ? (
          // Wavemarks Tab
          <div style={{ padding: '4px', overflow: 'auto', flex: 1 }}>
            {wavemarks.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('panel.waveform.noSignals')}
              </div>
            ) : (
              <div>
                {/* Header with resize handles */}
                <div style={{ 
                  display: 'flex', 
                  borderBottom: '2px solid #ddd',
                  fontWeight: 'bold',
                  fontSize: '11px',
                  padding: '4px 0',
                  marginBottom: '4px',
                }}>
                  <div style={{ width: wavemarkColWidths.color, minWidth: 20, paddingRight: '4px' }}>{t('panel.signal.value')}</div>
                  <div 
                    style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                    onMouseDown={(e) => handleResizeStart(e, 'wavemarks', 'color')}
                  />
                  <div style={{ width: wavemarkColWidths.name, minWidth: 50, paddingRight: '4px' }}>{t('panel.signal.name')}</div>
                  <div 
                    style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                    onMouseDown={(e) => handleResizeStart(e, 'wavemarks', 'name')}
                  />
                  <div style={{ width: wavemarkColWidths.time, minWidth: 50, paddingRight: '4px' }}>{t('panel.waveform.time')}</div>
                  <div 
                    style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                    onMouseDown={(e) => handleResizeStart(e, 'wavemarks', 'time')}
                  />
                  <div style={{ width: wavemarkColWidths.groups, minWidth: 50, paddingRight: '4px' }}>Groups</div>
                  <div 
                    style={{ width: '4px', cursor: 'col-resize', background: '#ddd' }}
                    onMouseDown={(e) => handleResizeStart(e, 'wavemarks', 'groups')}
                  />
                  <div style={{ width: wavemarkColWidths.action, minWidth: 30 }} />
                </div>
                
                {/* Wavemark List */}
                {wavemarks.map((wavemark) => (
                  <div
                    key={wavemark.id}
                    onDoubleClick={() => onWavemarkClick?.(wavemark)}
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      padding: '4px 0',
                      borderBottom: '1px solid #eee',
                      cursor: 'pointer',
                      fontSize: '11px',
                      position: 'relative',
                    }}
                  >
                    {/* Color Indicator */}
                    <div
                      data-color-indicator
                      onClick={(e) => {
                        e.stopPropagation();
                        setShowColorPicker(showColorPicker === wavemark.id ? null : wavemark.id);
                      }}
                      style={{
                        width: wavemarkColWidths.color,
                        minWidth: 20,
                        paddingRight: '4px',
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      <div
                        style={{
                          width: '16px',
                          height: '16px',
                          borderRadius: '3px',
                          background: wavemark.color,
                          cursor: 'pointer',
                          border: '1px solid #ccc',
                        }}
                        title="Click to change color"
                      />
                    </div>
                    
                    {/* Resize handle */}
                    <div style={{ width: '4px' }} />
                    
                    {/* Color Picker Dropdown */}
                    {showColorPicker === wavemark.id && (
                      <div
                        data-color-picker
                        style={{
                          position: 'absolute',
                          left: '0',
                          top: '24px',
                          background: '#fff',
                          border: '1px solid #ddd',
                          borderRadius: '4px',
                          padding: '4px',
                          zIndex: 100,
                          display: 'flex',
                          flexWrap: 'wrap',
                          gap: '4px',
                          width: '80px',
                          boxShadow: '0 2px 8px rgba(0,0,0,0.15)',
                        }}
                      >
                        {WAVEMARK_COLORS.map((color) => (
                          <div
                            key={color}
                            onClick={(e) => {
                              e.stopPropagation();
                              onWavemarkColorChange?.(wavemark.id, color);
                              setShowColorPicker(null);
                            }}
                            style={{
                              width: '16px',
                              height: '16px',
                              borderRadius: '2px',
                              background: color,
                              cursor: 'pointer',
                              border: wavemark.color === color ? '2px solid #333' : '1px solid #ccc',
                            }}
                            title={color}
                          />
                        ))}
                      </div>
                    )}
                    
                    {/* Name */}
                    <div style={{ width: wavemarkColWidths.name, minWidth: 50, paddingRight: '4px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {editingWavemark === wavemark.id ? (
                        <input
                          type="text"
                          value={editWavemarkValue}
                          onChange={(e) => setEditWavemarkValue(e.target.value)}
                          onBlur={() => {
                            onWavemarkRename?.(wavemark.id, editWavemarkValue);
                            setEditingWavemark(null);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter') {
                              onWavemarkRename?.(wavemark.id, editWavemarkValue);
                              setEditingWavemark(null);
                            }
                          }}
                          autoFocus
                          style={{
                            width: '100%',
                            fontSize: '11px',
                            padding: '2px 4px',
                            border: '1px solid #1976d2',
                            borderRadius: '2px',
                          }}
                        />
                      ) : (
                        <span
                          onClick={() => {
                            setEditingWavemark(wavemark.id);
                            setEditWavemarkValue(wavemark.name);
                          }}
                          style={{ cursor: 'text' }}
                          title="Click to edit"
                        >
                          {wavemark.name}
                        </span>
                      )}
                    </div>
                    
                    {/* Resize handle */}
                    <div style={{ width: '4px' }} />
                    
                    {/* Time */}
                    <div style={{ width: wavemarkColWidths.time, minWidth: 50, paddingRight: '4px', color: '#666', fontFamily: 'monospace', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {wavemark.time}
                    </div>
                    
                    {/* Resize handle */}
                    <div style={{ width: '4px' }} />
                    
                    {/* Expanded Groups - Clickable */}
                    <div 
                      data-group-count
                      style={{ 
                        width: wavemarkColWidths.groups, 
                        minWidth: 50, 
                        paddingRight: '4px', 
                        color: '#666', 
                        cursor: 'pointer', 
                        overflow: 'hidden', 
                        textOverflow: 'ellipsis', 
                        whiteSpace: 'nowrap',
                      }}
                      onClick={(e) => {
                        e.stopPropagation();
                        setShowGroupSelector(showGroupSelector === wavemark.id ? null : wavemark.id);
                        setSelectedGroups(wavemark.expandedGroups);
                      }}
                      title="Click to edit expanded groups"
                    >
                      {/* Count groups excluding root */}
                      {wavemark.expandedGroups.filter(id => id !== 'root').length} groups
                    </div>
                    
                    {/* Group Selector Dropdown - positioned at row level */}
                    {showGroupSelector === wavemark.id && (
                      <div
                        data-group-selector
                        style={{
                          position: 'absolute',
                          left: `${30 + 4 + wavemarkColWidths.name + 4 + wavemarkColWidths.time + 4}px`,
                          top: '24px',
                          background: '#fff',
                          border: '1px solid #ddd',
                          borderRadius: '4px',
                          padding: '8px',
                          zIndex: 100,
                          minWidth: '150px',
                          maxHeight: '200px',
                          overflow: 'auto',
                          boxShadow: '0 2px 8px rgba(0,0,0,0.15)',
                        }}
                        onClick={(e) => e.stopPropagation()}
                      >
                        <div style={{ fontWeight: 'bold', marginBottom: '4px', fontSize: '10px' }}>
                          Select Expanded Groups:
                        </div>
                        {/* Filter out root group */}
                        {availableGroups.filter(g => g.id !== 'root').length === 0 ? (
                          <div style={{ color: '#999', fontSize: '10px' }}>No groups available</div>
                        ) : (
                          availableGroups.filter(g => g.id !== 'root').map((group) => (
                            <label
                              key={group.id}
                              style={{
                                display: 'flex',
                                alignItems: 'center',
                                padding: '2px 0',
                                cursor: 'pointer',
                                fontSize: '10px',
                              }}
                            >
                              <input
                                type="checkbox"
                                checked={selectedGroups.includes(group.id)}
                                onChange={(e) => {
                                  const newSelected = e.target.checked
                                    ? [...selectedGroups, group.id]
                                    : selectedGroups.filter(id => id !== group.id);
                                  setSelectedGroups(newSelected);
                                  onWavemarkGroupsChange?.(wavemark.id, newSelected);
                                }}
                                style={{ marginRight: '4px' }}
                              />
                              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                {group.name}
                              </span>
                            </label>
                          ))
                        )}
                      </div>
                    )}
                    
                    {/* Delete Button - positioned at the right edge */}
                    <div style={{ 
                      width: wavemarkColWidths.action, 
                      minWidth: 30, 
                      display: 'flex', 
                      alignItems: 'center', 
                      justifyContent: 'center',
                      marginLeft: 'auto', // Push to right
                    }}>
                      <button
                        onClick={(e) => {
                          e.stopPropagation();
                          onWavemarkDelete?.(wavemark.id);
                        }}
                        style={{
                          width: '24px',
                          padding: '2px 4px',
                          fontSize: '10px',
                          border: '1px solid #ddd',
                          borderRadius: '2px',
                          background: '#fff',
                          cursor: 'pointer',
                          color: '#d32f2f',
                        }}
                        title="Delete wavemark"
                      >
                        ✕
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        ) : activeTab === 'search' ? (
          // Search Results Tab
          <div style={{ padding: '4px', overflow: 'auto', flex: 1 }}>
            {searchResults.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('panel.hierarchy.noResults')}
              </div>
            ) : (
              <div>
                {searchResults.map((searchGroup) => (
                  <div key={searchGroup.id} style={{ marginBottom: '8px', border: '1px solid #ddd', borderRadius: '4px' }}>
                    {/* Search Group Header */}
                    <div style={{
                      display: 'flex',
                      alignItems: 'center',
                      padding: '4px 8px',
                      background: '#f5f5f5',
                      borderBottom: '1px solid #ddd',
                      fontSize: '11px',
                      fontWeight: 'bold',
                    }}>
                      <span style={{ flex: 1 }}>
                        {searchGroup.pattern} ({searchGroup.resultCount} results)
                        {searchGroup.isSignalSearch ? ' - Signals' : ' - Instances'}
                      </span>
                      <button
                        onClick={() => onSearchResultDelete?.(searchGroup.id)}
                        style={{
                          padding: '2px 6px',
                          fontSize: '10px',
                          border: '1px solid #ddd',
                          borderRadius: '2px',
                          background: '#fff',
                          cursor: 'pointer',
                          color: '#d32f2f',
                        }}
                        title="Delete search results"
                      >
                        ✕
                      </button>
                    </div>
                    
                    {/* Search Results List */}
                    <div style={{ maxHeight: '200px', overflow: 'auto' }}>
                      {searchGroup.results.map((result, index) => (
                        <div
                          key={`${searchGroup.id}-${index}`}
                          onDoubleClick={() => onSearchResultClick?.(result)}
                          style={{
                            padding: '4px 8px',
                            borderBottom: '1px solid #eee',
                            cursor: 'pointer',
                            fontSize: '11px',
                            display: 'flex',
                            alignItems: 'center',
                          }}
                          onMouseEnter={(e) => (e.currentTarget.style.background = '#f0f0f0')}
                          onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
                        >
                          <span style={{
                            display: 'inline-block',
                            width: '12px',
                            height: '12px',
                            borderRadius: '2px',
                            marginRight: '8px',
                            background: result.type === 'signal' ? '#4caf50' : '#2196f3',
                          }} />
                          <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                            {result.fullName}
                          </span>
                          <span style={{ color: '#999', fontSize: '10px', marginLeft: '8px' }}>
                            {result.type === 'signal' ? t('panel.signal.title') : 'Module'}
                          </span>
                        </div>
                      ))}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        ) : activeTab === 'drivers' ? (
          // Drivers Tab
          <div style={{ overflow: 'auto' }}>
            {driverGroups.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('panel.hierarchy.noResults')}
              </div>
            ) : (
              <>
                {/* Common Header */}
                <div
                  style={{
                    display: 'flex',
                    borderBottom: '1px solid #ddd',
                    fontWeight: 'bold',
                    fontSize: '11px',
                    padding: '4px 8px',
                    color: '#666',
                    background: '#f5f5f5',
                    position: 'sticky',
                    top: 0,
                    zIndex: 1,
                  }}
                >
                  <div style={{ width: '20px' }}></div>
                  <div style={{ width: driverColWidths.signal, minWidth: 50, paddingRight: '4px' }}>{t('panel.signal.name')}</div>
                  <div
                    style={{ width: '4px', cursor: 'col-resize', background: '#eee' }}
                    onMouseDown={(e) => handleResizeStart(e, 'drivers', 'signal')}
                  />
                  <div style={{ width: driverColWidths.file, minWidth: 50, paddingRight: '4px' }}>{t('panel.source.title')}</div>
                  <div
                    style={{ width: '4px', cursor: 'col-resize', background: '#eee' }}
                    onMouseDown={(e) => handleResizeStart(e, 'drivers', 'file')}
                  />
                  <div style={{ width: driverColWidths.line, minWidth: 40, paddingRight: '4px', textAlign: 'center' }}>{t('panel.source.line')}</div>
                  <div style={{ width: '4px' }} />
                  <div style={{ width: '60px', textAlign: 'center' }}>{t('panel.source.title')}</div>
                  <div style={{ width: '24px' }} />
                </div>

                {/* Driver Groups */}
                <div style={{ padding: '4px' }}>
                  {driverGroups.map((group) => (
                    <DriverGroupComponent
                      key={group.id}
                      group={group}
                      colWidths={driverColWidths}
                      onToggle={() => handleToggleGroup(group.id)}
                      onDelete={(e) => handleDeleteDriverGroup(e, group.id)}
                      onParentDoubleClick={() => {
                        // Navigate to parent signal source
                        if (onDriverClick) {
                          onDriverClick({
                            signalGlobalId: group.targetSignal.globalId,
                            line: group.clickLocation.lineNumber,
                            fileId: group.clickLocation.fileId,
                          });
                        }
                      }}
                      onDriverDoubleClick={(d) => handleDriverDoubleClick(d, group)}
                      onTraceLoads={(d) => traceLoadsForSignal(d.driverSignalGlobalId)}
                    />
                  ))}
                </div>
              </>
            )}
          </div>
        ) : activeTab === 'loads' ? (
          // Loads Tab
          <div style={{ overflow: 'auto' }}>
            {loadGroups.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('panel.hierarchy.noResults')}
              </div>
            ) : (
              <>
                {/* Common Header (same columns as the Drivers tab) */}
                <div
                  style={{
                    display: 'flex',
                    borderBottom: '1px solid #ddd',
                    fontWeight: 'bold',
                    fontSize: '11px',
                    padding: '4px 8px',
                    color: '#666',
                    background: '#f5f5f5',
                    position: 'sticky',
                    top: 0,
                    zIndex: 1,
                  }}
                >
                  <div style={{ width: '20px' }}></div>
                  <div style={{ width: driverColWidths.signal, minWidth: 50, paddingRight: '4px' }}>{t('panel.signal.name')}</div>
                  <div
                    style={{ width: '4px', cursor: 'col-resize', background: '#eee' }}
                    onMouseDown={(e) => handleResizeStart(e, 'loads', 'signal')}
                  />
                  <div style={{ width: driverColWidths.file, minWidth: 50, paddingRight: '4px' }}>{t('panel.source.title')}</div>
                  <div
                    style={{ width: '4px', cursor: 'col-resize', background: '#eee' }}
                    onMouseDown={(e) => handleResizeStart(e, 'loads', 'file')}
                  />
                  <div style={{ width: driverColWidths.line, minWidth: 40, paddingRight: '4px', textAlign: 'center' }}>{t('panel.source.line')}</div>
                  <div style={{ width: '4px' }} />
                  <div style={{ width: '60px', textAlign: 'center' }}>{t('panel.source.title')}</div>
                  <div style={{ width: '24px' }} />
                </div>

                {/* Load Groups */}
                <div style={{ padding: '4px' }}>
                  {loadGroups.map((group) => (
                    <LoadGroupComponent
                      key={group.id}
                      group={group}
                      colWidths={driverColWidths}
                      onToggle={() => handleToggleLoadGroup(group.id)}
                      onDelete={(e) => handleDeleteLoadGroup(e, group.id)}
                      onParentDoubleClick={() => {
                        if (onDriverClick) {
                          onDriverClick({
                            signalGlobalId: group.sourceSignal.globalId,
                            line: group.clickLocation.lineNumber,
                            fileId: group.clickLocation.fileId,
                          });
                        }
                      }}
                      onLoadDoubleClick={(d) => handleLoadDoubleClick(d)}
                      onTraceDrivers={(d) => traceDriversForSignal(d.loadSignalGlobalId)}
                      onTraceLoads={(d) => traceLoadsForSignal(d.loadSignalGlobalId)}
                    />
                  ))}
                </div>
              </>
            )}
          </div>
        ) : activeTab === 'compile' ? (
          <SimLogPane lines={simLogs?.compile ?? []} kind="compile" selectedLine={simSelected.compile} onLineClick={onSimLineClick} />
        ) : activeTab === 'simulate' ? (
          <SimLogPane lines={simLogs?.simulate ?? []} kind="simulate" selectedLine={simSelected.simulate} onLineClick={onSimLineClick} />
        ) : activeTab === 'shell' ? (
          <ShellPane />
        ) : (
          // Trace Tab
          <div style={{ overflow: 'auto', display: 'flex', flexDirection: 'column' }}>
            <div style={{ padding: '6px', borderBottom: '1px solid #ddd', display: 'flex', flexDirection: 'column', gap: '4px' }}>
              <div style={{ display: 'flex', gap: '6px', alignItems: 'center' }}>
                <span style={{ fontSize: '11px', minWidth: '30px' }}>{t('dialog.tracePath.fromShort')}</span>
                <input type="text" value={traceFrom} onChange={e => setTraceFrom(e.target.value)}
                  placeholder="work@top.module.signal_a" style={{ flex: 1, fontSize: '11px', padding: '2px 4px' }} />
                <span style={{ fontSize: '11px', minWidth: '22px' }}>{t('dialog.tracePath.toShort')}</span>
                <input type="text" value={traceTo} onChange={e => setTraceTo(e.target.value)}
                  placeholder="work@top.module.signal_b" style={{ flex: 1, fontSize: '11px', padding: '2px 4px' }} />
              </div>
              <div style={{ display: 'flex', gap: '6px', alignItems: 'center' }}>
                <span style={{ fontSize: '11px' }}>{t('dialog.tracePath.stagesLabel')}</span>
                <select value={traceStages} onChange={e => setTraceStages(Number(e.target.value))}>
                  <option value={1}>1</option>
                  <option value={2}>2</option>
                  <option value={3}>3</option>
                  <option value={4}>4</option>
                </select>
                <select value={traceMode} onChange={e => setTraceMode(e.target.value as 'shortest' | 'all')}>
                  <option value="shortest">{t('dialog.tracePath.modeShortest')}</option>
                  <option value="all">{t('dialog.tracePath.modeAll')}</option>
                </select>
                <button onClick={() => { void handleRunTrace(); }} disabled={traceBusy} style={{ fontSize: '11px', padding: '2px 10px', cursor: 'pointer' }}>
                  {t('dialog.tracePath.traceButton')}
                </button>
                {traceError && <span style={{ color: '#c00', fontSize: '11px' }}>{traceError}</span>}
              </div>
            </div>
            {traceGroups.length === 0 ? (
              <div style={{ color: '#999', padding: '8px', fontSize: '12px' }}>
                {t('dialog.tracePath.hint')}
              </div>
            ) : (
              traceGroups.map(group => (
                <TraceGroupComponent
                  key={group.id}
                  group={group}
                  onToggle={() => traceManager.toggleGroupExpanded(group.id)}
                  onDelete={() => traceManager.deleteTraceGroup(group.id)}
                  onJump={(gid, line) => { if (onDriverClick) onDriverClick({ signalGlobalId: gid, line }); }}
                />
              ))
            )}
          </div>
        )}
      </div>
    </div>
  );
}

const TRACE_KIND_LABEL: Record<number, string> = {
  0: '', 1: 'blocking', 2: 'non-blocking', 3: 'assign', 4: 'port',
};

function TraceTrieNodeView({ node, depth, onJump }: { node: TraceTrieNode; depth: number; onJump: (gid: number, line: number) => void }) {
  const [expanded, setExpanded] = useState(true);
  const hasChildren = node.children.length > 0 || node.flopLeaves.length > 0;
  const grey = node.through === 0;
  return (
    <div>
      <div
        style={{ display: 'flex', gap: '6px', alignItems: 'baseline', padding: '1px 4px', paddingLeft: `${4 + depth * 14}px`, fontFamily: 'monospace', fontSize: '11px', color: grey ? '#999' : '#222' }}
        onDoubleClick={() => { if (node.line > 0) onJump(node.gid, node.line); }}
        title={node.line > 0 ? 'Double-click to jump to the assignment' : undefined}
      >
        <span style={{ width: '10px', cursor: 'pointer', flexShrink: 0 }} onClick={() => { if (hasChildren) setExpanded(!expanded); }}>
          {hasChildren ? (expanded ? '▼' : '▶') : ''}
        </span>
        <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{node.name}</span>
        {node.through > 1 && <span style={{ color: '#666' }}>×{node.through}</span>}
        {node.endsHere > 0 && <span style={{ color: '#2e7d32' }}>✓</span>}
        {node.sequential && <span style={{ color: '#b06000' }}>flop</span>}
        {node.kind > 0 && <span style={{ color: '#666' }}>{TRACE_KIND_LABEL[node.kind]}</span>}
        {node.line > 0 && <span style={{ color: '#999' }}>:{node.line}</span>}
      </div>
      {expanded && node.children.map((c, i) => (
        <TraceTrieNodeView key={i} node={c} depth={depth + 1} onJump={onJump} />
      ))}
      {expanded && node.flopLeaves.map((f, i) => (
        <div
          key={`flop${i}`}
          style={{ display: 'flex', gap: '6px', alignItems: 'baseline', padding: '1px 4px', paddingLeft: `${4 + (depth + 1) * 14}px`, fontFamily: 'monospace', fontSize: '11px', color: '#b06000', fontStyle: 'italic' }}
          onDoubleClick={() => { if (f.line > 0) onJump(f.gid, f.line); }}
        >
          <span style={{ width: '10px', flexShrink: 0 }}></span>
          <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{f.name}</span>
          <span>flop · blocked</span>
          {f.line > 0 && <span style={{ color: '#999' }}>:{f.line}</span>}
        </div>
      ))}
    </div>
  );
}

function TraceGroupComponent({ group, onToggle, onDelete, onJump }: {
  group: TraceGroup;
  onToggle: () => void;
  onDelete: () => void;
  onJump: (gid: number, line: number) => void;
}) {
  const { t } = useT();
  const summary = group.found
    ? (group.mode === 'all'
        ? `${group.pathCount} ${t('dialog.tracePath.pathsFound')}`
        : t('dialog.tracePath.found'))
      + (group.truncated ? ` · ${t('dialog.tracePath.truncatedNote')}` : '')
      + (group.stagesCrossed > 0 ? ` · ${group.stagesCrossed} ${t('dialog.tracePath.flopCrossing')}` : '')
    : `${t('dialog.tracePath.notFound')} · ${group.exploredNodes} ${t('dialog.tracePath.exploredSuffix')}`;
  return (
    <div style={{ borderBottom: '1px solid #eee' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: '6px', padding: '3px 4px', background: '#fafafa', fontSize: '11px', color: '#444', userSelect: 'none' }}>
        <span style={{ width: '14px', cursor: 'pointer' }} onClick={onToggle}>{group.isExpanded ? '▼' : '▶'}</span>
        <span style={{ fontFamily: 'monospace', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', flex: 1 }}>
          {group.fromName} → {group.toName}
        </span>
        <span>{group.mode === 'all' ? t('dialog.tracePath.modeAll') : t('dialog.tracePath.modeShortest')}</span>
        <span>· {group.maxStages} st</span>
        <span style={{ color: group.found ? '#2e7d32' : '#c00' }}>{summary}</span>
        <span style={{ cursor: 'pointer', color: '#999', padding: '0 2px' }} onClick={onDelete} title="Delete this trace">×</span>
      </div>
      {group.isExpanded && (
        <div style={{ padding: '2px 0 4px 0' }}>
          {group.trie && (
            <TraceTrieNodeView node={group.trie} depth={0} onJump={onJump} />
          )}
          {!group.found && group.boundary.length > 0 && (
            <div style={{ padding: '2px 6px' }}>
              <div style={{ fontSize: '11px', fontWeight: 600 }}>{t('dialog.tracePath.boundaryTitle')}</div>
              {group.boundary.map((b, i) => (
                <div key={i}
                  style={{ display: 'flex', gap: '6px', fontFamily: 'monospace', fontSize: '11px', padding: '1px 0' }}
                  onDoubleClick={() => { if (b.line > 0) onJump(b.gid, b.line); }}>
                  <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{b.name}</span>
                  <span style={{ color: '#b06000' }}>flop</span>
                  {b.line > 0 && <span style={{ color: '#999' }}>:{b.line}</span>}
                </div>
              ))}
            </div>
          )}
          {group.loops.length > 0 && (
            <div style={{ padding: '2px 6px', color: '#c00' }}>
              <div style={{ fontSize: '11px', fontWeight: 600 }}>{t('dialog.tracePath.loopsTitle')}</div>
              {group.loops.map((cyc, i) => (
                <div key={i} style={{ fontFamily: 'monospace', fontSize: '10px', wordBreak: 'break-all' }}>
                  {cyc.join(' → ')} → {cyc[0]}
                </div>
              ))}
            </div>
          )}
          {!group.sawKindData && (
            <div style={{ fontSize: '10px', color: '#888', padding: '2px 6px' }}>{t('dialog.tracePath.noKindData')}</div>
          )}
        </div>
      )}
    </div>
  );
}

// Driver Group Component
interface DriverGroupComponentProps {
  group: DriverGroup;
  colWidths: typeof DEFAULT_DRIVER_COL_WIDTHS;
  onToggle: () => void;
  onDelete: (e: React.MouseEvent) => void;
  onParentDoubleClick: () => void;
  onDriverDoubleClick: (driver: DriverEntry) => void;
  onTraceLoads: (driver: DriverEntry) => void;
}

function DriverGroupComponent({
  group,
  colWidths,
  onToggle,
  onDelete,
  onParentDoubleClick,
  onDriverDoubleClick,
  onTraceLoads,
}: DriverGroupComponentProps) {
  return (
    <div style={{ marginBottom: '2px' }}>
      {/* Compact Group Header */}
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          padding: '2px 4px',
          background: '#fafafa',
          borderBottom: '1px solid #eee',
          userSelect: 'none',
          fontSize: '10px',
          color: '#666',
        }}
      >
        {/* Expand/Collapse Icon - Click to toggle */}
        <div 
          style={{ width: '16px', fontSize: '10px', cursor: 'pointer' }}
          onClick={onToggle}
        >
          {group.isExpanded ? '▼' : '▶'}
        </div>

        {/* Target Signal Info - Double click to navigate */}
        <div 
          style={{ 
            flex: 1, 
            overflow: 'hidden', 
            textOverflow: 'ellipsis', 
            whiteSpace: 'nowrap',
            cursor: 'pointer',
          }}
          onDoubleClick={onParentDoubleClick}
          title="Double-click to navigate to signal"
        >
          <span style={{ fontWeight: 'bold', color: '#0d47a1' }}>{group.targetSignal.fullName}</span>
          <span style={{ marginLeft: '8px', color: '#999' }}>
            ({group.drivers.length} drivers)
          </span>
        </div>

        {/* Source Location */}
        <div style={{ color: '#1976d2', marginRight: '8px' }}>
          {group.clickLocation.fileName.split('/').pop()}:{group.clickLocation.lineNumber}
        </div>

        {/* Delete Button */}
        <button
          onClick={(e) => {
            e.stopPropagation();
            onDelete(e);
          }}
          style={{
            width: '16px',
            height: '16px',
            padding: '0',
            fontSize: '10px',
            border: 'none',
            background: 'transparent',
            cursor: 'pointer',
            color: '#d32f2f',
          }}
          title="Delete"
        >
          ✕
        </button>
      </div>

      {/* Driver Rows */}
      {group.isExpanded && (
        <div>
          {group.drivers.map((driver, index) => (
            <div
              key={index}
              onDoubleClick={(e) => {
                e.preventDefault();
                e.stopPropagation();
                // Check if double-clicked on driver signal name column
                const target = e.target as HTMLElement;
                const isDriverSignalColumn = target.closest('.driver-signal-name') !== null;
                
                if (isDriverSignalColumn && driver.driverDeclarationLine) {
                  // Jump to driver signal declaration line
                  onDriverDoubleClick({
                    ...driver,
                    line: driver.driverDeclarationLine,
                  });
                } else {
                  // Jump to driver assignment line (original behavior)
                  onDriverDoubleClick(driver);
                }
              }}
              onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = '#f5f5f5'; }}
              onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'transparent'; }}
              style={{
                display: 'flex',
                alignItems: 'center',
                padding: '2px 4px',
                borderBottom: '1px solid #f5f5f5',
                fontSize: '11px',
                cursor: 'pointer',
                userSelect: 'none',
              }}
            >
              <div style={{ width: '20px' }}></div>
              
              {/* Driver Signal Full Name */}
              <div
                className="driver-signal-name"
                style={{
                  width: colWidths.signal,
                  minWidth: 50,
                  paddingRight: '4px',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                  color: '#333',
                }}
                title={driver.driverFullName || `Signal ${driver.driverSignalGlobalId}${driver.driverDeclarationLine ? ` (declared at line ${driver.driverDeclarationLine})` : ''}`}
              >
                {driver.driverFullName || `Signal ${driver.driverSignalGlobalId}`}
              </div>

              {/* Spacer */}
              <div style={{ width: '4px' }} />

              {/* Driver File */}
              <DriverFileNameCell fileId={driver.fileId} width={colWidths.file} />

              {/* Spacer */}
              <div style={{ width: '4px' }} />

              {/* Driver Line */}
              <div
                style={{
                  width: colWidths.line,
                  minWidth: 40,
                  paddingRight: '4px',
                  color: '#1976d2',
                  textAlign: 'center',
                }}
              >
                {driver.line}
              </div>

              {/* Spacer */}
              <div style={{ width: '4px' }} />

              {/* Source Info */}
              <div style={{ width: '60px', textAlign: 'center', fontSize: '10px', color: '#999' }}>
                {'>'}
              </div>

              {/* Trace this driver signal's loads */}
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  onTraceLoads(driver);
                }}
                style={{
                  width: '24px',
                  height: '16px',
                  padding: '0',
                  fontSize: '10px',
                  border: 'none',
                  background: 'transparent',
                  cursor: 'pointer',
                  color: '#1976d2',
                }}
                title="Trace loads of this signal"
              >
                L⇢
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

// Load Group Component — the dual of DriverGroupComponent, plus the
// scale handling fanout lists need: rows are sectioned by the load
// signal's parent module, with chunked rendering
// (driver lists are dozens of rows; load lists reach five figures).
interface LoadGroupComponentProps {
  group: LoadGroup;
  colWidths: typeof DEFAULT_DRIVER_COL_WIDTHS;
  onToggle: () => void;
  onDelete: (e: React.MouseEvent) => void;
  onParentDoubleClick: () => void;
  onLoadDoubleClick: (load: LoadEntry) => void;
  onTraceDrivers: (load: LoadEntry) => void;
  onTraceLoads: (load: LoadEntry) => void;
}

const LOAD_RENDER_CHUNK = 300;

function LoadGroupComponent({
  group,
  colWidths,
  onToggle,
  onDelete,
  onParentDoubleClick,
  onLoadDoubleClick,
  onTraceDrivers,
  onTraceLoads,
}: LoadGroupComponentProps) {
  const [visibleCount, setVisibleCount] = useState(LOAD_RENDER_CHUNK);
  const [collapsedModules, setCollapsedModules] = useState<Set<number>>(new Set());

  const indexed = group.loads.map((entry, index) => ({ entry, index }));

  // Section by parent module, preserving first-appearance order.
  // Entries whose names have not resolved yet collect under module -1.
  const sections: Array<{ moduleId: number; entries: Array<{ entry: LoadEntry; index: number }> }> = [];
  const sectionByModule = new Map<number, { moduleId: number; entries: Array<{ entry: LoadEntry; index: number }> }>();
  for (const item of indexed) {
    const mid = item.entry.parentModuleId ?? -1;
    let sec = sectionByModule.get(mid);
    if (!sec) {
      sec = { moduleId: mid, entries: [] };
      sectionByModule.set(mid, sec);
      sections.push(sec);
    }
    sec.entries.push(item);
  }

  let rendered = 0;
  let totalRenderable = 0;
  for (const sec of sections) {
    if (!collapsedModules.has(sec.moduleId)) totalRenderable += sec.entries.length;
  }

  const toggleModule = (mid: number) => {
    setCollapsedModules(prev => {
      const next = new Set(prev);
      if (next.has(mid)) next.delete(mid); else next.add(mid);
      return next;
    });
  };

  return (
    <div style={{ marginBottom: '2px' }}>
      {/* Compact Group Header (mirrors the driver group header) */}
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          padding: '2px 4px',
          background: '#fafafa',
          borderBottom: '1px solid #eee',
          userSelect: 'none',
          fontSize: '10px',
          color: '#666',
        }}
      >
        <div
          style={{ width: '16px', fontSize: '10px', cursor: 'pointer' }}
          onClick={onToggle}
        >
          {group.isExpanded ? '▼' : '▶'}
        </div>

        <div
          style={{
            flex: 1,
            overflow: 'hidden',
            textOverflow: 'ellipsis',
            whiteSpace: 'nowrap',
            cursor: 'pointer',
          }}
          onDoubleClick={onParentDoubleClick}
          title="Double-click to navigate to signal"
        >
          <span style={{ fontWeight: 'bold', color: '#0d47a1' }}>{group.sourceSignal.fullName}</span>
          <span style={{ marginLeft: '8px', color: '#999' }}>
            ({group.loads.length} loads)
          </span>
        </div>

        <div style={{ color: '#1976d2', marginRight: '8px' }}>
          {group.clickLocation.fileName.split('/').pop()}:{group.clickLocation.lineNumber}
        </div>

        <button
          onClick={(e) => {
            e.stopPropagation();
            onDelete(e);
          }}
          style={{
            width: '16px',
            height: '16px',
            padding: '0',
            fontSize: '10px',
            border: 'none',
            background: 'transparent',
            cursor: 'pointer',
            color: '#d32f2f',
          }}
          title="Delete"
        >
          ✕
        </button>
      </div>

      {group.isExpanded && (
        <div>
          {sections.map((sec) => {
            const collapsed = collapsedModules.has(sec.moduleId);
            const label = sec.moduleId > 0
              ? kdbManager.calculateModuleFullName(sec.moduleId)
              : '(resolving…)';
            return (
              <div key={sec.moduleId}>
                {/* Module section header */}
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    padding: '1px 4px 1px 20px',
                    background: '#f0f4f8',
                    borderBottom: '1px solid #e8e8e8',
                    fontSize: '10px',
                    color: '#555',
                    userSelect: 'none',
                  }}
                >
                  <div
                    style={{ width: '14px', fontSize: '9px', cursor: 'pointer' }}
                    onClick={() => toggleModule(sec.moduleId)}
                  >
                    {collapsed ? '▶' : '▼'}
                  </div>
                  <div style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={label}>
                    {label}
                    <span style={{ marginLeft: '6px', color: '#999' }}>({sec.entries.length})</span>
                  </div>
                </div>

                {!collapsed && sec.entries.map(({ entry: load }) => {
                  if (rendered >= visibleCount) return null;
                  rendered++;
                  return (
                    <div
                      key={`${load.loadSignalGlobalId}_${load.line}_${rendered}`}
                      onDoubleClick={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        const target = e.target as HTMLElement;
                        const isNameColumn = target.closest('.load-signal-name') !== null;
                        if (isNameColumn && load.loadDeclarationLine) {
                          onLoadDoubleClick({ ...load, line: load.loadDeclarationLine });
                        } else {
                          onLoadDoubleClick(load);
                        }
                      }}
                      onMouseEnter={(e) => { e.currentTarget.style.backgroundColor = '#f5f5f5'; }}
                      onMouseLeave={(e) => { e.currentTarget.style.backgroundColor = 'transparent'; }}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        padding: '2px 4px',
                        borderBottom: '1px solid #f5f5f5',
                        fontSize: '11px',
                        cursor: 'pointer',
                        userSelect: 'none',
                      }}
                    >
                      <div style={{ width: '20px' }}></div>

                      <div
                        className="load-signal-name"
                        style={{
                          width: colWidths.signal,
                          minWidth: 50,
                          paddingRight: '4px',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                          color: '#333',
                        }}
                        title={load.loadFullName || `Signal ${load.loadSignalGlobalId}${load.loadDeclarationLine ? ` (declared at line ${load.loadDeclarationLine})` : ''}`}
                      >
                        {load.loadFullName || `Signal ${load.loadSignalGlobalId}`}
                      </div>

                      <div style={{ width: '4px' }} />

                      <DriverFileNameCell fileId={load.fileId} width={colWidths.file} />

                      <div style={{ width: '4px' }} />

                      <div
                        style={{
                          width: colWidths.line,
                          minWidth: 40,
                          paddingRight: '4px',
                          color: '#1976d2',
                          textAlign: 'center',
                        }}
                      >
                        {load.line}
                      </div>

                      <div style={{ width: '4px' }} />

                      <div style={{ width: '60px', textAlign: 'center', fontSize: '10px', color: '#999' }}>
                        {'<'}
                      </div>

                      {/* Cross-trace: this load signal's drivers / loads */}
                      <button
                        onClick={(e) => { e.stopPropagation(); onTraceDrivers(load); }}
                        style={{ width: '24px', height: '16px', padding: '0', fontSize: '10px', border: 'none', background: 'transparent', cursor: 'pointer', color: '#1976d2' }}
                        title="Trace drivers of this signal"
                      >
                        D⇢
                      </button>
                      <button
                        onClick={(e) => { e.stopPropagation(); onTraceLoads(load); }}
                        style={{ width: '24px', height: '16px', padding: '0', fontSize: '10px', border: 'none', background: 'transparent', cursor: 'pointer', color: '#1976d2' }}
                        title="Trace loads of this signal"
                      >
                        L⇢
                      </button>
                    </div>
                  );
                })}
              </div>
            );
          })}

          {totalRenderable > visibleCount && (
            <div style={{ padding: '2px 4px 2px 24px' }}>
              <button
                onClick={() => setVisibleCount(c => c + LOAD_RENDER_CHUNK)}
                style={{ fontSize: '11px', padding: '1px 8px', cursor: 'pointer' }}
              >
                Show more ({totalRenderable - visibleCount} remaining)
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
