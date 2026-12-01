// ============================================
// Trace Manager - Manage Trace Groups for the Trace Tab
// ============================================
//
// Mirrors driverManager/loadManager: a singleton store with subscribe /
// notify. Also carries the pending endpoint set by the source editor's
// "Add to Trace From/To" context menu actions; MessageWindow consumes
// it (fills the field, activates the Trace tab) and clears it.

import type { TraceGroup } from '../../types/trace';

type TraceChangeListener = () => void;

export interface PendingTraceEndpoint {
  which: 'from' | 'to';
  gid: number;
  name: string;
  /** Monotonic counter so repeated sets of the same value still notify. */
  nonce: number;
}

class TraceManager {
  private traceGroups: TraceGroup[] = [];
  private listeners: TraceChangeListener[] = [];
  private pendingEndpoint: PendingTraceEndpoint | null = null;
  private nonce = 0;

  subscribe(listener: TraceChangeListener): () => void {
    this.listeners.push(listener);
    return () => {
      const index = this.listeners.indexOf(listener);
      if (index !== -1) {
        this.listeners.splice(index, 1);
      }
    };
  }

  private notify() {
    this.listeners.forEach(listener => listener());
  }

  getTraceGroups(): TraceGroup[] {
    return [...this.traceGroups];
  }

  addTraceGroup(group: Omit<TraceGroup, 'id' | 'isExpanded' | 'createdAt'>): string {
    const id = `trace_${Date.now()}_${Math.random().toString(36).substr(2, 9)}`;
    this.traceGroups.push({ ...group, id, isExpanded: true, createdAt: Date.now() });
    this.notify();
    return id;
  }

  deleteTraceGroup(id: string): void {
    this.traceGroups = this.traceGroups.filter(g => g.id !== id);
    this.notify();
  }

  toggleGroupExpanded(id: string): void {
    const group = this.traceGroups.find(g => g.id === id);
    if (group) {
      group.isExpanded = !group.isExpanded;
      this.notify();
    }
  }

  clearAll(): void {
    this.traceGroups = [];
    this.notify();
  }

  getCount(): number {
    return this.traceGroups.length;
  }

  /** Called by the source editor context menu actions (via App). */
  setTraceEndpoint(which: 'from' | 'to', gid: number, name: string): void {
    this.pendingEndpoint = { which, gid, name, nonce: ++this.nonce };
    this.notify();
  }

  getPendingEndpoint(): PendingTraceEndpoint | null {
    return this.pendingEndpoint;
  }

  clearPendingEndpoint(nonce: number): void {
    if (this.pendingEndpoint && this.pendingEndpoint.nonce === nonce) {
      this.pendingEndpoint = null;
    }
  }
}

export const traceManager = new TraceManager();
