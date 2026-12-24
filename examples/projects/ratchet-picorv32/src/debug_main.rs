//! ratchet-picorv32 debug harness: `make debug` builds this file
//! (with src/model.rs) as build/sim-debug.wasm. The batch binary
//! (src/main.rs -> build/sim.wasm) contains none of this code and
//! is cycle-identical with or without it.
//!
//! This is the ratchet equivalent of the Verilator debug harness
//! (web-client/public/verilator/harness/harness_debug.cpp): it owns
//! the tick loop, pauses the model between ticks at instruction
//! fetch boundaries, publishes each pause snapshot into the ring
//! v2 SharedArrayBuffer, blocks in Atomics.wait (via the env.ring_*
//! imports) while paused, and services poke requests while frozen.
//! The DM worker, protocol causes and Debug tab are shared with
//! the Icarus/Verilator paths; see docs/debug-contract.md ("Ring
//! v2") for the exact slot layout, which this file mirrors:
//! 192 Int32 ring slots, 96 Int32 BP-table slots (pc lo [0..31],
//! generation [32], pc hi [33..64]), options SAB [0] snapshot
//! enable / [1] immediate-snapshot counter.
//!
//! Host imports (env.*), provided by the debug sim worker; their
//! presence in the module is what marks an artifact debug-capable
//! (the Makefile debug link adds --allow-undefined so they stay
//! imports; wasirun/Simulate refuse a module carrying them):
//!   int  ring_load(int idx)            Atomics.load(ring, idx)
//!   void ring_store(int idx, int val)  Atomics.store(ring, idx, val)
//!   int  ring_wait(int idx, int val)   Atomics.wait(ring, idx, val)
//!                                      once; a notify that does not
//!                                      change the slot also wakes
//!                                      it (immediate-snapshot).
//!   void ring_notify(int idx)          Atomics.notify(ring, idx)
//!   int  bp_load(int idx)              Atomics.load(bpTable, idx)
//!   int  options_load(int idx)         Atomics.load(options, idx)
//!   void fst_snapshot(const void* ptr, int len, int cause, int seq,
//!                     int time_lo, int time_hi)
//!                                      JS copies the bytes out of
//!                                      wasm memory and posts them
//! Everything else is WASI: UART bytes to stdout, firmware hex in
//! the preopen (build/firmware.hex, seeded by the session from
//! the ELF so RAM and symbols come from one build; firmware.hex
//! at the preopen root is accepted as a fallback), wave.fst
//! segments in the preopen root, final WHAT_DONE / WHAT_TIMEOUT /
//! WHAT_TRAP / WHAT_ABORTED line. argv carries timeout_cycles=<n>
//! (0 = no watchdog; default 1000000 when absent).
//!
//! Generic contract: the protocol machinery (`Harness<M>`) is
//! model-independent. A ratchet RISC-V model debugs by providing
//! a `DebugModel` adapter (below) that exposes, between ticks:
//!   - a fetch boundary: the next instruction's PC, not yet
//!     executed, with all earlier instructions retired (register
//!     writeback of the previous instruction visible in `regs()`);
//!   - register snapshot/poke, memory read/write over the design
//!     RAM (out-of-range refused by name/status, never wrapped);
//!   - retired-instruction count, done/trap terminal state, and
//!     the store presentation for the one write watchpoint;
//!   - ebreak recognition at the boundary and a skip operation
//!     (resume past an ebreak without trapping);
//!   - FST trace start/finish for waveform snapshot segments.
//! Copy this file, replace `PicorvDebug` with your model's
//! adapter, keep `Harness` as is. XLEN is 32 in this v1 (pc/regs
//! are u32, hi ring slots are published as 0); an RV64 model
//! widens the adapter types and fills the hi slots, the ring
//! layout does not change.
//!
//! Pause semantics (this model):
//! - Boundary: after a tick, cpu_state == fetch with
//!   decoder_trigger set. The instruction at the boundary PC
//!   (the fetch block's current_pc) has been fetched and decoded
//!   but not launched: count_instr is its index, and the previous
//!   instruction's writeback is the only pending register effect
//!   (a load completing into a pseudo-trigger boundary; `regs()`
//!   applies it virtually, pokes materialize it). Exactly one
//!   boundary per launched instruction, so breakpoints are exact
//!   PC matches, step lands on the next boundary, and step-over
//!   is the DM's temporary breakpoint at the return address, as
//!   on the other backends. Resuming launches the paused
//!   instruction, so a breakpoint at the resume PC does not
//!   re-hit until control returns to it; no suppression window
//!   is needed.
//! - Entry: pause at the first boundary (reset PC 0, which is
//!   the firmware e_entry as linked, nothing executed), halt
//!   cause. No breakpoint slot
//!   is consumed; a user breakpoint at the entry PC is satisfied
//!   by the entry pause and re-arms on the next arrival.
//! - ebreak pauses as a breakpoint (cause 1, hit id -1) before
//!   executing. Resume/step skip it: the decoded
//!   instruction is rewritten to a nop, so it retires as one
//!   instruction and the next boundary is pc+4. Poking the word
//!   at the pause PC re-decodes it (below), so an ebreak poked
//!   away executes as the new instruction and a word poked to
//!   ebreak skips on resume. ecall and other system instructions
//!   trap as in batch.
//! - Watchpoint: one write watchpoint, exact address match with
//!   mem_wstrb[0] set (word-aligned byte-lane-0, as Icarus /
//!   Verilator), detected on the CPU memory interface. The pause
//!   lands at the next fetch boundary, after the store has
//!   retired into the testbench RAM; hit address/data reported.
//! - Halt: ring [41] is a sequence counter, baselined at pause
//!   publish into [119] (see harness_debug.cpp); an outstanding
//!   increment pauses at the next fetch boundary. A halt raised
//!   after a publish -- including right after Resume -- lands.
//! - Pokes while paused: register (access widths 1/2/4/8, low
//!   bytes merged), memory read/write at widths 1/2/4/8 over
//!   RAM 0..128KiB via the testbench code array + write overlay
//!   (overlay-full and out-of-range refuse by name on stderr
//!   with a poke status, never a partial write), CSR read of
//!   dpc only (there is no dcsr/dscratch0 state; ring [72] is
//!   published 0). PC writes are refused
//!   (not-supported), never silently ignored. A memory poke
//!   touching the pause-PC word re-decodes the boundary
//!   instruction, including its launch transition, so code
//!   patches at the current PC take effect on resume. Register
//!   pokes land in both the committed state and the pending
//!   next state (the launch transition is already computed when
//!   the pause publishes; operand reads happen after it), so a
//!   poked source register is what the paused instruction reads.
//! - Waveform snapshot on halt: the debug build always traces
//!   FST (wave.fst). At a pause with options[0] set (step pauses
//!   excepted, as Icarus), or on an immediate-snapshot request
//!   while paused, the harness closes the trace segment, merges
//!   its value-change blocks onto earlier segments', patches the
//!   header (start 0, end = last dumped cycle, VC block count),
//!   hands the whole-run FST to env.fst_snapshot before
//!   publishing the pause, and starts a fresh segment. Ring
//!   pause time [2] is the tick count at the pause; the
//!   fst_snapshot time argument is picoseconds (ratchet FST
//!   timestamps are cycles at a 1 ns timescale; the last dumped
//!   sample is cycle-1). The
//!   ratchet FST writer stamps a restarted segment's first
//!   value-change section with start_time 0 and an x frame; the
//!   merge patches that section's start to the segment's first
//!   sample cycle. Snapshots stop past a 32 MiB merged cap (the
//!   done sequence does not advance) rather than truncating
//!   silently. After a snapshot, wave.fst in the preopen holds
//!   only the last segment; the snapshot bytes are the whole-run
//!   artifact.
//! - Terminal: done register = cause done, CPU trap = cause
//!   trap, watchdog expiry = cause timeout, host abort = cause
//!   aborted, all with control finished. UART output goes to
//!   stdout (the Simulate message tab). The testbench UART
//!   buffer is drained and reset each tick, so output longer
//!   than the model's 64-byte buffer is not truncated in debug
//!   sessions (the waveform's uart_len therefore differs from
//!   batch; nothing else does).

mod model;

use model::{load_firmware, SocCL};
use ratchet::Sim;
use std::io::Write;

// ---------------------------------------------------------------------------
// Host imports (see header). On wasm these are env.* imports; a
// native build gets a scripted stub so the harness can be smoke
// tested on the host (RATCHET_DEBUG_SCRIPT=step,resume,... one
// token per pause, RATCHET_DEBUG_BP=0x.. arms breakpoint slot 0,
// RATCHET_DEBUG_WP=0x.. arms the watchpoint,
// RATCHET_DEBUG_SNAPSHOT=1 sets options[0]). The stub is cfg'd
// out of the wasm artifact entirely.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
mod host {
    extern "C" {
        fn ring_load(idx: i32) -> i32;
        fn ring_store(idx: i32, val: i32);
        fn ring_wait(idx: i32, val: i32) -> i32;
        fn ring_notify(idx: i32);
        fn bp_load(idx: i32) -> i32;
        fn options_load(idx: i32) -> i32;
        fn fst_snapshot(ptr: *const u8, len: i32, cause: i32, seq: i32, time_lo: i32, time_hi: i32);
    }
    pub fn load(idx: i32) -> i32 {
        unsafe { ring_load(idx) }
    }
    pub fn store(idx: i32, val: i32) {
        unsafe { ring_store(idx, val) }
    }
    pub fn wait(idx: i32, val: i32) -> i32 {
        unsafe { ring_wait(idx, val) }
    }
    pub fn notify(idx: i32) {
        unsafe { ring_notify(idx) }
    }
    pub fn bp(idx: i32) -> i32 {
        unsafe { bp_load(idx) }
    }
    pub fn options(idx: i32) -> i32 {
        unsafe { options_load(idx) }
    }
    pub fn snapshot(bytes: &[u8], cause: i32, seq: i32, time_ps: u64) {
        unsafe {
            fst_snapshot(
                bytes.as_ptr(),
                bytes.len() as i32,
                cause,
                seq,
                time_ps as u32 as i32,
                (time_ps >> 32) as u32 as i32,
            )
        }
    }
    pub fn snapshot_too_large(cause: i32, seq: i32, time_ps: u64) {
        // len -1: host notes it and keeps the previous waveform.
        unsafe {
            fst_snapshot(
                std::ptr::null(),
                -1,
                cause,
                seq,
                time_ps as u32 as i32,
                (time_ps >> 32) as u32 as i32,
            )
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod host {
    use std::sync::Mutex;

    struct Stub {
        ring: [i32; 192],
        bp: [i32; 96],
        options: [i32; 2],
        script: std::collections::VecDeque<String>,
    }
    static STUB: Mutex<Option<Stub>> = Mutex::new(None);

    fn with<R>(f: impl FnOnce(&mut Stub) -> R) -> R {
        let mut guard = STUB.lock().unwrap();
        let stub = guard.get_or_insert_with(|| {
            let mut stub = Stub {
                ring: [0; 192],
                bp: [0; 96],
                options: [0; 2],
                script: std::env::var("RATCHET_DEBUG_SCRIPT")
                    .unwrap_or_default()
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect(),
            };
            if let Ok(v) = std::env::var("RATCHET_DEBUG_BP") {
                stub.bp[0] = i32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0);
                stub.bp[32] = 1;
            }
            if let Ok(v) = std::env::var("RATCHET_DEBUG_WP") {
                stub.ring[50] = i32::from_str_radix(v.trim_start_matches("0x"), 16).unwrap_or(0);
            }
            if std::env::var("RATCHET_DEBUG_SNAPSHOT").is_ok() {
                stub.options[0] = 1;
            }
            stub
        });
        f(stub)
    }
    pub fn load(idx: i32) -> i32 {
        with(|s| s.ring[idx as usize])
    }
    pub fn store(idx: i32, val: i32) {
        with(|s| s.ring[idx as usize] = val)
    }
    pub fn wait(_idx: i32, _val: i32) -> i32 {
        with(|s| {
            if s.ring[0] == 2 {
                eprintln!(
                    "ratchet-debug stub: pause seq={} cause={} pc={:#010x} hit={} count={}",
                    s.ring[4], s.ring[39], s.ring[3] as u32, s.ring[40], s.ring[55]
                );
                match s.script.pop_front().as_deref() {
                    Some("step") => {
                        s.ring[76] = 1;
                        s.ring[0] = 1;
                    }
                    Some("abort") => s.ring[0] = 3,
                    _ => {
                        s.ring[76] = 0;
                        s.ring[0] = 1;
                    }
                }
            }
            0
        })
    }
    pub fn notify(_idx: i32) {}
    pub fn bp(idx: i32) -> i32 {
        with(|s| s.bp[idx as usize])
    }
    pub fn options(idx: i32) -> i32 {
        with(|s| s.options[idx as usize])
    }
    pub fn snapshot(bytes: &[u8], cause: i32, seq: i32, time_ps: u64) {
        eprintln!(
            "ratchet-debug stub: fst_snapshot len={} cause={} seq={} time_ps={}",
            bytes.len(),
            cause,
            seq,
            time_ps
        );
        if let Ok(path) = std::env::var("RATCHET_DEBUG_SNAPSHOT_FILE") {
            let _ = std::fs::write(path, bytes);
        }
    }
    pub fn snapshot_too_large(cause: i32, seq: i32, time_ps: u64) {
        eprintln!(
            "ratchet-debug stub: fst_snapshot len=-1 (too large) cause={cause} seq={seq} time_ps={time_ps}"
        );
    }
}

// Ring v2 slot indices (docs/debug-contract.md; harness_debug.cpp).
mod slot {
    pub const CONTROL: i32 = 0;
    pub const TIME_LO: i32 = 2;
    pub const PC_LO: i32 = 3;
    pub const SEQ: i32 = 4;
    pub const REGS_LO: i32 = 7;
    pub const CAUSE: i32 = 39;
    pub const HIT_ID: i32 = 40;
    pub const HALT_REQ: i32 = 41;
    pub const BP_GEN: i32 = 46;
    pub const WP_ARM_LO: i32 = 50;
    pub const WP_HIT_DATA_LO: i32 = 51;
    pub const WP_HIT_ADDR_LO: i32 = 52;
    pub const FLAGS: i32 = 53;
    pub const COUNT_LO: i32 = 55;
    pub const POKE_REQ: i32 = 57;
    pub const POKE_ARG1_LO: i32 = 58;
    pub const POKE_ARG2_LO: i32 = 59;
    pub const POKE_STATUS: i32 = 60;
    pub const READBACK_LO: i32 = 61;
    pub const POKE_COUNT: i32 = 62;
    pub const PC_HI: i32 = 64;
    pub const TIME_HI: i32 = 65;
    pub const COUNT_HI: i32 = 66;
    pub const HIT_ADDR_LO: i32 = 67;
    pub const HIT_ADDR_HI: i32 = 68;
    pub const WP_ARM_HI: i32 = 69;
    pub const WP_HIT_DATA_HI: i32 = 70;
    pub const WP_HIT_ADDR_HI: i32 = 71;
    pub const DCSR: i32 = 72;
    pub const POKE_ARG1_HI: i32 = 73;
    pub const POKE_ARG2_HI: i32 = 74;
    pub const READBACK_HI: i32 = 75;
    pub const RESUME_MODE: i32 = 76;
    pub const SNAPSHOT_REQ: i32 = 77;
    pub const SNAPSHOT_DONE_SEQ: i32 = 78;
    pub const REGS_HI: i32 = 80;
    pub const POKE_SIZE: i32 = 118;
    pub const HALT_CONSUMED: i32 = 119;
}

mod cause {
    pub const BREAKPOINT: i32 = 1;
    pub const HALT: i32 = 2;
    pub const STEP: i32 = 3;
    pub const DONE: i32 = 4;
    pub const TIMEOUT: i32 = 5;
    pub const TRAP: i32 = 6;
    pub const ABORTED: i32 = 7;
    pub const WATCHPOINT: i32 = 8;
}

const POKE_OK: i32 = 1;
const POKE_UNSUPPORTED: i32 = 2;
const POKE_REFUSED: i32 = 3; // issued while running
const POKE_ERROR: i32 = 5;

const FST_SNAPSHOT_CAP: usize = 32 * 1024 * 1024;
const WAVE_PATH: &str = "wave.fst";

fn store64(lo: i32, hi: i32, v: u64) {
    host::store(lo, v as u32 as i32);
    host::store(hi, (v >> 32) as u32 as i32);
}
fn load64(lo: i32, hi: i32) -> u64 {
    (host::load(lo) as u32 as u64) | ((host::load(hi) as u32 as u64) << 32)
}

// ---------------------------------------------------------------------------
// Generic debug-model contract (see header). The harness below is
// the reusable part; the adapter further down is this demo's.
// ---------------------------------------------------------------------------

/// A fetch boundary: next instruction at `pc`, not yet executed.
pub struct Boundary {
    pub pc: u32,
    pub ebreak: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Terminal {
    Done,
    Trap,
}

/// A refused poke: ring status code plus a name for stderr, so a
/// refusal is never silent (out of range, overlay full, ...).
pub struct PokeRefusal {
    pub status: i32,
    pub name: String,
}

pub trait DebugModel {
    /// Advance one cycle. UART output is drained to stdout here.
    fn tick(&mut self);
    fn cycles(&self) -> u64;
    /// Some at a fetch boundary (see header), else None.
    fn boundary(&self) -> Option<Boundary>;
    /// Architectural registers at a pause/terminal: previous
    /// instruction retired, boundary instruction not executed.
    fn regs(&self) -> [u32; 32];
    fn count_instr(&self) -> u64;
    /// PC to publish for a terminal snapshot.
    fn snapshot_pc(&self) -> u32;
    fn terminal(&self) -> Option<Terminal>;
    /// Ring flags slot: bit0 done seen, bit1 trap seen.
    fn flags(&self) -> i32;
    /// Store data if the model is presenting a write to `arm`
    /// with byte-lane-0 strobe this cycle (watchpoint source).
    fn store_watchpoint(&self, arm: u32) -> Option<u32>;
    /// Poke a register (low `size` bytes merged); returns the
    /// full-register readback. Must affect the boundary
    /// instruction's operand reads.
    fn poke_reg(&mut self, reg: u32, value: u64, size: usize) -> Result<u32, PokeRefusal>;
    fn mem_read(&self, addr: u64, size: usize) -> Result<u64, PokeRefusal>;
    /// Must affect the boundary instruction if it patches the
    /// word at the pause PC (re-decode), and refuse atomically:
    /// no partial write on refusal.
    fn mem_write(&mut self, addr: u64, data: u64, size: usize) -> Result<(), PokeRefusal>;
    /// CSR read: dpc (0x7b1, the pause pc) only in v1; every
    /// other CSR is None = not supported.
    fn csr_read(&self, csr: u32, pause_pc: u32) -> Option<u32>;
    /// Tell the adapter where the current pause is (None while
    /// running), for pause-PC code patches and dpc.
    fn note_pause(&mut self, pc: Option<u32>);
    /// Is the boundary instruction currently an ebreak? Re-read
    /// at resume time: pokes may have changed the word.
    fn boundary_is_ebreak(&self) -> bool;
    /// Retire the boundary ebreak as a nop (resume/step skip).
    fn skip_boundary_insn(&mut self);
    fn trace_start(&mut self, path: &str) -> std::io::Result<()>;
    fn trace_finish(&mut self) -> std::io::Result<()>;
}

// ---------------------------------------------------------------------------
// Harness: ring v2 protocol, pause loop, FST segment merge.
// Mirrors harness_debug.cpp; see its header for the rationale
// behind halt baselining, snapshot forcing and poke refusal.
// ---------------------------------------------------------------------------

enum Outcome {
    Pause {
        cause: i32,
        hit_id: i32,
        hit_addr: u64,
    },
    Terminal {
        cause: i32,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum RunMode {
    Entry,
    Resume,
    Step,
}

struct Harness<M: DebugModel> {
    model: M,
    timeout_cycles: u64,
    seq: i32,
    poke_count: i32,
    last_snapshot_req: i32,
    last_options_req: i32,
    snapshot_req_baselined: bool,
    halt_baseline: i32,
    bps: [u64; 32],
    bp_gen: i32,
    pause_pc: u32,
    // FST snapshot segment-merge state (see snapshot_fst).
    fst_merged_vc: Vec<u8>,
    fst_merged_blocks: u64,
    fst_merged_overflow: bool,
    segment_first_sample: u64,
    segment_ticks: u64,
    last_snapshot_cycle: u64,
    last_snapshot_seq: i32,
}

impl<M: DebugModel> Harness<M> {
    fn new(model: M, timeout_cycles: u64) -> Self {
        Harness {
            model,
            timeout_cycles,
            seq: 0,
            poke_count: 0,
            last_snapshot_req: 0,
            last_options_req: 0,
            snapshot_req_baselined: false,
            halt_baseline: 0,
            bps: [0; 32],
            bp_gen: -1,
            pause_pc: 0,
            fst_merged_vc: Vec::new(),
            fst_merged_blocks: 0,
            fst_merged_overflow: false,
            segment_first_sample: 0,
            segment_ticks: 0,
            last_snapshot_cycle: u64::MAX,
            last_snapshot_seq: -1,
        }
    }

    /// Pause time in picoseconds: FST timestamps are cycles at a
    /// 1 ns timescale and the boundary state is the last dumped
    /// sample, cycle-1.
    fn pause_time_ps(&self) -> u64 {
        self.model.cycles().saturating_sub(1) * 1000
    }

    fn reload_bps_if_changed(&mut self) {
        let gen = host::bp(32);
        if gen == self.bp_gen {
            return;
        }
        self.bp_gen = gen;
        for i in 0..32 {
            self.bps[i] = (host::bp(i as i32) as u32 as u64)
                | ((host::bp(33 + i as i32) as u32 as u64) << 32);
        }
        host::store(slot::BP_GEN, gen);
    }

    // ---- FST snapshot (segment merge) -------------------------------
    // Close the trace segment (the only point where the ratchet
    // FST writer produces a complete, readable file), merge its
    // value-change blocks onto earlier segments', hand the
    // assembled whole-run FST to the host, then start a fresh
    // segment on wave.fst. Ratchet FST layout is header,
    // hierarchy, geometry, then VC sections (unlike fstcpp's
    // trailer order), so the merged file is header + hierarchy/
    // geometry from the just-closed segment + merged VC blocks,
    // exactly a single-run layout. Header start is patched to 0,
    // end to the last dumped cycle, VC block count to the merged
    // total, and the header start-offset field to 0. A restarted
    // segment's first VC section carries start_time 0 (writer
    // quirk; its time table is absolute), patched here to the
    // segment's first sample cycle. An empty segment (snapshot
    // with no ticks since the last) contributes no VC blocks.
    // Past the 32 MiB cap snapshots stop (done_seq does not
    // advance) rather than truncating silently.
    fn snapshot_fst(&mut self, cause: i32, pause_seq: i32, pause_time_ps: u64) -> bool {
        if pause_seq == self.last_snapshot_seq && self.model.cycles() == self.last_snapshot_cycle {
            host::store(slot::SNAPSHOT_DONE_SEQ, pause_seq);
            return true; // unchanged since the snapshot just sent
        }
        let mut sent = false;
        let img = match self.model.trace_finish() {
            Ok(()) => std::fs::read(WAVE_PATH).ok(),
            Err(e) => {
                eprintln!("ratchet-debug: waveform snapshot unavailable: trace finish: {e}");
                None
            }
        };
        if let Some(img) = img {
            match self.merge_segment(&img) {
                Some(out) => {
                    host::snapshot(&out, cause, pause_seq, pause_time_ps);
                    host::store(slot::SNAPSHOT_DONE_SEQ, pause_seq);
                    self.last_snapshot_seq = pause_seq;
                    self.last_snapshot_cycle = self.model.cycles();
                    sent = true;
                }
                None if self.fst_merged_overflow => {
                    host::snapshot_too_large(cause, pause_seq, pause_time_ps);
                }
                None => {}
            }
        }
        // Next segment, whatever happened above: the trace must
        // keep running for later snapshots and the final wave.fst.
        if let Err(e) = self.model.trace_start(WAVE_PATH) {
            eprintln!("ratchet-debug: waveform trace restart failed: {e}");
        }
        self.segment_first_sample = self.model.cycles();
        self.segment_ticks = 0;
        sent
    }

    /// Merge one closed segment into the accumulated VC blocks
    /// and return the whole-run FST, or None (overflow past the
    /// cap, or an unparseable segment).
    fn merge_segment(&mut self, img: &[u8]) -> Option<Vec<u8>> {
        // Split into FST blocks: type byte + BE64 length (length
        // counts the 8 length bytes, not the type byte).
        fn be64(p: &[u8]) -> u64 {
            p.iter().fold(0u64, |v, b| (v << 8) | *b as u64)
        }
        let mut blocks: Vec<(usize, usize, u8)> = Vec::new(); // off, size, type
        let mut off = 0usize;
        while off < img.len() {
            if img.len() - off < 9 {
                return None;
            }
            let len = be64(&img[off + 1..off + 9]);
            if len < 8 || off as u64 + 1 + len > img.len() as u64 {
                return None;
            }
            blocks.push((off, 1 + len as usize, img[off]));
            off += 1 + len as usize;
        }
        if blocks.is_empty() || blocks[0].2 != 0 {
            return None; // no HEADER block
        }
        let (header_off, header_size, _) = blocks[0];
        let mut trailer: Vec<u8> = Vec::new();
        if !self.fst_merged_overflow && self.segment_ticks > 0 {
            let mut first_vc = true;
            for &(boff, bsize, btype) in &blocks[1..] {
                if btype == 1 || btype == 5 || btype == 8 {
                    let start = self.fst_merged_vc.len();
                    self.fst_merged_vc
                        .extend_from_slice(&img[boff..boff + bsize]);
                    if first_vc && self.segment_first_sample > 0 && bsize >= 17 {
                        // Patch the restarted segment's first VC
                        // section start_time (see header comment).
                        let v = self.segment_first_sample.to_be_bytes();
                        self.fst_merged_vc[start + 9..start + 17].copy_from_slice(&v);
                    }
                    first_vc = false;
                    self.fst_merged_blocks += 1;
                }
            }
        }
        for &(boff, bsize, btype) in &blocks[1..] {
            if btype != 1 && btype != 5 && btype != 8 {
                trailer.extend_from_slice(&img[boff..boff + bsize]);
            }
        }
        let total = header_size + trailer.len() + self.fst_merged_vc.len();
        if total > FST_SNAPSHOT_CAP {
            if !self.fst_merged_overflow {
                eprintln!(
                    "ratchet-debug: waveform snapshot stopped: merged FST {total} bytes \
                     exceeds the 32 MiB cap"
                );
            }
            self.fst_merged_overflow = true;
            self.fst_merged_vc.clear();
            self.fst_merged_vc.shrink_to_fit();
            return None;
        }
        if self.fst_merged_overflow || trailer.is_empty() {
            return None;
        }
        let mut out: Vec<u8> = Vec::with_capacity(total);
        out.extend_from_slice(&img[header_off..header_off + header_size]);
        let put = |out: &mut Vec<u8>, at: usize, v: u64| {
            if at + 8 <= out.len() {
                out[at..at + 8].copy_from_slice(&v.to_be_bytes());
            }
        };
        put(&mut out, 9, 0); // start_time
        put(&mut out, 17, self.model.cycles().saturating_sub(1)); // end_time
        put(&mut out, 65, self.fst_merged_blocks); // VC section count
        put(&mut out, 322, 0); // header start-offset field
        out.extend_from_slice(&trailer);
        out.extend_from_slice(&self.fst_merged_vc);
        Some(out)
    }

    /// Terminal: close the final segment, merge it, and leave
    /// the whole-run FST in wave.fst (and build/dump.fst when
    /// the build directory exists) for the worker's read-back,
    /// whether or not a snapshot was sent at the terminal pause.
    /// On merge overflow the last segment file is left as is
    /// (snapshots already reported len -1 by then).
    fn finalize_wave(&mut self) {
        if self.model.trace_finish().is_err() {
            return;
        }
        let Ok(img) = std::fs::read(WAVE_PATH) else {
            return;
        };
        if let Some(out) = self.merge_segment(&img) {
            let _ = std::fs::write(WAVE_PATH, &out);
            if std::path::Path::new("build").is_dir() {
                let _ = std::fs::write("build/dump.fst", &out);
            }
        }
        self.segment_ticks = 0;
    }

    // ---- Pause publishing -------------------------------------------
    fn write_snapshot(&mut self, cause: i32, hit_id: i32, hit_addr: u64, pc: u32) {
        store64(slot::TIME_LO, slot::TIME_HI, self.model.cycles()); // tick count
        store64(slot::PC_LO, slot::PC_HI, pc as u64);
        let regs = self.model.regs();
        for (r, v) in regs.iter().enumerate() {
            store64(
                slot::REGS_LO + r as i32,
                slot::REGS_HI + r as i32,
                *v as u64,
            );
        }
        host::store(slot::CAUSE, cause);
        host::store(slot::HIT_ID, hit_id);
        store64(slot::HIT_ADDR_LO, slot::HIT_ADDR_HI, hit_addr);
        host::store(slot::DCSR, 0); // no debug CSR state (contract)
        store64(slot::COUNT_LO, slot::COUNT_HI, self.model.count_instr());
        host::store(slot::FLAGS, self.model.flags());
        host::store(slot::SEQ, self.seq);
    }

    /// Apply one poke while paused; mirrors the v1/v2 handshake
    /// (status/readback, clear req, bump count, control=2, notify).
    fn apply_poke(&mut self) {
        let req = host::load(slot::POKE_REQ);
        let arg1 = load64(slot::POKE_ARG1_LO, slot::POKE_ARG1_HI);
        let arg2 = load64(slot::POKE_ARG2_LO, slot::POKE_ARG2_HI);
        let size = host::load(slot::POKE_SIZE);
        let mut status = POKE_ERROR;
        let mut readback: u64 = 0;
        let size_ok = matches!(size, 1 | 2 | 4 | 8);
        match req {
            1 => {
                // reg (size = access width, low bytes merged)
                if arg1 <= 31 && size_ok {
                    match self.model.poke_reg(arg1 as u32, arg2, size as usize) {
                        Ok(v) => {
                            readback = v as u64;
                            status = POKE_OK;
                            store64(
                                slot::REGS_LO + arg1 as i32,
                                slot::REGS_HI + arg1 as i32,
                                readback,
                            );
                        }
                        Err(r) => {
                            eprintln!("ratchet-debug: register poke refused: {}", r.name);
                            status = r.status;
                        }
                    }
                }
            }
            2 => {
                // mem write
                if size_ok {
                    match self.model.mem_write(arg1, arg2, size as usize) {
                        Ok(()) => {
                            readback = self.model.mem_read(arg1, size as usize).unwrap_or(0);
                            status = POKE_OK;
                        }
                        Err(r) => {
                            eprintln!("ratchet-debug: memory poke refused: {}", r.name);
                            status = r.status;
                        }
                    }
                }
            }
            4 => {
                // csr read: dpc only
                if let Some(v) = self.model.csr_read(arg1 as u32, self.pause_pc) {
                    readback = v as u64;
                    status = POKE_OK;
                } else {
                    status = POKE_UNSUPPORTED;
                }
            }
            5 => status = POKE_OK, // noop
            6 => {
                // mem read, size bytes zero-extended
                if size_ok {
                    match self.model.mem_read(arg1, size as usize) {
                        Ok(v) => {
                            readback = v;
                            status = POKE_OK;
                        }
                        Err(r) => {
                            eprintln!("ratchet-debug: memory read refused: {}", r.name);
                            status = r.status;
                        }
                    }
                }
            }
            3 | 7 | 8 => status = POKE_UNSUPPORTED, // pc pokes: refused, never ignored
            _ => {}
        }
        host::store(slot::POKE_STATUS, status);
        store64(slot::READBACK_LO, slot::READBACK_HI, readback);
        host::store(slot::POKE_REQ, 0);
        self.poke_count += 1;
        host::store(slot::POKE_COUNT, self.poke_count);
        host::store(slot::CONTROL, 2);
        host::notify(slot::CONTROL);
    }

    /// Publish a pause and block until resume/step/abort.
    /// Returns the resume mode, or None on abort.
    fn pause_wait(&mut self, cause: i32, hit_id: i32, hit_addr: u64) -> Option<RunMode> {
        // A poke pending at pause entry was issued while running:
        // refuse it, never apply (v1 rule).
        if host::load(slot::POKE_REQ) != 0 {
            host::store(slot::POKE_STATUS, POKE_REFUSED);
            host::store(slot::POKE_REQ, 0);
        }
        self.seq += 1;
        // Baseline the halt counter at publish: requests up to
        // here are satisfied by this pause; any later increment
        // stays outstanding and lands in the run loop.
        self.halt_baseline = host::load(slot::HALT_REQ);
        host::store(slot::HALT_CONSUMED, self.halt_baseline);
        let pc = self.pause_pc;
        self.write_snapshot(cause, hit_id, hit_addr, pc);
        let mut forced = false;
        if !self.snapshot_req_baselined {
            self.last_options_req = host::options(1);
            self.last_snapshot_req = host::load(slot::SNAPSHOT_REQ);
            self.snapshot_req_baselined = true;
        } else if host::options(1) != self.last_options_req
            || host::load(slot::SNAPSHOT_REQ) != self.last_snapshot_req
        {
            // Immediate-snapshot request raised while running:
            // honor it at this pause, even a step pause.
            self.last_options_req = host::options(1);
            self.last_snapshot_req = host::load(slot::SNAPSHOT_REQ);
            forced = true;
        }
        // Snapshot before publishing, so wave refresh and pause
        // land together. Step pauses are excepted unless forced.
        if forced || (cause != cause::STEP && host::options(0) != 0) {
            let seq = self.seq;
            let t = self.pause_time_ps();
            self.snapshot_fst(cause, seq, t);
        }
        host::store(slot::CONTROL, 2);
        host::notify(slot::CONTROL);
        loop {
            host::wait(slot::CONTROL, 2);
            match host::load(slot::CONTROL) {
                5 => self.apply_poke(),
                3 => return None,
                1 => {
                    return Some(if host::load(slot::RESUME_MODE) == 1 {
                        RunMode::Step
                    } else {
                        RunMode::Resume
                    })
                }
                2 => {
                    // Notify without a control change:
                    // immediate-snapshot request.
                    let oreq = host::options(1);
                    let sreq = host::load(slot::SNAPSHOT_REQ);
                    if oreq != self.last_options_req || sreq != self.last_snapshot_req {
                        self.last_options_req = oreq;
                        self.last_snapshot_req = sreq;
                        let seq = self.seq;
                        let t = self.pause_time_ps();
                        self.snapshot_fst(cause, seq, t);
                    }
                }
                // control 0/4 or anything else: resume (v1 did).
                _ => return Some(RunMode::Resume),
            }
        }
    }

    fn publish_terminal(&mut self, cause: i32) {
        self.seq += 1;
        let pc = self.model.snapshot_pc();
        self.pause_pc = pc;
        self.write_snapshot(cause, -1, 0, pc);
        if host::options(0) != 0 {
            let seq = self.seq;
            let t = self.pause_time_ps();
            self.snapshot_fst(cause, seq, t);
        }
        host::store(slot::CONTROL, 4);
        host::notify(slot::CONTROL);
    }

    /// Run until the next pause or terminal state. Boundary
    /// cause priority: entry halt first; on a step, ebreak /
    /// watchpoint are reported as themselves and a breakpoint at
    /// the landing PC does not steal the step cause (the next
    /// resume launches past it); on a resume, breakpoint, then
    /// ebreak, then watchpoint, then halt. Terminal done/trap
    /// wins over a coincident boundary; the watchdog is checked
    /// after the boundary so a pause exactly at the limit lands.
    fn run_until(&mut self, mode: RunMode) -> Outcome {
        let mut wp_pending: Option<(u32, u32)> = None; // addr, data
        let mut wp_latched = false;
        let mut halt_pending = false;
        loop {
            self.model.tick();
            self.segment_ticks += 1;
            self.reload_bps_if_changed();
            // Watchpoint: exact addr, byte-lane-0 write strobe.
            // Latched while the store presentation is held, so
            // one store fires once.
            let arm = load64(slot::WP_ARM_LO, slot::WP_ARM_HI);
            let hit = if arm != 0 && arm <= u32::MAX as u64 {
                self.model.store_watchpoint(arm as u32)
            } else {
                None
            };
            match hit {
                Some(data) => {
                    if !wp_latched && wp_pending.is_none() {
                        wp_pending = Some((arm as u32, data));
                        store64(slot::WP_HIT_ADDR_LO, slot::WP_HIT_ADDR_HI, arm);
                        store64(slot::WP_HIT_DATA_LO, slot::WP_HIT_DATA_HI, data as u64);
                    }
                    wp_latched = true;
                }
                None => wp_latched = false,
            }
            // Halt request: any sequence past the publish
            // baseline is outstanding; pause at the next boundary.
            if host::load(slot::HALT_REQ) != self.halt_baseline {
                self.halt_baseline = host::load(slot::HALT_REQ);
                host::store(slot::HALT_CONSUMED, self.halt_baseline);
                halt_pending = true;
            }
            if host::load(slot::CONTROL) == 3 {
                return Outcome::Terminal {
                    cause: cause::ABORTED,
                };
            }
            if let Some(t) = self.model.terminal() {
                return Outcome::Terminal {
                    cause: match t {
                        Terminal::Done => cause::DONE,
                        Terminal::Trap => cause::TRAP,
                    },
                };
            }
            if let Some(b) = self.model.boundary() {
                self.pause_pc = b.pc;
                let bp_hit = self
                    .bps
                    .iter()
                    .position(|&bp| bp != 0 && bp == b.pc as u64)
                    .map(|i| i as i32);
                let pause = |cause: i32, hit_id: i32, hit_addr: u64| Outcome::Pause {
                    cause,
                    hit_id,
                    hit_addr,
                };
                match mode {
                    RunMode::Entry => return pause(cause::HALT, -1, 0),
                    RunMode::Step => {
                        if b.ebreak {
                            return pause(cause::BREAKPOINT, -1, b.pc as u64);
                        }
                        if let Some((addr, _)) = wp_pending {
                            return pause(cause::WATCHPOINT, -1, addr as u64);
                        }
                        return pause(cause::STEP, -1, 0);
                    }
                    RunMode::Resume => {
                        if let Some(hit) = bp_hit {
                            return pause(cause::BREAKPOINT, hit, b.pc as u64);
                        }
                        if b.ebreak {
                            return pause(cause::BREAKPOINT, -1, b.pc as u64);
                        }
                        if let Some((addr, _)) = wp_pending {
                            return pause(cause::WATCHPOINT, -1, addr as u64);
                        }
                        if halt_pending {
                            return pause(cause::HALT, -1, 0);
                        }
                    }
                }
            }
            if self.timeout_cycles != 0 && self.model.cycles() >= self.timeout_cycles {
                return Outcome::Terminal {
                    cause: cause::TIMEOUT,
                };
            }
        }
    }

    /// Whole session: entry pause, then resume/step until a
    /// terminal state or abort. Returns (cause, exit code).
    fn run(&mut self) -> (i32, i32) {
        // Ring metadata slots (xlen/ram/entry) are DM/worker
        // published; the host also presets BP/WP/halt before
        // launch. The harness owns only its counters below and
        // must not clear host presets.
        host::store(slot::SEQ, 0);
        host::store(slot::POKE_COUNT, 0);
        host::store(slot::SNAPSHOT_DONE_SEQ, 0);
        host::store(slot::FLAGS, 0);
        self.reload_bps_if_changed();
        let mut mode = RunMode::Entry;
        loop {
            match self.run_until(mode) {
                Outcome::Terminal { cause } => {
                    self.model.note_pause(None);
                    self.publish_terminal(cause);
                    return (cause, if cause == cause::TIMEOUT { 2 } else { 0 });
                }
                Outcome::Pause {
                    cause,
                    hit_id,
                    hit_addr,
                } => {
                    self.model.note_pause(Some(self.pause_pc));
                    match self.pause_wait(cause, hit_id, hit_addr) {
                        None => {
                            self.publish_terminal(cause::ABORTED);
                            return (cause::ABORTED, 0);
                        }
                        Some(next) => {
                            // ebreak skip: re-read the word, pokes
                            // may have changed it either way.
                            if self.model.boundary_is_ebreak() {
                                self.model.skip_boundary_insn();
                            }
                            self.model.note_pause(None);
                            mode = next;
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PicoRV32 adapter. Boundary = fetch state with decoder_trigger
// (see header). Two state copies matter at a pause: the committed
// fields (the boundary cycle, already sampled into the FST) and
// the pending next_state (the launch transition, already
// computed). Pokes mutate both so the paused instruction reads
// poked operands and a patched code word re-decodes with its
// launch transition recomputed.
// ---------------------------------------------------------------------------

use model::{CpuState, Picorv32CL, SocTbCL, ST_FETCH, ST_LD_RS1};
use ratchet::CompHandle;

const RAM_BYTES: u64 = 0x2_0000; // 128 KiB at 0
const EBREAK: u32 = 0x0010_0073;
const NOP: u32 = 0x0000_0013; // addi x0, x0, 0

/// Full two-stage decode of `w` into a state copy (Picorv32CL
/// fields or CpuState; same names/types). Mirrors the decoder
/// always block in src/model.rs: first stage (opcode class,
/// decoded_rd/rs/imm_j), second stage (funct decode,
/// decoded_imm), and the derived is_* flags as the launch tick's
/// decoder block leaves them. `pseudo` selects the derived-flag
/// ending: a pseudo-trigger boundary already ran the second
/// stage in an earlier cycle, so its launch tick only recomputes
/// the derived flags; a plain boundary runs the second stage in
/// the launch tick, which clears is_compare and
/// is_lui_auipc_jal_jalr_addi_add_sub.
macro_rules! decode_into {
    ($c:expr, $w:expr, $pseudo:expr) => {{
        let c = &mut $c;
        let w: u32 = $w;
        let op = w & 0x7f;
        let f3 = (w >> 12) & 7;
        let f7 = (w >> 25) & 0x7f;
        // first stage
        c.instr_lui = op == 0b0110111;
        c.instr_auipc = op == 0b0010111;
        c.instr_jal = op == 0b1101111;
        c.instr_jalr = op == 0b1100111 && f3 == 0;
        c.instr_dret = w == 0x7b20_0073;
        c.is_beq_bne_blt_bge_bltu_bgeu = op == 0b1100011;
        c.is_lb_lh_lw_lbu_lhu = op == 0b0000011;
        c.is_sb_sh_sw = op == 0b0100011;
        c.is_alu_reg_imm = op == 0b0010011;
        c.is_alu_reg_reg = op == 0b0110011;
        c.decoded_imm_j = model::pure::sext(
            ((w >> 31) << 20)
                | (((w >> 12) & 0xff) << 12)
                | (((w >> 20) & 1) << 11)
                | (((w >> 21) & 0x3ff) << 1),
            21,
        );
        c.decoded_rd = ((w >> 7) & 31) as u8;
        c.decoded_rs1 = ((w >> 15) & 31) as u8;
        c.decoded_rs2 = ((w >> 20) & 31) as u8;
        // second stage
        c.pcpi_insn = w;
        c.instr_beq = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 0;
        c.instr_bne = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 1;
        c.instr_blt = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 4;
        c.instr_bge = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 5;
        c.instr_bltu = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 6;
        c.instr_bgeu = c.is_beq_bne_blt_bge_bltu_bgeu && f3 == 7;
        c.instr_lb = c.is_lb_lh_lw_lbu_lhu && f3 == 0;
        c.instr_lh = c.is_lb_lh_lw_lbu_lhu && f3 == 1;
        c.instr_lw = c.is_lb_lh_lw_lbu_lhu && f3 == 2;
        c.instr_lbu = c.is_lb_lh_lw_lbu_lhu && f3 == 4;
        c.instr_lhu = c.is_lb_lh_lw_lbu_lhu && f3 == 5;
        c.instr_sb = c.is_sb_sh_sw && f3 == 0;
        c.instr_sh = c.is_sb_sh_sw && f3 == 1;
        c.instr_sw = c.is_sb_sh_sw && f3 == 2;
        c.instr_addi = c.is_alu_reg_imm && f3 == 0;
        c.instr_slti = c.is_alu_reg_imm && f3 == 2;
        c.instr_sltiu = c.is_alu_reg_imm && f3 == 3;
        c.instr_xori = c.is_alu_reg_imm && f3 == 4;
        c.instr_ori = c.is_alu_reg_imm && f3 == 6;
        c.instr_andi = c.is_alu_reg_imm && f3 == 7;
        c.instr_slli = c.is_alu_reg_imm && f3 == 1 && f7 == 0;
        c.instr_srli = c.is_alu_reg_imm && f3 == 5 && f7 == 0;
        c.instr_srai = c.is_alu_reg_imm && f3 == 5 && f7 == 0b0100000;
        c.instr_add = c.is_alu_reg_reg && f3 == 0 && f7 == 0;
        c.instr_sub = c.is_alu_reg_reg && f3 == 0 && f7 == 0b0100000;
        c.instr_sll = c.is_alu_reg_reg && f3 == 1 && f7 == 0;
        c.instr_slt = c.is_alu_reg_reg && f3 == 2 && f7 == 0;
        c.instr_sltu = c.is_alu_reg_reg && f3 == 3 && f7 == 0;
        c.instr_xor = c.is_alu_reg_reg && f3 == 4 && f7 == 0;
        c.instr_srl = c.is_alu_reg_reg && f3 == 5 && f7 == 0;
        c.instr_sra = c.is_alu_reg_reg && f3 == 5 && f7 == 0b0100000;
        c.instr_or = c.is_alu_reg_reg && f3 == 6 && f7 == 0;
        c.instr_and = c.is_alu_reg_reg && f3 == 7 && f7 == 0;
        let sys = op == 0b1110011;
        c.instr_rdcycle =
            sys && ((w >> 12) == 0b11000000000000000010 || (w >> 12) == 0b11000000000100000010);
        c.instr_rdcycleh =
            sys && ((w >> 12) == 0b11001000000000000010 || (w >> 12) == 0b11001000000100000010);
        c.instr_rdinstr = sys && (w >> 12) == 0b11000000001000000010;
        c.instr_rdinstrh = sys && (w >> 12) == 0b11001000001000000010;
        c.instr_ecall_ebreak = sys && (w >> 21) == 0 && ((w >> 7) & 0x1fff) == 0;
        c.instr_fence = op == 0b0001111 && f3 == 0;
        c.instr_csr =
            sys && matches!(f3, 1 | 2 | 3 | 5 | 6 | 7) && matches!(w >> 20, 0x7b0 | 0x7b1 | 0x7b2);
        c.is_slli_srli_srai = c.is_alu_reg_imm
            && ((f3 == 1 && f7 == 0) || (f3 == 5 && f7 == 0) || (f3 == 5 && f7 == 0b0100000));
        c.is_jalr_addi_slti_sltiu_xori_ori_andi =
            c.instr_jalr || (c.is_alu_reg_imm && matches!(f3, 0 | 2 | 3 | 4 | 6 | 7));
        c.is_sll_srl_sra = c.is_alu_reg_reg
            && ((f3 == 1 && f7 == 0) || (f3 == 5 && f7 == 0) || (f3 == 5 && f7 == 0b0100000));
        c.decoded_imm = if c.instr_jal {
            c.decoded_imm_j
        } else if c.instr_lui || c.instr_auipc {
            w & 0xffff_f000
        } else if c.instr_jalr || c.is_lb_lh_lw_lbu_lhu || c.is_alu_reg_imm {
            model::pure::sext(w >> 20, 12)
        } else if c.is_beq_bne_blt_bge_bltu_bgeu {
            model::pure::sext(
                ((w >> 31) << 12)
                    | (((w >> 7) & 1) << 11)
                    | (((w >> 25) & 0x3f) << 5)
                    | (((w >> 8) & 0xf) << 1),
                13,
            )
        } else if c.is_sb_sh_sw {
            model::pure::sext(((w >> 25) << 5) | ((w >> 7) & 31), 12)
        } else {
            0
        };
        // derived flags (decoder block top, launch tick)
        c.is_lui_auipc_jal = c.instr_lui || c.instr_auipc || c.instr_jal;
        c.is_slti_blt_slt = c.instr_slti || c.instr_blt || c.instr_slt;
        c.is_sltiu_bltu_sltu = c.instr_sltiu || c.instr_bltu || c.instr_sltu;
        c.is_lbu_lhu_lw = c.instr_lbu || c.instr_lhu || c.instr_lw;
        if $pseudo {
            c.is_lui_auipc_jal_jalr_addi_add_sub = c.instr_lui
                || c.instr_auipc
                || c.instr_jal
                || c.instr_jalr
                || c.instr_addi
                || c.instr_add
                || c.instr_sub;
            c.is_compare = c.is_beq_bne_blt_bge_bltu_bgeu
                || c.instr_slti
                || c.instr_slt
                || c.instr_sltiu
                || c.instr_sltu;
        } else {
            // second stage in the launch tick clears these
            c.is_lui_auipc_jal_jalr_addi_add_sub = false;
            c.is_compare = false;
        }
    }};
}

struct PicorvDebug {
    sim: Sim,
    cpu: CompHandle<Picorv32CL>,
    tb: CompHandle<SocTbCL>,
    cycles: u64,
    pause_pc: Option<u32>,
}

impl PicorvDebug {
    /// Testbench RAM word: write overlay wins over the firmware
    /// code array, zero beyond it (the tb sample path's truth).
    fn mem_word(&self, addr: u32) -> u32 {
        let tb = self.tb.borrow();
        let word_addr = addr & !3;
        for i in 0..tb.overlay_len as usize {
            if tb.overlay_addr[i] == word_addr {
                return tb.overlay_data[i];
            }
        }
        let idx = (word_addr >> 2) as usize;
        if idx < tb.code.len() {
            tb.code[idx]
        } else {
            0
        }
    }

    fn range_check(&self, addr: u64, size: usize) -> Result<(), PokeRefusal> {
        if addr + size as u64 <= RAM_BYTES && addr + size as u64 >= addr {
            Ok(())
        } else {
            Err(PokeRefusal {
                status: POKE_UNSUPPORTED,
                name: format!(
                    "address {addr:#x} size {size} outside design RAM 0..{RAM_BYTES:#x} \
                     (ratchet-picorv32 tb RAM is 128 KiB at 0)"
                ),
            })
        }
    }

    /// Re-decode the boundary instruction at the pause PC from
    /// the current RAM word, in both state copies, recomputing
    /// the pending launch transition for the new word. Used for
    /// code patches at the pause PC and for the ebreak skip
    /// (word = NOP, RAM itself unchanged).
    fn redecode_pause_word(&mut self, word: u32) {
        let Some(pc) = self.pause_pc else { return };
        let mut cpu = self.cpu.borrow_mut();
        let pseudo = cpu.decoder_pseudo_trigger;
        cpu.mem_rdata_q = word;
        cpu.next_insn_opcode = word;
        decode_into!(*cpu, word, pseudo);
        if cpu.next_state.valid() && !cpu.next_state.consumed() {
            let n: &mut CpuState = cpu.next_state.peek_mut();
            n.mem_rdata_q = word;
            n.next_insn_opcode = word;
            decode_into!(*n, word, pseudo);
            // Fetch launch transition for the new word (the
            // count_instr increment is already in the pending
            // state; the previous writeback already applied).
            n.reg_pc = pc;
            n.latched_rd = n.decoded_rd;
            n.latched_store = false;
            n.latched_stalu = false;
            n.latched_is_lu = false;
            n.latched_is_lh = false;
            n.latched_is_lb = false;
            n.mem_wordsize = 0;
            n.mem_do_rdata = false;
            n.mem_do_wdata = false;
            if n.instr_jal {
                n.reg_next_pc = pc.wrapping_add(n.decoded_imm_j);
                n.latched_branch = true;
                n.mem_do_rinst = true;
                n.mem_do_prefetch = false;
                n.cpu_state = ST_FETCH;
            } else {
                n.reg_next_pc = pc.wrapping_add(4);
                n.latched_branch = false;
                n.mem_do_rinst = false;
                n.mem_do_prefetch = !n.instr_jalr;
                n.cpu_state = ST_LD_RS1;
            }
        }
    }
}

impl DebugModel for PicorvDebug {
    fn tick(&mut self) {
        self.sim.tick();
        self.cycles += 1;
        // UART output as it arrives, like $write in soc_tb. The
        // 64-byte tb buffer is drained and reset so long output
        // is not truncated (see header).
        let mut tb = self.tb.borrow_mut();
        let len = tb.uart_len as usize;
        if len > 0 {
            let bytes = tb.uart[..len].to_vec();
            tb.uart_len = 0;
            drop(tb);
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            let _ = lock.write_all(&bytes);
            let _ = lock.flush();
        }
    }

    fn cycles(&self) -> u64 {
        self.cycles
    }

    fn boundary(&self) -> Option<Boundary> {
        let (pc, resetn) = {
            let cpu = self.cpu.borrow();
            let tb = self.tb.borrow();
            if !tb.resetn || cpu.cpu_state != ST_FETCH || !cpu.decoder_trigger {
                return None;
            }
            // The fetch block's current_pc.
            let pc = if cpu.latched_branch && cpu.latched_store {
                (if cpu.latched_stalu {
                    cpu.alu_out_q
                } else {
                    cpu.reg_out
                }) & !1
            } else {
                cpu.reg_next_pc
            };
            (pc, tb.resetn)
        };
        let _ = resetn;
        Some(Boundary {
            pc,
            ebreak: self.mem_word(pc) == EBREAK,
        })
    }

    fn regs(&self) -> [u32; 32] {
        let cpu = self.cpu.borrow();
        let mut regs = cpu.cpuregs;
        // Previous instruction's writeback, pending in the fetch
        // write port at a boundary (load pseudo-trigger): apply
        // it virtually, exactly as the launch transition does.
        if cpu.cpu_state == ST_FETCH && cpu.latched_rd != 0 {
            if cpu.latched_branch {
                regs[cpu.latched_rd as usize] = cpu.reg_pc.wrapping_add(4);
            } else if cpu.latched_store {
                regs[cpu.latched_rd as usize] = if cpu.latched_stalu {
                    cpu.alu_out_q
                } else {
                    cpu.reg_out
                };
            }
        }
        regs[0] = 0;
        regs
    }

    fn count_instr(&self) -> u64 {
        self.cpu.borrow().count_instr
    }

    fn snapshot_pc(&self) -> u32 {
        if let Some(b) = self.boundary() {
            b.pc
        } else {
            self.cpu.borrow().reg_pc
        }
    }

    fn terminal(&self) -> Option<Terminal> {
        let tb = self.tb.borrow();
        if tb.done {
            return Some(Terminal::Done);
        }
        if tb.resetn && self.cpu.borrow().trap {
            return Some(Terminal::Trap);
        }
        None
    }

    fn flags(&self) -> i32 {
        let tb = self.tb.borrow();
        let mut f = 0;
        if tb.done {
            f |= 1;
        }
        if tb.resetn && self.cpu.borrow().trap {
            f |= 2;
        }
        f
    }

    fn store_watchpoint(&self, arm: u32) -> Option<u32> {
        let cpu = self.cpu.borrow();
        if cpu.mem_valid && !cpu.mem_instr && cpu.mem_wstrb & 1 != 0 && cpu.mem_addr == arm {
            Some(cpu.mem_wdata)
        } else {
            None
        }
    }

    fn poke_reg(&mut self, reg: u32, value: u64, size: usize) -> Result<u32, PokeRefusal> {
        if reg > 31 || !matches!(size, 1 | 2 | 4 | 8) {
            return Err(PokeRefusal {
                status: POKE_ERROR,
                name: format!("register poke x{reg} size {size} not supported"),
            });
        }
        if reg == 0 {
            return Ok(0);
        }
        let mask: u64 = if size == 8 {
            u64::MAX
        } else {
            (1u64 << (size * 8)) - 1
        };
        let merged = ((self.regs()[reg as usize] as u64 & !mask) | (value & mask)) as u32;
        let mut cpu = self.cpu.borrow_mut();
        cpu.cpuregs[reg as usize] = merged;
        // Materialize a pending writeback to this register: the
        // poke replaces it, and clearing the latched flags (with
        // the boundary PC materialized so fetch cannot redirect)
        // keeps later snapshots from re-applying the old value.
        if cpu.latched_rd as u32 == reg && (cpu.latched_store || cpu.latched_branch) {
            if let Some(pc) = self.pause_pc {
                cpu.reg_pc = pc;
                cpu.reg_next_pc = pc;
            }
            cpu.latched_branch = false;
            cpu.latched_store = false;
            cpu.latched_stalu = false;
        }
        if cpu.next_state.valid() && !cpu.next_state.consumed() {
            cpu.next_state.peek_mut().cpuregs[reg as usize] = merged;
        }
        Ok(merged)
    }

    fn mem_read(&self, addr: u64, size: usize) -> Result<u64, PokeRefusal> {
        self.range_check(addr, size)?;
        let mut v: u64 = 0;
        for i in 0..size {
            let a = addr as u32 + i as u32;
            let byte = (self.mem_word(a) >> ((a & 3) * 8)) & 0xff;
            v |= (byte as u64) << (i * 8);
        }
        Ok(v)
    }

    fn mem_write(&mut self, addr: u64, data: u64, size: usize) -> Result<(), PokeRefusal> {
        self.range_check(addr, size)?;
        // Words touched, with their new values; check overlay
        // capacity for all of them before mutating any, so a
        // refusal is atomic (no partial write).
        let mut words: Vec<(u32, u32)> = Vec::new();
        for i in 0..size {
            let a = addr as u32 + i as u32;
            let word_addr = a & !3;
            let byte = ((data >> (i * 8)) & 0xff) as u32;
            let shift = (a & 3) * 8;
            if let Some(entry) = words.iter_mut().find(|(w, _)| *w == word_addr) {
                entry.1 = (entry.1 & !(0xff << shift)) | (byte << shift);
            } else {
                let cur = self.mem_word(word_addr);
                words.push((word_addr, (cur & !(0xff << shift)) | (byte << shift)));
            }
        }
        {
            let tb = self.tb.borrow();
            let mut needed = 0usize;
            for (word_addr, _) in &words {
                let in_overlay =
                    (0..tb.overlay_len as usize).any(|i| tb.overlay_addr[i] == *word_addr);
                let in_code = (*word_addr >> 2) as usize <= tb.code.len() - 1;
                if !in_overlay && !in_code {
                    needed += 1;
                }
            }
            if tb.overlay_len as usize + needed > tb.overlay_addr.len() {
                return Err(PokeRefusal {
                    status: POKE_ERROR,
                    name: format!(
                        "ratchet-picorv32 tb: write overlay full ({} words); \
                         memory poke at {addr:#x} refused",
                        tb.overlay_addr.len()
                    ),
                });
            }
        }
        let pause_word = self.pause_pc.map(|pc| pc & !3);
        let mut touched_pause_word = false;
        {
            let mut tb = self.tb.borrow_mut();
            for (word_addr, value) in &words {
                if Some(*word_addr) == pause_word {
                    touched_pause_word = true;
                }
                let mut found = false;
                for i in 0..tb.overlay_len as usize {
                    if tb.overlay_addr[i] == *word_addr {
                        tb.overlay_data[i] = *value;
                        found = true;
                    }
                }
                if !found {
                    let idx = (*word_addr >> 2) as usize;
                    if idx < tb.code.len() {
                        tb.code[idx] = *value;
                    } else {
                        let slot = tb.overlay_len as usize;
                        tb.overlay_addr[slot] = *word_addr;
                        tb.overlay_data[slot] = *value;
                        tb.overlay_len += 1;
                    }
                }
            }
        }
        if touched_pause_word {
            // Code patch at the current PC: re-decode so the
            // patched instruction is what resumes.
            let pc = self.pause_pc.unwrap();
            let word = self.mem_word(pc);
            self.redecode_pause_word(word);
        }
        Ok(())
    }

    fn csr_read(&self, csr: u32, pause_pc: u32) -> Option<u32> {
        match csr {
            0x7b1 => Some(pause_pc),
            _ => None,
        }
    }

    fn note_pause(&mut self, pc: Option<u32>) {
        self.pause_pc = pc;
    }

    fn boundary_is_ebreak(&self) -> bool {
        match self.pause_pc {
            Some(pc) => self.mem_word(pc) == EBREAK,
            None => false,
        }
    }

    fn skip_boundary_insn(&mut self) {
        self.redecode_pause_word(NOP);
    }

    fn trace_start(&mut self, path: &str) -> std::io::Result<()> {
        self.sim.trace_fst(path)
    }

    fn trace_finish(&mut self) -> std::io::Result<()> {
        self.sim.trace_finish()
    }
}

fn main() {
    let mut timeout_cycles: u64 = 1_000_000;
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.trim_start_matches('+').strip_prefix("timeout_cycles=") {
            if let Ok(n) = v.parse::<u64>() {
                timeout_cycles = n;
            }
        }
    }
    // The session seeds build/firmware.hex from the ELF; the
    // debug sim worker also seeds firmware.hex at the preopen
    // root. Accept either, build/ first.
    let firmware_path = ["build/firmware.hex", "firmware.hex", "firmware64.hex"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or_else(|| {
            panic!(
                "ratchet-debug: no firmware hex in preopen \
                 (looked for build/firmware.hex, firmware.hex, firmware64.hex)"
            )
        });
    let memory = load_firmware(firmware_path);
    let mut sim = Sim::new();
    let top = SocCL::construct(&mut sim, memory);
    sim.elaborate().expect("soc elaborates");
    // Waveform trace is always on in the debug harness
    // (snapshot on halt is part of the contract).
    sim.trace_fst(WAVE_PATH).expect("trace starts");
    let (cpu, tb) = {
        let top = top.borrow();
        (top.cpu.clone(), top.tb.clone())
    };
    let model = PicorvDebug {
        sim,
        cpu,
        tb,
        cycles: 0,
        pause_pc: None,
    };
    let mut harness = Harness::new(model, timeout_cycles);
    let (cause_code, exit_code) = harness.run();
    let cycles = harness.model.cycles();
    // Merge the final segment and leave the whole-run FST for
    // the worker's read-back (see finalize_wave).
    harness.finalize_wave();
    let line = match cause_code {
        cause::DONE => "WHAT_DONE",
        cause::TIMEOUT => "WHAT_TIMEOUT",
        cause::TRAP => "WHAT_TRAP",
        cause::ABORTED => "WHAT_ABORTED",
        _ => "WHAT_DONE",
    };
    println!("\n{line} cycles={cycles}");
    std::process::exit(exit_code);
}
