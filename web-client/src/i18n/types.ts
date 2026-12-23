// ============================================
// i18n Types - 多语言类型定义
// ============================================

export type Language = 'en' | 'zh-CN' | 'zh-TW' | 'ja' | 'de' | 'fr' | 'ru';

export interface LanguageConfig {
  code: Language;
  name: string;
  nativeName: string;
}

export interface Translations {
  // 菜单
  menu: {
    file: string;
    project: string;
    view: string;
    navigate: string;
    waveform: string;
    help: string;
  };
  // 菜单项
  menuItems: {
    // File
    connect: string;
    disconnect: string;
    openKdb: string;
    openCachedKdb: string;
    openKdbUrl: string;
    openWaveUrl: string;
    openLocalKdb: string;
    openLocalWaveform: string;
    openWaveform: string;
    closeKdb: string;
    closeWaveform: string;
    saveSession: string;
    restoreSession: string;
    newProject: string;
    openProject: string;
    importProject: string;
    exportProject: string;
    closeProject: string;
    // View
    zoomIn: string;
    zoomOut: string;
    zoomFull: string;
    language: string;
    // Navigate
    historyBack: string;
    historyForward: string;
    addBookmark: string;
    findDriver: string;
    findDefinition: string;
    // Waveform
    addSignal: string;
    removeSignal: string;
    opfsCache: string;
    memoryCache: string;
    prefetchCache: string;
    prefetchRequiresCache: string;
    // Help
    kdbDebugTool: string;
    about: string;
  };
  // 工具栏
  toolbar: {
    connect: string;
    connected: string;
    openKdb: string;
    openCachedKdb: string;
    openWaveform: string;
    zoomIn: string;
    zoomOut: string;
    zoomFull: string;
    display: string;
    start: string;
    cursor: string;
    span: string;
    apply: string;
    search: string;
    cancelSearch: string;
    signals: string;
    addSourceTab: string;
    addWaveformTab: string;
    addTableViewTab: string;
    addDiagramTab: string;
    addBookmark: string;
    refreshCheck: string;
    autoCheckOn: string;
    autoCheckOff: string;
    previousLocation: string;
    nextLocation: string;
    parentInstanceLocation: string;
    pattern: string;
    value: string;
    edge: string;
    transition: string;
    rising: string;
    falling: string;
    any: string;
    from: string;
    to: string;
    searchBackward: string;
    searchForward: string;
  };
  // 对话框
  dialog: {
    // 通用
    cancel: string;
    ok: string;
    connect: string;
    retry: string;
    downloadAndLoad: string;
    // Connection
    connection: {
      title: string;
      host: string;
      port: string;
    };
    // KDB Selection
    kdbSelection: {
      title: string;
      loading: string;
      error: string;
      empty: string;
      noMatching: string;
      selectPrompt: string;
      selectProjectPrompt: string;
      tabDesigns: string;
      tabProjects: string;
      downloadAndImport: string;
      downloading: string;
      filterPlaceholder: string;
      size: string;
    };
    // Cached (local IDB/OPFS) KDB Selection
    cachedKdb: {
      title: string;
      loading: string;
      error: string;
      empty: string;
      noMatching: string;
      selectPrompt: string;
      filterPlaceholder: string;
      open: string;
    };
    // Open KDB from URL
    kdbUrl: {
      title: string;
      prompt: string;
      placeholder: string;
      empty: string;
      invalid: string;
      load: string;
    };
    waveUrl: {
      title: string;
      prompt: string;
      placeholder: string;
      empty: string;
      invalid: string;
      load: string;
    };
    tracePath: {
      title: string;
      fromLabel: string;
      toLabel: string;
      stagesLabel: string;
      traceButton: string;
      closeButton: string;
      empty: string;
      resolveError: string;
      unavailable: string;
      found: string;
      hops: string;
      flopCrossing: string;
      notFound: string;
      exploredSuffix: string;
      boundaryTitle: string;
      loopsTitle: string;
      noKindData: string;
      fromShort: string;
      toShort: string;
      modeShortest: string;
      modeAll: string;
      pathsFound: string;
      truncatedNote: string;
      hint: string;
    };
    // Wave Selection
    waveSelection: {
      title: string;
      loading: string;
      error: string;
      empty: string;
    };
    // File Change
    fileChange: {
      title: string;
      message: string;
      reload: string;
    };
    // Session
    session: {
      saveTitle: string;
      restoreTitle: string;
      name: string;
      description: string;
      createTime: string;
      load: string;
      delete: string;
      confirmDelete: string;
      empty: string;
    };
  };
  // 状态
  status: {
    connected: string;
    disconnected: string;
  };
  // 语言名称
  languages: {
    'en': string;
    'zh-CN': string;
    'zh-TW': string;
    'ja': string;
    'de': string;
    'fr': string;
    'ru': string;
  };
  // Panel相关
  panel: {
    // Design Browser / Hierarchy
    hierarchy: {
      title: string;
      searchPlaceholder: string;
      noResults: string;
      loading: string;
      files: string;
    };
    // Signal Panel / Signal List
    signal: {
      title: string;
      name: string;
      value: string;
      type: string;
      width: string;
      searchPlaceholder: string;
      noSignals: string;
      loading: string;
      addToWaveform: string;
      removeFromWaveform: string;
      selectModule: string;
    };
    // Message Window
    message: {
      title: string;
      clear: string;
      copy: string;
      info: string;
      warning: string;
      error: string;
      success: string;
    };
    // Splitter tooltip
    splitter: {
      hideLeftPanel: string;
      showLeftPanel: string;
    };
    // Tab Panel
    tab: {
      source: string;
      waveform: string;
      table: string;
      close: string;
      closeOthers: string;
      closeAll: string;
      unsaved: string;
    };
    // Waveform Window
    waveform: {
      time: string;
      signalName: string;
      signalValue: string;
      noSignals: string;
      loading: string;
      noSignalsAdded: string;
      cursor: string;
      // Waveform signal list headers
      scope: string;
      name: string;
      value: string;
      group: string;
      all: string;
    };
    // Source Code Window
    source: {
      title: string;
      line: string;
      column: string;
      noFile: string;
      loading: string;
      selectInstance: string;
      cursorTime: string;
      signal: string;
      value: string;
      width: string;
      radix: string;
    };
    // Table View
    table: {
      title: string;
      time: string;
      noData: string;
      loading: string;
    };
  };
  // Table View specific
  tableView: {
    earlyExit: string;
    maxRows: string;
    filter: string;
    removeSignal: string;
    filterByMetadata: string;
    continueFetch: string;
    fetching: string;
    pageSize: string;
    columns: string;
    toggleColumns: string;
    refreshData: string;
    // Metadata filters
    hasX: string;
    hasZ: string;
    mixed: string;
    transition: string;
    toggle: string;
  };
  // Message Window tabs
  messageTabs: {
    messages: string;
    bookmarks: string;
    wavemarks: string;
    search: string;
    drivers: string;
    loads: string;
    trace: string;
    shell: string;
  };
  // Messages
  messages: {
    appInitialized: string;
    pleaseConnect: string;
    addedSourceTab: string;
    addedWaveformTab: string;
    addedTableViewTab: string;
    connected: string;
    disconnected: string;
    kdbLoaded: string;
    waveformLoaded: string;
    createdTableView: string;
    signals: string;
    timeRange: string;
  };
  project: {
    modeChip: string;
    modeChipTitle: string;
    tabProjectFiles: string;
    tabKdbFiles: string;
    buildOutputs: string;
    otherKdbFiles: string;
    unsavedTitle: string;
    unsavedBody: string;
    saveAll: string;
    discardChanges: string;
    compile: string;
    synthesize: string;
    compileGates: string;
    simulateGates: string;
    simulate: string;
    stop: string;
    settings: string;
    newFile: string;
    newFolder: string;
    refresh: string;
    deleteEntry: string;
    deleteEntryConfirm: string;
    addToProject: string;
    removeFromProject: string;
    projectSource: string;
    addFiles: string;
    remove: string;
    rename: string;
    moveUp: string;
    moveDown: string;
    staleHint: string;
    newProjectTitle: string;
    openProjectTitle: string;
    projectName: string;
    create: string;
    delete: string;
    deleteConfirm: string;
    topModule: string;
    generation: string;
    backend: string;
    backendHint: string;
    backendMakefileHint: string;
    ratchetHint: string;
    verilatorTemplate: string;
    verilatorTemplateNone: string;
    verilatorFirmware: string;
    verilatorFirmwareHint: string;
    verilatorTrace: string;
    defines: string;
    includeDirs: string;
    definesHint: string;
    save: string;
    cancel: string;
    close: string;
    noKdbYet: string;
    changedSinceCompile: string;
    deletedLines: string;
    openLiveFile: string;
    jumpEdited: string;
    dumpTitle: string;
    dumpBody: string;
    appendAndSimulate: string;
    simulateAnyway: string;
    removeFileConfirm: string;
    invalidName: string;
    emptyProject: string;
    readOnlyProject: string;
    enterFailed: string;
    exitNote: string;
  };
  debug: {
    title: string;
    run: string;
    halt: string;
    resume: string;
    step: string;
    stepOver: string;
    stop: string;
    restart: string;
    registers: string;
    console: string;
    causeLabel: string;
    countInstr: string;
    simTime: string;
    design: string;
    elf: string;
    entryBreakpoint: string;
    resetHalt: string;
    noLocation: string;
    noSource: string;
    breakpoints: string;
    callStack: string;
    callStackNote: string;
    callStackCurrent: string;
    callStackPausedOnly: string;
    callStackGoToFrame: string;
    memory: string;
    memoryNote: string;
    memoryGo: string;
    memoryRefresh: string;
    memoryPausedOnly: string;
    memoryStale: string;
    memoryInvalidAddress: string;
    memoryInvalidValue: string;
    memoryEdit: string;
    memoryByte: string;
    memoryWord: string;
    memoryWrite: string;
    memoryWriteOk: string;
    memoryWriteFailed: string;
    registerEditHint: string;
    registerWriteOk: string;
    registerWriteFailed: string;
    registerInvalidValue: string;
    disassembly: string;
    disassemblyNote: string;
    disassemblyPausedOnly: string;
    disassemblyStale: string;
    snapshotStale: string;
    disassemblyIllegal: string;
    disassemblyNeedsRv64: string;
    disassemblyOnlyRv32: string;
    disassemblyUnreadable: string;
    disassemblySubstituted: string;
    disassemblyNotFollowing: string;
    disassemblyFollowPc: string;
    watchpoint: string;
    watchpointNote: string;
    watchpointNone: string;
    watchpointDisabled: string;
    watchpointSet: string;
    watchpointClear: string;
    watchpointEnabled: string;
    watchpointPending: string;
    watchpointHit: string;
    fstSnapshot: string;
    fstSnapshotNote: string;
    fstSnapshotInfo: string;
    fstSnapshotLag: string;
    fstSnapshotUnavailable: string;
    dividerHint: string;
    watchpointRefused: {
      zero: string;
      unaligned: string;
      range: string;
      'done-register': string;
    };
    stackEnd: {
      'ra-zero': string;
      's0-zero': string;
      's0-invalid': string;
      's0-nonmonotonic': string;
      'ra-outside-ram': string;
      'depth-cap': string;
      'sba-failed': string;
    };
    noBreakpoints: string;
    breakpointLimit: string;
    breakpointUnresolved: string;
    breakpointPending: string;
    breakpointHit: string;
    removeBreakpoint: string;
    entryFallbackSlotsFull: string;
    chooseFile: string;
    elfNone: string;
    pickerHint: string;
    elfMode: {
      source: string;
      function: string;
      address: string;
    };
    state: {
      idle: string;
      starting: string;
      running: string;
      paused: string;
      stopping: string;
      finished: string;
      trapped: string;
      timeout: string;
      'dm-timeout': string;
      stopped: string;
      'project-closed': string;
      error: string;
    };
    cause: {
      '0': string;
      '1': string;
      '2': string;
      '3': string;
      '4': string;
      '5': string;
      '6': string;
      '7': string;
      '8': string;
    };
  };
}

export interface I18nContextType {
  language: Language;
  setLanguage: (lang: Language) => void;
  t: (key: string) => string | Record<string, string>;
  languages: LanguageConfig[];

}
