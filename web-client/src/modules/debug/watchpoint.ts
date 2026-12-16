// User watchpoint (Phase 5 final item): ONE write watchpoint,
// the single ring slot [50] the VPI module implements. The UI
// is honest about that: there is no list of many.
//
// Verified module semantics (wasm-build/dbg_vpi.c): the module
// caches ring[50] at simulation start and re-reads it on every
// resume from a pause. A mem_addr value-change equal to the
// watched address is confirmed 1 ns later as a write
// transaction (mem_valid && mem_wstrb[0]); the hit deposits
// the halt level and pauses through the debug-mode entry
// confirm as cause 8 (WP-as-halt-entry, mirroring BP Fix 2):
// the store retires, pc is the next instruction, hit
// data/address are in ring[51]/[52], and a step from the
// pause is an ordinary CMD step (+1). A hit while already in
// Debug Mode (ROM store to the watched address) pauses
// directly instead, since no new entry can occur. PicoRV32 drives
// mem_addr word-aligned, so the watchable unit is a word and
// the confirm requires byte lane 0: a word store, a low-half
// store, or a byte store at the exact address fires; byte/half
// writes to the other lanes do not. Reads never fire. Any
// address works, RAM or MMIO (UART 0x10000000 proven in
// Phase 2), except the refused cases below. The watchpoint is
// a separate mechanism from the 32 breakpoint slots and
// consumes none of them.
//
// Persistence: per project through the same workspace-state
// mechanism as breakpoints (what-state.json via App
// capture/restore). A raw address can go stale across
// recompiles (a moved variable); MMIO addresses are stable.
// The armed address is always shown in the tab so a stale
// watchpoint is visible, never hidden.

export interface DebugWatchpoint {
  /** Word-aligned byte address (see refusal rules). */
  address: number;
  enabled: boolean;
}

export type WatchpointRefusal =
  | 'zero'
  | 'unaligned'
  | 'range'
  | 'done-register';

/** Why an address can never fire, or null when it is watchable.
 *  Refused addresses are never armed-and-never-firing:
 *  - 0 is the ring's disabled encoding;
 *  - unaligned never equals the core's word-aligned mem_addr;
 *  - >= 0x80000000 reads negative in the Icarus module's signed
 *    cache check (dbg_wp_addr > 0) and would never match there;
 *    the Verilator harness (ring v2, 64-bit arm in slots
 *    [50]/[69]) has no such limit and RV64 RAM lives at
 *    0x80000000+, so callers in a Verilator session pass
 *    allowHigh;
 *  - 0x20000000 is the testbench DONE register: the module
 *    reports program completion for that write before the
 *    watchpoint check, so it can never pause. */
export function watchpointRefusal(address: number, allowHigh = false): WatchpointRefusal | null {
  const addr = address >>> 0;
  if (addr === 0) return 'zero';
  if ((addr & 3) !== 0) return 'unaligned';
  if (!allowHigh && addr >= 0x80000000) return 'range';
  if (addr === 0x20000000) return 'done-register';
  return null;
}

type Listener = () => void;

class WatchpointManager {
  private byProject = new Map<string, DebugWatchpoint | null>();
  private listeners = new Set<Listener>();

  subscribe(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  private notify(): void {
    for (const l of this.listeners) l();
  }

  get(project: string): DebugWatchpoint | null {
    const wp = this.byProject.get(project);
    return wp ? { ...wp } : null;
  }

  /** Restore from persisted workspace state. An invalid stored
   *  address (hand-edited state) is dropped rather than armed:
   *  it could never fire. */
  setProject(project: string, raw: unknown): void {
    let wp: DebugWatchpoint | null = null;
    if (raw && typeof raw === 'object') {
      const address = (raw as any).address;
      if (typeof address === 'number' && Number.isInteger(address) &&
          watchpointRefusal(address, true) === null) {
        wp = { address: address >>> 0, enabled: (raw as any).enabled === true };
      }
    }
    this.byProject.set(project, wp);
    this.notify();
  }

  /** Set/replace/clear the project's one watchpoint. Returns a
   *  refusal reason instead of arming an address that can never
   *  fire. */
  set(
    project: string,
    wp: DebugWatchpoint | null,
    allowHigh = false,
  ): { ok: boolean; reason?: WatchpointRefusal } {
    if (wp) {
      const reason = watchpointRefusal(wp.address, allowHigh);
      if (reason) return { ok: false, reason };
      this.byProject.set(project, { address: wp.address >>> 0, enabled: wp.enabled });
    } else {
      this.byProject.set(project, null);
    }
    this.notify();
    return { ok: true };
  }
}

export const watchpointManager = new WatchpointManager();
