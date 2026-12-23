//! Host debug module state — Phase 3 item 3.3.
//!
//! The DM owns ALL debug-module state host-side (DM O-01): dmcontrol,
//! dmstatus (as a host-side latch), abstractcs, command, data0/1, SBA
//! state, and the breakpoint set. The testbench shim (VPI module) only
//! executes a single run's script; nothing in the sim survives a re-run,
//! while this state survives re-runs (it lives in the wasm module).
//!
//! Register map (RISC-V External Debug Support, version 1.0 shape;
//! bit positions verified against the 1.0 spec text at docs.riscv.org
//! plus the CVA6 `dm_pkg.sv` struct definitions and the neorv32 OCD
//! tables, which agree):
//! ```text
//! data0      0x04  R/W   abstract data (32-bit only; datacount=1)
//! data1      0x05  R     hardwired 0 (datacount=1; not an abstract arg)
//! dmcontrol  0x10  R/W   haltreq[31] resumereq[30] hartreset[29, WARL 0]
//!                    ackhavereset[28,W1] ackunavail[27,W1] hasel[26,WARL 0]
//!                    hartsello[25:16,WARL 0] hartselhi[15:6,WARL 0]
//!                    setkeepalive[5,W1,ignored] clrkeepalive[4,W1,ignored]
//!                    setresethaltreq[3,W1] clrresethaltreq[2,W1]
//!                    ndmreset[1,WARL 0] dmactive[0,R/W]
//! dmstatus   0x11  R     ndmresetpending[24]=0 stickyunavail[23]=0
//!                    impebreak[22]=0 allhavereset[19] anyhavereset[18]
//!                    allresumeack[17] anyresumeack[16]
//!                    allnonexistent[15]=0 anynonexistent[14]=0
//!                    allunavail[13]=0 anyunavail[12]=0
//!                    allrunning[11] anyrunning[10] allhalted[9] anyhalted[8]
//!                    authenticated[7]=1 authbusy[6]=0 hasresethaltreq[5]=1
//!                    confstrptrvalid[4]=0 version[3:0]=3 (spec 1.0)
//! hartinfo   0x12  R     nscratch[23:20]=1 dataaccess[16]=0 datasize[15:12]=0
//!                    dataaddr[11:0]=0 (the hart never touches data regs
//!                    in v1: no progbuf, so no CSR is dedicated to
//!                    shadowing them; the DM-side datacount=1 is separate)
//! abstractcs 0x16  R/W   progbufsize[28:24]=0 busy[12] relaxedpriv[11]=0
//!                    cmderr[10:8] datacount[3:0]=1
//! command    0x17  W     cmdtype[31:24] control[23:0]; reads return 0
//! abstractauto 0x18 R    not implemented (reads 0, writes ignored)
//! sbcs       0x38  R/W   sbversion[31:29]=1 sbbusyerror[22,W1C] sbbusy[21]
//!                    sbreadonaddr[20] sbaccess[19:17] sbautoincrement[16]
//!                    sbreadondata[15] sberror[14:12,W1C] sbasize[11:5]=32
//!                    sbaccess32[2]=1 (only 32-bit in v1)
//! sbaddress0 0x39  R/W   SBA address
//! sbdata0    0x3c  R/W   SBA data (access triggers)
//! ```
//!
//! Settled rules (item 3.3):
//! * cmderr lifecycle: write-1-to-clear ONLY (spec: "The bits in this
//!   field remain set until they are cleared by writing 1 to them").
//!   There is NO clear-on-halt-entry for abstractcs.cmderr — the O-14
//!   "clears only on halt entry" is the CORE's `dbg_cmderr`, a different
//!   register the DM cannot observe (see below). A command write while
//!   cmderr != 0 is ignored (spec); a command write while busy sets
//!   cmderr=1; abstractcs/data writes while busy defer cmderr=1 until
//!   the busy state clears.
//! * CMD/step sequence: the ROM reads CMD in the cause-3/5 handler
//!   AND in the is_step handler (Fix 1, 2026-12-10), once per
//!   debug-mode entry, before the poll; the pause lands before the
//!   handler runs (proven by 3.2's step). So a step is armed at a
//!   ring-cause-2 pause (halt entry, shim cause 3) and at a VPI BP
//!   pause (ring cause 1, hit_id >= 0, shim cause 3 — the BP pause
//!   is now a genuine debug-mode entry, dpc = BP PC, so CMD is read
//!   by the cause-3 handler on the resume path). At an ebreak-entry
//!   pause (ring cause 1, hit_id -1) the ROM already handles the step
//!   (patched BP: step set by the ROM; literal ebreak: PEND dpc+4),
//!   so `dm_step` resumes WITHOUT poking CMD. At a step-completion
//!   pause (ring cause 3) `dm_step` still REFUSES (-2) and pokes no
//!   CMD; a plain resume after the refusal is plain (the is_step
//!   handler reads CMD==0 and clears step). A CMD poked at a step
//!   pause bypassing `dm_step` is consumed by the is_step handler on
//!   the next resume as a step — it cannot linger past one resume
//!   (the 3.3 stale-CMD hazard is closed by the consume-on-read).
//!   At a resethaltreq entry (shim cause 5) a step is REFUSED (-4)
//!   (O-15: the first instruction after dret loses its writeback
//!   and the step fires after the second).
//! * Core cmderr / fault_pc are NOT observable with the 2.2 VPI module:
//!   the CSR probe serves only 0x7b0/0x7b1/0x7b2 (any other CSR -> status
//!   2). So the DM cannot read the core's `dbg_cmderr`/`dbg_fault_pc`,
//!   and the "cmderr=3 with fault_pc in the ROM is session-fatal" rule
//!   is implemented through its only live signature: the halt
//!   challenge. The ring's time [2] and `count_instr` [55] are written
//!   ONLY at a pause, so they cannot be sampled while the sim runs —
//!   the "sample time/count while running" design cannot work with
//!   the 2.2 module (its first version would always return "not
//!   stuck"). Instead, `dm_check_stuck` issues a halt request and
//!   waits: a normally-running core halts (new pause) — not stuck; a
//!   core already in Debug Mode consumes the request in the watchdog
//!   ("the request is satisfied by the pause in progress — just
//!   consume it") and no new entry — hence no new pause — can ever
//!   arrive — stuck in Debug Mode, the ROM-fault loop. On detection
//!   it sets abstractcs.cmderr=3 (exception) and marks the session
//!   fatal; resume/step/abstract commands are then refused. A
//!   waitirq park is the known false-positive source (the demo
//!   firmware never parks).
//! * havereset is set on a cause-5 entry (which implies a reset). A
//!   reset WITHOUT resethaltreq is invisible to the DM: the module
//!   observes `resetn` but writes no reset flag to the ring (no free
//!   slots). hasresethaltreq is a static capability bit (=1), NOT set on
//!   a cause-5 entry — the spec defines it as "1 if this DM supports
//!   halt-on-reset"; the cause-5 entry is the proof that it works.
//! * hartreset / ndmreset are WARL 0 (not implemented in v1): a write
//!   is ignored and the bit reads back 0, which is the spec's discovery
//!   mechanism ("read the register back to see if the feature is
//!   supported"). HARTSELLEN=0 (only hart 0; hartsel writes ignored).
//! * SBA is the poke protocol while paused (O-03), RAM-only, 32-bit
//!   only. Out-of-range -> sberror=2, unaligned -> 3, bad size -> 4,
//!   access while running or while fatal -> 7 (other). While sberror
//!   is non-zero no new access is initiated (spec); sberror and
//!   sbbusyerror are W1C.
//! * The breakpoint set lives here (DM-owned); the 3.2 Target reads it
//!   (see `bp_add` / `bp_remove` / `bp_kind_by_slot`). Transport is
//!   the dedicated BP-table SAB (32 PC slots + generation; the ring
//!   has no free slots), with ring [42..45] mirroring the first 4
//!   PCs and [46] the generation for old harnesses.
//! * Ring v2 (phase 4, `dm_attach_width(64, ram_base, ram_size)`):
//!   RV64/Verilator sessions use the 192-slot ring + 96-slot BP SAB
//!   (layout in lib.rs). datacount=2 (data0/data1), aarsize 2 or 3,
//!   SBA sbaddress0/1 + sbdata0/1 with sbasize=64 and sbaccess
//!   8/16/32/64 bounded to ram_base..ram_base+ram_size, BP PCs u64,
//!   step = resume_mode[76]=1 + resume (no CMD RAM poke, no
//!   dm_session_zero words), plain resume sets resume_mode=0, shim
//!   cause from ring dcsr [72] (no CSR poke). Width mode survives
//!   dmactive reset. Everything above remains the v1 behaviour
//!   when xlen=32 (the default); extended slots are never touched.
//! * Register cache: the DM keeps its own GPR/PC cache, refreshed from
//!   the ring at each NEW pause (seq change) and updated by successful
//!   GPR pokes. The ring snapshot is stale after a poke, so abstract
//!   reads must use the cache. (The 3.2 Target keeps a separate cache;
//!   both re-sync from the ring at each new pause. Mixed GDB + abstract
//!   sessions are out of scope.)

use crate::{
    bp_load_at, bp_store_at, cause, control, issue_poke, issue_poke64, load, poke, slot, store,
    wait_ring,
};

// ---------------------------------------------------------------------------
// DMI addresses.
// ---------------------------------------------------------------------------

pub const ADDR_DATA0: i32 = 0x04;
pub const ADDR_DATA1: i32 = 0x05;
pub const ADDR_DMCONTROL: i32 = 0x10;
pub const ADDR_DMSTATUS: i32 = 0x11;
pub const ADDR_HARTINFO: i32 = 0x12;
pub const ADDR_ABSTRACTCS: i32 = 0x16;
pub const ADDR_COMMAND: i32 = 0x17;
pub const ADDR_ABSTRACTAUTO: i32 = 0x18;
pub const ADDR_SBCS: i32 = 0x38;
pub const ADDR_SBADDRESS0: i32 = 0x39;
pub const ADDR_SBADDRESS1: i32 = 0x3a;
pub const ADDR_SBDATA0: i32 = 0x3c;
pub const ADDR_SBDATA1: i32 = 0x3d;

// ---------------------------------------------------------------------------
// Error codes.
// ---------------------------------------------------------------------------

/// abstractcs.cmderr values (spec 1.0). BUS (5) is not generated in v1
/// (poke failures map to OTHER); it is listed for spec completeness.
#[allow(dead_code)]
pub mod cmderr {
    pub const NONE: u32 = 0;
    pub const BUSY: u32 = 1;
    pub const NOTSUP: u32 = 2;
    pub const EXC: u32 = 3;
    pub const HALTRESUME: u32 = 4;
    pub const BUS: u32 = 5;
    pub const OTHER: u32 = 7;
}

/// sbcs.sberror values (spec 1.0).
pub mod sberr {
    pub const NONE: u32 = 0;
    pub const TIMEOUT: u32 = 1;
    pub const ADDR: u32 = 2;
    pub const ALIGN: u32 = 3;
    pub const SIZE: u32 = 4;
    pub const OTHER: u32 = 7;
}

/// `dm_step` return codes.
pub mod step_rc {
    /// Step armed (CMD=1 poked) and resumed.
    pub const OK: i32 = 0;
    /// Resumed without a CMD poke: an ebreak-entry pause, where the ROM
    /// arms the step itself (patched BP) or applies PEND (literal).
    pub const RESUMED_NO_CMD: i32 = 1;
    pub const NOT_PAUSED: i32 = -1;
    /// Refused: step-completion pause (consecutive step needs the ROM's
    /// is_step handler to read CMD — a Phase 1 follow-up).
    pub const STEP_PAUSE: i32 = -2;
    /// Refused: VPI breakpoint pause (core not in Debug Mode).
    pub const BP_PAUSE: i32 = -3;
    /// Refused: reset-halt resume (O-15 writeback loss).
    pub const RESETHALT: i32 = -4;
    /// Refused: session is fatal.
    pub const FATAL: i32 = -5;
    /// Refused: the CMD poke failed.
    pub const POKE_FAILED: i32 = -6;
}

// ---------------------------------------------------------------------------
// Constants.
// ---------------------------------------------------------------------------

/// DM-reserved RAM words (O-15).
const DM_CMD_ADDR: u32 = 0x3008;
const DM_ORIG_ADDR: u32 = 0x300c;
const DM_BP_FLAG_ADDR: u32 = 0x3010;
const DM_PEND_ADDR: u32 = 0x3014;

/// Debug ROM range (46 words, 0x40000000-0x400000b7).
const ROM_BASE: u32 = 0x4000_0000;
const ROM_END: u32 = 0x4000_00b8;

/// Breakpoint PC-match slots (BP-table SAB [0..31], generation
/// at [32]). Ring [42..45] mirror the first 4 for old harnesses.
pub(crate) const BP_SLOT_COUNT: usize = 32;
const BP_GEN_IDX: i32 = 32;

/// Breakpoint kind mask bits.
pub(crate) const BP_SW: u8 = 1;
pub(crate) const BP_HW: u8 = 2;

/// Shim CSRs served by the VPI probe (req=4).
const CSR_DCSR: u16 = 0x7b0;
const CSR_DPC: u16 = 0x7b1;
const CSR_DSCRATCH0: u16 = 0x7b2;

/// How long `dm_check_stuck` waits for a halt pause after issuing the
/// challenge halt (ms). The watchdog polls ring[41] every 1 us sim
/// time (~10 ms wall), and a running core halts within ~21 cycles, so
/// 5 s is generous; a stuck core never pauses at all.
const STUCK_HALT_WAIT_MS: i32 = 5000;

// ---------------------------------------------------------------------------
// DM state (host-side, survives re-runs; single-threaded wasm).
// ---------------------------------------------------------------------------

pub(crate) struct DmState {
    // dmcontrol latches
    dmactive: bool,
    resethaltreq: bool,
    havereset: bool,
    resumeack: bool,
    resume_pending: bool,
    // abstract command state
    cmderr: u32,
    busy: bool,
    busy_pending_cmderr1: bool,
    data0: u32,
    data1: u32,
    command_regno: u16,
    // SBA state
    sbaddress0: u32,
    sbaddress1: u32,
    sbdata0: u32,
    sbdata1: u32,
    sbreadonaddr: bool,
    sbreadondata: bool,
    sbautoincrement: bool,
    sbaccess: u32,
    sberror: u32,
    sbbusyerror: bool,
    sb_busy: bool,
    // breakpoints (DM-owned)
    bp: [Option<(u64, u8)>; BP_SLOT_COUNT],
    // register cache (refreshed at each new pause, updated by pokes)
    regs: [u64; 32],
    pc: u64,
    // Target XLEN and ring layout are independent: RV32 Verilator uses
    // ring v2, while legacy Icarus uses RV32 with ring v1.
    xlen: u32,
    ring_v2: bool,
    ram_base: u64,
    ram_size: u64,
    // pause tracking
    last_seq: i32,
    pause_cause: i32,
    pause_hit_id: i32,
    pause_shim_cause: i32,
    // session
    session_fatal: bool,
    fatal_reason: u32,
    // test hooks (force a busy state to stage collisions)
    test_busy: bool,
    test_sb_busy: bool,
}

impl DmState {
    const fn new() -> Self {
        DmState {
            dmactive: false,
            resethaltreq: false,
            havereset: false,
            resumeack: false,
            resume_pending: false,
            cmderr: cmderr::NONE,
            busy: false,
            busy_pending_cmderr1: false,
            data0: 0,
            data1: 0,
            command_regno: 0,
            sbaddress0: 0,
            sbaddress1: 0,
            sbdata0: 0,
            sbdata1: 0,
            sbreadonaddr: false,
            sbreadondata: false,
            sbautoincrement: false,
            sbaccess: 2,
            sberror: sberr::NONE,
            sbbusyerror: false,
            sb_busy: false,
            bp: [None; BP_SLOT_COUNT],
            regs: [0; 32],
            pc: 0,
            xlen: 32,
            ring_v2: false,
            ram_base: 0,
            ram_size: poke::RAM_SIZE as u64,
            last_seq: -1,
            pause_cause: -1,
            pause_hit_id: -1,
            pause_shim_cause: -1,
            session_fatal: false,
            fatal_reason: 0,
            test_busy: false,
            test_sb_busy: false,
        }
    }

    /// Reset all DM state to its power-on values (dmactive=0).
    /// The width mode survives: it describes the attached ring,
    /// not DM register state, and dmactive toggling must not
    /// silently revert a v2 session to the 64-slot ring.
    fn reset(&mut self) {
        let (xlen, ring_v2, ram_base, ram_size) =
            (self.xlen, self.ring_v2, self.ram_base, self.ram_size);
        *self = DmState::new();
        self.xlen = xlen;
        self.ring_v2 = ring_v2;
        self.ram_base = ram_base;
        self.ram_size = ram_size;
    }
}

static mut DM: DmState = DmState::new();

#[allow(static_mut_refs)]
pub(crate) fn state() -> &'static mut DmState {
    unsafe { &mut DM }
}

pub(crate) fn is_session_fatal() -> bool {
    state().session_fatal
}

/// True in ring-v2 Verilator mode, independent of architectural XLEN. Extended ring/BP slots
/// are touched only when this holds.
pub(crate) fn is_v2() -> bool {
    state().ring_v2
}

/// Attach a target width and ring mode. A zero ram_size preserves the
/// legacy RV32 ring-v1 mode; nonzero geometry selects ring v2 for either
/// XLEN. In v2, SBA is bounded to ram_base..ram_base+ram_size and the
/// geometry is published to the harness. Returns 0, -1 for unsupported
/// XLEN, -2 for zero ram_size in v2. Call before dmactive/BP arming.
#[no_mangle]
pub extern "C" fn dm_attach_width(
    xlen: i32,
    ram_base_lo: i32,
    ram_base_hi: i32,
    ram_size_lo: i32,
    ram_size_hi: i32,
) -> i32 {
    if xlen != 32 && xlen != 64 {
        return -1;
    }
    let ram_base = (ram_base_lo as u32 as u64) | ((ram_base_hi as u32 as u64) << 32);
    let ram_size = (ram_size_lo as u32 as u64) | ((ram_size_hi as u32 as u64) << 32);
    let ring_v2 = xlen == 64 || ram_size != 0;
    if ring_v2 && ram_size == 0 {
        return -2;
    }
    let s = state();
    s.xlen = xlen as u32;
    s.ring_v2 = ring_v2;
    s.ram_base = ram_base;
    s.ram_size = if ring_v2 { ram_size } else { poke::RAM_SIZE as u64 };
    if ring_v2 {
        store(slot::XLEN, xlen);
        store(slot::RAM_BASE_LO, ram_base_lo);
        store(slot::RAM_BASE_HI, ram_base_hi);
        store(slot::RAM_SIZE_LO, ram_size_lo);
        store(slot::RAM_SIZE_HI, ram_size_hi);
    }
    0
}

/// Current width mode (32 or 64).
#[no_mangle]
pub extern "C" fn dm_xlen() -> i32 {
    state().xlen as i32
}

fn is_busy() -> bool {
    let s = state();
    s.busy || s.test_busy
}

fn is_sb_busy() -> bool {
    let s = state();
    s.sb_busy || s.test_sb_busy
}

/// Set cmderr if it is currently 0 (errors never overwrite each other).
fn set_cmderr(code: u32) {
    let s = state();
    if s.cmderr == cmderr::NONE {
        s.cmderr = code;
    }
}

// ---------------------------------------------------------------------------
// Pause sync: refresh the DM's view of the ring at a pause.
// ---------------------------------------------------------------------------

/// Read the ring pause state into the DM. Refreshes the register cache
/// only on a NEW pause (seq change) — re-reading the ring at the same
/// pause would overwrite poke-updated cache values with the stale
/// snapshot. Reads dcsr via the CSR probe to learn the shim cause
/// (meaningful at a debug-mode entry pause) and sets `havereset` on a
/// cause-5 (resethaltreq) entry. Returns the control value.
pub(crate) fn sync_pause_internal() -> i32 {
    let c = load(slot::CONTROL);
    if c != control::PAUSED {
        return c;
    }
    let seq = load(slot::SEQ);
    let s = state();
    let v2 = is_v2();
    if seq != s.last_seq {
        s.last_seq = seq;
        for i in 0..32 {
            let lo = load(slot::REGS + i as i32) as u32 as u64;
            let hi = if v2 { load(slot::REGS_HI + i as i32) as u32 as u64 } else { 0 };
            s.regs[i] = lo | (hi << 32);
        }
        s.regs[0] = 0; // x0 is hardwired 0
        let pc_lo = load(slot::PC) as u32 as u64;
        let pc_hi = if v2 { load(slot::PC_HI) as u32 as u64 } else { 0 };
        s.pc = pc_lo | (pc_hi << 32);
    }
    s.pause_cause = load(slot::CAUSE);
    s.pause_hit_id = load(slot::HIT_ID);
    if v2 {
        // The harness publishes dcsr in ring [72]; no CSR poke
        // round trip. dcsr==0 means unpublished: shim unknown.
        let dcsr = load(slot::DCSR) as u32;
        if dcsr != 0 {
            let shim = ((dcsr >> 6) & 7) as i32;
            s.pause_shim_cause = shim;
            if shim == 5 {
                s.havereset = true;
            }
        } else {
            s.pause_shim_cause = -1;
        }
        return c;
    }
    // The CSR probe needs the pause (control==2); it is a poke round
    // trip while the sim is frozen.
    let (st, dcsr) = issue_poke(poke::CSR, CSR_DCSR as u32, 0);
    if st == poke::ST_OK {
        let shim = ((dcsr >> 6) & 7) as i32;
        s.pause_shim_cause = shim;
        if shim == 5 {
            // A cause-5 entry implies a reset happened.
            s.havereset = true;
        }
    } else {
        s.pause_shim_cause = -1;
    }
    c
}

// ---------------------------------------------------------------------------
// Breakpoints (DM-owned; the Target reads this set).
// ---------------------------------------------------------------------------

fn commit_bps() {
    let v2 = is_v2();
    let s = state();
    for (i, slot) in s.bp.iter().enumerate() {
        let pc = slot.map(|(pc, _)| pc).unwrap_or(0);
        bp_store_at(i as i32, pc as u32 as i32);
        if v2 {
            // BP SAB v2 hi halves at [33..64].
            bp_store_at(33 + i as i32, (pc >> 32) as u32 as i32);
        } else if i < 4 {
            store(42 + i as i32, pc as u32 as i32); // legacy ring mirror
        }
    }
    let gen = bp_load_at(BP_GEN_IDX) + 1;
    bp_store_at(BP_GEN_IDX, gen);
    store(slot::BP_GEN, gen);
}

/// Add a breakpoint (both kinds map to the same VPI PC-match slots).
/// Returns false when the PC is not representable (addr 0) or no slot
/// is free (<=32 PCs total).
pub(crate) fn bp_add(addr: u64, kind: u8) -> bool {
    if addr == 0 {
        return false; // slot value 0 == empty; addr 0 is not representable
    }
    let s = state();
    for slot in s.bp.iter_mut() {
        if let Some((pc, k)) = slot {
            if *pc == addr {
                *k |= kind;
                let _ = s;
                commit_bps();
                return true;
            }
        }
    }
    for slot in s.bp.iter_mut() {
        if slot.is_none() {
            *slot = Some((addr, kind));
            let _ = s;
            commit_bps();
            return true;
        }
    }
    false
}

/// Remove a breakpoint kind from a PC; clears the slot when no kind
/// remains. Returns false when the PC is not in the set.
pub(crate) fn bp_remove(addr: u64, kind: u8) -> bool {
    let s = state();
    for slot in s.bp.iter_mut() {
        if let Some((pc, k)) = slot {
            if *pc == addr {
                *k &= !kind;
                if *k == 0 {
                    *slot = None;
                }
                let _ = s;
                commit_bps();
                return true;
            }
        }
    }
    false
}

/// Kind mask for the breakpoint in slot `idx` (0 if the slot is empty).
pub(crate) fn bp_kind_by_slot(idx: usize) -> u8 {
    state()
        .bp
        .get(idx)
        .and_then(|s| s.map(|(_, k)| k))
        .unwrap_or(0)
}

/// PC in breakpoint slot `idx` (0 if empty).
pub(crate) fn bp_pc_by_slot(idx: usize) -> u64 {
    state()
        .bp
        .get(idx)
        .and_then(|s| s.map(|(pc, _)| pc))
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// DMI register reads.
// ---------------------------------------------------------------------------

/// dmstatus (spec 1.0). The resume-ack latch is updated lazily here: a
/// pending resume is acknowledged once the hart has left the paused
/// state. Running/halted come from the ring control: 0/1 = running,
/// 2/5 = halted, 3/4 (abort/finished) = neither.
fn read_dmstatus() -> u32 {
    let s = state();
    if s.resume_pending {
        let c = load(slot::CONTROL);
        if c != control::PAUSED {
            s.resumeack = true;
            s.resume_pending = false;
        }
    }
    let c = load(slot::CONTROL);
    let running = c == control::IDLE || c == control::RESUME;
    let halted = c == control::PAUSED || c == control::POKE_REQUEST;
    let s = state();
    let mut v: u32 = 3; // version = 3 (spec 1.0)
    v |= 1 << 7; // authenticated (no auth in v1)
    v |= 1 << 5; // hasresethaltreq (capability, always supported)
    if s.havereset {
        v |= 1 << 19; // allhavereset
        v |= 1 << 18; // anyhavereset
    }
    if s.resumeack {
        v |= 1 << 17; // allresumeack
        v |= 1 << 16; // anyresumeack
    }
    if running {
        v |= 1 << 11; // allrunning
        v |= 1 << 10; // anyrunning
    }
    if halted {
        v |= 1 << 9; // allhalted
        v |= 1 << 8; // anyhalted
    }
    v
}

/// hartinfo: nscratch=1, dataaccess=0 (CSR shadow), datasize=0 (no CSR
/// dedicated to shadowing data regs — the hart never touches them in
/// v1: no progbuf), dataaddr=0.
fn read_hartinfo() -> u32 {
    (1 << 20) | (0 << 16) | (0 << 12) | 0
}

/// abstractcs: progbufsize=0, busy, relaxedpriv=0, cmderr,
/// datacount=1 (v1) / 2 (v2, data0+data1 for aarsize=3).
fn read_abstractcs() -> u32 {
    let s = state();
    let mut v: u32 = if is_v2() { 2 } else { 1 }; // datacount
    if is_busy() {
        v |= 1 << 12; // busy
    }
    v |= (s.cmderr & 0x7) << 8;
    v
}

/// sbcs: sbversion=1, sbbusyerror, sbbusy, sbreadonaddr, sbaccess,
/// sbautoincrement, sbreadondata, sberror, sbasize=32, sbaccess32=1.
fn read_sbcs() -> u32 {
    let s = state();
    let mut v: u32 = 0;
    v |= 1 << 29; // sbversion = 1
    if s.sbbusyerror {
        v |= 1 << 22;
    }
    if is_sb_busy() {
        v |= 1 << 21; // sbbusy
    }
    if s.sbreadonaddr {
        v |= 1 << 20;
    }
    v |= (s.sbaccess & 0x7) << 17;
    if s.sbautoincrement {
        v |= 1 << 16;
    }
    if s.sbreadondata {
        v |= 1 << 15;
    }
    v |= (s.sberror & 0x7) << 12;
    if is_v2() {
        v |= 64 << 5; // sbasize = 64
        v |= 1 << 2; // sbaccess32
        v |= 1 << 3; // sbaccess64
        v |= 1 << 1; // sbaccess16
        v |= 1 << 0; // sbaccess8
    } else {
        v |= 32 << 5; // sbasize = 32
        v |= 1 << 2; // sbaccess32
    }
    v
}

pub(crate) fn read_dmreg(addr: i32) -> u32 {
    match addr {
        ADDR_DATA0 => state().data0,
        // data1: hardwired 0 in v1 (datacount=1); the hi half of
        // a 64-bit abstract transfer in v2 (datacount=2).
        ADDR_DATA1 => if is_v2() { state().data1 } else { 0 },
        ADDR_DMCONTROL => {
            // haltreq reads back whether a halt is outstanding
            // (v1: the ring level; v2: [41] sequence past the
            // harness baseline [119]); resumereq and the W1
            // pulses read 0; hartreset/ndmreset/hasel/hartsel
            // read 0 (not implemented, WARL 0).
            let halt = crate::halt_outstanding();
            let dmactive = if state().dmactive { 1u32 } else { 0 };
            ((halt as u32) << 31) | dmactive
        }
        ADDR_DMSTATUS => read_dmstatus(),
        ADDR_HARTINFO => read_hartinfo(),
        ADDR_ABSTRACTCS => read_abstractcs(),
        ADDR_COMMAND => 0,      // write-only (WARZ)
        ADDR_ABSTRACTAUTO => 0, // not implemented
        ADDR_SBCS => read_sbcs(),
        ADDR_SBADDRESS0 => state().sbaddress0,
        ADDR_SBADDRESS1 => if is_v2() { state().sbaddress1 } else { 0 },
        ADDR_SBDATA0 => {
            // A read triggers a fresh bus read when sbreadondata is set.
            if state().sbreadondata {
                let _ = sba_access(false);
            }
            state().sbdata0
        }
        // sbdata1 read never triggers (sbreadondata triggers on
        // sbdata0); 0 in v1.
        ADDR_SBDATA1 => if is_v2() { state().sbdata1 } else { 0 },
        _ => 0, // unimplemented registers read 0
    }
}

// ---------------------------------------------------------------------------
// DMI register writes.
// ---------------------------------------------------------------------------

/// Apply a dmcontrol write. Returns 0. Processing order (documented):
/// dmactive first (0 resets all DM state and the rest of the write is
/// ignored, per spec); then ackhavereset, set/clrresethaltreq (clr wins
/// if both are set), resumereq (ignored if haltreq is set in the same
/// write, or if the hart is running, or while dmactive=0), haltreq.
/// hartreset / ndmreset / hasel / hartsel / keepalive are WARL 0
/// (ignored, not implemented in v1).
fn write_dmcontrol(val: u32) {
    let v = val as u32;
    // dmactive=0 resets the DM; the rest of the write is ignored.
    if v & 1 == 0 {
        // Clear the breakpoint set in the BP table too (DM state).
        state().reset();
        commit_bps();
        return;
    }
    state().dmactive = true;
    if v & (1 << 28) != 0 {
        state().havereset = false; // ackhavereset
    }
    // setresethaltreq is suppressed when clrresethaltreq is also set.
    if v & (1 << 2) != 0 {
        state().resethaltreq = false; // clrresethaltreq
    } else if v & (1 << 3) != 0 {
        state().resethaltreq = true; // setresethaltreq
    }
    // resumereq: ignored if haltreq is set in this write, if the hart
    // is running, while the session is fatal, or while the DM was just
    // (re)activated with no pause.
    if v & (1 << 30) != 0 && v & (1 << 31) == 0 && !state().session_fatal {
        if load(slot::CONTROL) == control::PAUSED {
            let s = state();
            s.resumeack = false;
            s.resume_pending = true;
            crate::dm_resume();
        }
    }
    // haltreq: 1 issues a halt (running hart), 0 cancels an outstanding
    // halt request.
    if v & (1 << 31) != 0 {
        crate::dm_halt();
    } else {
        // Cancel: rewind the sequence to the sim baseline
        // ([119] v2 / [54] v1). Best-effort against a halt
        // landing concurrently (the pause then still arrives,
        // as with a level cancel racing debug entry).
        let consumed = if is_v2() {
            slot::HALT_CONSUMED
        } else {
            slot::HALT_CONSUMED_V1
        };
        store(slot::HALT_REQ, load(consumed));
    }
    // hartreset[29], ackunavail[27], hasel[26], hartsel[25:6],
    // setkeepalive[5], clrkeepalive[4], ndmreset[1]: ignored (WARL 0).
}

/// Write abstractcs: only the cmderr field has an effect (W1C). A write
/// while busy defers cmderr=1 until the busy state clears (spec).
fn write_abstractcs(val: u32) {
    if is_busy() {
        state().busy_pending_cmderr1 = true;
    }
    let clear = (val >> 8) & 0x7;
    if clear != 0 {
        let s = state();
        s.cmderr &= !clear;
    }
}

/// Execute one Access Register abstract command (cmdtype=0). See the
/// module doc comment for the case table. `busy` is held for the
/// duration (synchronous execution); the test hook can force it.
fn exec_command(cmd: u32) {
    // A command issued while cmderr != 0 is ignored (spec).
    if state().cmderr != cmderr::NONE {
        return;
    }
    if is_busy() {
        set_cmderr(cmderr::BUSY);
        return;
    }
    if !state().dmactive {
        set_cmderr(cmderr::HALTRESUME);
        return;
    }
    if state().session_fatal {
        set_cmderr(cmderr::HALTRESUME);
        return;
    }
    let cmdtype = (cmd >> 24) & 0xff;
    if cmdtype != 0 {
        set_cmderr(cmderr::NOTSUP);
        return;
    }
    let aarsize = (cmd >> 20) & 0x7;
    let postinc = (cmd >> 21) & 1 != 0;
    let postexec = (cmd >> 18) & 1 != 0;
    let transfer = (cmd >> 17) & 1 != 0;
    let write = (cmd >> 16) & 1 != 0;
    let regno = (cmd & 0xffff) as u16;

    // The hart must be halted.
    let c = load(slot::CONTROL);
    if c != control::PAUSED && c != control::POKE_REQUEST {
        set_cmderr(cmderr::HALTRESUME);
        return;
    }
    // No progbuf in v1.
    if postexec {
        set_cmderr(cmderr::NOTSUP);
        return;
    }
    // transfer=0 with no postexec: a no-op that succeeds. Per the spec,
    // transfer=0 lets the debugger "just execute the Program Buffer
    // without having to worry about placing valid values into aarsize
    // or regno" — so aarsize/regno are not validated here, and there is
    // no regno increment (no access happened).
    if !transfer {
        state().command_regno = regno;
        return;
    }
    // v1: only 32-bit accesses (the poke protocol is word-only).
    // v2: 32-bit (data0, zero-extended) and 64-bit (data1:data0).
    // (Checked after the transfer=0 early return, per the spec note.)
    if aarsize != 2 && !(state().xlen == 64 && aarsize == 3) {
        set_cmderr(cmderr::NOTSUP);
        return;
    }

    // The regno shadow tracks the last command's regno; a successful
    // postincrement access advances it (16-bit wrap).
    state().command_regno = regno;
    state().busy = true;
    let result = exec_transfer(regno, write, aarsize);
    state().busy = false;
    match result {
        Ok(()) => {
            if postinc {
                // The 16-bit regno wraps to 0 on overflow (spec).
                let s = state();
                s.command_regno = s.command_regno.wrapping_add(1);
            }
        }
        Err(code) => set_cmderr(code),
    }
}

/// Perform the register transfer of an Access Register command.
/// Ok(()) on success; Err(cmderr) on failure. `data0` is the source
/// (write) / destination (read) of the transfer.
fn exec_transfer(regno: u16, write: bool, aarsize: u32) -> Result<(), u32> {
    // Transfer value: aarsize=3 is data1:data0; aarsize=2 is data0
    // zero-extended (documented choice; the UI pokes small values).
    let wide = aarsize == 3;
    let value = if wide {
        (state().data0 as u64) | ((state().data1 as u64) << 32)
    } else {
        state().data0 as u64
    };
    let store_data = |v: u64| {
        let s = state();
        s.data0 = v as u32;
        if wide {
            s.data1 = (v >> 32) as u32;
        }
    };
    match regno {
        0x1000..=0x101f => {
            // GPR x0..x31.
            let idx = (regno - 0x1000) as usize;
            if write {
                if idx == 0 {
                    // x0 writes are an architectural no-op (per 3.2).
                    return Ok(());
                }
                // Full-width register write; RV32 ring-v2 targets still
                // use a 4-byte architectural register.
                let size = if wide || state().xlen == 64 { 8 } else { 4 };
                let (status, readback) = issue_poke64(poke::REG, idx as u64, value, size);
                if status == poke::ST_NOTSUP {
                    return Err(cmderr::NOTSUP);
                }
                if status != poke::ST_OK && status != poke::ST_FORCEOK {
                    return Err(cmderr::OTHER);
                }
                let mask = if size == 8 { u64::MAX } else { 0xffff_ffff };
                if readback & mask != value & mask {
                    return Err(cmderr::OTHER);
                }
                state().regs[idx] = value; // update the DM cache
                Ok(())
            } else {
                // Read from the DM cache (the ring snapshot is stale
                // after a poke); x0 is masked to 0.
                let v = if idx == 0 { 0 } else { state().regs[idx] };
                store_data(v);
                Ok(())
            }
        }
        0x1020..=0x103f => Err(cmderr::EXC), // FPRs do not exist
        0x0000..=0x0fff => {
            // CSR.
            if write {
                // CSR writes are not supported (dm O-02; dbg_dcsr is a
                // combinational wire). Never attempted.
                return Err(cmderr::NOTSUP);
            }
            match regno {
                CSR_DCSR | CSR_DPC | CSR_DSCRATCH0 => {
                    let size = if wide { 8 } else { 4 };
                    let (status, val) = issue_poke64(poke::CSR, regno as u64, 0, size);
                    if status != poke::ST_OK {
                        return Err(cmderr::NOTSUP);
                    }
                    store_data(val);
                    Ok(())
                }
                _ => Err(cmderr::EXC), // the register does not exist
            }
        }
        _ => Err(cmderr::EXC), // reserved regno: does not exist
    }
}

/// One SBA access. `is_write`: poke MEM with sbdata1:sbdata0, or
/// MEMREAD into sbdata1:sbdata0. Access size is 1<<sbaccess bytes:
/// v1 allows only sbaccess=2 (32-bit, RAM 0..0x20000, as before);
/// v2 allows sbaccess 0..3 (8/16/32/64-bit) bounded to
/// ram_base..ram_base+ram_size, issued as a poke with poke_size.
/// Returns Ok(value) for a read, Ok(0) for a write. On failure sets
/// sberror and returns Err(()). While sberror is non-zero no new
/// access is initiated (spec).
fn sba_access(is_write: bool) -> Result<u64, ()> {
    let s = state();
    if !s.dmactive {
        let _ = s;
        set_sberror(sberr::OTHER);
        return Err(());
    }
    if s.session_fatal {
        let _ = s;
        set_sberror(sberr::OTHER);
        return Err(());
    }
    if s.sberror != sberr::NONE {
        return Err(()); // refused; sberror stays until W1C-cleared
    }
    if is_sb_busy() {
        state().sbbusyerror = true;
        return Err(());
    }
    let v2 = is_v2();
    if (!v2 && s.sbaccess != 2) || (v2 && s.sbaccess > 3) {
        let _ = s;
        set_sberror(sberr::SIZE);
        return Err(());
    }
    let size: u64 = 1 << s.sbaccess;
    let addr = if v2 {
        (s.sbaddress0 as u64) | ((s.sbaddress1 as u64) << 32)
    } else {
        s.sbaddress0 as u64
    };
    if addr % size != 0 {
        let _ = s;
        set_sberror(sberr::ALIGN);
        return Err(());
    }
    let (ram_base, ram_size) = (s.ram_base, s.ram_size);
    if addr < ram_base || addr - ram_base > ram_size || size > ram_size - (addr - ram_base) {
        let _ = s;
        set_sberror(sberr::ADDR);
        return Err(());
    }
    // No running access (O-03): the poke protocol needs a pause.
    if load(slot::CONTROL) != control::PAUSED {
        let _ = s;
        set_sberror(sberr::OTHER);
        return Err(());
    }
    let data = (s.sbdata0 as u64) | ((s.sbdata1 as u64) << 32);
    state().sb_busy = true;
    let (status, val) = if is_write {
        issue_poke64(poke::MEM, addr, data, size as u32)
    } else {
        issue_poke64(poke::MEMREAD, addr, 0, size as u32)
    };
    state().sb_busy = false;
    if status == -1 {
        set_sberror(sberr::TIMEOUT);
        return Err(());
    }
    if status != poke::ST_OK {
        set_sberror(sberr::OTHER);
        return Err(());
    }
    if !is_write {
        let mask = if size >= 8 { u64::MAX } else { (1u64 << (size * 8)) - 1 };
        let v = val & mask;
        let s = state();
        s.sbdata0 = v as u32;
        s.sbdata1 = (v >> 32) as u32;
    }
    if state().sbautoincrement {
        let next = addr.wrapping_add(size);
        let s = state();
        s.sbaddress0 = next as u32;
        s.sbaddress1 = (next >> 32) as u32;
    }
    Ok(if is_write { 0 } else { val })
}

/// Set sberror if it is currently 0 (errors never overwrite each other).
fn set_sberror(code: u32) {
    let s = state();
    if s.sberror == sberr::NONE {
        s.sberror = code;
    }
}

/// Write sbcs: R/W fields update; sberror and sbbusyerror are W1C.
/// A write while sbbusy is undefined behaviour per spec; our accesses
/// are synchronous so sbbusy is only observable via the test hook.
fn write_sbcs(val: u32) {
    let v = val as u32;
    let s = state();
    if v & (1 << 22) != 0 {
        s.sbbusyerror = false; // W1C
    }
    let clear_err = (v >> 12) & 0x7;
    if clear_err != 0 {
        s.sberror &= !clear_err; // W1C
    }
    s.sbreadonaddr = v & (1 << 20) != 0;
    s.sbaccess = (v >> 17) & 0x7;
    s.sbautoincrement = v & (1 << 16) != 0;
    s.sbreadondata = v & (1 << 15) != 0;
}

pub(crate) fn write_dmreg(addr: i32, val: i32) -> i32 {
    let v = val as u32;
    match addr {
        ADDR_DATA0 => {
            if is_busy() {
                state().busy_pending_cmderr1 = true;
            }
            state().data0 = v;
        }
        ADDR_DATA1 => {
            // v1: hardwired 0, writes ignored. v2: hi half of a
            // 64-bit abstract transfer.
            if is_v2() {
                if is_busy() {
                    state().busy_pending_cmderr1 = true;
                }
                state().data1 = v;
            }
        }
        ADDR_DMCONTROL => write_dmcontrol(v),
        ADDR_DMSTATUS | ADDR_HARTINFO => {} // read-only; writes ignored
        ADDR_ABSTRACTCS => write_abstractcs(v),
        ADDR_COMMAND => {
            // A data0 write while busy (above) already recorded the
            // deferred cmderr=1; the command itself is handled here.
            exec_command(v);
        }
        ADDR_ABSTRACTAUTO => {} // not implemented
        ADDR_SBCS => write_sbcs(v),
        ADDR_SBADDRESS0 => {
            state().sbaddress0 = v;
            if state().sbreadonaddr {
                let _ = sba_access(false);
            }
        }
        // sbaddress1 write never triggers sbreadonaddr (that is
        // sbaddress0's job): write hi first, then lo. v1: ignored.
        ADDR_SBADDRESS1 => {
            if is_v2() {
                state().sbaddress1 = v;
            }
        }
        ADDR_SBDATA0 => {
            // Store the value first (hardware-faithful: the register
            // holds the last written value even if the access fails),
            // then trigger the bus write.
            state().sbdata0 = v;
            let _ = sba_access(true);
        }
        // sbdata1 write never triggers: for a 64-bit write, store
        // hi here first, then sbdata0 triggers. v1: ignored.
        ADDR_SBDATA1 => {
            if is_v2() {
                state().sbdata1 = v;
            }
        }
        _ => {} // unimplemented registers: writes ignored
    }
    0
}

// ---------------------------------------------------------------------------
// Step (the settled CMD rule — see the module doc comment).
// ---------------------------------------------------------------------------

/// Step the hart once. Returns a `step_rc` code; on OK (0) or
/// RESUMED_NO_CMD (1) the hart has been resumed. On any negative code
/// the hart is still paused and no CMD was poked.
pub(crate) fn dm_step_inner() -> i32 {
    if state().session_fatal {
        return step_rc::FATAL;
    }
    if load(slot::CONTROL) != control::PAUSED {
        return step_rc::NOT_PAUSED;
    }
    if is_v2() {
        // Ring v2 step: resume_mode=1 + resume. No CMD RAM poke
        // (there is no DM-reserved RAM word in the Verilator
        // contract; the harness drives the ROM mailbox), and no
        // cause classification: consecutive steps and steps from
        // BP/watchpoint/entry pauses all take this path. The
        // harness reports the step-complete pause (cause 3).
        sync_pause_internal();
        crate::resume_with_mode(1);
        return step_rc::OK;
    }
    sync_pause_internal();
    let s = state();
    match (s.pause_cause, s.pause_hit_id) {
        (cause::HALT, _) => {
            // Halt / resethaltreq entry: distinguish shim cause 3 vs 5
            // via the dcsr probe taken in sync_pause.
            match s.pause_shim_cause {
                5 => step_rc::RESETHALT, // never step on a reset-halt resume
                3 => {
                    let _ = s;
                    let (status, readback) = issue_poke(poke::MEM, DM_CMD_ADDR, 1);
                    if status != poke::ST_OK || readback != 1 {
                        return step_rc::POKE_FAILED;
                    }
                    crate::dm_resume();
                    step_rc::OK
                }
                _ => step_rc::POKE_FAILED, // unknown shim cause: refuse
            }
        }
        (cause::BREAKPOINT, hit) if hit < 0 => {
            // Ebreak entry: the ROM already handles the step (patched
            // BP: step set by the ROM; literal: PEND dpc+4). Resume
            // without poking CMD.
            let _ = s;
            crate::dm_resume();
            step_rc::RESUMED_NO_CMD
        }
        (cause::BREAKPOINT, _) => {
            // VPI BP pause (Phase 3 fixes): the BP pause is now a
            // genuine debug-mode entry — the module deposits halt on
            // a PC-match and the core enters with shim cause 3, dpc
            // = BP PC — so a step is armed by poking CMD exactly like
            // a halt pause. Refuse only if the shim cause is
            // anything else (not an entry pause).
            if s.pause_shim_cause != 3 {
                return step_rc::BP_PAUSE;
            }
            let _ = s;
            let (status, readback) = issue_poke(poke::MEM, DM_CMD_ADDR, 1);
            if status != poke::ST_OK || readback != 1 {
                return step_rc::POKE_FAILED;
            }
            crate::dm_resume();
            step_rc::OK
        }
        (cause::STEP, _) => step_rc::STEP_PAUSE,
        _ => step_rc::NOT_PAUSED,
    }
}

// ---------------------------------------------------------------------------
// Stuck-in-Debug-Mode detector (the observable proxy for a ROM fault).
// ---------------------------------------------------------------------------

/// Halt challenge: the observable proxy for a core stuck in Debug Mode
/// (the ROM-fault loop signature). Call while the sim is running
/// (control==RESUME), after a resume that produced no pause/terminal
/// within the driver's bound. Issues a halt request and waits up to
/// STUCK_HALT_WAIT_MS for a pause: a normally-running core halts (the
/// watchdog deposits the level, the core enters Debug Mode at the next
/// fetch boundary, the entry callback pauses) — returns 0, and the
/// session is now paused at a halt entry (a side effect the caller
/// must expect). A core already in Debug Mode cannot produce a new
/// entry: the watchdog consumes the request (ring[41] -> 0, ring[47]
/// written) and no new pause can ever arrive — returns 1, marks the
/// session fatal, and sets abstractcs.cmderr=3 (exception); further
/// resume/step/abstract commands are then refused. Returns -1 if the
/// check does not apply (not running) or is inconclusive (no pause,
/// but the request was never consumed — the watchdog never observed
/// it, so the sim may not be advancing at all).
pub(crate) fn check_stuck_internal() -> i32 {
    if load(slot::CONTROL) != control::RESUME {
        return -1;
    }
    // Issue the challenge halt.
    crate::dm_halt();
    // Wait for a pause / terminal, in slices, so a state change is
    // noticed promptly.
    let mut waited = 0;
    while waited < STUCK_HALT_WAIT_MS {
        let slice = (STUCK_HALT_WAIT_MS - waited).min(250);
        wait_ring(slot::CONTROL, control::RESUME, slice);
        waited += slice;
        if load(slot::CONTROL) != control::RESUME {
            // A pause (halted normally) or a terminal arrived: the
            // core was running, not stuck.
            return 0;
        }
    }
    // No pause arrived. Was the request consumed? The watchdog
    // consumes [41] on first sight (every ~1 us sim time, i.e. ~10 ms
    // wall) — if a halt is still outstanding, the watchdog never
    // observed the request and the result is inconclusive.
    // (Outstanding is [41] past the sim baseline [119]/[54];
    // the sim baselines at pause publish / halt observation, so
    // a consumed-with-no-pause outcome means it observed the
    // request while already in Debug Mode -- the stuck
    // signature.)
    if crate::halt_outstanding() != 0 {
        return -1;
    }
    // Consumed with no pause: the watchdog saw the request while the
    // core was already in Debug Mode (its own comment: "the request
    // is satisfied by the pause in progress — just consume it"), so
    // no new entry — and no new pause — can ever arrive. Stuck.
    let s = state();
    s.session_fatal = true;
    s.fatal_reason = 1; // stuck in Debug Mode (suspected ROM fault)
    let _ = s;
    set_cmderr(cmderr::EXC);
    1
}

// ---------------------------------------------------------------------------
// Session start.
// ---------------------------------------------------------------------------

/// Zero the DM-reserved RAM words (CMD, ORIG, BP flag, PEND) via poke
/// mem writes. Must be called at a pause (the first one, before the
/// first resume); returns the number of words zeroed (4), or -1 if not
/// paused, or -2 on a poke failure. An uninitialized CMD (X) is
/// misread as "step" by the ROM, so this must run before any resume
/// from a reset-halt entry.
fn session_zero_internal() -> i32 {
    if is_v2() {
        // No DM-reserved RAM words in the Verilator contract:
        // nothing to zero. Returns 0 (words zeroed), not 4.
        return 0;
    }
    if load(slot::CONTROL) != control::PAUSED {
        return -1;
    }
    for addr in [DM_CMD_ADDR, DM_ORIG_ADDR, DM_BP_FLAG_ADDR, DM_PEND_ADDR] {
        let (status, _) = issue_poke(poke::MEM, addr, 0);
        if status != poke::ST_OK {
            return -2;
        }
    }
    4
}

/// Re-commit the DM-owned breakpoint set into the ring (for a fresh
/// sim after the SAB was reset — the DM state survives re-runs, the
/// ring does not). Returns 0.
fn session_start_internal() -> i32 {
    commit_bps();
    0
}

// ---------------------------------------------------------------------------
// WASM exports.
// ---------------------------------------------------------------------------

/// Read a DMI register (see the module doc comment for the map).
#[no_mangle]
pub extern "C" fn dm_read_dmreg(addr: i32) -> i32 {
    read_dmreg(addr) as i32
}

/// Write a DMI register. Returns 0 (effects are observed via reads;
/// abstract-command failures surface in abstractcs.cmderr, SBA
/// failures in sbcs.sberror).
#[no_mangle]
pub extern "C" fn dm_write_dmreg(addr: i32, val: i32) -> i32 {
    write_dmreg(addr, val)
}

/// Sync the DM's pause state from the ring (call after `dm_wait_pause`
/// returns a pause). Returns the control value.
#[no_mangle]
pub extern "C" fn dm_sync_pause() -> i32 {
    sync_pause_internal()
}

/// Ring cause at the last synced pause (-1 if none).
#[no_mangle]
pub extern "C" fn dm_pause_cause() -> i32 {
    state().pause_cause
}

/// Shim dcsr.cause at the last synced pause (-1 if unknown).
#[no_mangle]
pub extern "C" fn dm_pause_shim_cause() -> i32 {
    state().pause_shim_cause
}

/// Hit id at the last synced pause (-1 if none).
#[no_mangle]
pub extern "C" fn dm_pause_hit_id() -> i32 {
    state().pause_hit_id
}

/// Step the hart once (see `step_rc`). The hart is resumed on 0 / 1.
#[no_mangle]
pub extern "C" fn dm_step() -> i32 {
    dm_step_inner()
}

/// Zero the DM-reserved RAM words at session start (see
/// `session_zero_internal`).
#[no_mangle]
pub extern "C" fn dm_session_zero() -> i32 {
    session_zero_internal()
}

/// Re-commit DM-owned ring state (breakpoint set) for a fresh sim run.
#[no_mangle]
pub extern "C" fn dm_session_start() -> i32 {
    session_start_internal()
}

/// 1 if the resethaltreq latch is set, else 0.
#[no_mangle]
pub extern "C" fn dm_resethaltreq() -> i32 {
    if state().resethaltreq {
        1
    } else {
        0
    }
}

/// 1 if the session is fatal (stuck in Debug Mode), else 0.
#[no_mangle]
pub extern "C" fn dm_session_fatal() -> i32 {
    if state().session_fatal {
        1
    } else {
        0
    }
}

/// Fatal reason: 0 none, 1 stuck in Debug Mode (suspected ROM fault).
#[no_mangle]
pub extern "C" fn dm_fatal_reason() -> i32 {
    state().fatal_reason as i32
}

/// Stuck-in-Debug-Mode check (see `check_stuck_internal`).
#[no_mangle]
pub extern "C" fn dm_check_stuck() -> i32 {
    check_stuck_internal()
}

/// Current abstract-command regno shadow (for the postincrement test).
#[no_mangle]
pub extern "C" fn dm_abstract_regno() -> i32 {
    state().command_regno as i32
}

/// DM register cache read (x`idx`, x0 masked to 0). -1 outside 0..32.
#[no_mangle]
pub extern "C" fn dm_cache_reg(idx: i32) -> i32 {
    if !(0..32).contains(&idx) {
        return -1;
    }
    state().regs[idx as usize] as u32 as i32
}

/// DM register cache hi half (x`idx` >> 32; 0 in v1). -1 outside 0..32.
#[no_mangle]
pub extern "C" fn dm_cache_reg_hi(idx: i32) -> i32 {
    if !(0..32).contains(&idx) {
        return -1;
    }
    (state().regs[idx as usize] >> 32) as u32 as i32
}

/// Add a breakpoint to the DM-owned set (kind: 1 = SW, 2 = HW).
/// Returns 1 on success, 0 when refused (addr 0 or no free slot).
#[no_mangle]
pub extern "C" fn dm_add_bp(addr: i32, kind: i32) -> i32 {
    if bp_add(addr as u32 as u64, kind as u8) {
        1
    } else {
        0
    }
}

/// Add a 64-bit breakpoint (ring v2; commits lo [0..31] and hi
/// [33..64] BP SAB slots). Returns 1 on success, 0 when refused
/// (addr 0 or no free slot).
#[no_mangle]
pub extern "C" fn dm_add_bp64(addr_lo: i32, addr_hi: i32, kind: i32) -> i32 {
    let addr = (addr_lo as u32 as u64) | ((addr_hi as u32 as u64) << 32);
    if bp_add(addr, kind as u8) {
        1
    } else {
        0
    }
}

/// Remove a breakpoint kind from the DM-owned set. Returns 1 on
/// success, 0 when the PC is not in the set.
#[no_mangle]
pub extern "C" fn dm_remove_bp(addr: i32, kind: i32) -> i32 {
    if bp_remove(addr as u32 as u64, kind as u8) {
        1
    } else {
        0
    }
}

/// Remove a 64-bit breakpoint kind (ring v2). Returns 1 on
/// success, 0 when the PC is not in the set.
#[no_mangle]
pub extern "C" fn dm_remove_bp64(addr_lo: i32, addr_hi: i32, kind: i32) -> i32 {
    let addr = (addr_lo as u32 as u64) | ((addr_hi as u32 as u64) << 32);
    if bp_remove(addr, kind as u8) {
        1
    } else {
        0
    }
}

/// PC in breakpoint slot `idx` (0 if empty). -1 outside 0..32.
#[no_mangle]
pub extern "C" fn dm_bp_slot(idx: i32) -> i32 {
    if !(0..BP_SLOT_COUNT as i32).contains(&idx) {
        return -1;
    }
    bp_pc_by_slot(idx as usize) as u32 as i32
}

/// Hi half of the PC in breakpoint slot `idx` (0 if empty/v1).
/// -1 outside 0..32.
#[no_mangle]
pub extern "C" fn dm_bp_slot_hi(idx: i32) -> i32 {
    if !(0..BP_SLOT_COUNT as i32).contains(&idx) {
        return -1;
    }
    (bp_pc_by_slot(idx as usize) >> 32) as u32 as i32
}

/// Test-only: force the abstract-command busy state (1) or clear it
/// (0). Clearing applies a deferred cmderr=1 if an abstractcs/data
/// access happened while busy. Returns 0.
#[no_mangle]
pub extern "C" fn dm_test_set_busy(v: i32) -> i32 {
    let s = state();
    s.test_busy = v != 0;
    if !s.test_busy && s.busy_pending_cmderr1 {
        s.busy_pending_cmderr1 = false;
        let _ = s;
        set_cmderr(cmderr::BUSY);
    }
    0
}

/// Test-only: force the SBA busy state (1) or clear it (0).
#[no_mangle]
pub extern "C" fn dm_test_set_sb_busy(v: i32) -> i32 {
    state().test_sb_busy = v != 0;
    0
}

/// Test-only backdoor: issue one raw poke and return its status
/// (see `issue_poke`). Used to stage the CMD-lingering hazard that
/// `dm_step` refuses to stage. Returns the poke status, or a negative
/// sentinel (-2 not paused, -1 timeout, -3 finished/aborted).
#[no_mangle]
pub extern "C" fn dm_test_poke(req: i32, arg1: i32, arg2: i32) -> i32 {
    let (status, _) = issue_poke(req, arg1 as u32, arg2 as u32);
    status
}

/// Is the ROM address `addr` inside the debug ROM (for the fault rule)?
/// The DM cannot read fault_pc with the 2.2 module (the probe serves
/// only dcsr/dpc/dscratch0); this helper exists for the future module
/// change that exposes it, and for the test to classify a staged fault.
#[no_mangle]
pub extern "C" fn dm_in_rom(addr: i32) -> i32 {
    let a = addr as u32;
    if (ROM_BASE..ROM_END).contains(&a) {
        1
    } else {
        0
    }
}
