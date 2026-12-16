//! Host debug module — Phase 3 item 3.1 skeleton.
//!
//! The DM runs as a Rust/WASM module (cdylib, `wasm32-unknown-unknown`)
//! and talks to the debug VPI module through the 64-slot Int32 ring
//! over a SharedArrayBuffer (Phase 2, `dbg_vpi.c`).
//!
//! Architecture choice (recorded): the SAB never enters WASM linear
//! memory. All ring access goes through five host imports that the JS
//! side implements with `Atomics` on the SAB — the same shape as the
//! S5 module's EM_JS glue (`dbg_ring_write_js` etc.), inverted: there
//! the C module reached out to JS; here the Rust module reaches out
//! to JS. This keeps the .wasm loadable with plain
//! `WebAssembly.instantiate` (no wasm-bindgen, no CLI, no generated
//! glue) in Node and in a browser worker.
//!
//! Wait choice (recorded): `dm_wait_pause` blocks in `Atomics.wait`
//! via the `ring_wait` host import, the way the S5 VPI module blocks
//! in its pause callback. That is legal in a Node main thread and in
//! a browser *worker* thread, and the DM runs in a worker (O-07
//! shape a2: main-thread Target over the snapshot, async session
//! manager). A non-blocking `dm_control` poll is also exposed for a
//! JS session manager that prefers to drive the wait itself
//! (`Atomics.waitAsync` + poll-5 fallback).
//!
//! Crate choice (recorded): `std` is used. `wasm32-unknown-unknown`
//! supports std; `no_std` would need `alloc` + custom panic handling
//! for no benefit at skeleton scale. gdbstub itself is `no_std` and
//! links fine under std. Revisit only if binary size forces it.
//!
//! Ring layout (O-06 + O-02 poke protocol, 64 Int32 slots):
//! ```text
//! [0] control: 0=idle 1=resume 2=paused 3=abort 4=finished 5=poke-request
//! [1] cmd (mirror)  [2] sim time ps (low 32)  [3] reg_pc or dpc
//! [4] seq  [5]/[6] wall lo/hi  [7..38] regs x0..x31  [39] cause
//! [40] hit id  [41] halt_req  [42..45] legacy BP mirror  [46] generation
//! [47] halt-observed sim time ps  [48]/[49] halt-observed wall
//! [50] watchpoint addr  [51] wp data  [52] wp addr
//! [53] terminal flags  [54] pc-cb count  [55] count_instr
//! [56] mem-cb count  [57..63] poke protocol
//! ```
//! Cause codes: 0=timed 1=breakpoint 2=halt 3=step 4=done 5=timeout
//! 6=trap 7=aborted 8=watchpoint.
//!
//! Ring v2 (phase 4, Verilator/RV64 sessions only; Icarus keeps the
//! 64-slot v1 ring above byte-for-byte): 192 Int32 slots. The v1
//! slots keep their indices and carry the low halves:
//! [2] time_lo [3] pc_lo [7..38] regs_lo [50] wp_arm_lo
//! [51] wp_data_lo [52] wp_hit_addr_lo [55] count_lo
//! [57..62] poke req/arg1_lo/arg2_lo/status/readback_lo/count.
//! Extended slots: [64] pc_hi [65] time_hi [66] count_hi
//! [67]/[68] hit_addr lo/hi [69] wp_arm_hi [70] wp_data_hi
//! [71] wp_hit_addr_hi [72] dcsr [73]/[74] poke arg1_hi/arg2_hi
//! [75] poke readback_hi [76] resume_mode (0 plain, 1 step)
//! [77] snapshot_req [78] snapshot_done [79] xlen
//! [80..111] regs_hi [112..117] ram_base/ram_size/entry lo/hi
//! [118] poke_size (access size in bytes for poke MEM/MEMREAD/REG;
//! 0 or 4 = legacy word). [119] halt_consumed sequence: in v2
//! [41] is a halt sequence counter (producers increment, never
//! store a level) and the harness baselines it into [119] at
//! pause publish / halt trigger, so [41] != [119] means a halt
//! is outstanding. This is what lets a Halt tapped right after
//! Resume land instead of being consumed by the pause being
//! exited. V1 has the same counter semantics with the baseline
//! mirrored to [54] (dbg_vpi); [119] is v2-only.
//! BP-table SAB v2 is 96 Int32: [0..31] PC
//! lo, [32] generation, [33..64] PC hi. The width mode is set by
//! `dm_attach_width`; extended slots are never touched in v1 (the
//! v1 SABs are exactly 64/33 slots and Atomics OOB would throw).

/// Ring slot indices.
pub mod slot {
    pub const CONTROL: i32 = 0;
    pub const CMD: i32 = 1;
    pub const TIME_PS: i32 = 2;
    pub const PC: i32 = 3;
    pub const SEQ: i32 = 4;
    pub const REGS: i32 = 7; // x0..x31 live in [7..38]
    pub const CAUSE: i32 = 39;
    pub const HIT_ID: i32 = 40;
    pub const HALT_REQ: i32 = 41;
    pub const BP_GEN: i32 = 46;
    pub const FLAGS: i32 = 53;
    pub const COUNT_INSTR: i32 = 55;
    // Ring v2 extended slots (see module doc).
    pub const PC_HI: i32 = 64;
    pub const TIME_HI: i32 = 65;
    pub const COUNT_HI: i32 = 66;
    pub const HIT_ADDR_LO: i32 = 67;
    pub const HIT_ADDR_HI: i32 = 68;
    pub const WP_ARM_HI: i32 = 69;
    pub const WP_DATA_HI: i32 = 70;
    pub const WP_HIT_ADDR_HI: i32 = 71;
    pub const DCSR: i32 = 72;
    pub const RESUME_MODE: i32 = 76;
    pub const SNAPSHOT_REQ: i32 = 77;
    pub const SNAPSHOT_DONE: i32 = 78;
    pub const XLEN: i32 = 79;
    pub const REGS_HI: i32 = 80; // x0..x31 hi in [80..111]
    pub const RAM_BASE_LO: i32 = 112;
    pub const RAM_BASE_HI: i32 = 113;
    pub const RAM_SIZE_LO: i32 = 114;
    pub const RAM_SIZE_HI: i32 = 115;
    pub const ENTRY_LO: i32 = 116;
    pub const ENTRY_HI: i32 = 117;
    pub const HALT_CONSUMED: i32 = 119;
    /// V1 halt_consumed mirror (was an unused hist count slot).
    pub const HALT_CONSUMED_V1: i32 = 54;
}

/// Control values written to slot [0] / [1].
pub mod control {
    pub const IDLE: i32 = 0;
    pub const RESUME: i32 = 1;
    pub const PAUSED: i32 = 2;
    pub const ABORT: i32 = 3;
    pub const FINISHED: i32 = 4;
    pub const POKE_REQUEST: i32 = 5;
}

/// Cause codes read from slot [39].
pub mod cause {
    pub const TIMED: i32 = 0;
    pub const BREAKPOINT: i32 = 1;
    pub const HALT: i32 = 2;
    pub const STEP: i32 = 3;
    pub const DONE: i32 = 4;
    pub const TIMEOUT: i32 = 5;
    pub const TRAP: i32 = 6;
    pub const ABORTED: i32 = 7;
    pub const WATCHPOINT: i32 = 8;
}

const RING_SLOTS_V1: i32 = 64;
const RING_SLOTS_V2: i32 = 192;

pub(crate) fn ring_slots() -> i32 {
    if dm::is_v2() { RING_SLOTS_V2 } else { RING_SLOTS_V1 }
}
const NOTIFY_ALL: i32 = i32::MAX;

// Host imports, implemented by the JS side with `Atomics` on the SAB.
// `ring_wait` returns 0 = woken ("ok"), 1 = value already changed
// ("not-equal"), 2 = timed out.
#[link(wasm_import_module = "env")]
extern "C" {
    fn ring_load(idx: i32) -> i32;
    fn ring_store(idx: i32, val: i32);
    fn ring_add(idx: i32, val: i32) -> i32;
    // BP-table SAB (32 PC slots [0..31], generation [32]); the
    // ring has no free slots for 32 breakpoints (2026-12-11).
    fn bp_load(idx: i32) -> i32;
    fn bp_store(idx: i32, val: i32);
    fn ring_notify(idx: i32, count: i32) -> i32;
    fn ring_wait(idx: i32, expected: i32, timeout_ms: i32) -> i32;
    fn host_now_ms() -> i64;
}

/// Poke protocol slots [57..63] and codes (O-02). Host issues ONLY while
/// paused (control==2): write args, then req, then control=5 + notify-all.
/// The module applies it while frozen, bumps poke_count [62], sets
/// control=2 + notify. The host waits for poke_count to change.
pub mod poke {
    pub const REQ: i32 = 57;
    pub const ARG1: i32 = 58;
    pub const ARG2: i32 = 59;
    pub const STATUS: i32 = 60;
    pub const READBACK: i32 = 61;
    pub const COUNT: i32 = 62;
    pub const LOOKUPS: i32 = 63;
    // Ring v2 poke extension.
    pub const ARG1_HI: i32 = 73;
    pub const ARG2_HI: i32 = 74;
    pub const READBACK_HI: i32 = 75;
    pub const SIZE: i32 = 118;

    // Request codes (slot [57]).
    pub const REG: i32 = 1;
    pub const MEM: i32 = 2;
    pub const PC: i32 = 3;
    pub const CSR: i32 = 4;
    pub const NOOP: i32 = 5;
    pub const MEMREAD: i32 = 6;
    pub const PCFORCE: i32 = 7;
    pub const PCRELEASE: i32 = 8;

    // Status codes (slot [60]).
    pub const ST_IDLE: i32 = 0;
    pub const ST_OK: i32 = 1;
    pub const ST_NOTSUP: i32 = 2;
    pub const ST_REFUSED: i32 = 3;
    pub const ST_FORCEOK: i32 = 4;
    pub const ST_ERROR: i32 = 5;

    /// RAM size in bytes (0x00000..0x1FFFF). Poke mem enforces it.
    pub const RAM_SIZE: u32 = 0x20000;
}

/// How long `issue_poke` waits for the module to apply a poke (ms).
const POKE_TIMEOUT_MS: i64 = 10_000;

pub(crate) fn load(idx: i32) -> i32 {
    // SAFETY: the host binds these imports to Atomics on the SAB.
    unsafe { ring_load(idx) }
}

pub(crate) fn store(idx: i32, val: i32) {
    unsafe { ring_store(idx, val) }
}

pub(crate) fn bp_load_at(idx: i32) -> i32 {
    unsafe { bp_load(idx) }
}

pub(crate) fn bp_store_at(idx: i32, val: i32) {
    unsafe { bp_store(idx, val) }
}

/// Blocking wait on a ring slot (Atomics.wait via the host import).
/// Returns 0 = woken ("ok"), 1 = value already changed ("not-equal"),
/// 2 = timed out.
pub(crate) fn wait_ring(idx: i32, expected: i32, timeout_ms: i32) -> i32 {
    unsafe { ring_wait(idx, expected, timeout_ms) }
}

/// Issue one poke while paused (control==2) and wait for the module to
/// apply it. Returns (status, readback). Status is the module's status
/// code (0..5) on success, or a negative sentinel: -1 = timeout waiting
/// for the module, -2 = not paused (refused host-side, never issued),
/// -3 = run finished / aborted while waiting. Readback is slot [61].
/// A poke is never issued while the sim is running.
pub(crate) fn issue_poke(req: i32, arg1: u32, arg2: u32) -> (i32, u32) {
    let (status, readback) = issue_poke64(req, arg1 as u64, arg2 as u64, 4);
    (status, readback as u32)
}

/// 64-bit poke (ring v2): arg/readback hi halves in slots
/// [73]/[74]/[75], access size in bytes in [118]. In v1 mode the
/// extended slots are never written and hi halves are dropped, so
/// the v1 wire behaviour is identical to the original issue_poke.
pub(crate) fn issue_poke64(req: i32, arg1: u64, arg2: u64, size: u32) -> (i32, u64) {
    if load(slot::CONTROL) != control::PAUSED {
        return (-2, 0);
    }
    let v2 = dm::is_v2();
    let prev_count = load(poke::COUNT);
    let deadline = unsafe { host_now_ms() } + POKE_TIMEOUT_MS;
    store(poke::ARG1, arg1 as u32 as i32);
    store(poke::ARG2, arg2 as u32 as i32);
    if v2 {
        store(poke::ARG1_HI, (arg1 >> 32) as u32 as i32);
        store(poke::ARG2_HI, (arg2 >> 32) as u32 as i32);
        store(poke::SIZE, size as i32);
    }
    store(poke::REQ, req);
    store(slot::CMD, control::POKE_REQUEST);
    store(slot::CONTROL, control::POKE_REQUEST);
    unsafe { ring_notify(slot::CONTROL, NOTIFY_ALL) };
    loop {
        let c = load(slot::CONTROL);
        let count = load(poke::COUNT);
        if c == control::PAUSED && count != prev_count {
            let lo = load(poke::READBACK) as u32 as u64;
            let hi = if v2 { load(poke::READBACK_HI) as u32 as u64 } else { 0 };
            return (load(poke::STATUS), lo | (hi << 32));
        }
        if c == control::FINISHED || c == control::ABORT {
            return (-3, 0);
        }
        let now = unsafe { host_now_ms() };
        if now >= deadline {
            return (-1, 0);
        }
        let remaining = (deadline - now).min(i32::MAX as i64) as i32;
        wait_ring(slot::CONTROL, c, remaining);
    }
}

mod dm;
mod target;

// Re-export the DM registers for the driver / test harnesses.
pub use dm::{
    dm_abstract_regno, dm_add_bp64, dm_attach_width, dm_bp_slot_hi, dm_cache_reg, dm_cache_reg_hi,
    dm_fatal_reason, dm_in_rom, dm_remove_bp, dm_remove_bp64, dm_session_start, dm_session_zero,
    dm_test_poke, dm_test_set_busy, dm_test_set_sb_busy, dm_xlen,
};
pub use dm::{
    dm_add_bp, dm_bp_slot, dm_check_stuck, dm_pause_cause, dm_pause_hit_id, dm_pause_shim_cause,
    dm_read_dmreg, dm_resethaltreq, dm_session_fatal, dm_step, dm_sync_pause, dm_write_dmreg,
};

/// Skeleton version.
#[no_mangle]
pub extern "C" fn dm_version() -> i32 {
    1
}

/// Probe that the gdbstub crate links into the wasm build. Returns
/// the GDB signal number for SIGTRAP (5). The Target trait is NOT
/// implemented here — that is item 3.2.
#[no_mangle]
pub extern "C" fn dm_gdbstub_probe() -> i32 {
    gdbstub::common::Signal::SIGTRAP.0 as i32
}

/// Attach check: read slot [0] through the import channel and return
/// its value. The SAB itself is attached on the JS side (the imports
/// close over it); this call proves the channel is live.
#[no_mangle]
pub extern "C" fn dm_attach() -> i32 {
    load(slot::CONTROL)
}

/// Non-blocking poll of the control slot [0]. The JS session manager
/// drives its wait loop off this when it does not want the blocking
/// `dm_wait_pause`.
#[no_mangle]
pub extern "C" fn dm_control() -> i32 {
    load(slot::CONTROL)
}

/// Generic ring read (bounds-checked; -1 outside the ring: 64
/// slots in v1, 192 in v2).
#[no_mangle]
pub extern "C" fn dm_ring_load(idx: i32) -> i32 {
    if !(0..ring_slots()).contains(&idx) {
        return -1;
    }
    load(idx)
}

/// Generic ring write (bounds-checked; no-op outside the ring).
#[no_mangle]
pub extern "C" fn dm_ring_store(idx: i32, val: i32) {
    if !(0..ring_slots()).contains(&idx) {
        return;
    }
    store(idx, val)
}

/// Ring slot count for the current width mode (64 v1 / 192 v2).
#[no_mangle]
pub extern "C" fn dm_ring_slots() -> i32 {
    ring_slots()
}

/// Issue a halt and notify-all on slot [0]. [41] is a halt
/// sequence counter on both rings, incremented atomically so a
/// halt issued while the sim is exiting a pause (Halt tapped
/// right after Resume) is not consumed by that pause; the sim
/// baselines the counter at pause publish. Returns 0.
#[no_mangle]
pub extern "C" fn dm_halt() -> i32 {
    unsafe { ring_add(slot::HALT_REQ, 1) };
    unsafe { ring_notify(slot::CONTROL, NOTIFY_ALL) };
    0
}

/// Resume from a pause: cmd [1]=1, control [0]=1, notify-all.
/// The VPI module forces the TB resume flag and releases halt_req.
/// Returns 0, or -1 when the session is fatal (the DM refuses any
/// resume once it has marked the session fatal — see dm.rs).
#[no_mangle]
pub extern "C" fn dm_resume() -> i32 {
    resume_with_mode(0)
}

/// Resume with an explicit ring-v2 resume_mode ([76]: 0 plain,
/// 1 step). `dm_resume` is always plain (mode 0); `dm_step` in v2
/// resumes with mode 1 and no CMD RAM poke. In v1 the mode slot
/// does not exist and is never written.
pub(crate) fn resume_with_mode(mode: i32) -> i32 {
    if dm::is_session_fatal() {
        return -1;
    }
    if dm::is_v2() {
        store(slot::RESUME_MODE, mode);
    }
    store(slot::CMD, control::RESUME);
    store(slot::CONTROL, control::RESUME);
    unsafe { ring_notify(slot::CONTROL, NOTIFY_ALL) };
    0
}

/// Abort at a pause (halt first, then abort — ABORT while running is
/// silently dropped by the module). cmd [1]=3, control [0]=3.
/// Returns 0.
#[no_mangle]
pub extern "C" fn dm_abort() -> i32 {
    store(slot::CMD, control::ABORT);
    store(slot::CONTROL, control::ABORT);
    unsafe { ring_notify(slot::CONTROL, NOTIFY_ALL) };
    0
}

/// Block until the control slot becomes PAUSED (2) or FINISHED (4),
/// or `timeout_ms` elapses. Returns the control value observed
/// (2 or 4), or -1 on timeout. Implemented as a load / Atomics.wait
/// loop; each wait is bounded by the remaining time, measured with
/// the host clock.
#[no_mangle]
pub extern "C" fn dm_wait_pause(timeout_ms: i32) -> i32 {
    let deadline = unsafe { host_now_ms() } + timeout_ms as i64;
    loop {
        let c = load(slot::CONTROL);
        if c == control::PAUSED || c == control::FINISHED {
            return c;
        }
        let now = unsafe { host_now_ms() };
        if now >= deadline {
            return -1;
        }
        let remaining = (deadline - now).min(i32::MAX as i64) as i32;
        // Wait while control still equals c; a notify (pause/finish)
        // or the timeout wakes us, then we re-check.
        unsafe { ring_wait(slot::CONTROL, c, remaining) };
    }
}

/// Snapshot reads (all plain Atomics loads through the imports).
#[no_mangle]
pub extern "C" fn dm_cause() -> i32 {
    load(slot::CAUSE)
}

#[no_mangle]
pub extern "C" fn dm_pc() -> i32 {
    load(slot::PC)
}

#[no_mangle]
pub extern "C" fn dm_time_ps() -> i32 {
    load(slot::TIME_PS)
}

#[no_mangle]
pub extern "C" fn dm_seq() -> i32 {
    load(slot::SEQ)
}

#[no_mangle]
pub extern "C" fn dm_count_instr() -> i32 {
    load(slot::COUNT_INSTR)
}

#[no_mangle]
pub extern "C" fn dm_halt_req() -> i32 {
    halt_outstanding()
}

/// 1 while a halt request is outstanding (issued, not yet
/// baselined by the sim), else 0: the [41] sequence differs
/// from the sim-published baseline ([119] v2, [54] v1).
pub(crate) fn halt_outstanding() -> i32 {
    let consumed = if dm::is_v2() {
        slot::HALT_CONSUMED
    } else {
        slot::HALT_CONSUMED_V1
    };
    (load(slot::HALT_REQ) != load(consumed)) as i32
}

#[no_mangle]
pub extern "C" fn dm_flags() -> i32 {
    load(slot::FLAGS)
}

#[no_mangle]
pub extern "C" fn dm_hit_id() -> i32 {
    load(slot::HIT_ID)
}

/// Register snapshot: x`idx` from slots [7..38]. Returns -1 for
/// idx outside 0..32.
#[no_mangle]
pub extern "C" fn dm_snapshot_reg(idx: i32) -> i32 {
    if !(0..32).contains(&idx) {
        return -1;
    }
    load(slot::REGS + idx)
}

/// Ring-v2 hi halves (0 in v1; the extended slots are not read).
#[no_mangle]
pub extern "C" fn dm_pc_hi() -> i32 {
    if dm::is_v2() { load(slot::PC_HI) } else { 0 }
}

#[no_mangle]
pub extern "C" fn dm_time_ps_hi() -> i32 {
    if dm::is_v2() { load(slot::TIME_HI) } else { 0 }
}

#[no_mangle]
pub extern "C" fn dm_count_instr_hi() -> i32 {
    if dm::is_v2() { load(slot::COUNT_HI) } else { 0 }
}

/// Hit breakpoint address lo/hi (ring v2 [67]/[68]; lo is 0 in v1,
/// where the hit address comes from the BP slot instead).
#[no_mangle]
pub extern "C" fn dm_hit_addr_lo() -> i32 {
    if dm::is_v2() { load(slot::HIT_ADDR_LO) } else { 0 }
}

#[no_mangle]
pub extern "C" fn dm_hit_addr_hi() -> i32 {
    if dm::is_v2() { load(slot::HIT_ADDR_HI) } else { 0 }
}

/// Register snapshot hi half: x`idx` from slots [80..111] in v2,
/// 0 in v1. -1 for idx outside 0..32.
#[no_mangle]
pub extern "C" fn dm_snapshot_reg_hi(idx: i32) -> i32 {
    if !(0..32).contains(&idx) {
        return -1;
    }
    if dm::is_v2() { load(slot::REGS_HI + idx) } else { 0 }
}
