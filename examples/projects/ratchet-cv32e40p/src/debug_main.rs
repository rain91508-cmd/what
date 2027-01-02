//! ratchet-cv32e40p debug harness: `make debug` builds this file
//! (with src/model.rs) as build/sim-debug.wasm. The batch binary
//! (src/main.rs -> build/sim.wasm) contains none of this code and
//! is cycle-identical with or without it.
//!
//! This is the ratchet equivalent of the Verilator debug harness
//! (web-client/public/verilator/harness/harness_debug.cpp): it owns
//! the tick loop, pauses the model between ticks at instruction
//! boundaries, publishes each pause snapshot into the ring v2
//! SharedArrayBuffer, blocks in Atomics.wait (via the env.ring_*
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
//!   void ring_notify(int idx)          Atomics.notify(ring, idx)
//!   int  bp_load(int idx)              Atomics.load(bpTable, idx)
//!   int  options_load(int idx)         Atomics.load(options, idx)
//!   void fst_snapshot(const void* ptr, int len, int cause, int seq,
//!                     int time_lo, int time_hi)
//! Everything else is WASI: UART bytes to stdout, firmware hex in
//! the preopen (build/firmware.hex, seeded by the session from
//! the ELF so RAM and symbols come from one build; firmware.hex
//! at the preopen root is accepted as a fallback), wave.fst
//! segments in the preopen root, final WHAT_DONE / WHAT_TIMEOUT /
//! WHAT_TRAP / WHAT_ABORTED line. argv carries timeout_cycles=<n>
//! (0 = no watchdog; default 1000000 when absent).
//!
//! Generic contract: the protocol machinery (`Harness<M>`) is
//! model-independent and copied unchanged from ratchet-picorv32.
//! A ratchet RISC-V model debugs by providing a `DebugModel`
//! adapter (below) that exposes, between ticks: a fetch boundary
//! (next instruction's PC, not yet executed, earlier instructions
//! retired in `regs()`), register snapshot/poke, memory
//! read/write over the design RAM (out-of-range refused by
//! name/status, never wrapped), retired-instruction count,
//! done/trap terminal state, the store presentation for the one
//! write watchpoint, ebreak recognition at the boundary and a
//! skip operation, and FST trace start/finish for waveform
//! snapshot segments. XLEN is 32 in this v1.
//!
//! Pause semantics (this model):
//! - Boundary: the pending next state has `pc_valid` set for the
//!   ID-slot instruction — it decodes/issues in the next cycle
//!   and has not executed; operands are captured on the
//!   transition after that, so register pokes land in the
//!   register file it reads. Exactly one boundary per issued
//!   instruction (an instruction stalled in ID by a load-use,
//!   jr, misaligned or multi-cycle-EX hazard boundaries only in
//!   its issue cycle), so breakpoints are exact PC matches,
//!   step lands on the next boundary, and step-over is the DM's
//!   temporary breakpoint at the return address. `regs()` starts
//!   from the pending register file and applies the pending
//!   EX/WB writes (including a load still in EX/WB, assembled
//!   from testbench memory), so every earlier instruction's
//!   result is visible; a register poke cancels a pending
//!   EX/WB write to that register, so the poked value is what
//!   the boundary instruction reads even where forwarding would
//!   otherwise supply the producer's result. The published
//!   count is the boundary instruction's index (`id_seq`).
//! - Entry: pause at the first boundary (reset PC 0, nothing
//!   executed), halt cause. No breakpoint slot is consumed; a
//!   user breakpoint at the entry PC is satisfied by the entry
//!   pause and re-arms on the next arrival.
//! - ebreak (32-bit or c.ebreak) pauses as a breakpoint (cause
//!   1, hit id -1) before executing. Resume/step skip it: the
//!   ID slot is rewritten to a nop of the same length (a
//!   c.ebreak skips one halfword), so it retires as one
//!   instruction and the next boundary is pc+len. Poking the
//!   code at the pause PC invalidates the ID slot and fetch
//!   queue and re-fetches from the pause PC, so an ebreak poked
//!   away executes as the new instruction and a word poked to
//!   ebreak skips on resume.
//! - Watchpoint: one write watchpoint, exact address match with
//!   data_be[0] set on the OBI data request (word-aligned
//!   byte-lane-0, as Icarus / Verilator; a misaligned store's
//!   second beat presents the aligned address), detected on the
//!   data bus. The pause lands at the next boundary, after the
//!   store has retired into the testbench RAM; hit
//!   address/data reported.
//! - Halt: ring [41] is a sequence counter, baselined at pause
//!   publish into [119]; an outstanding increment pauses at the
//!   next boundary. A halt raised after a publish -- including
//!   right after Resume -- lands.
//! - Pokes while paused: register (access widths 1/2/4/8, low
//!   bytes merged; poking the rs1 of a boundary jalr retargets
//!   its fetch redirect), memory read/write at widths 1/2/4/8
//!   over RAM 0..128KiB via the testbench code array + write
//!   overlay (overlay-full and out-of-range refuse by name on
//!   stderr with a poke status, never a partial write), CSR
//!   read of dpc only (ring [72] is published 0). PC writes are
//!   refused (not-supported), never silently ignored. A memory
//!   poke touching the pause-PC word invalidates the ID slot
//!   and fetch queue and re-fetches the patched instruction; a
//!   poke into the prefetched queue range invalidates the
//!   fetch queue and re-fetches from the aligner PC, so code
//!   patches take effect on resume.
//! - Waveform snapshot on halt: the debug build always traces
//!   FST (wave.fst). At a pause with options[0] set (step pauses
//!   excepted, as Icarus), or on an immediate-snapshot request
//!   while paused, the harness closes the trace segment, merges
//!   its value-change blocks onto earlier segments', patches the
//!   header, hands the whole-run FST to env.fst_snapshot before
//!   publishing the pause, and starts a fresh segment. Ring
//!   pause time [2] is the tick count at the pause; the
//!   fst_snapshot time argument is picoseconds (ratchet FST
//!   timestamps are cycles at a 1 ns timescale). Snapshots stop
//!   past a 32 MiB merged cap rather than truncating silently.
//! - Terminal: done register = cause done, CPU trap = cause
//!   trap, watchdog expiry = cause timeout, host abort = cause
//!   aborted, all with control finished. UART output goes to
//!   stdout. The testbench UART buffer is drained and reset
//!   each tick, so output longer than the model's 64-byte
//!   buffer is not truncated in debug sessions (the waveform's
//!   uart_len therefore differs from batch; nothing else does).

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
// CV32E40P adapter. Boundary = pending pc_valid for the ID slot
// (see header). Two state copies matter at a pause: the
// committed fields (the current cycle, already sampled into
// the FST) and the pending next_state (the next cycle, in
// which the boundary instruction issues). Pokes mutate both so
// the boundary instruction reads poked operands and a patched
// code word is re-fetched before it can issue.
// ---------------------------------------------------------------------------

use model::{
    CpuState, Cv32e40pCL, SocTbCL, CTRL_DECODE, CTRL_REDIRECT, OP_ALU, OP_CSR, OP_EBREAK, OP_JALR,
};
use ratchet::CompHandle;

const RAM_BYTES: u64 = 0x2_0000; // 128 KiB at 0

struct Cv32Debug {
    sim: Sim,
    cpu: CompHandle<Cv32e40pCL>,
    tb: CompHandle<SocTbCL>,
    cycles: u64,
    pause_pc: Option<u32>,
    pause_seq: Option<u64>,
    // Boundary sequence already paused at and resumed from: a
    // code patch at the pause PC re-fetches the same sequence
    // number, which must then execute without re-pausing.
    suppress_seq: Option<u64>,
}

impl Cv32Debug {
    /// Testbench RAM word: write overlay wins over the firmware
    /// code array, zero beyond it (the tb sample path's truth).
    /// A store presented this cycle has its write in the tb
    /// edge, not yet in the overlay; apply it virtually so a
    /// pending load of the same word reads the stored value.
    fn mem_word(&self, addr: u32) -> u32 {
        let tb = self.tb.borrow();
        let word_addr = addr & !3;
        if tb.edge.valid() && !tb.edge.consumed() {
            let edge = tb.edge.peek();
            if edge.wr_valid && edge.wr_addr == word_addr {
                return edge.wr_data;
            }
        }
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

    /// Value a load of (addr, size, sign) will write back,
    /// assembled from testbench memory / ROM / MMIO rules.
    fn load_value(&self, addr: u32, size: u8, sign: bool) -> u32 {
        let first = if addr < 0x2_0000 {
            self.mem_word(addr)
        } else if (0x4000_0000..0x4000_1000).contains(&addr) {
            model::pure::rom_word(addr & !3)
        } else {
            0
        };
        let second_addr = addr.wrapping_add(4);
        let second = if second_addr < 0x2_0000 {
            self.mem_word(second_addr)
        } else if (0x4000_0000..0x4000_1000).contains(&second_addr) {
            model::pure::rom_word(second_addr & !3)
        } else {
            0
        };
        model::pure::load_result(first, second, addr, size, sign)
    }

    fn csr_value(state: &CpuState, addr: u32) -> u32 {
        match addr {
            0x300 => state.csr_mstatus,
            0x301 => 0x4000_1104,
            0x304 => state.csr_mie,
            0x305 => state.csr_mtvec,
            0x340 => state.csr_mscratch,
            0x341 => state.csr_mepc,
            0x342 => state.csr_mcause,
            0x343 => state.csr_mtval,
            0x344 => state.csr_mip,
            0xb00 | 0xc00 => state.csr_mcycle as u32,
            0xb02 | 0xc02 => state.csr_minstret as u32,
            0xb03 | 0xc03 => state.csr_mhpmcounter3 as u32,
            0xb20 => state.csr_mcountinhibit,
            0xb23 => state.csr_mhpmevent3,
            0xb80 | 0xc80 => (state.csr_mcycle >> 32) as u32,
            0xb82 | 0xc82 => (state.csr_minstret >> 32) as u32,
            0xb83 | 0xc83 => (state.csr_mhpmcounter3 >> 32) as u32,
            _ => 0,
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
                     (ratchet-cv32e40p tb RAM is 128 KiB at 0)"
                ),
            })
        }
    }

    /// Pending boundary state, if the next cycle issues an ID
    /// instruction that has not already been paused at.
    fn pending_boundary(&self) -> Option<CpuState> {
        let cpu = self.cpu.borrow();
        if !cpu.next_state.valid() || cpu.next_state.consumed() {
            return None;
        }
        let n = cpu.next_state.peek();
        if !n.pc_valid || !n.id_present {
            return None;
        }
        if self.suppress_seq == Some(n.id_seq) {
            return None;
        }
        Some(n)
    }

    /// Invalidate the fetch queue in both state copies and
    /// re-fetch from `from_pc` starting in the pending cycle.
    fn invalidate_fetch(&mut self, from_pc: u32) {
        let mut cpu = self.cpu.borrow_mut();
        cpu.al_valid = false;
        cpu.fifo0_valid = false;
        cpu.fifo1_valid = false;
        cpu.al_pc = from_pc;
        cpu.pc_if = from_pc;
        cpu.capture_valid = false;
        if cpu.next_state.valid() && !cpu.next_state.consumed() {
            let n: &mut CpuState = cpu.next_state.peek_mut();
            n.al_valid = false;
            n.fifo0_valid = false;
            n.fifo1_valid = false;
            n.al_pc = from_pc;
            n.pc_if = from_pc;
            n.capture_valid = false;
            n.instr_req = true;
            n.instr_gnt = true;
            n.instr_addr = from_pc & !3;
            n.fetch_addr = (from_pc & !3).wrapping_add(4);
            if n.ctrl_state == CTRL_DECODE {
                n.ctrl_state = CTRL_REDIRECT;
            }
        }
    }

    /// Code patch at the pause PC: drop the ID slot in both
    /// copies and re-fetch the patched instruction. The same
    /// id_seq re-boundaries after the fetch; suppress_seq (set
    /// on resume) lets it execute without re-pausing.
    fn invalidate_id_and_fetch(&mut self, pc: u32) {
        {
            let mut cpu = self.cpu.borrow_mut();
            cpu.id_present = false;
            cpu.pc_valid = false;
            cpu.is_decoding = false;
            cpu.ctrl_state = CTRL_REDIRECT;
            if cpu.next_state.valid() && !cpu.next_state.consumed() {
                let n: &mut CpuState = cpu.next_state.peek_mut();
                n.id_present = false;
                n.pc_valid = false;
                n.is_decoding = false;
                n.ctrl_state = CTRL_REDIRECT;
            }
        }
        self.invalidate_fetch(pc);
    }
}

impl DebugModel for Cv32Debug {
    fn tick(&mut self) {
        self.sim.tick();
        self.cycles += 1;
        // UART output as it arrives. The 64-byte tb buffer is
        // drained and reset so long output is not truncated
        // (see header).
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
        let n = self.pending_boundary()?;
        Some(Boundary {
            pc: n.id_pc,
            ebreak: n.id_op == OP_EBREAK,
        })
    }

    fn regs(&self) -> [u32; 32] {
        let cpu = self.cpu.borrow();
        let mut regs = cpu.cpuregs;
        if cpu.next_state.valid() && !cpu.next_state.consumed() {
            let n = cpu.next_state.peek();
            regs = n.cpuregs;
            // Apply pending WB then EX writes (younger wins):
            // every instruction before the boundary retires
            // into the snapshot, including a load still in
            // EX/WB in the pending cycle.
            if n.wb_present && n.wb_writes && n.wb_rd != 0 {
                regs[n.wb_rd as usize] = self.load_value(n.wb_addr, n.wb_size, n.wb_sign);
            }
            if n.ex_present && n.ex_writes && n.ex_rd != 0 {
                regs[n.ex_rd as usize] = if n.ex_load {
                    self.load_value(n.ex_addr, n.ex_size, n.ex_sign)
                } else if n.ex_op == OP_CSR {
                    Self::csr_value(&n, n.ex_imm)
                } else {
                    n.ex_result
                };
            }
        }
        regs[0] = 0;
        regs
    }

    fn count_instr(&self) -> u64 {
        if let Some(seq) = self.pause_seq {
            if self.pause_pc.is_some() {
                return seq;
            }
        }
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
        if cpu.data_req && cpu.data_we && cpu.data_be & 1 != 0 && cpu.data_addr == arm {
            Some(cpu.data_wdata)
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
        // Cancel pending EX/WB writes to this register: the
        // poke replaces the producer's result, including where
        // forwarding would supply it to the boundary operand.
        if cpu.ex_present && cpu.ex_rd as u32 == reg {
            cpu.ex_writes = false;
        }
        if cpu.wb_present && cpu.wb_rd as u32 == reg {
            cpu.wb_writes = false;
        }
        // Boundary jalr on the poked register retargets.
        let mut retarget: Option<u32> = None;
        if cpu.id_present && cpu.id_op == OP_JALR && cpu.id_rs1 as u32 == reg {
            retarget = Some(merged.wrapping_add(cpu.id_imm) & !1);
            cpu.id_target = retarget.unwrap();
        }
        if cpu.next_state.valid() && !cpu.next_state.consumed() {
            let n: &mut CpuState = cpu.next_state.peek_mut();
            n.cpuregs[reg as usize] = merged;
            if n.ex_present && n.ex_rd as u32 == reg {
                n.ex_writes = false;
            }
            if n.wb_present && n.wb_rd as u32 == reg {
                n.wb_writes = false;
            }
            if n.id_present && n.id_op == OP_JALR && n.id_rs1 as u32 == reg {
                let target = merged.wrapping_add(n.id_imm) & !1;
                n.id_target = target;
                retarget = Some(target);
                // The pending cycle is the jalr issue cycle:
                // its fetch redirect already points at the old
                // target; repoint it and drop the queue.
                n.al_valid = false;
                n.fifo0_valid = false;
                n.fifo1_valid = false;
                n.al_pc = target;
                n.pc_if = target;
                n.capture_valid = false;
                n.instr_req = true;
                n.instr_gnt = true;
                n.instr_addr = target & !3;
                n.fetch_addr = (target & !3).wrapping_add(4);
            }
        }
        let _ = retarget;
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
                        "ratchet-cv32e40p tb: write overlay full ({} words); \
                         memory poke at {addr:#x} refused",
                        tb.overlay_addr.len()
                    ),
                });
            }
        }
        // If the tb edge holds a store write to a touched word,
        // the poke must win over it at the next commit.
        let pause_pc = self.pause_pc;
        let al_pc = {
            let cpu = self.cpu.borrow();
            if cpu.next_state.valid() && !cpu.next_state.consumed() {
                cpu.next_state.peek().al_pc
            } else {
                cpu.al_pc
            }
        };
        {
            let mut tb = self.tb.borrow_mut();
            if tb.edge.valid() && !tb.edge.consumed() {
                let edge = tb.edge.peek_mut();
                if edge.wr_valid && words.iter().any(|(w, _)| *w == edge.wr_addr) {
                    edge.wr_valid = false;
                }
            }
            for (word_addr, value) in &words {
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
        if let Some(pc) = pause_pc {
            let end = addr + size as u64;
            if addr < (pc as u64 + 4) && end > pc as u64 {
                // Code patch at the pause PC (or its word):
                // re-fetch the patched instruction.
                self.invalidate_id_and_fetch(pc);
            } else if addr < al_pc as u64 + 16 && end > pc as u64 {
                // Patch into the prefetched queue range:
                // invalidate fetch and re-fetch from the
                // aligner PC; the ID slot is untouched.
                self.invalidate_fetch(al_pc);
            }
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
        match pc {
            Some(pc) => {
                self.pause_pc = Some(pc);
                self.pause_seq = self.pending_boundary().map(|n| n.id_seq);
            }
            None => {
                if self.pause_pc.is_some() {
                    self.suppress_seq = self.pause_seq;
                }
                self.pause_pc = None;
            }
        }
    }

    fn boundary_is_ebreak(&self) -> bool {
        // Re-read memory: pokes may have changed the word.
        match self.pause_pc {
            Some(pc) => {
                let word = self.mem_word(pc);
                let half = if pc & 2 == 0 {
                    word & 0xffff
                } else {
                    word >> 16
                };
                if half & 3 != 3 {
                    half == 0x9002
                } else {
                    let insn = if pc & 3 == 0 {
                        word
                    } else {
                        (word >> 16) | (self.mem_word(pc.wrapping_add(4)) << 16)
                    };
                    insn == 0x0010_0073
                }
            }
            None => false,
        }
    }

    fn skip_boundary_insn(&mut self) {
        let Some(pc) = self.pause_pc else { return };
        let mut cpu = self.cpu.borrow_mut();
        // The boundary instruction may live only in the pending
        // state (entry pause: the ID slot fills in the pending
        // cycle) or in both copies (stalled ID slot).
        let in_fields = cpu.id_present && cpu.id_pc == pc;
        let in_pending = cpu.next_state.valid()
            && !cpu.next_state.consumed()
            && cpu.next_state.peek().id_present
            && cpu.next_state.peek().id_pc == pc;
        if in_fields || in_pending {
            // Rewrite the ID slot to a nop of the same length
            // (c.ebreak skips one halfword) in both copies.
            let len = if in_pending {
                cpu.next_state.peek().id_len
            } else {
                cpu.id_len
            };
            if in_fields {
                cpu.id_op = OP_ALU;
                cpu.id_alu_op = 0;
                cpu.id_rd = 0;
                cpu.id_rs1 = 0;
                cpu.id_rs2 = 0;
                cpu.id_imm = 0;
                cpu.id_insn = 0x0000_0013;
                cpu.id_raw = if len == 2 { 0x0001 } else { 0x0000_0013 };
                cpu.id_rs1_used = false;
                cpu.id_rs2_used = false;
                cpu.id_writes = false;
                cpu.id_imm_op = true;
                cpu.id_flush_delay = 0;
                cpu.id_trap_cause = 0;
                cpu.id_counts = true;
                cpu.id_target = 0;
            }
            if in_pending {
                let n: &mut CpuState = cpu.next_state.peek_mut();
                n.id_op = OP_ALU;
                n.id_alu_op = 0;
                n.id_rd = 0;
                n.id_rs1 = 0;
                n.id_rs2 = 0;
                n.id_imm = 0;
                n.id_insn = 0x0000_0013;
                n.id_raw = if len == 2 { 0x0001 } else { 0x0000_0013 };
                n.id_rs1_used = false;
                n.id_rs2_used = false;
                n.id_writes = false;
                n.id_imm_op = true;
                n.id_flush_delay = 0;
                n.id_trap_cause = 0;
                n.id_counts = true;
                n.id_target = 0;
            }
        } else {
            // ID slot was invalidated by a code patch that
            // turned the word into an ebreak: skip past it by
            // fetching from pc+len instead.
            let word = self.mem_word(pc);
            let half = if pc & 2 == 0 {
                word & 0xffff
            } else {
                word >> 16
            };
            let len = if half & 3 != 3 { 2 } else { 4 };
            drop(cpu);
            self.invalidate_fetch(pc.wrapping_add(len));
        }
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
    let model = Cv32Debug {
        sim,
        cpu,
        tb,
        cycles: 0,
        pause_pc: None,
        pause_seq: None,
        suppress_seq: None,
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
