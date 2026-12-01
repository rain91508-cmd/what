// ============================================
// Load Manager - Manage Load Groups for Loads Tab
// (mirror of driverManager.ts)
// ============================================

import type { LoadGroup, LoadClickInfo } from '../../types/load';

type LoadChangeListener = () => void;

class LoadManager {
  private loadGroups: LoadGroup[] = [];
  private listeners: LoadChangeListener[] = [];

  /**
   * Subscribe to load group changes
   */
  subscribe(listener: LoadChangeListener): () => void {
    this.listeners.push(listener);
    return () => {
      const index = this.listeners.indexOf(listener);
      if (index !== -1) {
        this.listeners.splice(index, 1);
      }
    };
  }

  /**
   * Notify all listeners of changes
   */
  private notify() {
    this.listeners.forEach(listener => listener());
  }

  /**
   * Get all load groups
   */
  getLoadGroups(): LoadGroup[] {
    return [...this.loadGroups];
  }

  /**
   * Add a new load group
   */
  addLoadGroup(info: LoadClickInfo & { loads: Array<{ loadSignalGlobalId: number; line: number; loadDeclarationLine?: number; kind?: number; edgeTriggered?: boolean }> }): string {
    const id = `load_${Date.now()}_${Math.random().toString(36).substr(2, 9)}`;

    const group: LoadGroup = {
      id,
      sourceSignal: info.sourceSignal,
      clickLocation: info.clickLocation,
      loads: info.loads.map(d => ({
        loadSignalGlobalId: d.loadSignalGlobalId,
        line: d.line,
        kind: d.kind,
        edgeTriggered: d.edgeTriggered,
      })),
      isExpanded: true,
      createdAt: Date.now(),
    };

    this.loadGroups.push(group);
    this.notify();
    return id;
  }

  /**
   * Delete a load group
   */
  deleteLoadGroup(id: string): void {
    const index = this.loadGroups.findIndex(g => g.id === id);
    if (index !== -1) {
      this.loadGroups.splice(index, 1);
      this.notify();
    }
  }

  /**
   * Toggle group expanded state
   */
  toggleGroupExpanded(id: string): void {
    const group = this.loadGroups.find(g => g.id === id);
    if (group) {
      group.isExpanded = !group.isExpanded;
      this.notify();
    }
  }

  /**
   * Update load entries in bulk after async name/file resolution. One
   * notify for the whole batch: fanout lists can hold thousands of
   * entries, so per-entry updates would storm the listeners.
   */
  updateLoadEntries(groupId: string, updates: Array<{ index: number; fullName?: string; fileId?: number; parentModuleId?: number; declarationLine?: number }>): void {
    const group = this.loadGroups.find(g => g.id === groupId);
    if (!group) return;
    let changed = false;
    for (const u of updates) {
      const entry = group.loads[u.index];
      if (!entry) continue;
      if (u.fullName !== undefined && entry.loadFullName !== u.fullName) { entry.loadFullName = u.fullName; changed = true; }
      if (u.fileId !== undefined && entry.fileId !== u.fileId) { entry.fileId = u.fileId; changed = true; }
      if (u.parentModuleId !== undefined && entry.parentModuleId !== u.parentModuleId) { entry.parentModuleId = u.parentModuleId; changed = true; }
      if (u.declarationLine !== undefined && entry.loadDeclarationLine !== u.declarationLine) { entry.loadDeclarationLine = u.declarationLine; changed = true; }
    }
    if (changed) this.notify();
  }

  /**
   * Clear all load groups
   */
  clearAll(): void {
    this.loadGroups = [];
    this.notify();
  }

  /**
   * Get load group count
   */
  getCount(): number {
    return this.loadGroups.length;
  }
}

// Singleton instance
export const loadManager = new LoadManager();
