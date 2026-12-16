//! gdbstub Target (Riscv32) over the ring API — Phase 3 item 3.2.
//!
//! Architecture
//! ------------
//! * `Picorv32Target` implements gdbstub's `Target` for `Riscv32`
//!   (gdbstub_arch 0.3.3). All Target methods are synchronous and read the
//!   register snapshot cached from the ring at the last pause; the VPI module
//!   only refreshes the ring snapshot at a pause, so the Target keeps its own
//!   cache (`regs`/`pc`), refreshed by the event loop when a new pause is
//!   observed and updated by successful GPR pokes. A `g` issued right after a
//!   `P` therefore returns the poked value, not the stale ring slot.
//! * Breakpoints: BOTH Z0 (software) and Z1 (hardware) map to the same VPI
//!   PC-match slots (BP-table SAB, <=32 PCs total across both kinds). The VPI
//!   mechanism is a PC comparator (`cbValueChange` on `reg_pc`); there is no
//!   instruction-replacement path in the sim, so Z0 cannot be "software" in
//!   the usual sense — the observable behaviour (pause when pc == addr) is
//!   identical for both, and GDB's `break` (Z0) is the primary verb, so Z0
//!   must work. `kind` is ignored (PC-match is address-only). A slot stores
//!   a kind mask (SW=1, HW=2); the stop reason prefers HwBreak when the HW
//!   bit is set, else SwBreak. A breakpoint at addr 0 is not representable
//!   (slot value 0 == empty) -> `Ok(false)`.
//! * Single-step: the DM owns the step decision (`dm::dm_step_inner`,
//!   item 3.3 — the settled CMD rule). The ROM's CMD=1 path is poked
//!   (RAM 0x3008 = 1) only at a halt/resethaltreq entry pause, and the
//!   target resumed; the core re-enters with cause=4 (ring cause 3 ->
//!   `DoneStep`). At an ebreak-entry pause the DM resumes WITHOUT a CMD
//!   poke (the ROM arms the step itself); at a step-completion, VPI BP,
//!   or reset-halt pause the DM refuses the step.
//!   Step from a VPI breakpoint pause CANNOT be refused with an error:
//!   gdbstub's `SingleThreadSingleStep::step` returns `Result<(), E>`, and
//!   an `Err` is mapped to a fatal `GdbStubError::TargetError` that
//!   terminates the whole session (there is no non-fatal channel here, and
//!   not advertising single-step at all makes `s` fail the same way with
//!   `UnexpectedStepPacket`). So a step from a BP pause RESUMES the target
//!   and the event loop reports the next stop (a BP hit or DONE) — it
//!   behaves as a continue, NOT a +1 step. Documented limitation, not a
//!   bug to work around: a BP pause leaves the core outside debug mode,
//!   so the ROM step path cannot apply; the halt_req set while paused is
//!   consumed as stale on resume (O-06 F1) and a re-set race cannot
//!   guarantee a +1 step. Module-level fix (BP hits should enter debug
//!   mode) is a follow-up, out of scope for 3.2. A failed CMD poke falls
//!   back to a plain resume for the same reason (never kill the session
//!   for a step).
//! * PC writes are REFUSED with `TargetError::Errno(38)` (ENOSYS -> wire
//!   E26, the cmderr=2 mapping). Never silently no-op, never attempt the VPI
//!   PC poke (O-02 proved it does not redirect execution). `write_registers`
//!   checks pc FIRST and refuses the whole write before any poke
//!   (atomicity: a refused `G` applies nothing).
//! * CSR reads via poke req=4 (dcsr 0x7b0, dpc 0x7b1, dscratch0 0x7b2 — the
//!   2.2 module returns status=1 now); anything else -> status 2 ->
//!   `Errno(38)`. CSR writes refused (`Errno(38)`). `Priv` returns 3
//!   (prv hardwired 3). FPRs -> `Errno(38)` (no FP in PicoRV32).
//! * Memory: word-wise via poke req=6 (read) / req=2 (write), RAM-only
//!   0x00000..0x1FFFF. Unaligned accesses are handled by aligning down and
//!   slicing (read) / read-modify-write (write). A partial read returns the
//!   bytes read so far if > 0, else an error; a write with any part out of
//!   range is refused entirely, before any poke.
//! * Pokes only while paused (control == 2). A poke issued while running is
//!   refused (`NonFatal`), never applied mid-cycle.
//!
//! Stop reasons (ring cause -> `SingleThreadStopReason<u32>`):
//!   1 (breakpoint) -> `SwBreak`/`HwBreak` per the per-PC kind record
//!     (hit_id >= 0), or `SwBreak` for an ebreak entry (hit_id == -1 — the
//!     ebreak instruction itself is the trap that caused the stop);
//!   2 (halt) -> `Signal(SIGINT)`; 3 (step) -> `DoneStep`; 4 (done) ->
//!   `Exited(0)`; 5 (timeout) -> `Signal(SIGALRM)`; 6 (trap) ->
//!   `Signal(SIGILL)`; 7 (abort) -> `Terminated(SIGKILL)`; 8 (watchpoint)
//!   -> `Signal(SIGTRAP)` (no HwWatchpoint IDET is implemented in 3.2, so
//!   a watchpoint hit reports as a trap); 0 (timed) / anything else ->
//!   `Signal(SIGTRAP)` fallback.
//!
//! GDB channel
//! -----------
//! gdbstub's `Connection` runs over a SECOND SharedArrayBuffer (1024 Int32
//! slots = 4 KiB) shared between the GDB client (driver thread / page) and
//! the DM worker:
//!   [0] rx_doorbell (0/1)  [1] rx_head (driver write index, bytes)
//!   [2] rx_tail (Rust read index, bytes)  [3] tx_head (Rust write index)
//!   [4] tx_tail (driver read index)  [5] tx_doorbell (0/1)
//!   [8..264]   rx bytes (1024)  [264..520] tx bytes (1024)
//! A second SAB is required because the driver thread must notify the
//! doorbell directly: the DM worker blocks in `Atomics.wait` on the ring and
//! cannot run an event loop to process a postMessage, which would deadlock
//! the \x03 path. Host imports: `gdb_rx_read` / `gdb_rx_peek` /
//! `gdb_rx_wait(timeout_ms)` / `gdb_tx_write(byte)` / `gdb_tx_flush`.
//!
//! Driver model
//! ------------
//! `dm_gdb_run()` runs `GdbStub::run_blocking::<DmEventLoop>` on the calling
//! thread (the DM worker in the browser; the main thread in Node). It blocks
//! until the client detaches (`D`) or the stub errors. The Target methods
//! stay synchronous over the cached snapshot; the wait loop lives in
//! `DmEventLoop::wait_for_stop_reason`, which polls the ring (5 ms
//! `ring_wait`) and the connection's `peek()` in the same loop, so a Ctrl-C
//! arriving while running is observed within 5 ms. `on_interrupt` issues
//! `dm_halt()` and returns `None`, deferring the stop reason to the ensuing
//! halt pause (the ring cause field is the authority).
//!
//! gdbstub quirk (verified in the 0.7.10 source, `stub/mod.rs` +
//! `stub/state_machine.rs`): a \x03 is only reported as a stop while the
//! stub is in the Running state. The sim runs on its own, but the stub
//! starts in Idle (it only enters Running on a `c`/`s`), so a \x03 sent
//! while Idle is deferred until the next packet — and a client waiting
//! for the S02 reply deadlocks with the stub waiting for a byte.
//! The scripted client therefore sends `c` FIRST (a no-op resume: the
//! sim is already running; it just puts the stub in Running), waits for
//! the ack only, then sends \x03 and reads the S02 stop reply (which is
//! the `c`'s reply). `on_interrupt` returning `None` is correct for the
//! Running path: the state machine returns to Running and
//! `wait_for_stop_reason` reports the halt pause when it arrives.

use gdbstub::common::Signal;
use gdbstub::conn::{Connection, ConnectionExt};
use gdbstub::stub::run_blocking::{BlockingEventLoop, Event, WaitForStopReasonError};
use gdbstub::stub::{GdbStub, SingleThreadStopReason};
use gdbstub::target::ext::base::single_register_access::{
    SingleRegisterAccess, SingleRegisterAccessOps,
};
use gdbstub::target::ext::base::singlethread::{
    SingleThreadBase, SingleThreadResume, SingleThreadResumeOps, SingleThreadSingleStep,
    SingleThreadSingleStepOps,
};
use gdbstub::target::ext::base::BaseOps;
use gdbstub::target::ext::breakpoints::{
    Breakpoints, BreakpointsOps, HwBreakpoint, HwBreakpointOps, SwBreakpoint, SwBreakpointOps,
};
use gdbstub::target::{Target, TargetError, TargetResult};
use gdbstub_arch::riscv::reg::id::RiscvRegId;
use gdbstub_arch::riscv::reg::RiscvCoreRegs;
use gdbstub_arch::riscv::Riscv32;

use crate::poke;
use crate::slot;
use crate::{issue_poke, load, wait_ring};

// ---------------------------------------------------------------------------
// Ring slot indices / constants used only by this module.
// ---------------------------------------------------------------------------

/// ENOSYS -> wire E26, the cmderr=2 mapping (operation not supported by the
/// debug hardware / shim).
const ERRNO_NOTSUP: u8 = 38;

// ---------------------------------------------------------------------------
// GDB channel host imports (JS-provided, over the second SAB).
// ---------------------------------------------------------------------------

#[link(wasm_import_module = "env")]
extern "C" {
    /// Pop a byte from the rx ring; -1 if empty.
    fn gdb_rx_read() -> i32;
    /// Peek at the next rx byte without consuming; -1 if empty.
    fn gdb_rx_peek() -> i32;
    /// Atomics.wait on the rx doorbell for up to `timeout_ms` ms.
    /// Returns 0 ok / 1 not-equal / 2 timed-out.
    fn gdb_rx_wait(timeout_ms: i32) -> i32;
    /// Push a byte into the tx ring; 0 ok, -1 if full.
    fn gdb_tx_write(byte: i32) -> i32;
    /// Raise the tx doorbell and notify the driver; 0.
    fn gdb_tx_flush() -> i32;
}

// ---------------------------------------------------------------------------
// GdbConn: gdbstub Connection over the second SAB.
// ---------------------------------------------------------------------------

pub struct GdbConn;

impl Connection for GdbConn {
    type Error = ();

    fn write(&mut self, byte: u8) -> Result<(), ()> {
        if unsafe { gdb_tx_write(byte as i32) } == 0 {
            Ok(())
        } else {
            Err(())
        }
    }

    fn flush(&mut self) -> Result<(), ()> {
        unsafe {
            gdb_tx_flush();
        }
        Ok(())
    }
}

impl ConnectionExt for GdbConn {
    fn read(&mut self) -> Result<u8, ()> {
        loop {
            let b = unsafe { gdb_rx_read() };
            if b >= 0 {
                return Ok(b as u8);
            }
            // No bytes: wait up to 1 s for the doorbell, then re-check.
            // Indefinite blocking is correct here — gdbstub only calls
            // read() while waiting for a packet; the session ends when the
            // client detaches or the driver kills the worker.
            unsafe {
                gdb_rx_wait(1000);
            }
        }
    }

    fn peek(&mut self) -> Result<Option<u8>, ()> {
        let b = unsafe { gdb_rx_peek() };
        Ok(if b >= 0 { Some(b as u8) } else { None })
    }
}

// ---------------------------------------------------------------------------
// Pause state cached from the ring at the last observed pause.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct PauseState {
    cause: i32,
    hit_id: i32,
}

// ---------------------------------------------------------------------------
// Picorv32Target
// ---------------------------------------------------------------------------

pub struct Picorv32Target {
    /// seq of the last pause reported to the stub (-1 == none yet).
    last_seq: i32,
    /// The pause currently being reported / acted on.
    pause: PauseState,
    /// Register cache: refreshed from the ring at each pause, updated by
    /// successful GPR pokes. The ring snapshot is only refreshed by the
    /// module at a pause, so this cache is the Target's source of truth.
    regs: [u32; 32],
    /// PC cache (ring [3] at the pause). Never written by pokes.
    pc: u32,
}

impl Picorv32Target {
    pub fn new() -> Self {
        Picorv32Target {
            last_seq: -1,
            pause: PauseState::default(),
            regs: [0; 32],
            pc: 0,
        }
    }

    /// Refresh the register/PC cache from the ring snapshot. Called by the
    /// event loop when a new pause is observed.
    fn refresh_cache(&mut self) {
        for i in 0..32 {
            self.regs[i] = load(slot::REGS + i as i32) as u32;
        }
        self.regs[0] = 0; // x0 is hardwired 0
        self.pc = load(slot::PC) as u32;
    }

    /// Map the cached pause to a gdbstub stop reason.
    fn stop_reason(&self) -> SingleThreadStopReason<u32> {
        match self.pause.cause {
            1 => {
                // Breakpoint / ebreak entry.
                if self.pause.hit_id >= 0 {
                    let idx = self.pause.hit_id as usize;
                    // The breakpoint set is DM-owned (dm.rs, item 3.3);
                    // the kind comes from the DM's slot record.
                    let hw = crate::dm::bp_kind_by_slot(idx) & crate::dm::BP_HW != 0;
                    if hw {
                        SingleThreadStopReason::HwBreak(())
                    } else {
                        SingleThreadStopReason::SwBreak(())
                    }
                } else {
                    // ebreak entry (hit_id == -1): the ebreak instruction
                    // itself caused the stop.
                    SingleThreadStopReason::SwBreak(())
                }
            }
            2 => SingleThreadStopReason::Signal(Signal::SIGINT),
            3 => SingleThreadStopReason::DoneStep,
            4 => SingleThreadStopReason::Exited(0),
            5 => SingleThreadStopReason::Signal(Signal::SIGALRM),
            6 => SingleThreadStopReason::Signal(Signal::SIGILL),
            7 => SingleThreadStopReason::Terminated(Signal::SIGKILL),
            8 => SingleThreadStopReason::Signal(Signal::SIGTRAP),
            _ => SingleThreadStopReason::Signal(Signal::SIGTRAP),
        }
    }

    /// Poke a GPR and update the cache on success.
    fn poke_gpr(&mut self, idx: u32, val: u32) -> TargetResult<(), Self> {
        let (status, readback) = issue_poke(poke::REG, idx as u32, val);
        if status != poke::ST_OK && status != poke::ST_FORCEOK {
            // status 4 (ok-via-force) is also a success for regs (see
            // dm-o02: the force fallback sticks the value).
            return Err(TargetError::NonFatal);
        }
        if readback != val {
            return Err(TargetError::NonFatal);
        }
        self.regs[idx as usize] = val;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------

impl Target for Picorv32Target {
    type Arch = Riscv32;
    type Error = ();

    fn base_ops(&mut self) -> BaseOps<'_, Self::Arch, Self::Error> {
        BaseOps::SingleThread(self)
    }

    fn support_breakpoints(&mut self) -> Option<BreakpointsOps<'_, Self>> {
        Some(self)
    }
}

impl SingleThreadBase for Picorv32Target {
    fn read_registers(&mut self, regs: &mut RiscvCoreRegs<u32>) -> TargetResult<(), Self> {
        if load(slot::CONTROL) != 2 {
            // Not paused: no valid register state exists.
            return Err(TargetError::NonFatal);
        }
        for i in 0..32 {
            regs.x[i] = if i == 0 { 0 } else { self.regs[i] };
        }
        regs.pc = self.pc;
        Ok(())
    }

    fn write_registers(&mut self, regs: &RiscvCoreRegs<u32>) -> TargetResult<(), Self> {
        if load(slot::CONTROL) != 2 {
            return Err(TargetError::NonFatal);
        }
        // PC first: a refused write applies NOTHING (atomicity).
        if regs.pc != self.pc {
            return Err(TargetError::Errno(ERRNO_NOTSUP));
        }
        for i in 1..32 {
            if regs.x[i] != self.regs[i] {
                self.poke_gpr(i as u32, regs.x[i])?;
            }
        }
        Ok(())
    }

    fn support_single_register_access(&mut self) -> Option<SingleRegisterAccessOps<'_, (), Self>> {
        Some(self)
    }

    fn read_addrs(&mut self, start_addr: u32, data: &mut [u8]) -> TargetResult<usize, Self> {
        if data.is_empty() {
            return Ok(0);
        }
        // A read entirely out of range returns no bytes (error below);
        // a partial read past the end returns the bytes read so far.
        let mut read = 0usize;
        while read < data.len() {
            let addr = start_addr + read as u32;
            if addr >= poke::RAM_SIZE {
                break;
            }
            let word_addr = addr & !3;
            let (status, word) = issue_poke(poke::MEMREAD, word_addr, 0);
            if status != poke::ST_OK {
                break;
            }
            let off = (addr & 3) as usize;
            let bytes = word.to_le_bytes();
            let take = (4 - off).min(data.len() - read);
            data[read..read + take].copy_from_slice(&bytes[off..off + take]);
            read += take;
        }
        if read == 0 {
            Err(TargetError::NonFatal)
        } else {
            Ok(read)
        }
    }

    fn write_addrs(&mut self, start_addr: u32, data: &[u8]) -> TargetResult<(), Self> {
        if data.is_empty() {
            return Ok(());
        }
        // Refuse the whole write up front if any part is out of range.
        let end = start_addr.checked_add(data.len() as u32);
        match end {
            Some(e) if e <= poke::RAM_SIZE => {}
            _ => return Err(TargetError::NonFatal),
        }
        let mut written = 0usize;
        while written < data.len() {
            let addr = start_addr + written as u32;
            let word_addr = addr & !3;
            let off = (addr & 3) as usize;
            let take = (4 - off).min(data.len() - written);
            let mut word = if take == 4 {
                [0u8; 4]
            } else {
                // Read-modify-write for a partial word.
                let (status, cur) = issue_poke(poke::MEMREAD, word_addr, 0);
                if status != poke::ST_OK {
                    return Err(TargetError::NonFatal);
                }
                cur.to_le_bytes()
            };
            word[off..off + take].copy_from_slice(&data[written..written + take]);
            let (status, _) = issue_poke(poke::MEM, word_addr, u32::from_le_bytes(word));
            if status != poke::ST_OK {
                return Err(TargetError::NonFatal);
            }
            written += take;
        }
        Ok(())
    }

    fn support_resume(&mut self) -> Option<SingleThreadResumeOps<'_, Self>> {
        Some(self)
    }
}

impl SingleThreadResume for Picorv32Target {
    fn resume(&mut self, _signal: Option<Signal>) -> Result<(), Self::Error> {
        crate::dm_resume();
        Ok(())
    }

    fn support_single_step(&mut self) -> Option<SingleThreadSingleStepOps<'_, Self>> {
        Some(self)
    }
}

impl SingleThreadSingleStep for Picorv32Target {
    fn step(&mut self, _signal: Option<Signal>) -> Result<(), Self::Error> {
        // NOTE: this returns Result<(), ()> — an Err is session-fatal in
        // gdbstub, so a step can never be "refused" here. The DM owns the
        // step decision (dm::dm_step_inner, item 3.3, as amended by the
        // Phase 3 fixes): it arms the CMD step at a halt entry pause and
        // at a VPI BP pause (now a genuine debug-mode entry, shim cause
        // 3), resumes without a CMD poke at an ebreak-entry pause (the
        // ROM handles the step), and refuses at a step-completion or
        // reset-halt pause. Any refusal falls back to a plain resume —
        // the step then behaves as a continue, NOT a +1 step.
        // (The 3.2 BP-pause behaviour is fixed by the module change;
        // the step-completion refusal remains.)
        let rc = crate::dm::dm_step_inner();
        if rc < 0 {
            crate::dm_resume();
        }
        Ok(())
    }
}

impl SingleRegisterAccess<()> for Picorv32Target {
    fn read_register(
        &mut self,
        _tid: (),
        reg_id: RiscvRegId<u32>,
        buf: &mut [u8],
    ) -> TargetResult<usize, Self> {
        match reg_id {
            RiscvRegId::Gpr(i) => {
                if i > 31 {
                    return Err(TargetError::NonFatal);
                }
                let v = if i == 0 { 0 } else { self.regs[i as usize] };
                let bytes = v.to_le_bytes();
                let n = buf.len().min(4);
                buf[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            }
            RiscvRegId::Pc => {
                let bytes = self.pc.to_le_bytes();
                let n = buf.len().min(4);
                buf[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            }
            RiscvRegId::Csr(csr) => {
                // CSR probe (poke req=4). The 2.2 module reads the shim's
                // dcsr/dpc/dscratch0 (status=1); anything else -> status 2.
                if buf.len() < 4 {
                    return Err(TargetError::NonFatal);
                }
                let (status, val) = issue_poke(poke::CSR, csr as u32, 0);
                if status != poke::ST_OK {
                    return Err(TargetError::Errno(ERRNO_NOTSUP));
                }
                buf[..4].copy_from_slice(&val.to_le_bytes());
                Ok(4)
            }
            RiscvRegId::Fpr(_) => Err(TargetError::Errno(ERRNO_NOTSUP)),
            RiscvRegId::Priv => {
                // prv hardwired 3 (no MPRV, no user mode in the shim).
                let n = buf.len().min(1);
                if n > 0 {
                    buf[0] = 3;
                }
                Ok(n)
            }
            _ => Err(TargetError::Errno(ERRNO_NOTSUP)),
        }
    }

    fn write_register(
        &mut self,
        _tid: (),
        reg_id: RiscvRegId<u32>,
        val: &[u8],
    ) -> TargetResult<(), Self> {
        match reg_id {
            RiscvRegId::Gpr(i) => {
                if i == 0 {
                    // x0 writes are an architectural no-op.
                    return Ok(());
                }
                if i > 31 || val.len() < 4 {
                    return Err(TargetError::NonFatal);
                }
                self.poke_gpr(
                    i as u32,
                    u32::from_le_bytes([val[0], val[1], val[2], val[3]]),
                )
            }
            RiscvRegId::Pc => Err(TargetError::Errno(ERRNO_NOTSUP)),
            RiscvRegId::Csr(_) => Err(TargetError::Errno(ERRNO_NOTSUP)),
            _ => Err(TargetError::Errno(ERRNO_NOTSUP)),
        }
    }
}

impl Breakpoints for Picorv32Target {
    fn support_sw_breakpoint(&mut self) -> Option<SwBreakpointOps<'_, Self>> {
        Some(self)
    }

    fn support_hw_breakpoint(&mut self) -> Option<HwBreakpointOps<'_, Self>> {
        Some(self)
    }
}

impl SwBreakpoint for Picorv32Target {
    fn add_sw_breakpoint(&mut self, addr: u32, _kind: usize) -> TargetResult<bool, Self> {
        // Both Z0 and Z1 map to the same DM-owned PC-match set (dm.rs).
        Ok(crate::dm::bp_add(addr as u64, crate::dm::BP_SW))
    }

    fn remove_sw_breakpoint(&mut self, addr: u32, _kind: usize) -> TargetResult<bool, Self> {
        Ok(crate::dm::bp_remove(addr as u64, crate::dm::BP_SW))
    }
}

impl HwBreakpoint for Picorv32Target {
    fn add_hw_breakpoint(&mut self, addr: u32, _kind: usize) -> TargetResult<bool, Self> {
        Ok(crate::dm::bp_add(addr as u64, crate::dm::BP_HW))
    }

    fn remove_hw_breakpoint(&mut self, addr: u32, _kind: usize) -> TargetResult<bool, Self> {
        Ok(crate::dm::bp_remove(addr as u64, crate::dm::BP_HW))
    }
}

// ---------------------------------------------------------------------------
// DmEventLoop: BlockingEventLoop over the ring + the GDB channel.
// ---------------------------------------------------------------------------

pub struct DmEventLoop;

impl BlockingEventLoop for DmEventLoop {
    type Target = Picorv32Target;
    type Connection = GdbConn;
    type StopReason = SingleThreadStopReason<u32>;

    fn wait_for_stop_reason(
        target: &mut Picorv32Target,
        conn: &mut GdbConn,
    ) -> Result<Event<SingleThreadStopReason<u32>>, WaitForStopReasonError<(), ()>> {
        loop {
            let c = load(slot::CONTROL);
            if c == 2 || c == 4 {
                let seq = load(slot::SEQ);
                if c == 2 && seq == target.last_seq {
                    // Stale pause: the one we already reported, seen again
                    // before the module cleared it. Fall through to the
                    // wait below; do not report it twice.
                } else {
                    target.last_seq = seq;
                    target.pause = PauseState {
                        cause: load(slot::CAUSE),
                        hit_id: load(slot::HIT_ID),
                    };
                    target.refresh_cache();
                    // Give the DM a chance to classify the pause (shim
                    // cause, havereset, resumeack) and refresh its
                    // register cache — its view is authoritative for the
                    // step decision and the stop reason.
                    crate::dm::sync_pause_internal();
                    let reason = target.stop_reason();
                    return Ok(Event::TargetStopped(reason));
                }
            }
            // Incoming GDB data (e.g. \x03) takes priority over the wait.
            if conn
                .peek()
                .map_err(WaitForStopReasonError::Connection)?
                .is_some()
            {
                let b = conn.read().map_err(WaitForStopReasonError::Connection)?;
                return Ok(Event::IncomingData(b));
            }
            // Wait up to 5 ms for a ring change, then re-check both
            // channels. (A single Atomics.wait location cannot watch both
            // the ring and the gdb doorbell; 5 ms bounds the Ctrl-C
            // latency.)
            wait_ring(slot::CONTROL, c, 5);
        }
    }

    fn on_interrupt(
        target: &mut Picorv32Target,
    ) -> Result<Option<SingleThreadStopReason<u32>>, ()> {
        // Halt the sim; defer the stop reason to the ensuing halt pause
        // (the ring cause field is the authority).
        let _ = target;
        crate::dm_halt();
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Driver export.
// ---------------------------------------------------------------------------

static mut LAST_GDB_STATUS: i32 = 0;

/// Run the GDB stub session on the calling thread. Blocks until the client
/// detaches (`D`) or the stub errors. Returns 0 on a clean disconnect, -1
/// on a stub error. `dm_gdb_status()` reports the last run's result.
#[no_mangle]
pub extern "C" fn dm_gdb_run() -> i32 {
    let mut target = Picorv32Target::new();
    let conn = GdbConn;
    let stub = GdbStub::new(conn);
    let result = stub.run_blocking::<DmEventLoop>(&mut target);
    let code = match result {
        Ok(_) => 0, // Disconnect / Kill / TargetExited / TargetTerminated
        Err(_) => -1,
    };
    unsafe {
        LAST_GDB_STATUS = code;
    }
    code
}

/// Last `dm_gdb_run` result: 0 = never ran / clean disconnect, -1 = stub
/// error.
#[no_mangle]
pub extern "C" fn dm_gdb_status() -> i32 {
    unsafe { LAST_GDB_STATUS }
}
