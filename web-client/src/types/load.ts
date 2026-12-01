// ============================================
// Load Types for Message Window Loads Tab
// (the dual of types/driver.ts: a "load" of signal S is a signal that
// reads S; the stored line is the reading assignment's line, which
// lives in the load signal's def-module file)
// ============================================

import type { LoadLocation } from './kdb';

/**
 * Single load entry information
 */
export interface LoadEntry {
  /** Load signal global ID (the signal that reads the source signal) */
  loadSignalGlobalId: number;
  /** Source line number of the reading assignment */
  line: number;
  /** Assignment kind of the reading edge (proto DriverKind); absent for old KDBs */
  kind?: number;
  /** True when the reading statement sits in an edge-triggered process */
  edgeTriggered?: boolean;
  /** Load signal declaration line (where the load signal is defined) */
  loadDeclarationLine?: number;
  /** Load signal full name (computed) */
  loadFullName?: string;
  /** Load signal file ID (its declaration file) */
  fileId?: number;
  /** Parent module id of the load signal (for module grouping) */
  parentModuleId?: number;
}

/**
 * Load group - represents a traced signal and its loads
 */
export interface LoadGroup {
  /** Unique ID for this group */
  id: string;
  /** The signal whose loads were traced (the source signal) */
  sourceSignal: {
    /** Signal global ID */
    globalId: number;
    /** Signal full name */
    fullName: string;
    /** Parent module ID */
    parentModuleId: number;
  };
  /** Click location info (where the trace was started from) */
  clickLocation: {
    /** File ID where click occurred */
    fileId: number;
    /** Line number where click occurred */
    lineNumber: number;
    /** File name */
    fileName: string;
  };
  /** Load locations for the source signal */
  loads: LoadEntry[];
  /** Whether the group is expanded */
  isExpanded: boolean;
  /** Timestamp when created */
  createdAt: number;
}

/**
 * Props for load trace handler
 */
export interface LoadClickInfo {
  /** Source signal info */
  sourceSignal: {
    globalId: number;
    fullName: string;
    parentModuleId: number;
  };
  /** Click location */
  clickLocation: {
    fileId: number;
    lineNumber: number;
    fileName: string;
  };
  /** Load locations */
  loads: LoadLocation[];
}
