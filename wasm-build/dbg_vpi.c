/*
 * dbg_vpi.c -- Phase 2 item 2.2: the WHAT debug VPI module.
 *
 * Merged from the O-06 spike module (halt (b) watchdog 100 ns,
 * run-until-PC breakpoints, cause field, terminal reporting) and the
 * O-02 spike module (poke protocol [57..63]), plus the kit's F3 diag
 * gating, plus the Sdext-shim integration (Phase 1 core):
 *   - the watchdog (b) / carrier (a) deposit the halt request into
 *     the CORE's dbg_halt_req input via the testbench's
 *     `dbg_vpi_halt_r` reg (vpi_put_value, force); the pause happens
 *     on the core's dbg_debug_mode entry, not on the request deposit
 *     (the O-06 (a) observation callback is retired — it paused
 *     before the core had entered and dpc was valid).
 *   - the debug-mode entry is observed by a cbValueChange on
 *     soc_tb.cpu.dbg_debug_mode; a +1000 ps confirm callback (the
 *     O-06 sibling-signal race fix) reads dcsr_cause/dpc and pauses
 *     with the mapped cause, reporting dpc in ring[3].
 *   - resethaltreq: the host sets ring[41] before callMain; the
 *     module deposits dbg_halt_req=1 from cbStartOfSimulation, so
 *     the reset block enters with cause=5, dpc=reset vector.
 *   - resume: on resume from a debug-mode entry pause the module
 *     forces the testbench resume_flag (0x2000000c, the ROM's poll
 *     target) to 1 and releases dbg_halt_req (force 0 + release);
 *     on the debug-mode falling edge (dret exit) it forces the
 *     resume flag back to 0 + release, so the next halt parks again.
 *     EXCEPTION (found by the ebreak/bp_ebreak Node scenarios):
 *     a cause-5 (resethaltreq) entry pause happens DURING RESET
 *     (entry+1 ns), and the core's reset block re-samples
 *     dbg_halt_req every cycle while resetn==0 -- releasing the
 *     level on resume therefore clears Debug Mode at the next
 *     reset edge and undoes the entry (the ROM never runs, ebreakm
 *     never set, the program runs normally and traps at its
 *     ebreak). So for a cause-5 entry the halt release is DEFERRED:
 *     the level stays held through reset release and is released
 *     on the debug-mode falling edge (the dret, resetn==1), which
 *     is still before the next fetch boundary. A fall with
 *     resetn==0 (reset-clear) does NOT release -- the level must
 *     stay held so the core re-halts after reset release (O-04).
 *   - ROM deposit experiment (+dbg_romdep=1): the module deposits
 *     the 54-word rom_final image (+ 10 zero spare words) into the
 *     testbench `rom` array at cbStartOfSimulation, so the client
 *     needs no rom.hex file.
 *   - run-until-PC breakpoints (Phase 3 fixes, 2026-12-10): a
 *     reg_pc match NO LONGER pauses directly in the value-change
 *     callback (that read the snapshot before the NBA updates
 *     landed — the 3.4 §8 stale snapshot). Instead the match
 *     records the pending hit and deposits the halt level; the core
 *     enters Debug Mode at the next decoder_trigger (dpc = the
 *     matched PC, the instruction not yet executed) and the pause
 *     comes through the deferred entry-confirm path like any halt,
 *     reported as a breakpoint (cause 1 + hit id) when the entry's
 *     dpc equals the matched PC. A BP pause is therefore a genuine
 *     debug-mode entry: the ROM runs, so a step from a BP pause
 *     works (CMD is read by the cause-3 handler on the resume path)
 *     and costs a ROM pass like a halt (the 3.4 "VPI BP = 0" no
 *     longer holds). The resumed instruction's fetch re-matches the
 *     same PC and is suppressed once, so a second halt deposit
 *     cannot steal the step arming (the halt branch clears
 *     dbg_step_armed); the suppression is cleared by that fetch or
 *     on resume if the breakpoint was removed while paused.
 *   - CSR probe now reads the shim's CSRs (dbg_dcsr/dbg_dpc/
 *     dbg_dscratch0) — they exist since Phase 1, so the probe
 *     returns status=1 with the value (was honestly not-supported
 *     in O-02, when the CSRs did not exist). CSR *writes* stay
 *     not-supported (dbg_dcsr is a combinational wire).
 *
 * TIME UNIT: VPI vpiSimTime is in PICOSECONDS for this design
 * (timescale 1ns/1ps). All times below are ps: 1,000,000 ps = 1000 ns.
 *
 * Ring layout (Int32Array over the SAB, 64 slots) -- O-06 layout
 * ([0..56]) + O-02 poke protocol ([57..63]):
 *   [0]  control: 0=idle, 1=resume-requested, 2=paused, 3=abort,
 *        4=finished, 5=poke-request (host -> module, while paused)
 *   [1]  cmd (mirror of control)
 *   [2]  paused sim time, ps (low 32 bits)
 *   [3]  reg_pc value at the pause -- OR dpc for a debug-mode entry
 *        pause (reg_pc is the ROM address then, not the stop PC)
 *   [4]  seq (monotonic pause counter)
 *   [5]  wall-clock pause timestamp, Date.now() ms, low 32 bits
 *   [6]  wall-clock pause timestamp, high 32 bits
 *   [7..38] full register snapshot x0..x31 (O-07)
 *   [39] cause: 0=timed, 1=breakpoint, 2=halt-request, 3=step-complete
 *        (shim dcsr.cause=4), 4=done, 5=timeout, 6=trap,
 *        7=aborted-by-host, 8=watchpoint. A shim cause=1 (ebreak)
 *        maps to 1; shim cause=5 (resethaltreq) maps to 2 (the host
 *        knows it requested a reset halt; dpc=0 confirms it).
 *   [40] hit id: breakpoint index (0..31), -1 if none
 *   [41] halt_req sequence counter: host increments per halt
 *        request, never a level, never cleared. The module
 *        baselines it at pause publish and at halt observation
 *        (mirrored to [54]); a sequence past the baseline is an
 *        outstanding halt. Generation-latched: a Halt tapped
 *        right after Resume -- while the pause is still being
 *        exited -- stays outstanding and lands, instead of being
 *        consumed as belonging to the pause in progress.
 *   [42..45] legacy breakpoint PCs (first 4 of the BP table,
 *        mirrored by the host for old harnesses; the module reads
 *        the dedicated BP-table SAB when present, see below)
 *   [46] bp generation: host bumps after changing the BP table
 *        (mirrors the BP-table SAB generation)
 *   [47] halt-observed sim time, ps
 *   [48] halt-observed wall ms, low 32 bits
 *   [49] halt-observed wall ms, high 32 bits
 *   [50] watchpoint addr (0 = disabled; write watchpoint only;
 *        cached at start of simulation, re-read on every resume)
 *   [51] watchpoint hit data (mem_wdata at the hit)
 *   [52] watchpoint hit addr
 *        A hit deposits the halt level and pauses through the
 *        debug-mode entry confirm as cause 8 (WP-as-halt-entry,
 *        Phase 5 watchpoints, mirroring BP Fix 2): the store
 *        retires, dpc is the next instruction, and a step from
 *        the pause is an ordinary CMD step. The old direct
 *        mid-transaction freeze could not step exactly +1 (the
 *        next instruction was already prefetched past a
 *        temporary breakpoint). A hit while already in Debug
 *        Mode (a ROM store to the watched address) still pauses
 *        directly, since no new entry can occur.
 *   [53] terminal flags: bit0 = done_seen, bit1 = trap_seen
 *   [54] halt_consumed sequence mirror (module-published baseline
 *        of [41]; [41] != [54] means a halt is outstanding).
 *        Was a hist-mode callback count, never written.
 *   [55] count_instr at the pause
 *   [56] mem_addr callback invocation count (hist mode)
 *   [57] poke_req: 0=none, 1=reg, 2=mem, 3=pc, 4=csr-probe, 5=noop,
 *        6=mem-read, 7=pc-force (held), 8=pc-release.
 *   [58] poke_arg1: reg index (1) / mem byte address (2,6) /
 *        CSR address (4)
 *   [59] poke_arg2: value (1,2,3)
 *   [60] poke_status: 0=idle, 1=ok (vpiNoDelay), 2=not-supported
 *        (CSR), 3=refused (issued while running), 4=ok via
 *        vpiForceFlag fallback (released afterwards), 5=error
 *   [61] poke_readback: value read back immediately after the put
 *   [62] poke_count (host waits for this to change)
 *   [63] handle_lookups
 *
 * Modes (+dbg=<mode>, default halt_b100 -- the full debug mode):
 *   none, hist, halt_a, halt_b100, halt_b1000, bp.
 *   halt_a is the O-06 (a) carrier (clk value-change deposits into
 *   dbg_vpi_halt_r); the pause is the debug-mode entry in all modes.
 *
 * Waveform snapshot on halt (auto-flush, 2026-12-11): when the
 * host sets globalThis.__dbg_fstsnap before callMain (debug-tab
 * checkbox, default off), every pause except step-complete
 * (cause 3) first calls the main module's what_fst_snapshot()
 * export (fst-snapshot.patch: flush the current FST section +
 * geometry/hierarchy sidecar to /dump.fst.geom), then an EM_JS
 * hook reads the dump prefix + sidecar from MEMFS via the
 * worker-supplied globalThis.__dbg_fs and postMessages them to
 * the main thread, which truncates the in-progress block,
 * appends the sidecar, and re-registers dump.fst so wave tabs
 * refresh in place. Single-step pauses do not snapshot (they are
 * frequent and each flush segments the dump); step-over landings
 * pause as breakpoint/halt causes and do. Transfer is capped
 * (32 MiB, honest note event when exceeded) and skipped when the
 * dump bytes are unchanged since the last snapshot. The gating
 * flag is live: the host owns a dedicated options SAB
 * (globalThis.__dbg_options, Int32[0]) shared with the sim
 * worker and writes the checkbox state there immediately; the
 * EM_JS hook reads it at each pause, so toggling mid-session
 * (including while paused) applies at the next qualifying pause
 * with no restart. The legacy __dbg_fstsnap global remains as a
 * fallback for harnesses that set it directly.
 *
 * Observed-signal surface (2026-12-11): the module looks up
 * explicit alias wires at the testbench top level (soc_tb.*),
 * which the user assigns from their core instance
 * (`assign dbg_debug_mode = dut.some_signal;`), so the core
 * instance name and its internal signal names are the user's
 * choice: dbg_debug_mode, dbg_dcsr_cause, dbg_dpc, dbg_dcsr,
 * dbg_dscratch0, dbg_pc, dbg_count_instr, dbg_mem_addr,
 * dbg_mem_valid, dbg_mem_wstrb, dbg_mem_wdata. The single
 * exception is the register file, soc_tb.cpu.cpuregs[0..31]:
 * snapshot reads and register pokes deposit into the core
 * regfile, and a VPI deposit on an assign-driven alias wire
 * cannot write the regfile (ROM-mediated write rejected: the
 * 64-word ROM has no room for a 32-entry jump table, s0 is
 * saved/restored via dscratch0 so an x8 poke would be clobbered
 * at exit, and pokes are applied while the sim is frozen in the
 * pause callback whereas ROM execution would require
 * unfreezing). Backward compat: when an alias is absent the
 * module falls back to the pre-alias soc_tb.cpu.* path, so old
 * designs keep working; missing both is warned by alias name.
 *
 * Breakpoint table (2026-12-11, 4 -> 32 slots): the ring has no
 * free slots, so the 32 PC-match slots live in a dedicated
 * BP-table SAB (globalThis.__dbg_bp, Int32[0..31] PCs, 0 =
 * empty, Int32[32] generation) shared host<->sim worker. The
 * host DM writes the table and bumps the generation; the module
 * re-reads it at simulation start and on every resume from a
 * pause (same points as the old ring slots). Without __dbg_bp
 * (old Node harnesses) the module falls back to the legacy ring
 * slots [42..45] + generation [46] (4 slots).
 *
 * Side-module linking (item 2.3, grill 1): this file is compiled
 * -fPIC and linked -sSIDE_MODULE=1 as dbg_vpi.wasm, loaded by the
 * main-module vvp at runtime via `-m /dbg_vpi.wasm` (dlopen) only
 * for debug sessions; batch Simulate never loads it. It therefore
 * defines its own vlog_startup_routines[] table (below) and exports
 * dbg_vpi_abi_version(). It is NOT statically linked into vvp and
 * dbg_startup() is NOT in vpi/sys_table.c's table.
 * No $stop/vpiStop anywhere (O-5: banned as the pause mechanism).
 * No $finish from the module except on host ABORT (vpiFinish).
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "vpi_user.h"

#ifdef __EMSCRIPTEN__
#include <emscripten.h>

EM_JS(int, dbg_sab_present_js, (), {
  return (typeof globalThis.__dbg_sab !== 'undefined' &&
          globalThis.__dbg_sab) ? 1 : 0;
});

EM_JS(void, dbg_ring_write_js, (int idx, int val), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  Atomics.store(new Int32Array(sab), idx, val);
});

EM_JS(int, dbg_ring_read_js, (int idx), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return 0;
  return Atomics.load(new Int32Array(sab), idx);
});

EM_JS(void, dbg_ring_notify_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  Atomics.notify(new Int32Array(sab), 0, Infinity);
});

/* BP-table SAB (32 PC slots + generation at [32]); see header. */
EM_JS(int, dbg_bp_present_js, (), {
  return (typeof globalThis.__dbg_bp !== 'undefined' &&
          globalThis.__dbg_bp &&
          new Int32Array(globalThis.__dbg_bp).length > 32) ? 1 : 0;
});

EM_JS(int, dbg_bp_gen_js, (), {
  if (!globalThis.__dbg_bp) return 0;
  return Atomics.load(new Int32Array(globalThis.__dbg_bp), 32);
});

EM_JS(int, dbg_bp_read_js, (int idx), {
  if (!globalThis.__dbg_bp) return 0;
  return Atomics.load(new Int32Array(globalThis.__dbg_bp), idx);
});

/* Block while control == 2 (paused); return the control value the host
 * set (1 = resume, 3 = abort). Loops on spurious wakeups and on a
 * notify that arrives while control is still 2 (e.g. the host setting
 * halt_req while paused must NOT resume the sim — O-07 latent bug:
 * the S5 wait returned control==2 as "resume"). Returns 0 if no SAB. */
EM_JS(int, dbg_wait_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return 0;
  var c = new Int32Array(sab);
  var v = Atomics.load(c, 0);
  /* Baseline the snapshot-request counter at wait entry so a
   * request issued while running is not mistaken for one issued
   * at this pause (the pause-entry snapshot already covered it). */
  var opts0 = globalThis.__dbg_options;
  if (typeof opts0 !== 'undefined' && opts0 &&
      new Int32Array(opts0).length > 1) {
    var req0 = Atomics.load(new Int32Array(opts0), 1);
    if (typeof globalThis.__dbg_fstsnap_req_seen === 'undefined')
      globalThis.__dbg_fstsnap_req_seen = req0;
    else if (req0 !== globalThis.__dbg_fstsnap_req_seen) {
      /* Request arrived while a poke was in flight (control 5)
       * or while running: honor it at this pause entry. The
       * transfer dedup makes a duplicate snapshot a no-op. */
      globalThis.__dbg_fstsnap_req_seen = req0;
      if (v === 2) return 6;
    }
  }
  while (v === 2) {
    Atomics.wait(c, 0, 2);
    v = Atomics.load(c, 0);
    /* Immediate-snapshot request (options SAB [1] counter, host
     * increments + notifies ring[0] when the waveform checkbox is
     * enabled while paused): wake the C wait loop with cmd 6 so
     * it snapshots THIS pause, not the next one. A request made
     * while running is seen here at the next pause and deduped
     * by the snapshot transfer's unchanged check. */
    if (v === 2) {
      var opts = globalThis.__dbg_options;
      if (typeof opts !== 'undefined' && opts &&
          new Int32Array(opts).length > 1) {
        var req = Atomics.load(new Int32Array(opts), 1);
        if (typeof globalThis.__dbg_fstsnap_req_seen === 'undefined')
          globalThis.__dbg_fstsnap_req_seen = req;
        else if (req !== globalThis.__dbg_fstsnap_req_seen) {
          globalThis.__dbg_fstsnap_req_seen = req;
          return 6;
        }
      }
    }
  }
  return v;
});

EM_JS(void, dbg_wall_write_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  var c = new Int32Array(sab);
  var ms = Date.now();
  Atomics.store(c, 5, ms % 4294967296);
  Atomics.store(c, 6, Math.floor(ms / 4294967296));
});

EM_JS(void, dbg_wall_write_halt_js, (), {
  var sab = globalThis.__dbg_sab;
  if (!sab) return;
  var c = new Int32Array(sab);
  var ms = Date.now();
  Atomics.store(c, 48, ms % 4294967296);
  Atomics.store(c, 49, Math.floor(ms / 4294967296));
});

/* F3 (kit, 2026-12-10): diagnostic prints are gated behind the
 * `globalThis.__dbg_diag` flag, read fresh on every print. Default:
 * OFF, so the client's sim-output panel shows only program output.
 * The host sets `globalThis.__dbg_diag = 1` before callMain to
 * re-enable them. getenv() is DEAD in the Emscripten build (ENV is a
 * closure-scoped {} never fed from process.env), so the flag rides
 * the same globalThis channel as the SAB. Native builds keep getenv
 * as the flag channel. */
EM_JS(int, dbg_diag_enabled_js, (), {
  return (typeof globalThis.__dbg_diag !== 'undefined' &&
          globalThis.__dbg_diag) ? 1 : 0;
});

/* Waveform snapshot on halt: live host opt-in. The host writes
 * the checkbox state into a dedicated options SAB shared with
 * the sim worker (globalThis.__dbg_options, Int32[0]); read it
 * fresh at every pause so a mid-session toggle applies at the
 * next qualifying pause. Legacy __dbg_fstsnap global is the
 * fallback when no options SAB was supplied (Node harnesses). */
EM_JS(int, dbg_fstsnap_enabled_js, (), {
  var opts = globalThis.__dbg_options;
  if (typeof opts !== 'undefined' && opts) {
    return Atomics.load(new Int32Array(opts), 0) ? 1 : 0;
  }
  return (typeof globalThis.__dbg_fstsnap !== 'undefined' &&
          globalThis.__dbg_fstsnap) ? 1 : 0;
});

/* Transfer dump prefix + geometry/hierarchy sidecar to the main
 * thread. Runs in the sim worker at pause, before Atomics.wait
 * blocks it. dumpPathPtr/sidecarPathPtr are C strings in wasm
 * memory. Cap: 32 MiB dump prefix; larger dumps post an honest
 * too-large note instead of transferring. Skip when the dump
 * bytes are unchanged since the last snapshot (size + FNV-1a). */
EM_JS(void, dbg_fst_snapshot_js, (int cause, int seq,
                                  double haltTimePs, double endTimePs,
                                  int dumpPathPtr, int sidecarPathPtr), {
  var CAP = 32 * 1024 * 1024;
  function cstr(ptr, fallback) {
    try {
      if (typeof UTF8ToString === 'function') return UTF8ToString(ptr);
    } catch (e) { /* fall through */ }
    return fallback;
  }
  function note(kind, detail, size) {
    globalThis.postMessage({ type: 'fst-snapshot-note', kind: kind,
                             detail: detail, size: size });
  }
  var fs = globalThis.__dbg_fs;
  if (!fs) { note('unavailable', 'sim filesystem not exposed to debug module'); return; }
  var dumpPath = cstr(dumpPathPtr, '/dump.fst');
  var sidecarPath = cstr(sidecarPathPtr, '/dump.fst.geom');
  var dump, sidecar;
  try {
    dump = fs.readFile(dumpPath);
    sidecar = fs.readFile(sidecarPath);
  } catch (e) {
    note('unavailable', 'snapshot files unreadable: ' + String(e && e.message || e));
    return;
  }
  if (dump.length > CAP) {
    note('too-large',
         'waveform dump is ' + dump.length + ' bytes, over the ' + CAP +
         '-byte snapshot cap; waveform stays post-run for this pause',
         dump.length);
    return;
  }
  var h = 2166136261 >>> 0;
  for (var i = 0; i < dump.length; i++) {
    h ^= dump[i];
    h = Math.imul(h, 16777619) >>> 0;
  }
  var last = globalThis.__dbg_fstsnap_last;
  if (last && last.size === dump.length && last.hash === h) return;
  globalThis.__dbg_fstsnap_last = { size: dump.length, hash: h };
  var dumpBuf = dump.buffer.slice(dump.byteOffset, dump.byteOffset + dump.byteLength);
  var sideBuf = sidecar.buffer.slice(sidecar.byteOffset, sidecar.byteOffset + sidecar.byteLength);
  globalThis.postMessage(
    { type: 'fst-snapshot', cause: cause, seq: seq,
      haltTimePs: haltTimePs, endTimePs: endTimePs,
      dump: dumpBuf, sidecar: sideBuf },
    [dumpBuf, sideBuf]);
});

EM_JS(void, dbg_fst_note_js, (int rc), {
  globalThis.postMessage({
    type: 'fst-snapshot-note', kind: 'unavailable',
    detail: rc === -2
      ? 'waveform snapshot sidecar could not be written'
      : 'no waveform data yet at this halt (dump not started or no finalized section)'
  });
});
#else
static int dbg_sab_present_js(void) { return 0; }
static void dbg_ring_write_js(int idx, int val) { (void)idx; (void)val; }
static int dbg_ring_read_js(int idx) { (void)idx; return 0; }
static void dbg_ring_notify_js(void) {}
static int dbg_bp_present_js(void) { return 0; }
static int dbg_bp_gen_js(void) { return 0; }
static int dbg_bp_read_js(int idx) { (void)idx; return 0; }
static int dbg_wait_js(void) { return 0; }
static void dbg_wall_write_js(void) {}
static void dbg_wall_write_halt_js(void) {}
/* Native builds have a real environment, so getenv works there and is
 * kept as the flag channel for native spike runs. */
static int dbg_diag_enabled_js(void) {
    const char *d = getenv("DBG_VPI_DIAG");
    return (d != NULL && d[0] != '\0' && d[0] != '0') ? 1 : 0;
}
static int dbg_fstsnap_enabled_js(void) { return 0; }
static void dbg_fst_snapshot_js(int cause, int seq, double halt, double end,
                                int dump_path, int sidecar_path) {
    (void)cause; (void)seq; (void)halt; (void)end;
    (void)dump_path; (void)sidecar_path;
}
static void dbg_fst_note_js(int rc) { (void)rc; }
#endif

/* Main-module export (fst-snapshot.patch, ABI 2): flush the
 * current FST section and write the geometry/hierarchy sidecar.
 * Native builds have no such export; snapshots are wasm-only. */
#ifdef __EMSCRIPTEN__
extern int what_fst_snapshot(const char *sidecar_path,
                             unsigned long long *end_time,
                             char *dump_path, int dump_path_len);
#else
static int what_fst_snapshot(const char *sidecar_path,
                             unsigned long long *end_time,
                             char *dump_path, int dump_path_len) {
    (void)sidecar_path; (void)end_time; (void)dump_path; (void)dump_path_len;
    return -1;
}
#endif

/* F3: gate every DBG_VPI diagnostic print on dbg_diag_enabled().
 * The reads are cheap and the prints are rare, so there is no
 * caching to go stale. The "no handle" WARNINGs are NOT gated on the
 * diag flag — they stay always-on in interactive mode (SAB present),
 * where they mean the pause mechanism itself is broken; in batch
 * mode (no SAB) they are suppressed, because the module is inert
 * and the TB may legitimately lack every handle. */
static int dbg_diag_enabled(void) { return dbg_diag_enabled_js() != 0; }
#define DBG_PRINTF(...) do { if (dbg_diag_enabled()) vpi_printf(__VA_ARGS__); } while (0)

/* Cause codes (ring[39]). */
#define CAUSE_TIMED 0
#define CAUSE_BP    1
#define CAUSE_HALT  2
#define CAUSE_STEP  3
#define CAUSE_DONE  4
#define CAUSE_TIMEOUT 5
#define CAUSE_TRAP  6
#define CAUSE_ABORT 7
#define CAUSE_WP    8

/* Modes. */
#define MODE_NONE 0
#define MODE_HIST 1
#define MODE_HALT_A 2
#define MODE_HALT_B100 3
#define MODE_HALT_B1000 4
#define MODE_BP 5

static int dbg_mode = MODE_NONE;
static int dbg_pause_count = 0;
/* Current pause identity, for an immediate snapshot requested
 * while paused (checkbox enabled mid-pause; cmd 6 wait wake). */
static int dbg_last_pause_cause = 0;
static unsigned long long dbg_last_pause_halt_ps = 0;
static int dbg_abort_requested = 0;
static int dbg_done_seen = 0;
static int dbg_trap_seen = 0;

/* Breakpoint set cache (module holds only the current set). */
#define DBG_BP_SLOTS 32
static int dbg_bp[DBG_BP_SLOTS] = {0};
static int dbg_bp_gen = 0;
/* Watchpoint addr cache (-1 = never read yet; 0 = disabled). */
static int dbg_wp_addr = -1;
/* WP-as-halt-entry state: a confirmed write hit whose pause is
 * owed by the next debug-mode entry confirm (shim cause 3).
 * Hit data/addr are already in ring[51]/[52]. */
static int dbg_wp_pending = 0;

/* Histogram (hist mode): distinct PCs, linear search (demo has <1000). */
#define HIST_MAX 1024
static int hist_pc[HIST_MAX];
static int hist_count[HIST_MAX];
static int hist_n = 0;
static long hist_pc_calls = 0;
static long hist_mem_calls = 0;

static vpiHandle h_reg_pc = NULL, h_clk = NULL, h_trap = NULL,
                 h_mem_addr = NULL, h_mem_valid = NULL, h_mem_wstrb = NULL,
                 h_mem_wdata = NULL, h_mem_instr = NULL, h_halt_req = NULL, h_count_instr = NULL,
                 h_dbg_mode = NULL, h_dcsr_cause = NULL, h_dpc = NULL,
                 h_dcsr = NULL, h_vpi_resume = NULL, h_resetn = NULL;

/* Shim integration state. */
static int dbg_halt_deposited = 0; /* dbg_vpi_halt_r is force-held at 1 */
static int dbg_halt_baseline = 0; /* ring[41] sequence baselined at
    the last pause publish / halt observation (mirrored to [54]) */
static int dbg_halt_release_pending = 0; /* cause-5 entry: release the
    halt level on the debug-mode falling edge (dret), not on resume --
    releasing it during reset would clear Debug Mode and undo the
    resethalt entry (see the header). */
/* BP-as-halt-entry state (Phase 3 fixes, 2026-12-10). A PC-match no
 * longer pauses directly in the value-change callback: that read the
 * snapshot before the NBA updates landed (the 3.4 §8 stale snapshot
 * — a register written by the immediately preceding instruction read
 * stale). Instead a match records the pending hit and deposits the
 * halt level; the core enters Debug Mode at the next decoder_trigger
 * (dpc = the matched PC — the instruction has not executed yet), and
 * the pause comes through the deferred entry-confirm path like any
 * halt, so the snapshot is read +1 ns after the entry edge. The
 * confirm reports the pause as a breakpoint (cause + hit id) only
 * when the entry's dpc equals the matched PC. dbg_suppress_pc names
 * the PC whose re-match must be ignored once: the resumed
 * instruction's fetch re-matches the same PC, and depositing a
 * second halt there would let the halt branch steal the step arming
 * (it clears dbg_step_armed) and lose the step. Cleared by the
 * resumed fetch's match, or on resume if the breakpoint was removed
 * while paused (see dbg_pause's resume path). */
static int dbg_bp_pending_slot = -1;
static int dbg_bp_pending_pc = 0;
static int dbg_bp_pending_fetch = 0; /* pending came from a fetch
 * match (speculative: a wrong-path prefetch can fetch the BP
 * address without executing it -- entry confirm auto-resumes
 * when dpc != pending pc instead of reporting a spurious halt) */
static int dbg_suppress_pc = 0;
static int dbg_suppress_fetch_pc = 0; /* fetch-match twin of
 * dbg_suppress_pc: each is consumed once by its own match path
 * after a BP-pause resume, so a loop back to the BP still hits */
static int dbg_romdep = 0;         /* +dbg_romdep: deposit the ROM image */

/* Alias-first lookup: soc_tb.<alias> (user-assigned in the
 * testbench), falling back to the pre-alias soc_tb.cpu.<legacy>
 * path so old designs keep working. */
static vpiHandle dbg_lookup_alias(const char *alias, const char *legacy)
{
    vpiHandle h = vpi_handle_by_name(alias, NULL);
    if (!h && legacy) h = vpi_handle_by_name(legacy, NULL);
    return h;
}

static void dbg_cache_handles(void)
{
    if (!h_reg_pc) h_reg_pc = dbg_lookup_alias("soc_tb.dbg_pc", "soc_tb.cpu.reg_pc");
    if (!h_clk) h_clk = vpi_handle_by_name("soc_tb.clk", NULL);
    if (!h_trap) h_trap = vpi_handle_by_name("soc_tb.trap", NULL);
    if (!h_mem_addr) h_mem_addr = dbg_lookup_alias("soc_tb.dbg_mem_addr", "soc_tb.cpu.mem_addr");
    if (!h_mem_valid) h_mem_valid = dbg_lookup_alias("soc_tb.dbg_mem_valid", "soc_tb.cpu.mem_valid");
    if (!h_mem_wstrb) h_mem_wstrb = dbg_lookup_alias("soc_tb.dbg_mem_wstrb", "soc_tb.cpu.mem_wstrb");
    if (!h_mem_wdata) h_mem_wdata = dbg_lookup_alias("soc_tb.dbg_mem_wdata", "soc_tb.cpu.mem_wdata");
    /* Optional: fetch-match breakpoint deposit (see dbg_mem_cb).
     * Absent on pre-alias designs; the reg_pc match remains. */
    if (!h_mem_instr) h_mem_instr = dbg_lookup_alias("soc_tb.dbg_mem_instr", "soc_tb.cpu.mem_instr");
    /* Phase 2 item 2.2: the halt force target is the testbench's
     * `dbg_vpi_halt_r` reg (OR'd into the core's dbg_halt_req input).
     * The O-06 scratch TB had a `reg dbg_halt_req`; the VPI test TB
     * (and the client's soc_tb.v) expose the VPI-drivable reg
     * separately, so the TB's own MMIO/trigger halt path is untouched. */
    if (!h_halt_req) h_halt_req = vpi_handle_by_name("soc_tb.dbg_vpi_halt_r", NULL);
    if (!h_count_instr) h_count_instr = dbg_lookup_alias("soc_tb.dbg_count_instr", "soc_tb.cpu.count_instr");
    /* Shim entry observation (Phase 1 core), via TB aliases. */
    if (!h_dbg_mode) h_dbg_mode = dbg_lookup_alias("soc_tb.dbg_debug_mode", "soc_tb.cpu.dbg_debug_mode");
    if (!h_dcsr_cause) h_dcsr_cause = dbg_lookup_alias("soc_tb.dbg_dcsr_cause", "soc_tb.cpu.dbg_dcsr_cause");
    if (!h_dpc) h_dpc = dbg_lookup_alias("soc_tb.dbg_dpc", "soc_tb.cpu.dbg_dpc");
    if (!h_dcsr) h_dcsr = dbg_lookup_alias("soc_tb.dbg_dcsr", "soc_tb.cpu.dbg_dcsr");
    if (!h_vpi_resume) h_vpi_resume = vpi_handle_by_name("soc_tb.resume_flag", NULL);
    if (!h_resetn) h_resetn = vpi_handle_by_name("soc_tb.resetn", NULL);
}

static int dbg_read_bp_set(void)
{
    int i, gen;
    if (!dbg_sab_present_js()) return 0;
    if (dbg_bp_present_js()) {
        gen = dbg_bp_gen_js();
        if (gen != dbg_bp_gen) {
            dbg_bp_gen = gen;
            for (i = 0; i < DBG_BP_SLOTS; i++) dbg_bp[i] = dbg_bp_read_js(i);
            DBG_PRINTF("DBG_VPI: bp table gen=%d slot0=%08x slot31=%08x\n", gen,
                       (unsigned)dbg_bp[0], (unsigned)dbg_bp[DBG_BP_SLOTS - 1]);
        }
    } else {
        /* Legacy fallback (old harnesses): ring slots [42..45]. */
        gen = dbg_ring_read_js(46);
        if (gen != dbg_bp_gen) {
            dbg_bp_gen = gen;
            for (i = 0; i < DBG_BP_SLOTS; i++)
                dbg_bp[i] = (i < 4) ? dbg_ring_read_js(42 + i) : 0;
            DBG_PRINTF("DBG_VPI: bp set (ring fallback) gen=%d [%08x %08x %08x %08x]\n", gen,
                       (unsigned)dbg_bp[0], (unsigned)dbg_bp[1],
                       (unsigned)dbg_bp[2], (unsigned)dbg_bp[3]);
        }
    }
    /* Watchpoint addr is cached too: reading the ring on every
     * mem_addr change would cost an EM_JS call per transaction. */
    dbg_wp_addr = dbg_ring_read_js(50);
    return 1;
}

/* Poke protocol (ring slots [57..63]). */
#define POKE_NONE 0
#define POKE_REG  1
#define POKE_MEM  2
#define POKE_PC   3
#define POKE_CSR  4
#define POKE_NOOP 5
#define POKE_MEMREAD 6
#define POKE_PCFORCE 7 /* deposit reg_pc with vpiForceFlag (held) */
#define POKE_PCRELEASE 8 /* release a forced reg_pc */
#define POKE_ST_IDLE 0
#define POKE_ST_OK 1
#define POKE_ST_NOTSUP 2
#define POKE_ST_REFUSED 3
#define POKE_ST_FORCEOK 4
#define POKE_ST_ERROR 5
#define RAM_SIZE 0x20000 /* 128 KB */

/* Handle caches shared by the pause snapshot and the poke path.
 * dbg_lookups counts every vpi_handle_by_name call (ring[63]). */
static int dbg_lookups = 0;
static vpiHandle dbg_reg_h[32];
static int dbg_reg_h_ok = -1; /* -1 = not attempted, 0 = failed, 1 = ok */

static vpiHandle dbg_get_reg_handle(int idx)
{
    int i;
    if (idx < 0 || idx > 31) return NULL;
    if (dbg_reg_h_ok < 0) {
        dbg_reg_h_ok = 1;
        for (i = 0; i < 32; i++) {
            char name[64];
            snprintf(name, sizeof(name), "soc_tb.cpu.cpuregs[%d]", i);
            dbg_lookups++;
            dbg_reg_h[i] = vpi_handle_by_name(name, NULL);
            if (!dbg_reg_h[i]) dbg_reg_h_ok = 0;
        }
        dbg_ring_write_js(63, dbg_lookups);
    }
    return dbg_reg_h_ok ? dbg_reg_h[idx] : NULL;
}

#define MEM_CACHE_N 16
static int mem_cache_addr[MEM_CACHE_N];
static vpiHandle mem_cache_h[MEM_CACHE_N];
static int mem_cache_next = 0;
static int mem_cache_init = 0;

static vpiHandle dbg_get_mem_handle(int byteaddr)
{
    int i, idx;
    if (!mem_cache_init) {
        for (i = 0; i < MEM_CACHE_N; i++) mem_cache_addr[i] = -1;
        mem_cache_init = 1;
    }
    for (i = 0; i < MEM_CACHE_N; i++)
        if (mem_cache_addr[i] == byteaddr) return mem_cache_h[i];
    idx = mem_cache_next;
    mem_cache_next = (mem_cache_next + 1) % MEM_CACHE_N;
    {
        char name[64];
        snprintf(name, sizeof(name), "soc_tb.memory[%d]", byteaddr >> 2);
        dbg_lookups++;
        mem_cache_h[idx] = vpi_handle_by_name(name, NULL);
        mem_cache_addr[idx] = byteaddr;
        dbg_ring_write_js(63, dbg_lookups);
    }
    return mem_cache_h[idx];
}

/* Deposit `value` into handle `h` and read it back. Try vpiNoDelay
 * first; if the readback mismatches, try vpiForceFlag, read back,
 * then release the force and read back a final time. Returns
 * POKE_ST_OK (1), POKE_ST_FORCEOK (4, force released, deposit
 * survived) or POKE_ST_ERROR (5). *readback is the final read value. */
static int dbg_deposit(vpiHandle h, int value, int *readback)
{
    s_vpi_value v;
    if (!h) return POKE_ST_ERROR;
    v.format = vpiIntVal; v.value.integer = value;
    vpi_put_value(h, &v, NULL, vpiNoDelay);
    v.format = vpiIntVal;
    vpi_get_value(h, &v);
    *readback = (int)v.value.integer;
    if (*readback == value) return POKE_ST_OK;
    DBG_PRINTF("DBG_VPI: deposit NoDelay mismatch (wrote 0x%08x read 0x%08x), trying ForceFlag\n",
               (unsigned)value, (unsigned)*readback);
    v.format = vpiIntVal; v.value.integer = value;
    vpi_put_value(h, &v, NULL, vpiForceFlag);
    v.format = vpiIntVal;
    vpi_get_value(h, &v);
    *readback = (int)v.value.integer;
    if (*readback != value) {
        v.format = vpiIntVal; v.value.integer = value;
        vpi_put_value(h, &v, NULL, vpiReleaseFlag);
        v.format = vpiIntVal;
        vpi_get_value(h, &v);
        *readback = (int)v.value.integer;
        return POKE_ST_ERROR;
    }
    v.format = vpiIntVal; v.value.integer = value;
    vpi_put_value(h, &v, NULL, vpiReleaseFlag);
    v.format = vpiIntVal;
    vpi_get_value(h, &v);
    *readback = (int)v.value.integer;
    return (*readback == value) ? POKE_ST_FORCEOK : POKE_ST_ERROR;
}

static int dbg_poke_reg(int idx, int value, int *readback)
{
    vpiHandle h;
    if (idx < 0 || idx > 31) return POKE_ST_ERROR;
    h = dbg_get_reg_handle(idx);
    if (!h) return POKE_ST_ERROR;
    return dbg_deposit(h, value, readback);
}

static int dbg_poke_mem(int byteaddr, int value, int *readback)
{
    vpiHandle h;
    if ((byteaddr & 3) != 0) return POKE_ST_ERROR; /* unaligned */
    if (byteaddr < 0 || byteaddr >= RAM_SIZE) return POKE_ST_ERROR;
    h = dbg_get_mem_handle(byteaddr);
    if (!h) return POKE_ST_ERROR;
    return dbg_deposit(h, value, readback);
}

static int dbg_read_mem(int byteaddr, int *readback)
{
    vpiHandle h;
    s_vpi_value v;
    if ((byteaddr & 3) != 0) return POKE_ST_ERROR;
    if (byteaddr < 0 || byteaddr >= RAM_SIZE) return POKE_ST_ERROR;
    h = dbg_get_mem_handle(byteaddr);
    if (!h) return POKE_ST_ERROR;
    v.format = vpiIntVal;
    vpi_get_value(h, &v);
    *readback = (int)v.value.integer;
    return POKE_ST_OK;
}

/* rom_final.asm (O-15), 54 words, assembled 2026-12-10 (Fix 1:
 * the is_step handler re-reads CMD, +8 words over the 46-word
 * original). The 10 spare words (indices 54..63) are deposited as
 * 0x00000000 (illegal) per the O-16 condition -- an uninitialized
 * spare fetch walks X words and traps only past the ROM window. */
static const int dbg_rom_image[54] = {
    0x7b241073, 0x7b002473, 0x00645413, 0x00747413,
    0xffc40413, 0x02040a63, 0x00340413, 0x04040c63,
    0x00008437, 0x7b042073, 0x00003437, 0x00842403,
    0x06040663, 0x00400413, 0x7b042073, 0x00003437,
    0x00042423, 0x0580006f, 0x00003437, 0x00842403,
    0x00040c63, 0x00400413, 0x7b042073, 0x00003437,
    0x00042423, 0x0380006f, 0x00400413, 0x7b043073,
    0x02c0006f, 0x00003437, 0x01042403, 0x00040863,
    0x00400413, 0x7b042073, 0x0140006f, 0x00003437,
    0x00140413, 0x008429a3, 0x0040006f, 0x20000437,
    0x00c42403, 0xfe040ce3, 0x00003437, 0x01442403,
    0x00040c63, 0x7b102473, 0x00440413, 0x7b141073,
    0x00003437, 0x00042a23, 0x20000437, 0x00042423,
    0x7b202473, 0x7b200073,
};

/* Deposit the ROM image (+ zero spare words) into the testbench
 * `rom` array (soc_tb.rom[i], 64 words). Called from
 * cbStartOfSimulation when +dbg_romdep=1. Each word is deposited
 * with vpiNoDelay and read back; the count of stuck words is
 * printed (gated). The TB must have skipped its $readmemh
 * (+vpi_romdep) or the file load would overwrite the deposit.
 * A deposit that does not stick (readback mismatch) is reported
 * but does not abort -- the TB's rom.hex load is the fallback. */
static void dbg_deposit_rom(void)
{
    int i, stuck = 0, failed = 0;
    for (i = 0; i < 64; i++) {
        int value = (i < 54) ? dbg_rom_image[i] : 0x00000000;
        char name[64];
        vpiHandle h;
        int readback = 0;
        snprintf(name, sizeof(name), "soc_tb.rom[%d]", i);
        dbg_lookups++;
        h = vpi_handle_by_name(name, NULL);
        if (!h) { failed++; continue; }
        {
            int st = dbg_deposit(h, value, &readback);
            if (st == POKE_ST_OK || st == POKE_ST_FORCEOK) stuck++;
            else failed++;
        }
    }
    dbg_ring_write_js(63, dbg_lookups);
    DBG_PRINTF("DBG_VPI: ROM deposit: %d/64 words stuck, %d failed\n", stuck, failed);
    if (failed > 0)
        vpi_printf("DBG_VPI: WARNING: ROM deposit failed for %d words (TB rom.hex load is the fallback)\n", failed);
}

static int dbg_probe_csr(int csraddr, int *readback)
{
    /* Phase 2 item 2.2: the shim's CSRs exist since Phase 1, so the
     * probe reads them by their real (dbg_*) names and returns
     * status=1 with the value. In O-02 the CSRs did not exist and
     * the probe honestly returned not-supported (status 2); that
     * answer is now obsolete. CSR *writes* stay not-supported:
     * dbg_dcsr is a combinational wire (a deposit would not stick),
     * and dpc/dscratch0 are only meaningful as debug-mode state.
     * dscratch1 does not exist (omitted, O-07) -> status 2. */
    const char *name = NULL, *legacy = NULL;
    vpiHandle h;
    s_vpi_value v;
    *readback = 0;
    switch (csraddr) {
    case 0x7b0: name = "soc_tb.dbg_dcsr"; legacy = "soc_tb.cpu.dbg_dcsr"; break;
    case 0x7b1: name = "soc_tb.dbg_dpc"; legacy = "soc_tb.cpu.dbg_dpc"; break;
    case 0x7b2: name = "soc_tb.dbg_dscratch0"; legacy = "soc_tb.cpu.dbg_dscratch0"; break;
    default: name = NULL; break;
    }
    if (!name) return POKE_ST_NOTSUP; /* unknown CSR address */
    dbg_lookups++;
    h = dbg_lookup_alias(name, legacy);
    dbg_ring_write_js(63, dbg_lookups);
    if (!h) return POKE_ST_NOTSUP; /* CSR does not exist: honest no */
    v.format = vpiIntVal;
    vpi_get_value(h, &v);
    *readback = (int)v.value.integer;
    return POKE_ST_OK;
}

static int dbg_poke_count = 0;

/* Apply one poke request (called from dbg_pause's wait loop, while
 * the sim is frozen inside a VPI callback). Writes status/readback,
 * bumps poke_count, sets control=2 + notify so the host's
 * waitForPoke completes, and returns to the wait loop. */
static void dbg_apply_poke(void)
{
    int req = dbg_ring_read_js(57);
    int arg1 = dbg_ring_read_js(58);
    int arg2 = dbg_ring_read_js(59);
    int status = POKE_ST_ERROR, readback = 0;
    /* h_reg_pc is resolved by dbg_cache_handles(); make sure the
     * reg cache is warm for the PC poke too. */
    dbg_cache_handles();
    switch (req) {
    case POKE_REG: status = dbg_poke_reg(arg1, arg2, &readback); break;
    case POKE_MEM: status = dbg_poke_mem(arg1, arg2, &readback); break;
    case POKE_PC:
        if (!h_reg_pc) status = POKE_ST_ERROR;
        else status = dbg_deposit(h_reg_pc, arg2, &readback);
        break;
    case POKE_CSR: status = dbg_probe_csr(arg1, &readback); break;
    case POKE_NOOP: status = POKE_ST_OK; readback = 0; break;
    case POKE_MEMREAD: status = dbg_read_mem(arg1, &readback); break;
    case POKE_PCFORCE: {
        s_vpi_value v;
        if (!h_reg_pc) { status = POKE_ST_ERROR; break; }
        v.format = vpiIntVal; v.value.integer = arg2;
        vpi_put_value(h_reg_pc, &v, NULL, vpiForceFlag);
        v.format = vpiIntVal;
        vpi_get_value(h_reg_pc, &v);
        readback = (int)v.value.integer;
        status = (readback == arg2) ? POKE_ST_OK : POKE_ST_ERROR;
        break;
    }
    case POKE_PCRELEASE: {
        s_vpi_value v;
        if (!h_reg_pc) { status = POKE_ST_ERROR; break; }
        v.format = vpiIntVal; v.value.integer = 0;
        vpi_put_value(h_reg_pc, &v, NULL, vpiReleaseFlag);
        v.format = vpiIntVal;
        vpi_get_value(h_reg_pc, &v);
        readback = (int)v.value.integer;
        status = POKE_ST_OK;
        break;
    }
    default: status = POKE_ST_ERROR; break;
    }
    dbg_ring_write_js(60, status);
    dbg_ring_write_js(61, readback);
    dbg_ring_write_js(57, 0);
    dbg_poke_count++;
    dbg_ring_write_js(62, dbg_poke_count);
    dbg_ring_write_js(0, 2);
    dbg_ring_notify_js();
    DBG_PRINTF("DBG_VPI: poke applied req=%d arg1=0x%08x arg2=0x%08x status=%d readback=0x%08x count=%d lookups=%d\n",
               req, (unsigned)arg1, (unsigned)arg2, status,
               (unsigned)readback, dbg_poke_count, dbg_lookups);
}

/* Waveform snapshot on halt (see header): flush + sidecar via
 * the main-module export, then transfer prefix+sidecar to the
 * main thread. Every pause cause except step-complete; the
 * checkbox flag is the host's opt-in. Failure is an honest note
 * event, never a blocked or failed pause. */
static void dbg_fst_snapshot_on_pause(int cause, int seq, unsigned long long halt_time_ps, int force)
{
    unsigned long long end_time_ps = 0;
    char dump_path[256];
    int rc;

    /* force: explicit host request at the current pause (checkbox
     * enabled while paused) — snapshot even a step-complete pause
     * and regardless of the opt-in flag the host just set. */
    if (!force && cause == CAUSE_STEP) return;
    if (!force && !dbg_fstsnap_enabled_js()) return;
    dump_path[0] = '\0';
    rc = what_fst_snapshot("/dump.fst.geom", &end_time_ps,
                           dump_path, (int)sizeof(dump_path));
    if (rc != 0) {
        dbg_fst_note_js(rc);
        DBG_PRINTF("DBG_VPI: fst snapshot unavailable rc=%d cause=%d seq=%d\n",
                   rc, cause, seq);
        return;
    }
    if (dump_path[0] == '\0') strcpy(dump_path, "/dump.fst");
    /* MEMFS paths are absolute in the worker; the writer was
     * given the $dumpfile name as-is, usually relative. */
    {
        char abs_path[264];
        const char *use_path = dump_path;
        if (dump_path[0] != '/') {
            snprintf(abs_path, sizeof(abs_path), "/%s", dump_path);
            use_path = abs_path;
        }
        dbg_fst_snapshot_js(cause, seq, (double)halt_time_ps,
                            (double)end_time_ps,
                            (int)(long)use_path, (int)(long)"/dump.fst.geom");
    }
    DBG_PRINTF("DBG_VPI: fst snapshot cause=%d seq=%d halt=%llu end=%llu path=%s\n",
               cause, seq, halt_time_ps, end_time_ps, dump_path);
}

/* Pause the sim with a cause. Writes the full snapshot (O-07 slots
 * [2..38] + [55] count_instr), then control=2 last, notifies, and
 * blocks until the host sets control to 1 (resume) or 3 (abort).
 * Returns 1 on resume, 0 on abort (caller must not re-arm), -1 if no
 * SAB (no-op pause: returns immediately as if resumed).
 *   pc_override >= 0: report this PC in ring[3] instead of reg_pc.
 *     A debug-mode entry pause reports dpc (reg_pc is the ROM address
 *     then, not the stop PC).
 *   entry_pause: this pause is a debug-mode entry pause (the core is
 *     parked in the ROM). On resume the module forces the testbench
 *     resume_flag (0x2000000c, the ROM's poll target) to 1 so the
 *     park loop exits, and releases dbg_halt_req (force 0 + release)
 *     so the dret resume does not re-halt at the next fetch boundary.
 *   shim_cause: the shim's dcsr.cause for an entry pause (0 for a
 *     non-entry pause). When it is 5 (resethaltreq) the halt release
 *     is DEFERRED to the debug-mode falling edge (see the header):
 *     the entry pause happens during reset, and releasing the level
 *     on resume would let the core's reset block clear Debug Mode.
 * On resume it also re-reads the BP set if the generation changed
 * and consumes a stale halt request (satisfied by this pause). */
static int dbg_pause(int cause, int hitid, int pc_override, int entry_pause, int shim_cause)
{
    s_vpi_time t;
    int pc = 0, cmd;
    int i;

    if (!dbg_sab_present_js()) return -1;

    /* Refusal rule (O-02/O-03): a poke request already pending at
     * pause entry was issued while the sim was RUNNING (the host
     * only issues pokes after observing a pause). Refuse it: never
     * applied, status=3 for the host to read at this pause. */
    if (dbg_ring_read_js(57) != 0) {
        int stale_req = dbg_ring_read_js(57);
        dbg_ring_write_js(60, POKE_ST_REFUSED);
        dbg_ring_write_js(57, 0);
        DBG_PRINTF("DBG_VPI: poke refused (issued while running), req was %d\n", stale_req);
    }

    dbg_cache_handles();
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (pc_override >= 0) {
        pc = pc_override;
    } else if (h_reg_pc) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_reg_pc, &v);
        pc = (int)v.value.integer;
    }
    dbg_pause_count++;
    dbg_wall_write_js();
    dbg_ring_write_js(2, (int)t.low);
    dbg_ring_write_js(3, pc);
    dbg_ring_write_js(39, cause);
    dbg_ring_write_js(40, hitid);
    if (h_count_instr) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_count_instr, &v);
        dbg_ring_write_js(55, (int)v.value.integer);
    }
    {
        /* Shared reg cache (also used by the poke path). */
        for (i = 0; i < 32; i++) {
            vpiHandle h = dbg_get_reg_handle(i);
            if (!h) break;
            {
                s_vpi_value rv; rv.format = vpiIntVal;
                vpi_get_value(h, &rv);
                dbg_ring_write_js(7 + i, (int)rv.value.integer);
            }
        }
    }
    /* Baseline the halt counter at publish: requests up to here
     * are satisfied by this pause; a later increment (Halt tapped
     * right after Resume, before the resume path below runs)
     * stays outstanding and the watchdog deposits it. */
    if (dbg_sab_present_js()) {
        dbg_halt_baseline = dbg_ring_read_js(41);
        dbg_ring_write_js(54, dbg_halt_baseline);
    }
    dbg_ring_write_js(4, dbg_pause_count);
    dbg_last_pause_cause = cause;
    dbg_last_pause_halt_ps =
        ((unsigned long long)(unsigned)t.high << 32) | (unsigned)t.low;
    /* Waveform snapshot before the host observes the pause, so
     * the wave refresh and the pause land together. */
    dbg_fst_snapshot_on_pause(cause, dbg_pause_count,
        dbg_last_pause_halt_ps, 0);
    dbg_ring_write_js(0, 2);
    dbg_ring_notify_js();
    DBG_PRINTF("DBG_VPI: paused cause=%d hit=%d time=%u pc=0x%08x seq=%d\n",
               cause, hitid, (unsigned)t.low, (unsigned)pc, dbg_pause_count);

    /* Wait loop: cmd==5 is a poke request (applied while frozen,
     * then re-block); cmd==1/0 resumes; cmd==3 aborts. */
    for (;;) {
        cmd = dbg_wait_js();

        vpi_get_time(NULL, &t);
        DBG_PRINTF("DBG_VPI: wait returned cmd=%d, time now=%u\n",
                   cmd, (unsigned)t.low);

        if (cmd == 5) {
            dbg_apply_poke();
            continue;
        }
        if (cmd == 6) {
            /* Immediate waveform snapshot for THIS pause (host
             * enabled the checkbox while paused; options SAB
             * request counter). Then re-block, still paused. */
            dbg_fst_snapshot_on_pause(dbg_last_pause_cause,
                                      dbg_pause_count,
                                      dbg_last_pause_halt_ps, 1);
            continue;
        }
        break;
    }

    if (cmd == 3) {
        dbg_abort_requested = 1;
        DBG_PRINTF("DBG_VPI: ABORT received, finishing simulation\n");
        vpi_control(vpiFinish);
        return 0;
    }
    if (cmd == 4) {
        /* Terminal report landed while paused (should not happen —
         * the sim is frozen — but be safe: do not re-arm). */
        return 0;
    }

    /* RESUME (cmd 1, or 0 if the wait was somehow skipped). */
    dbg_read_bp_set();
    /* BP-pause resume: if the breakpoint whose re-match is suppressed
     * was removed while paused, the resumed fetch cannot match, so
     * clear the suppression (otherwise a later hit at the same PC
     * would be wrongly suppressed once). */
    if (dbg_suppress_pc != 0 || dbg_suppress_fetch_pc != 0) {
        int still_armed = 0;
        int sup = dbg_suppress_pc ? dbg_suppress_pc : dbg_suppress_fetch_pc;
        for (i = 0; i < DBG_BP_SLOTS; i++) if (dbg_bp[i] == sup) still_armed = 1;
        if (!still_armed) { dbg_suppress_pc = 0; dbg_suppress_fetch_pc = 0; }
    }
    /* No stale-halt consume on resume: the counter was baselined
     * at publish, so a sequence past it is a halt requested after
     * the publish (e.g. tapped right after Resume) and must land
     * via the watchdog, not be swallowed here. */
    /* Debug-mode entry pause: release the halt level and wake the
     * parked ROM. The release must happen while the sim is still
     * blocked (here) -- after the dret the core samples the level at
     * the next fetch boundary, and a still-held level would re-halt
     * at once. The resume_flag force persists (vpiForceFlag) until
     * the debug-mode falling edge releases it; the ROM's next poll
     * load reads it and exits. */
    if (entry_pause) {
        if (dbg_halt_deposited && h_halt_req) {
            if (shim_cause == 5) {
                /* Resethaltreq: this pause happens during reset, and
                 * the core's reset block re-samples the level every
                 * cycle while resetn==0 -- releasing here would clear
                 * Debug Mode and undo the entry. Defer the release to
                 * the debug-mode falling edge (the dret), which is
                 * after reset release and still before the next fetch
                 * boundary. */
                dbg_halt_release_pending = 1;
                DBG_PRINTF("DBG_VPI: resethalt entry: halt release deferred to dret (level held through reset)\n");
            } else {
                s_vpi_value v; v.format = vpiIntVal; v.value.integer = 0;
                vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
                v.format = vpiIntVal; v.value.integer = 0;
                vpi_put_value(h_halt_req, &v, NULL, vpiReleaseFlag);
                dbg_halt_deposited = 0;
                DBG_PRINTF("DBG_VPI: dbg_vpi_halt_r released to 0 on resume\n");
            }
        }
        if (h_vpi_resume) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
            vpi_put_value(h_vpi_resume, &v, NULL, vpiForceFlag);
            DBG_PRINTF("DBG_VPI: resume_flag forced to 1 on resume\n");
        }
    }
    return 1;
}

/* Terminal report: sim is ending (DONE / TIMEOUT / TRAP / ABORT).
 * Writes cause + control=4 + notify; never blocks. Called eagerly
 * from the trap/DONE watchers and as a backstop from
 * cbEndOfSimulation (TIMEOUT has no eager signal). */
static void dbg_report_finished(int cause)
{
    s_vpi_time t;
    int pc = 0;
    if (!dbg_sab_present_js()) return;
    dbg_cache_handles();
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (h_reg_pc) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_reg_pc, &v);
        pc = (int)v.value.integer;
    }
    dbg_ring_write_js(2, (int)t.low);
    dbg_ring_write_js(3, pc);
    dbg_ring_write_js(39, cause);
    dbg_ring_write_js(40, -1);
    dbg_ring_write_js(53, (dbg_done_seen ? 1 : 0) | (dbg_trap_seen ? 2 : 0));
    dbg_ring_write_js(0, 4);
    dbg_ring_notify_js();
    DBG_PRINTF("DBG_VPI: finished cause=%d time=%u pc=0x%08x\n",
               cause, (unsigned)t.low, (unsigned)pc);
}

/* ---- callbacks ---- */

static PLI_INT32 dbg_start_cb(p_cb_data cb);
static void dbg_register_watchers(void);

static PLI_INT32 dbg_start_cb(p_cb_data cb)
{
    s_vpi_time t;
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    DBG_PRINTF("DBG_VPI: start of simulation, mode=%d, time=%u\n",
               dbg_mode, (unsigned)t.low);
    /* Handles are resolved and value-change callbacks registered
     * HERE, not in dbg_startup: at startup-routine time the design
     * hierarchy is not yet resolvable via vpi_handle_by_name
     * (hist run showed 0 callback invocations when registered in
     * dbg_startup). At cbStartOfSimulation the design exists. */
    dbg_register_watchers();
    /* Resethaltreq (O-04 open question, settled here): the host set
     * ring[41] before callMain. Deposit the halt level now -- before
     * the first clock edge and before the TB releases reset (cycle
     * 10) -- so the core's reset block samples it and enters Debug
     * Mode with cause=5, dpc=PROGADDR_RESET, first fetch to the ROM.
     * The request is consumed here (ring[41] cleared); the watchdog
     * never sees it. */
    if (dbg_sab_present_js() && dbg_ring_read_js(41) != 0) {
        dbg_ring_write_js(47, 0);
        dbg_wall_write_halt_js();
        dbg_halt_baseline = dbg_ring_read_js(41);
        dbg_ring_write_js(54, dbg_halt_baseline);
        if (h_halt_req && !dbg_halt_deposited) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
            vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
            dbg_halt_deposited = 1;
            DBG_PRINTF("DBG_VPI: resethaltreq deposited at start of simulation (ring[41] was set)\n");
        }
    }
    /* ROM deposit experiment (+dbg_romdep=1): write the rom_final
     * image into the testbench `rom` array now (the TB skipped its
     * $readmemh). The deposit happens before any clock edge, so no
     * ROM fetch can precede it. */
    if (dbg_romdep) dbg_deposit_rom();
    return 0;
}

/* reg_pc value change: hist counting, or the run-until-PC breakpoint
 * watch. Fires on EVERY pc change (every instruction); the compare is
 * up to 32 integer compares against the cached set (empty slots are
 * 0 and pc is never 0 at a fetch boundary that matters -- a match
 * requires dbg_bp[i] != 0). Never an array-level
 * callback on memory[] (VPI grill O-6). */
static PLI_INT32 dbg_pc_cb(p_cb_data cb)
{
    int pc = 0, i;
    if (cb->value) pc = (int)cb->value->value.integer;
    else if (h_reg_pc) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_reg_pc, &v);
        pc = (int)v.value.integer;
    }

    if (dbg_mode == MODE_HIST) {
        hist_pc_calls++;
        for (i = 0; i < hist_n; i++) {
            if (hist_pc[i] == pc) { hist_count[i]++; return 0; }
        }
        if (hist_n < HIST_MAX) {
            hist_pc[hist_n] = pc;
            hist_count[hist_n] = 1;
            hist_n++;
        }
        return 0;
    }

    /* Interactive modes: breakpoint match? A match deposits the halt
     * level and records the pending hit; the pause comes through the
     * deferred entry-confirm path (see the statics above) — never a
     * direct pause here, which would read the snapshot before the
     * NBA updates land (3.4 §8 stale snapshot). */
    for (i = 0; i < DBG_BP_SLOTS; i++) {
        if (dbg_bp[i] != 0 && pc == dbg_bp[i]) {
            if (dbg_suppress_pc != 0 && pc == dbg_suppress_pc) {
                /* The resumed instruction's fetch re-matches the BP
                 * PC: ignore it once (a second halt deposit here
                 * would let the halt branch steal the step arming
                 * and clear dbg_step_armed), then re-arm. */
                dbg_suppress_pc = 0;
                DBG_PRINTF("DBG_VPI: pc match 0x%08x suppressed (first fetch after a BP-pause resume)\n", (unsigned)pc);
                return 0;
            }
            if (!(dbg_bp_pending_slot >= 0 && dbg_bp_pending_pc == pc))
                dbg_bp_pending_fetch = 0;
            dbg_bp_pending_slot = i;
            dbg_bp_pending_pc = pc;
            if (h_halt_req == NULL) dbg_cache_handles();
            if (h_halt_req && !dbg_halt_deposited) {
                s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
                vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
                dbg_halt_deposited = 1;
                DBG_PRINTF("DBG_VPI: pc match 0x%08x (slot %d): halt deposited, entry will pause\n", (unsigned)pc, i);
            }
            return 0;
        }
    }
    return 0;
}

/* mem_addr value change: candidate detection only. The addr arrives
 * free in cb->value, so almost every firing (instruction fetches in
 * RAM range) returns after one integer compare. For a candidate
 * (DONE register or watchpoint addr) the transaction is confirmed in
 * a cbAfterDelay callback 1000 ps later: reading mem_valid /
 * mem_wstrb in THIS callback races the same-timestep NBA updates
 * (measured: valid=0 wstrb=0 for a real DONE write), and a
 * cbReadWriteSynch armed mid-sim from a value-change callback never
 * fires in this Icarus build (tried: current time and +1000 ps —
 * the S5 RWS diagnostics only ever fired when armed at startup for
 * a future time). The delay callback runs mid-cycle, after the edge-N
 * NBA updates are applied and before the testbench samples the
 * transaction at the next posedge (+10 ns), so mem_valid/wstrb still
 * hold the transaction's values. */
static int confirm_pending = 0;
static int confirm_addr = 0;
static unsigned confirm_armed_at = 0;

static PLI_INT32 dbg_confirm_cb(p_cb_data cb)
{
    int valid = 0, wstrb = 0;
    s_vpi_time t;
    int addr = confirm_addr;
    confirm_pending = 0;
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (h_mem_valid) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_valid, &v);
        valid = (int)v.value.integer;
    }
    if (h_mem_wstrb) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_wstrb, &v);
        wstrb = (int)v.value.integer;
    }
    DBG_PRINTF("DBG_VPI: confirm addr=0x%08x valid=%d wstrb=%d armed_at=%u now=%u\n",
               (unsigned)addr, valid, wstrb, confirm_armed_at, (unsigned)t.low);
    if (!valid || (wstrb & 1) == 0) {
        DBG_PRINTF("DBG_VPI: confirm rejected addr=0x%08x (not a write transaction)\n",
                   (unsigned)addr);
        return 0;
    }
    if (addr == 0x20000000) {
        /* DONE register write: the testbench $finishes on the next
         * posedge. Report eagerly; do NOT block. */
        dbg_done_seen = 1;
        dbg_report_finished(CAUSE_DONE);
        return 0;
    }
    /* Write watchpoint hit (WP-as-halt-entry): record the hit,
     * deposit the halt level, and let the core retire the store
     * and enter Debug Mode at the next fetch boundary; the
     * entry confirm reports the pause as cause 8 with dpc at
     * the next instruction. If the core is already in Debug
     * Mode (a ROM store to the watched address) no new entry
     * can occur, so pause directly as the old freeze did. */
    if (h_mem_wdata) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_wdata, &v);
        dbg_ring_write_js(51, (int)v.value.integer);
    }
    dbg_ring_write_js(52, addr);
    dbg_cache_handles();
    {
        int in_debug = 0;
        if (h_dbg_mode) {
            s_vpi_value v; v.format = vpiIntVal;
            vpi_get_value(h_dbg_mode, &v);
            in_debug = (int)v.value.integer == 1;
        }
        if (in_debug || !h_halt_req) {
            DBG_PRINTF("DBG_VPI: watchpoint hit addr=0x%08x in debug mode (or no halt handle): direct pause\n",
                       (unsigned)addr);
            dbg_pause(CAUSE_WP, -1, -1, 0, 0);
            return 0;
        }
    }
    dbg_wp_pending = 1;
    if (!dbg_halt_deposited) {
        s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
        vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
        dbg_halt_deposited = 1;
    }
    DBG_PRINTF("DBG_VPI: watchpoint hit addr=0x%08x: halt deposited, entry will pause\n",
               (unsigned)addr);
    return 0;
}

static void dbg_arm_confirm(void)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = 1000; /* 1 ns after the candidate: mid-cycle */
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_confirm_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
    confirm_pending = 1;
}

/* Fetch-match breakpoint deposit (multi-file test, 2026-12-11).
 * The reg_pc match alone is too late for a sequential instruction:
 * reg_pc changes to the BP address as the instruction starts, the
 * halt level is deposited during its execution, and the shim's
 * DEFER entry completes it -- dpc = BP+4, cause halt, the BP
 * instruction already executed and the hit unclassified (measured:
 * compute.c:11 / extra.c:6 pauses at BP+4 cause 2; call-target BPs
 * like fib masked it because the fetch boundary is longer).
 * Matching the instruction FETCH (mem_addr == BP with mem_instr)
 * deposits the halt while the previous instruction completes, so
 * entry dpc = BP address exactly. Fetch is speculative (wrong-path
 * prefetch of a taken branch's fall-through), so the pending hit
 * is marked fetch-sourced and entry confirm auto-resumes when
 * dpc != pending pc. Requires the dbg_mem_instr alias (optional);
 * without it the reg_pc match remains as before. */
static int fetch_confirm_pending = 0;
static int fetch_confirm_addr = 0;
static int fetch_confirm_slot = -1;

static PLI_INT32 dbg_fetch_confirm_cb(p_cb_data cb)
{
    int valid = 0, instr = 0, addr = fetch_confirm_addr, slot = fetch_confirm_slot;
    fetch_confirm_pending = 0;
    fetch_confirm_slot = -1;
    if (h_mem_valid) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_valid, &v);
        valid = (int)v.value.integer;
    }
    if (h_mem_instr) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_instr, &v);
        instr = (int)v.value.integer;
    }
    if (!valid || !instr) return 0; /* data access to the BP address */
    if (dbg_suppress_fetch_pc != 0 && addr == dbg_suppress_fetch_pc) {
        dbg_suppress_fetch_pc = 0;
        DBG_PRINTF("DBG_VPI: fetch match 0x%08x suppressed (first fetch after a BP-pause resume)\n",
                   (unsigned)addr);
        return 0;
    }
    if (dbg_bp_pending_slot >= 0 && dbg_bp_pending_pc == addr) return 0;
    dbg_bp_pending_slot = slot;
    dbg_bp_pending_pc = addr;
    dbg_bp_pending_fetch = 1;
    if (h_halt_req == NULL) dbg_cache_handles();
    if (h_halt_req && !dbg_halt_deposited) {
        s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
        vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
        dbg_halt_deposited = 1;
        DBG_PRINTF("DBG_VPI: fetch match 0x%08x (slot %d): halt deposited, entry will pause\n",
                   (unsigned)addr, slot);
    }
    return 0;
}

static void dbg_arm_fetch_confirm(int addr, int slot)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = 1000; /* 1 ns after the candidate: mid-cycle */
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_fetch_confirm_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
    fetch_confirm_pending = 1;
    fetch_confirm_addr = addr;
    fetch_confirm_slot = slot;
}

static PLI_INT32 dbg_mem_cb(p_cb_data cb)
{
    int addr = 0;
    s_vpi_time t;
    if (cb->value) addr = (int)cb->value->value.integer;
    else if (h_mem_addr) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_mem_addr, &v);
        addr = (int)v.value.integer;
    }

    if (dbg_mode == MODE_HIST) {
        hist_mem_calls++;
        return 0;
    }

    if (h_mem_instr && !fetch_confirm_pending) {
        int i;
        for (i = 0; i < DBG_BP_SLOTS; i++) {
            if (dbg_bp[i] != 0 && addr == dbg_bp[i]) {
                dbg_arm_fetch_confirm(addr, i);
                break;
            }
        }
    }

    if (addr == 0x20000000 || (dbg_wp_addr > 0 && addr == dbg_wp_addr)) {
        /* Candidate: confirm 1 ns later (see above). */
        t.type = vpiSimTime;
        vpi_get_time(NULL, &t);
        confirm_addr = addr;
        DBG_PRINTF("DBG_VPI: mem-cb candidate addr=0x%08x at time=%u, arming confirm\n",
                   (unsigned)addr, (unsigned)t.low);
        if (!confirm_pending) {
            confirm_armed_at = (unsigned)t.low;
            dbg_arm_confirm();
        } else {
            DBG_PRINTF("DBG_VPI: mem-cb candidate addr=0x%08x coalesced (confirm already pending)\n",
                       (unsigned)addr);
        }
    }
    return 0;
}

/* trap value change: eager TRAP report; do NOT block (the testbench
 * $finishes on the next posedge). */
static PLI_INT32 dbg_trap_cb(p_cb_data cb)
{
    int val = 0;
    if (cb->value) val = (int)cb->value->value.integer;
    if (val == 1 && !dbg_trap_seen) {
        dbg_trap_seen = 1;
        dbg_report_finished(CAUSE_TRAP);
    }
    return 0;
}

/* Mechanism (a) carrier: cbValueChange on soc_tb.clk. On each posedge,
 * read ring[41]; on first sight of a halt request, record the
 * observation time (sim + wall), clear the request, and deposit
 * dbg_halt_req=1 (force). The cbValueChange on dbg_halt_req then
 * fires and pauses. The deposit is the only bridge from the ring into
 * the sim: the host has no other path to a sim signal while the sim
 * runs, and the module has no executing code between callbacks. */
static PLI_INT32 dbg_clk_cb(p_cb_data cb)
{
    int clk = 0;
    s_vpi_time t;
    if (cb->value) clk = (int)cb->value->value.integer;
    if (clk != 1) return 0; /* posedge only: halves the EM_JS reads */
    if (!dbg_sab_present_js()) return 0;
    if (dbg_ring_read_js(41) == dbg_halt_baseline) return 0;
    /* First sight of an outstanding request. */
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    dbg_ring_write_js(47, (int)t.low);
    dbg_wall_write_halt_js();
    dbg_halt_baseline = dbg_ring_read_js(41);
    dbg_ring_write_js(54, dbg_halt_baseline);
    if (h_halt_req && !dbg_halt_deposited) {
        s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
        vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
        dbg_halt_deposited = 1;
        DBG_PRINTF("DBG_VPI: carrier saw halt_req at time=%u, deposited dbg_vpi_halt_r=1\n",
                   (unsigned)t.low);
    }
    return 0;
}

/* Phase 2 item 2.2: the O-06 (a) observation callback
 * (cbValueChange on the halt request, pausing at once) is RETIRED.
 * It paused before the core had entered Debug Mode, so dpc was not
 * yet valid and the pause PC was the deposit-time reg_pc, not the
 * stop PC. The pause trigger in every mode is now the debug-mode
 * entry callback below (dbg_dbgmode_cb + 1 ns confirm), which reads
 * dcsr_cause/dpc after the entry's NBA updates have settled. The
 * (a) *delivery* path (the clk carrier depositing into
 * dbg_vpi_halt_r) is kept as mode halt_a. */

/* Shim entry observation (Phase 2 item 2.2): cbValueChange on
 * soc_tb.cpu.dbg_debug_mode. Rising edge: the core has entered
 * Debug Mode (dpc valid); arm the +1000 ps confirm, which reads
 * dcsr_cause/dpc and pauses with the mapped cause. The confirm is
 * the O-06 sibling-signal race fix: dpc/dcsr_cause are updated by
 * the same sequential block as dbg_debug_mode, so reading them in
 * THIS callback can see the pre-entry values; 1 ns later (mid-cycle,
 * after the edge-N NBA updates) they are settled, and the core is
 * still in the ROM park loop (the first ROM fetch takes ~7 cycles),
 * so the pause at entry+1 ns loses nothing.
 * Falling edge: the core left Debug Mode (dret exit). Force the
 * resume flag back to 0 + release, so the next halt parks again
 * (the flag is only read by the ROM poll loop, which already exited
 * before the dret).
 *
 * Reset-block glitch (2026-12-10, found by the ebreak probe): the
 * core's reset branch does "dbg_debug_mode <= 0" then, when the halt
 * level is held, "dbg_debug_mode <= 1" in the SAME always block at
 * the SAME edge. Icarus's VPI value-change callbacks observe the
 * intermediate 0: the module sees a fall AND a rise at that edge,
 * although the signal never actually left Debug Mode (the TB's
 * posedge entry detector sees no second entry). Acting on the fall
 * immediately would release the resume flag while the ROM still
 * needs it (flag=1 from the resume), and the spurious rise would
 * arm a second entry confirm -> a phantom pause at pc=0. So the
 * falling edge is DEBOUNCED: it arms a +1 ns fall confirm that acts
 * only if debug_mode is still 0, and the entry confirm skips a
 * pause whose rise follows a fall by <= 2 ns (same edge). A real
 * re-entry needs a fetch+decode after the dret (>= 2 cycles =
 * 20000 ps), and a real reset-clear re-halt is >= 10 cycles after
 * the fall, so the 2 ns window cannot swallow a genuine entry. */
static PLI_INT32 dbg_entry_confirm_cb(p_cb_data cb);
static int dbg_entry_confirm_pending = 0;
static PLI_INT32 dbg_fall_confirm_cb(p_cb_data cb);
static int dbg_fall_confirm_pending = 0;
/* Time (ps) of the most recent 1 -> 0 fall of dbg_debug_mode, and
 * whether any fall has been seen yet. Used by the entry confirm to
 * recognise the reset-block glitch (fall and rise at the same edge). */
static unsigned dbg_last_fall_timePs = 0;
static int dbg_fall_seen = 0;

static void dbg_arm_fall_confirm(void)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = 1000; /* 1 ns after the falling edge: mid-cycle */
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_fall_confirm_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
    dbg_fall_confirm_pending = 1;
}

/* Fall confirm: act on a debug-mode exit only if the signal is
 * STILL 0 one ns after the falling edge. A reset-block glitch
 * (intermediate 0 in the same always block) is back to 1 by then
 * and is ignored, so the resume flag is not released while the ROM
 * still needs it. */
static PLI_INT32 dbg_fall_confirm_cb(p_cb_data cb)
{
    int mode = 0;
    dbg_fall_confirm_pending = 0;
    dbg_cache_handles();
    if (h_dbg_mode) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_dbg_mode, &v);
        mode = (int)v.value.integer;
    }
    if (mode != 0) {
        DBG_PRINTF("DBG_VPI: fall confirm: debug_mode back to 1 (reset-block glitch), no action\n");
        return 0;
    }
    /* Genuine exit (dret, or a reset that clears Debug Mode): the
     * ROM has exited, so the resume flag must go back to 0 for the
     * next halt. Release the force so the testbench reg is undriven
     * until the next resume. */
    if (h_vpi_resume) {
        s_vpi_value v; v.format = vpiIntVal; v.value.integer = 0;
        vpi_put_value(h_vpi_resume, &v, NULL, vpiForceFlag);
        v.format = vpiIntVal; v.value.integer = 0;
        vpi_put_value(h_vpi_resume, &v, NULL, vpiReleaseFlag);
        DBG_PRINTF("DBG_VPI: debug_mode fell, resume_flag released to 0\n");
    }
    /* Deferred resethalt release: a cause-5 entry keeps the halt
     * level held through reset release; release it here, on the
     * dret exit -- still before the next fetch boundary, so the
     * core does not re-halt. Only when resetn==1: a fall with
     * resetn==0 is a reset-clear, and the level must stay held
     * so the core re-halts after reset release (O-04). If the
     * resetn handle is missing, release anyway (the dret case is
     * the common one; the TB always has resetn). */
    if (dbg_halt_release_pending && dbg_halt_deposited && h_halt_req) {
        int rn = 1;
        if (h_resetn) {
            s_vpi_value rv; rv.format = vpiIntVal;
            vpi_get_value(h_resetn, &rv);
            rn = (int)rv.value.integer;
        }
        if (rn) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 0;
            vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
            v.format = vpiIntVal; v.value.integer = 0;
            vpi_put_value(h_halt_req, &v, NULL, vpiReleaseFlag);
            dbg_halt_deposited = 0;
            dbg_halt_release_pending = 0;
            DBG_PRINTF("DBG_VPI: deferred halt release on dret (resethalt entry done)\n");
        } else {
            DBG_PRINTF("DBG_VPI: debug_mode fell on reset-clear, halt level stays held\n");
        }
    }
    return 0;
}

static void dbg_arm_entry_confirm(void)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = 1000; /* 1 ns after the entry edge: mid-cycle */
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_entry_confirm_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
    dbg_entry_confirm_pending = 1;
}

static PLI_INT32 dbg_entry_confirm_cb(p_cb_data cb)
{
    int cause_code = 0, dpc = 0, cause = CAUSE_HALT, hitid = -1;
    s_vpi_time t;
    dbg_entry_confirm_pending = 0;
    dbg_cache_handles();
    t.type = vpiSimTime;
    vpi_get_time(NULL, &t);
    if (h_dcsr_cause) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_dcsr_cause, &v);
        cause_code = (int)v.value.integer;
    }
    if (h_dpc) {
        s_vpi_value v; v.format = vpiIntVal;
        vpi_get_value(h_dpc, &v);
        dpc = (int)v.value.integer;
    }
    /* Map the shim's dcsr.cause onto the O-06 cause field. */
    switch (cause_code) {
    case 1: cause = CAUSE_BP; break;   /* ebreak (patched or literal) */
    case 3: cause = CAUSE_HALT; break; /* halt request */
    case 4: cause = CAUSE_STEP; break; /* step complete */
    case 5: cause = CAUSE_HALT; break; /* resethaltreq (host knows) */
    default:
        DBG_PRINTF("DBG_VPI: entry confirm: unexpected dcsr.cause=%d at time=%u (treating as halt)\n",
                   cause_code, (unsigned)t.low);
        cause = CAUSE_HALT;
        break;
    }
    /* BP-as-halt-entry (Phase 3 fixes): if a PC-match deposited this
     * halt and the entry's dpc is the matched PC, report the pause as
     * a breakpoint hit (the same cause + hit id the direct pause used
     * to report). A mismatch means the entry belongs to an earlier
     * halt (e.g. a watchdog halt already held when the match fired);
     * the pending hit is dropped and the matched PC re-matches on a
     * later fetch. Consumed in all paths, including the glitch skip
     * below. */
    /* WP-as-halt-entry: a confirmed watchpoint hit owed this
     * entry. It wins over a breakpoint pending at the same dpc
     * (the store retired, then the next fetch matched): the BP
     * is not suppressed, so it re-matches on the resume fetch
     * and pauses then -- both hits are reported, in order.
     * Only a halt entry (shim cause 3) can be the watchpoint's;
     * an ebreak/step entry in between is reported as itself and
     * the pending hit is dropped (ring[51]/[52] still hold it).
     * Consumed in all paths, including the glitch skip below. */
    if (dbg_wp_pending && cause_code == 3) {
        cause = CAUSE_WP;
        hitid = -1;
    } else if (dbg_bp_pending_slot >= 0 && dpc == dbg_bp_pending_pc) {
        cause = CAUSE_BP;
        hitid = dbg_bp_pending_slot;
    }
    /* Wrong-path fetch match: the BP address was prefetched but
     * not executed (taken branch fall-through). The entry is ours
     * alone (no watchpoint, no host halt request), so do not
     * report a pause: release the halt level and wake the ROM
     * park loop; the core dret-resumes at dpc and runs on. The
     * BP stays armed and hits when actually executed. */
    if (cause != CAUSE_BP && dbg_bp_pending_fetch &&
        dbg_bp_pending_slot >= 0 && dpc != dbg_bp_pending_pc &&
        cause_code == 3 && !dbg_wp_pending &&
        !(dbg_sab_present_js() &&
          dbg_ring_read_js(41) != dbg_halt_baseline)) {
        DBG_PRINTF("DBG_VPI: fetch match 0x%08x wrong-path (dpc=0x%08x): auto-resume, no pause\n",
                   (unsigned)dbg_bp_pending_pc, (unsigned)dpc);
        dbg_wp_pending = 0;
        dbg_bp_pending_slot = -1;
        dbg_bp_pending_pc = 0;
        dbg_bp_pending_fetch = 0;
        if (dbg_halt_deposited && h_halt_req) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 0;
            vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
            vpi_put_value(h_halt_req, &v, NULL, vpiReleaseFlag);
            dbg_halt_deposited = 0;
        }
        if (h_vpi_resume) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
            vpi_put_value(h_vpi_resume, &v, NULL, vpiForceFlag);
        }
        return 0;
    }
    dbg_wp_pending = 0;
    dbg_bp_pending_slot = -1;
    dbg_bp_pending_pc = 0;
    dbg_bp_pending_fetch = 0;
    /* Reset-block glitch guard: if a 1 -> 0 fall was observed within
     * 2 ns of now, this rise is the intermediate-0 artefact of the
     * reset branch (fall and rise at the same edge), not a genuine
     * re-entry. Skip the pause. A genuine re-entry is >= 2 cycles
     * (20000 ps) after the exit that preceded it. */
    if (dbg_fall_seen && (unsigned)(t.low - dbg_last_fall_timePs) <= 2000) {
        DBG_PRINTF("DBG_VPI: entry confirm: rise %u ps after a fall (same edge, reset-block glitch), skipping pause\n",
                   (unsigned)(t.low - dbg_last_fall_timePs));
        return 0;
    }
    /* Arm the one-shot suppression for the resumed fetch (only when
     * the pause is actually reported). */
    if (hitid >= 0) { dbg_suppress_pc = dpc; dbg_suppress_fetch_pc = dpc; }
    DBG_PRINTF("DBG_VPI: debug-mode entry confirmed cause=%d (shim %d) dpc=0x%08x time=%u hit=%d\n",
               cause, cause_code, (unsigned)dpc, (unsigned)t.low, hitid);
    dbg_pause(cause, hitid, dpc, 1, cause_code);
    return 0;
}

static PLI_INT32 dbg_dbgmode_cb(p_cb_data cb)
{
    int val = 0;
    /* Track the previous value: the first firing is the X -> 0
     * reset transition, not a real exit -- only a 1 -> 0 fall
     * releases the resume flag. */
    static int dbg_prev_mode = -1;
    if (cb->value) val = (int)cb->value->value.integer;
    if (val == 1) {
        dbg_prev_mode = 1;
        if (!dbg_entry_confirm_pending) dbg_arm_entry_confirm();
    } else if (dbg_prev_mode == 1) {
        dbg_prev_mode = 0;
        /* Record the fall and debounce it: the reset block can
         * produce an intermediate 0 at the same edge it re-asserts
         * debug_mode (halt level held), and the fall confirm
         * decides whether this was a genuine exit. */
        {
            s_vpi_time ft; ft.type = vpiSimTime;
            vpi_get_time(NULL, &ft);
            dbg_last_fall_timePs = (unsigned)ft.low;
            dbg_fall_seen = 1;
        }
        if (!dbg_fall_confirm_pending) dbg_arm_fall_confirm();
    } else {
        dbg_prev_mode = 0;
    }
    return 0;
}

/* Mechanism (b) watchdog: periodic cbAfterDelay poll of ring[41].
 * Re-arms itself after every firing (and after a halt pause returns). */
static PLI_INT32 dbg_watchdog_cb(p_cb_data cb);
static unsigned dbg_watchdog_period = 1000000; /* ps */

static void dbg_arm_watchdog(void)
{
    s_cb_data cb;
    static s_vpi_time delay;
    delay.type = vpiSimTime;
    delay.low = dbg_watchdog_period;
    delay.high = 0;
    cb.reason = cbAfterDelay;
    cb.cb_rtn = dbg_watchdog_cb;
    cb.obj = NULL;
    cb.time = &delay;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
}

static PLI_INT32 dbg_watchdog_cb(p_cb_data cb)
{
    s_vpi_time t;
    if (!dbg_sab_present_js()) {
        dbg_arm_watchdog();
        return 0;
    }
    if (dbg_ring_read_js(41) != dbg_halt_baseline) {
        /* First sight of an outstanding request. Deposit the halt
         * level into the core's dbg_halt_req input (via the
         * testbench's dbg_vpi_halt_r reg, force-held) and record
         * the observation time. Do NOT pause here: the core takes
         * up to 21 cycles (DEFER) to enter Debug Mode, and dpc is
         * only valid after the entry. The debug-mode entry
         * callback below pauses. Already-in-Debug-Mode is NOT a
         * consume case any more: the sequence was baselined at
         * pause publish, so an outstanding sequence was requested
         * after that publish (Halt tapped right after Resume,
         * watchdog first firing while the ROM is still exiting)
         * and must deposit so the core re-halts after dret. If
         * the level is already force-held, that held level is
         * the deposit. */
        t.type = vpiSimTime;
        vpi_get_time(NULL, &t);
        dbg_ring_write_js(47, (int)t.low);
        dbg_wall_write_halt_js();
        dbg_halt_baseline = dbg_ring_read_js(41);
        dbg_ring_write_js(54, dbg_halt_baseline);
        if (h_halt_req && !dbg_halt_deposited) {
            s_vpi_value v; v.format = vpiIntVal; v.value.integer = 1;
            vpi_put_value(h_halt_req, &v, NULL, vpiForceFlag);
            dbg_halt_deposited = 1;
            DBG_PRINTF("DBG_VPI: watchdog saw halt_req at time=%u, deposited dbg_vpi_halt_r=1\n",
                       (unsigned)t.low);
        }
    }
    dbg_arm_watchdog();
    return 0;
}

/* End of simulation: backstop terminal report. TIMEOUT has no eager
 * signal, so this is its only report path. Cause: abort > trap >
 * done > timeout (the only other $finish path in this testbench). */
static PLI_INT32 dbg_end_cb(p_cb_data cb)
{
    int cause;
    if (dbg_mode == MODE_NONE) return 0; /* baseline: no reporting */
    if (dbg_mode == MODE_HIST) {
        int i, j;
        /* Simple selection of the top 15 by count. */
        DBG_PRINTF("DBG_VPI: hist pc_calls=%ld mem_calls=%ld distinct_pcs=%d\n",
                   hist_pc_calls, hist_mem_calls, hist_n);
        for (i = 0; i < 15 && i < hist_n; i++) {
            int best = -1;
            for (j = 0; j < hist_n; j++) {
                if (hist_count[j] < 0) continue;
                if (best < 0 || hist_count[j] > hist_count[best]) best = j;
            }
            if (best < 0) break;
            DBG_PRINTF("DBG_VPI: hist #%d pc=0x%08x count=%d\n",
                       i + 1, (unsigned)hist_pc[best], hist_count[best]);
            hist_count[best] = -1;
        }
        return 0;
    }
    if (dbg_abort_requested) cause = CAUSE_ABORT;
    else if (dbg_trap_seen) cause = CAUSE_TRAP;
    else if (dbg_done_seen) cause = CAUSE_DONE;
    else cause = CAUSE_TIMEOUT;
    dbg_report_finished(cause);
    return 0;
}

/* ---- registration helpers ---- */

static void dbg_reg_value_cb(int reason, vpiHandle obj,
                             PLI_INT32 (*rtn)(p_cb_data),
                             s_vpi_value *val)
{
    s_cb_data cb;
    cb.reason = reason;
    cb.cb_rtn = rtn;
    cb.obj = obj;
    cb.time = NULL;
    cb.value = val;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
}

static void dbg_reg_simple_cb(int reason, PLI_INT32 (*rtn)(p_cb_data))
{
    s_cb_data cb;
    cb.reason = reason;
    cb.cb_rtn = rtn;
    cb.obj = NULL;
    cb.time = NULL;
    cb.value = NULL;
    cb.user_data = NULL;
    vpi_register_cb(&cb);
}

/* Register the value-change watchers for the mode. Called from the
 * cbStartOfSimulation callback (handles are not resolvable earlier).
 * Value structs are static — vpi_register_cb keeps using them. */
static s_vpi_value v_pc, v_clk, v_trap, v_mem, v_halt, v_dbgmode;

static void dbg_register_watchers(void)
{
    dbg_cache_handles();
    /* The "no handle" WARNINGs stay always-on in interactive mode
     * (SAB present): they mean the pause mechanism itself is broken.
     * But in batch mode (no SAB) the module is inert and the TB may
     * legitimately lack every handle (smoke TB, soc_tb.v) — printing
     * them there is pure noise, and it once filled run_stage.mjs's
     * 160-char stdout slice and broke the E2E assertion. So the
     * warnings fire only when a host is attached. */
    if (dbg_sab_present_js()) {
        if (!h_reg_pc) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_pc\n");
        if (!h_mem_addr) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_mem_addr\n");
        if (!h_trap) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.trap\n");
        if (dbg_mode == MODE_HALT_A && !h_clk) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.clk\n");
        if (!h_halt_req) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_vpi_halt_r\n");
        if (!h_dbg_mode) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_debug_mode\n");
        if (!h_dcsr_cause) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_dcsr_cause\n");
        if (!h_dpc) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.dbg_dpc\n");
        if (!h_vpi_resume) vpi_printf("DBG_VPI: WARNING: no handle for soc_tb.resume_flag\n");
    }

    v_pc.format = vpiIntVal;
    v_clk.format = vpiIntVal;
    v_trap.format = vpiIntVal;
    v_mem.format = vpiIntVal;
    v_halt.format = vpiIntVal;
    v_dbgmode.format = vpiIntVal;

    if (h_reg_pc) dbg_reg_value_cb(cbValueChange, h_reg_pc, dbg_pc_cb, &v_pc);
    if (h_mem_addr) dbg_reg_value_cb(cbValueChange, h_mem_addr, dbg_mem_cb, &v_mem);
    if (h_trap) dbg_reg_value_cb(cbValueChange, h_trap, dbg_trap_cb, &v_trap);
    /* Shim entry observation: active in every interactive mode (and
     * in hist mode too -- a debug-mode entry is an entry whatever the
     * mode; the confirm no-ops without a SAB). */
    if (h_dbg_mode) dbg_reg_value_cb(cbValueChange, h_dbg_mode, dbg_dbgmode_cb, &v_dbgmode);

    if (dbg_mode == MODE_HIST) {
        DBG_PRINTF("DBG_VPI: watchers registered, mode=hist (count-only)\n");
        return;
    }

    /* Interactive modes: read the initial BP set from the ring. */
    dbg_read_bp_set();

    if (dbg_mode == MODE_HALT_A) {
        if (h_clk) dbg_reg_value_cb(cbValueChange, h_clk, dbg_clk_cb, &v_clk);
        DBG_PRINTF("DBG_VPI: watchers registered, mode=halt_a (clk carrier -> dbg_vpi_halt_r; pause on debug-mode entry)\n");
    } else if (dbg_mode == MODE_HALT_B100 || dbg_mode == MODE_HALT_B1000) {
        dbg_arm_watchdog();
        DBG_PRINTF("DBG_VPI: watchers registered, mode=halt_b period=%u ps\n", dbg_watchdog_period);
    } else if (dbg_mode == MODE_BP) {
        DBG_PRINTF("DBG_VPI: watchers registered, mode=bp (breakpoint watch only)\n");
    }
}

void dbg_startup(void)
{
    struct t_vpi_vlog_info info;
    int i;

    /* Mode from +dbg=<mode>. Default is the full debug mode
     * (halt_b100): the production module always has the watchers,
     * the watchdog, the poke protocol and the shim integration on.
     * `none` is the batch baseline (module loaded, no callbacks);
     * `hist` is count-only (cost measurement). */
    dbg_mode = MODE_HALT_B100;
    dbg_watchdog_period = 100000;
    if (vpi_get_vlog_info(&info)) {
        for (i = 0; i < info.argc; i++) {
            const char *a = info.argv[i];
            if (a && strncmp(a, "+dbg=", 5) == 0) {
                const char *m = a + 5;
                if (strcmp(m, "hist") == 0) dbg_mode = MODE_HIST;
                else if (strcmp(m, "halt_a") == 0) dbg_mode = MODE_HALT_A;
                else if (strcmp(m, "halt_b100") == 0) { dbg_mode = MODE_HALT_B100; dbg_watchdog_period = 100000; }
                else if (strcmp(m, "halt_b1000") == 0) { dbg_mode = MODE_HALT_B1000; dbg_watchdog_period = 1000000; }
                else if (strcmp(m, "bp") == 0) dbg_mode = MODE_BP;
                else dbg_mode = MODE_NONE;
                break;
            }
        }
    }

    /* ROM-deposit experiment (+dbg_romdep=1): the module deposits
     * the rom_final image into the testbench `rom` array at
     * cbStartOfSimulation. Read here (argv is visible to
     * vpi_get_vlog_info in both the native and the WASM build --
     * the O-06 browser test proved the WASM path). */
    dbg_romdep = 0;
    if (vpi_get_vlog_info(&info)) {
        for (i = 0; i < info.argc; i++) {
            const char *a = info.argv[i];
            if (a && strcmp(a, "+dbg_romdep") == 0) { dbg_romdep = 1; break; }
        }
    }

    /* Only the start/end callbacks are registered here. The value
     * watchers are registered from dbg_start_cb (see above). */
    dbg_reg_simple_cb(cbStartOfSimulation, dbg_start_cb);
    dbg_reg_simple_cb(cbEndOfSimulation, dbg_end_cb);

    if (dbg_mode == MODE_NONE) {
        DBG_PRINTF("DBG_VPI: startup mode=none (no callbacks)\n");
        return;
    }
    DBG_PRINTF("DBG_VPI: startup mode=%d (watchers register at start of simulation)\n", dbg_mode);
}

/* ---- side-module entry points (item 2.3) ----
 * vvp (main module) dlopens this module for `-m .../dbg_vpi.wasm`,
 * checks dbg_vpi_abi_version() BEFORE calling any startup routine
 * (loader check in iverilog-wasm.patch, vvp/vpi_modules.cc), then
 * calls the routines in this table.
 *
 * ABI VERSION DISCIPLINE: bump DBG_VPI_ABI_VERSION here AND the
 * expected value in iverilog-wasm.patch together whenever any of
 * these change incompatibly: the ring protocol (slot layout or
 * semantics), the set of main-module symbols this module imports
 * (the vvp EXPORTED_FUNCTIONS list in build_what.sh), or the
 * startup/plusarg contract. A mismatch is fatal at load: the
 * loader refuses to simulate rather than run with a skewed module.
 * ABI 2 (2026-12-11): imports what_fst_snapshot (waveform
 * snapshot on halt); an ABI 1 module against this vvp, or this
 * module against an ABI 1 vvp, is refused at load.
 * ABI 3 (2026-12-11): options SAB gains [1] immediate-snapshot
 * request counter (checkbox enabled while paused snapshots the
 * current pause via cmd 6 wait wake); an ABI 2 host/module pair
 * would silently defer that snapshot to the next pause.
 * Halt sequence counter (2026-12-16): ring[41] becomes a
 * generation-latched counter (host increments; baseline at
 * pause publish, mirrored to [54]) on BOTH rings, fixing
 * Halt-right-after-Resume being consumed by the exiting pause.
 * ABI stays 4 deliberately: the vvp loader contract (imports,
 * startup) is unchanged, and host JS + this module ship from
 * the same origin in the same deploy; a skewed host/module
 * pair degrades to first-halt-only, never a fatal load. Bump
 * to 5 with the next vvp rebuild.
 * ABI 4 (2026-12-11): observed signals move to TB-top-level
 * aliases soc_tb.dbg_* (legacy soc_tb.cpu.* fallback kept;
 * cpuregs exception unchanged) and breakpoints grow 4 -> 32 via
 * the dedicated BP-table SAB (__dbg_bp); an ABI 3 host would
 * never write the BP table and breakpoints past slot 3 would
 * silently not exist. */
#define DBG_VPI_ABI_VERSION 4
int dbg_vpi_abi_version(void) { return DBG_VPI_ABI_VERSION; }
void (*vlog_startup_routines[])(void) = { dbg_startup, 0 };
