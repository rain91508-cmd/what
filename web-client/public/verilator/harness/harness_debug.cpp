// WHAT Verilator backend debug harness (phase 4).
//
// Compiled into build/sim-debug.wasm in place of harness.cpp; the
// simulate sim.wasm never contains this file and batch Simulate is
// untouched. This harness is the dbg_vpi equivalent for Verilator:
// it owns the eval loop, asserts the wrapper's dbg_debug_req for
// entry halt / breakpoints / watchpoint / halt request, publishes
// each pause snapshot into the ring v2 SharedArrayBuffer, blocks in
// Atomics.wait (via the env.ring_* imports) while paused, and
// services poke requests while frozen. The DM worker, protocol
// causes and DebugWindow are shared with the Icarus path; only the
// ring layout is wider (64-bit lo/hi pairs, see below).
//
// Wrapper contract: the simulate ports (clk/rst/uart_valid/
// uart_data/done) plus the dbg_* ports in docs/debug-contract.md
// ("Verilator backend"). A wrapper without them fails this build;
// that is the honest missing-contract refusal.
//
// Host imports (env.*), provided by the debug sim worker; their
// presence in the module is what marks an artifact debug-capable:
//   int  ring_load(int idx)            Atomics.load(ring, idx)
//   void ring_store(int idx, int val)  Atomics.store(ring, idx, val)
//   int  ring_wait(int idx, int val)   Atomics.wait(ring, idx, val)
//                                      once; return value is the
//                                      wait result (0 ok / 1
//                                      not-equal / 2 timed-out),
//                                      NOT the slot value -- the
//                                      harness ring_loads after.
//                                      A notify that does not
//                                      change the slot also wakes
//                                      it (immediate-snapshot).
//   void ring_notify(int idx)          Atomics.notify(ring, idx)
//   int  bp_load(int idx)              Atomics.load(bpTable, idx)
//   int  options_load(int idx)         Atomics.load(options, idx)
//   void fst_snapshot(const void* ptr, int len, int cause, int seq,
//                     int time_lo, int time_hi)
//                                      JS copies the bytes out of
//                                      wasm memory and posts them
// Everything else is WASI: UART bytes to stdout, firmware64.hex and
// wave.fst in the preopen, final WHAT_DONE/WHAT_TIMEOUT/
// WHAT_ABORTED line like harness.cpp.
//
// Ring v2 (192 Int32 slots; v1 slot meanings kept in the low half):
//   [0] control 0 idle, 1 resume, 2 paused, 3 abort, 4 finished,
//       5 poke-request (host -> harness, while paused)
//   [1] cmd (mirror of control, host-written)
//   [2] pause time lo (trace time units, 2 per cycle), [65] hi
//   [3] pause pc (dpc) lo, [64] hi
//   [4] seq (monotonic pause counter)
//   [7..38] regs x0..x31 lo, [80..111] hi
//   [39] cause 0 timed, 1 breakpoint, 2 halt, 3 step, 4 done,
//        5 timeout, 6 trap, 7 aborted, 8 watchpoint
//   [40] hit id (BP index 0..31, -1 none)
//   [41] halt_req sequence counter (host Atomics.adds 1 per halt
//        request; never cleared -- see [119])
//   [46] bp generation mirror
//   [50] watchpoint arm addr lo, [69] hi (0 = disabled)
//   [51] watchpoint hit data lo, [70] hi
//   [52] watchpoint hit addr lo, [71] hi
//   [53] flags: bit0 done_seen, bit1 trap_seen (never set here)
//   [55] retired-instruction count lo (approx, commit-ack cycles),
//        [66] hi
//   [57] poke_req 0 none, 1 reg, 2 mem, 4 csr-read, 5 noop,
//        6 mem-read (3/7/8 pc pokes refused: status 2)
//   [58] poke arg1 lo, [73] hi (regno / addr / csrno)
//   [59] poke arg2 lo, [74] hi (value)
//   [60] poke_status 1 ok, 2 not-supported, 3 refused (running),
//        5 error
//   [61] poke readback lo, [75] hi
//   [62] poke_count (host waits for change)
//   [67] hit addr lo, [68] hi (BP target / WP addr)
//   [72] dcsr at pause
//   [76] resume_mode 0 resume, 1 step (DM sets before control=1)
//   [77] snapshot_req (DM sets to the pause seq to force a waveform
//        snapshot of the current pause), [78] snapshot_done_seq
//   [79] xlen, [112]/[113] ram base lo/hi, [114]/[115] ram size
//        (DM-published; harness does not write them),
//   [116]/[117] entry lo/hi (worker-published),
//   [118] poke size in bytes (1/2/4/8; REG/MEM/MEMREAD access
//        width: REG merges the low size bytes, readback is the
//        full register; MEMREAD returns size bytes zero-extended)
//   [119] halt_consumed sequence (harness-published: the [41]
//        value baselined at the last pause publish / halt trigger;
//        [41] != [119] means a halt request is outstanding)
// Poke/SBA addresses are absolute (ramBase-based); the wrapper's
// dbg_ram_* port translates them to RAM/ROM offsets.
// BP table SAB (96 Int32): [0..31] pc lo (0 = empty), [32]
// generation, [33..64] pc hi. Options SAB: [0] snapshot-on-halt
// enable, [1] immediate-snapshot request counter (host increments
// and notifies ring[0] to snapshot the current pause).
//
// Semantics (docs/debug-contract.md has the contract version):
// - Entry: dbg_debug_req asserted as reset is released; pause at e_entry,
//   nothing executed, cause 2 (shim dcsr.cause 3).
// - Breakpoints: decode-stage PC match (dbg_pc gated by
//   dbg_pc_valid) asserts debug_req; exact because the decoder tags
//   the matched instruction before it executes. Wrong-path
//   speculative decode can false-trigger: at halt entry dpc is
//   verified against the target and a mismatch auto-resumes and
//   rearms without publishing a pause. Resuming from a pause
//   suppresses a re-match at the resume PC until decode moves past
//   it (the resumed instruction is re-fetched), so loops/recursion
//   re-trigger on the next arrival, not immediately.
// - Watchpoint: one write watchpoint, exact addr match with
//   dbg_mem_wstrb[0] set (word-aligned byte-lane-0, as Icarus),
//   sourced from the wrapper's LSU-issue bus. Pause lands after the
//   store retires (dpc = next instruction); preventing the store is
//   not possible through these signals.
// - Step/resume go through the debug ROM mailbox (CMD 1/2);
//   debug_req is deasserted before the command or the core would
//   re-halt after dret. A step pause is cause 3 even if the landing
//   PC has a breakpoint (the next resume suppresses its re-match
//   once, as above).
// - Halt is generation-latched: [41] is a sequence counter, not a
//   level. pause_wait baselines the counter at publish ([119]);
//   a halt raised after that -- including one tapped right after
//   Resume, while this harness is still exiting the pause --
//   differs from the baseline and lands in the run loop instead
//   of being consumed as belonging to the pause in progress. A
//   halt raised before the publish (the one that caused the
//   pause, a step-time halt, the entry preset) is in the baseline
//   and is satisfied by that pause.
// - Snapshot regs substitute the ROM save slots for s0/t0/t1 (live
//   cells hold ROM scratch while halted); poking s0/t0/t1 writes
//   the save slot the ROM restores from. Other pokes write the
//   regfile/RAM host ports on one clock edge while frozen, so sim
//   time advances one cycle (a ROM poll iteration) per poke; the
//   published pause time does not move.
// - Memory poke/readback is RAM-array truth. Poking behind a cached
//   dcache line may be invisible to later CPU loads until eviction
//   (no flush/invalidate sequence in v1); readback is labeled as
//   such in the contract doc.
// - Waveform: FST trace is always on in this harness
//   (WHAT_TRACE_FST required). At a pause with options[0] set
//   (step pauses excepted, as Icarus), or on an immediate-snapshot
//   request, the harness assembles a complete whole-run FST (see
//   snapshot_fst) and hands it to env.fst_snapshot before
//   publishing the pause, so wave refresh and pause land together.
// - Trap (cause 6) is not detected: a firmware trap vectors to
//   mtvec, not debug mode; the run ends by timeout or halt request.
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>
#include <vector>
#include "verilated.h"
#ifndef WHAT_TRACE_FST
#error "harness_debug.cpp requires WHAT_TRACE_FST (verilate --trace-fst, link verilated_fst_c.cpp + deps/compress_shim.cpp); waveform snapshot on halt is part of the debug contract"
#endif
#include "verilated_fst_c.h"
#include "what_top.h"

#ifndef WHAT_RESET_CYCLES
#define WHAT_RESET_CYCLES 10
#endif
#ifndef WHAT_TOP_NAME
#define WHAT_TOP_NAME "top"
#endif
#ifndef WHAT_TIMEOUT_CYCLES
#define WHAT_TIMEOUT_CYCLES 10000000
#endif
#ifndef WHAT_XLEN
#define WHAT_XLEN 64
#endif
#if WHAT_XLEN != 32 && WHAT_XLEN != 64
#error "harness_debug.cpp supports WHAT_XLEN=32 or 64"
#endif
#ifndef WHAT_RAM_BASE
#define WHAT_RAM_BASE 0x80000000ull
#endif
#ifndef WHAT_RAM_SIZE
#define WHAT_RAM_SIZE 0x100000ull
#endif
#ifndef WHAT_ENTRY
#define WHAT_ENTRY WHAT_RAM_BASE
#endif
// Debug ROM contract addresses (template ROM; see debug-contract.md).
#ifndef WHAT_ROM_BASE
#define WHAT_ROM_BASE 0ull
#endif
#ifndef WHAT_ROM_SIZE
#define WHAT_ROM_SIZE 0x1000ull
#endif
#ifndef WHAT_ROM_SETTLE_FIXED_CYCLES
#define WHAT_ROM_SETTLE_FIXED_CYCLES 0
#endif
#ifndef WHAT_ROM_POLL_LO
#define WHAT_ROM_POLL_LO (WHAT_ROM_BASE + 0x83cull)
#endif
#ifndef WHAT_ROM_POLL_HI
#define WHAT_ROM_POLL_HI (WHAT_ROM_BASE + 0x844ull)
#endif
#define WHAT_SAVE_T0 (WHAT_ROM_BASE + 0x908ull)
#define WHAT_SAVE_T1 (WHAT_ROM_BASE + 0x910ull)
#define WHAT_SAVE_S0 (WHAT_ROM_BASE + 0x918ull)
#define WHAT_FST_SNAPSHOT_CAP (32u * 1024u * 1024u)

// WASI libc++ has no exception runtime; Verilator runtime references
// this symbol for thread-local statics (same as harness.cpp).
extern "C" int __cxa_thread_atexit(void (*)(void*), void*, void*) { return 0; }

// Host imports (see header). Declared weak so a native test build
// can substitute a stub TU; in wasm these are env.* imports and a
// missing one is an instantiation error, which is the detection.
extern "C" {
int ring_load(int idx);
void ring_store(int idx, int val);
int ring_wait(int idx, int val);
void ring_notify(int idx);
int bp_load(int idx);
int options_load(int idx);
void fst_snapshot(const void* ptr, int len, int cause, int seq,
                  int time_lo, int time_hi);
}

namespace {

// Ring slot indices (v2 layout in the header comment).
enum {
  R_CONTROL = 0, R_CMD = 1, R_TIME_LO = 2, R_PC_LO = 3, R_SEQ = 4,
  R_REGS_LO = 7, R_CAUSE = 39, R_HIT_ID = 40, R_HALT_REQ = 41,
  R_BP_GEN = 46, R_WP_ARM_LO = 50, R_WP_HIT_DATA_LO = 51,
  R_WP_HIT_ADDR_LO = 52, R_FLAGS = 53, R_COUNT_LO = 55,
  R_POKE_REQ = 57, R_POKE_ARG1_LO = 58, R_POKE_ARG2_LO = 59,
  R_POKE_STATUS = 60, R_READBACK_LO = 61, R_POKE_COUNT = 62,
  R_PC_HI = 64, R_TIME_HI = 65, R_COUNT_HI = 66,
  R_HIT_ADDR_LO = 67, R_HIT_ADDR_HI = 68, R_WP_ARM_HI = 69,
  R_WP_HIT_DATA_HI = 70, R_WP_HIT_ADDR_HI = 71, R_DCSR = 72,
  R_POKE_ARG1_HI = 73, R_POKE_ARG2_HI = 74, R_READBACK_HI = 75,
  R_RESUME_MODE = 76, R_SNAPSHOT_REQ = 77, R_SNAPSHOT_DONE_SEQ = 78,
  R_XLEN = 79, R_REGS_HI = 80, R_RAM_BASE_LO = 112,
  R_RAM_BASE_HI = 113, R_RAM_SIZE_LO = 114, R_RAM_SIZE_HI = 115,
  R_ENTRY_LO = 116, R_ENTRY_HI = 117, R_POKE_SIZE = 118,
  R_HALT_CONSUMED = 119,
};
enum { CAUSE_TIMED = 0, CAUSE_BP = 1, CAUSE_HALT = 2, CAUSE_STEP = 3,
       CAUSE_DONE = 4, CAUSE_TIMEOUT = 5, CAUSE_TRAP = 6,
       CAUSE_ABORTED = 7, CAUSE_WP = 8 };
enum { POKE_OK = 1, POKE_UNSUPPORTED = 2, POKE_REFUSED = 3,
       POKE_ERROR = 5 };

void store64(int lo_slot, int hi_slot, uint64_t v) {
  ring_store(lo_slot, (int32_t)(uint32_t)v);
  ring_store(hi_slot, (int32_t)(uint32_t)(v >> 32));
}
uint64_t load64(int lo_slot, int hi_slot) {
  return (uint64_t)(uint32_t)ring_load(lo_slot) |
         ((uint64_t)(uint32_t)ring_load(hi_slot) << 32);
}

struct Harness {
  std::unique_ptr<VerilatedContext> ctx;
  std::unique_ptr<WHAT_TOP_CLASS> top;
  std::unique_ptr<VerilatedFstC> tfp;
  uint64_t cycles = 0;
  uint64_t instr_count = 0;
  int seq = 0;
  int poke_count = 0;
  int last_snapshot_req = 0;
  int last_options_req = 0;
  bool snapshot_req_baselined = false;
  // Halt sequence baselined at the last pause publish / trigger.
  int halt_baseline = 0;
  // Breakpoint table cache.
  uint64_t bps[32] = {};
  int bp_gen = -1;
#ifdef WHAT_VEER_DMI
  // VeeR EH2 has four hardware PC-match triggers; breakpoints are
  // programmed into them while halted. veer_bp_hit_idx is the trigger
  // that fired (so the next resume/step can step over it once).
  int veer_bp_hit_idx = -1;
  int veer_programmed_gen = -1;
  bool veer_trigger_suppressed = false;
#endif
  // Resume-PC suppression (see header): no BP match at this PC
  // until decode is observed elsewhere.
  uint64_t suppress_pc = 0;
  bool wp_suppress = false;  // until dbg_mem_valid drops
  // FST snapshot segment-merge state (see snapshot_fst).
  std::vector<uint8_t> fst_merged_vc;  // VC blocks of closed segments
  uint64_t fst_merged_blocks = 0;
  bool fst_merged_overflow = false;
  uint64_t last_snapshot_cycle = ~0ull;
  int last_snapshot_seq = -1;

  // One clock cycle: rising edge (sample point for all checks),
  // then falling edge. Trace dumps both half-cycles, 1 time unit
  // each, matching harness.cpp.
  void tick() {
    top->clk = 1;
    top->eval();
    ctx->timeInc(1);
    tfp->dump(ctx->time());
    if (!top->rst) {
      if (top->uart_valid) {
        std::fputc((int)(top->uart_data & 0xff), stdout);
        std::fflush(stdout);
      }
      instr_count += (top->dbg_commit_ack & 1) +
                     ((top->dbg_commit_ack >> 1) & 1);
    }
    top->clk = 0;
    top->eval();
    ctx->timeInc(1);
    tfp->dump(ctx->time());
    ++cycles;
  }
#ifdef WHAT_VEER_DMI
  // Browser-side JTAG transport for VeeR's native Debug Module. Keep each
  // TCK phase stable across a core cycle, matching the native testbench.
  void jtag_cycle(bool tms_value, bool tdi_value) {
    top->dbg_jtag_tck = 0;
    top->dbg_jtag_tms = tms_value;
    top->dbg_jtag_tdi = tdi_value;
    top->eval();
    tick();
    top->dbg_jtag_tck = 1;
    top->eval();
    tick();
    top->dbg_jtag_tck = 0;
    top->eval();
  }
  void jtag_select_dmi() {
    const uint8_t instruction = 0x11;  // DMI instruction, LSB first.
    jtag_cycle(true, false);
    jtag_cycle(true, false);
    jtag_cycle(false, false);
    jtag_cycle(false, false);
    for (int bit = 0; bit < 5; ++bit)
      jtag_cycle(bit == 4, (instruction >> bit) & 1);
    jtag_cycle(true, false);
    jtag_cycle(false, false);
  }
  void dmi_write(uint8_t address, uint32_t data) {
    const uint64_t payload = ((uint64_t)(address & 0x7f) << 34) |
                             ((uint64_t)data << 2) | 2u;
    for (int bit = 0; bit < 5; ++bit) jtag_cycle(true, false);
    jtag_cycle(false, false);  // Test-Logic-Reset -> Run-Test/Idle.
    jtag_select_dmi();
    jtag_cycle(true, false);
    jtag_cycle(false, false);
    jtag_cycle(false, false);
    for (int bit = 0; bit < 41; ++bit)
      jtag_cycle(bit == 40, (payload >> bit) & 1);
    jtag_cycle(true, false);
    jtag_cycle(false, false);
    // Allow the DTM's synchronized write pulse to reach the Debug Module.
    for (int i = 0; i < 16; ++i) tick();
  }
  bool dmi_set_step(bool enabled) {
    dmi_write(0x04, enabled ? 0x00000004u : 0u);  // DATA0 = DCSR.step.
    dmi_write(0x17, 0x002307b0u);                 // Abstract CSR write.
    for (int i = 0; i < 300; ++i) {
      if (((top->dbg_dcsr >> 2) & 1) == (unsigned)enabled) return true;
      tick();
    }
    return false;
  }
  void request_halt() { dmi_write(0x10, 0x80000001u); }
  void dmi_write_csr(uint16_t csr, uint32_t value) {
    dmi_write(0x04, value);
    dmi_write(0x17, 0x00230000u | (uint32_t)(csr & 0xfffu));
    for (int i = 0; i < 64; ++i) tick();
  }
  void program_veer_triggers() {
    if (bp_gen == veer_programmed_gen) return;
    veer_programmed_gen = bp_gen;
    for (int i = 0; i < 4; ++i) {
      uint64_t addr = bps[i];
      dmi_write_csr(0x7a0, (uint32_t)i);          // tselect
      dmi_write_csr(0x7a2, (uint32_t)addr);       // tdata2 = PC
      // tdata1: dmode=1, action=debug mode, M=1, execute=1 (PC match).
      dmi_write_csr(0x7a1, addr != 0 ? 0x08001044u : 0u);
    }
  }
  bool veer_step_once() {
    if (!dmi_set_step(true)) return false;
    uint64_t count_before = instr_count;
    dmi_write(0x10, 0x40000001u);  // resumereq=1, haltreq=0, dmactive=1.
    for (int i = 0; i < 1000000; ++i) {
      if (instr_count > count_before && top->dbg_debug_mode) break;
      tick();
    }
    if (instr_count <= count_before) return false;
    settle_rom();
    return dmi_set_step(false);
  }
#else
  void request_halt() {
    top->dbg_debug_req = 1;
    top->eval();
  }
#endif
  bool timed_out() const {
    return cycles >= (uint64_t)WHAT_TIMEOUT_CYCLES;
  }

  // Combinational host-port reads (no clock edge).
  uint64_t read_reg(int r) {
    top->dbg_reg_addr = (uint8_t)r;
    top->eval();
    return top->dbg_reg_rdata;
  }
  uint64_t read_word(uint64_t addr) {  // aligned word, RAM or ROM
    top->dbg_ram_addr = addr & ~7ull;
    top->eval();
    return top->dbg_ram_rdata;
  }
  // Host-port writes land on a clock edge: one tick with the
  // strobe held (ROM poll iteration while paused).
  void write_reg(int r, uint64_t v) {
    top->dbg_reg_addr = (uint8_t)r;
    top->dbg_reg_wdata = v;
    top->dbg_reg_we = 1;
    tick();
    top->dbg_reg_we = 0;
    top->eval();
  }
  void write_word(uint64_t addr, uint64_t data, uint8_t wstrb) {
    top->dbg_ram_addr = addr & ~7ull;
    top->dbg_ram_wdata = data;
    top->dbg_ram_wstrb = wstrb;
    top->dbg_ram_we = 1;
    tick();
    top->dbg_ram_we = 0;
    top->dbg_ram_wstrb = 0;
    top->eval();
  }
  void mbox_cmd(uint32_t cmd) {
    top->dbg_mbox_wdata = cmd;
    top->dbg_mbox_we = 1;
    tick();
    top->dbg_mbox_we = 0;
    top->eval();
  }
  bool addr_in_range(uint64_t addr, uint64_t size) const {
    if (addr >= WHAT_RAM_BASE &&
        addr + size <= WHAT_RAM_BASE + WHAT_RAM_SIZE &&
        addr + size >= addr)
      return true;
    return addr >= WHAT_ROM_BASE &&
           addr + size <= WHAT_ROM_BASE + WHAT_ROM_SIZE &&
           addr + size >= addr;
  }
  // Byte-granular memory access over the aligned word port.
  uint64_t mem_read(uint64_t addr, int size) {
    uint64_t v = 0;
    for (int i = 0; i < size; ++i) {
      uint64_t a = addr + i;
      uint64_t w = read_word(a);
      v |= ((w >> ((a & 7) * 8)) & 0xff) << (i * 8);
    }
    return v;
  }
  void mem_write(uint64_t addr, uint64_t data, int size) {
    int i = 0;
    while (i < size) {
      uint64_t a = addr + i;
      int lane = (int)(a & 7);
      int n = size - i;
      if (n > 8 - lane) n = 8 - lane;
      uint64_t wdata = 0;
      uint8_t wstrb = 0;
      for (int j = 0; j < n; ++j) {
        wdata |= ((data >> ((i + j) * 8)) & 0xff) << ((lane + j) * 8);
        wstrb |= (uint8_t)(1u << (lane + j));
      }
      write_word(a, wdata, wstrb);
      i += n;
    }
  }

  void reload_bps_if_changed() {
    int gen = bp_load(32);
    if (gen == bp_gen) return;
    bp_gen = gen;
    for (int i = 0; i < 32; ++i)
      bps[i] = (uint64_t)(uint32_t)bp_load(i) |
               ((uint64_t)(uint32_t)bp_load(33 + i) << 32);
    ring_store(R_BP_GEN, gen);
  }

  // ---- FST snapshot (segment merge) -------------------------------
  // See snapshot_fst below. Verified with fst2vcd and the repo wave
  // reader; see docs/debug-contract.md.
  static uint64_t be64(const uint8_t* p) {
    uint64_t v = 0;
    for (int i = 0; i < 8; ++i) v = (v << 8) | p[i];
    return v;
  }
  static void put_be64(uint8_t* p, uint64_t v) {
    for (int i = 7; i >= 0; --i) { p[i] = (uint8_t)v; v >>= 8; }
  }
  static bool read_file(const char* path, std::vector<uint8_t>* out) {
    std::FILE* f = std::fopen(path, "rb");
    if (!f) return false;
    // Heap buffer: a 64 KiB stack array overflows the wasm stack
    // (observed as a trap at snapshot_fst entry, before any I/O).
    std::vector<uint8_t> buf(65536);
    size_t n;
    out->clear();
    while ((n = std::fread(buf.data(), 1, buf.size(), f)) > 0)
      out->insert(out->end(), buf.begin(), buf.begin() + n);
    std::fclose(f);
    return true;
  }
  // Split an FST image into blocks; returns false on truncation.
  // Block: type byte + BE64 length (length counts the 8 length
  // bytes, not the type byte), so block size = 1 + length.
  struct Block { size_t off; size_t size; uint8_t type; };
  static bool parse_blocks(const std::vector<uint8_t>& img,
                           std::vector<Block>* blocks) {
    size_t off = 0;
    while (off < img.size()) {
      if (img.size() - off < 9) return false;
      uint64_t len = be64(&img[off + 1]);
      if (len < 8 || off + 1 + len > img.size()) return false;
      blocks->push_back({off, (size_t)(1 + len), img[off]});
      off += 1 + (size_t)len;
    }
    return off == img.size();
  }
  // Snapshot: close the trace (the only point where fstcpp writes
  // a complete, readable FST: header + geometry/hierarchy trailer;
  // a flushed open file has a zeroed reserved header, no trailer,
  // and its VC block may still sit in the stream buffer), merge
  // this segment's value-change blocks onto the blocks of earlier
  // segments, hand the assembled whole-run FST to the host, then
  // reopen wave.fst for the next segment. Header start_time is
  // patched to 0, end_time to the
  // pause time, VC block count to the merged total; geometry and
  // hierarchy come from the just-closed segment (identical every
  // segment). Past the 32 MiB cap snapshots stop (done_seq does
  // not advance) rather than truncating silently.
  bool snapshot_fst(int cause, int pause_seq, uint64_t pause_time) {
    if (pause_seq == last_snapshot_seq &&
        cycles == last_snapshot_cycle) {
      ring_store(R_SNAPSHOT_DONE_SEQ, pause_seq);
      return true;  // unchanged since the snapshot just sent
    }
    tfp->close();
    std::vector<uint8_t> img;
    bool ok = read_file("wave.fst", &img);
    std::vector<Block> blocks;
    if (ok) ok = parse_blocks(img, &blocks) && !blocks.empty() &&
                 blocks[0].type == 0 /* HEADER */;
    bool sent = false;
    if (ok && !fst_merged_overflow) {
      std::vector<uint8_t> trailer;
      for (size_t i = 1; i < blocks.size(); ++i) {
        const Block& b = blocks[i];
        if (b.type == 1 || b.type == 5 || b.type == 8) {
          fst_merged_vc.insert(fst_merged_vc.end(),
                               img.begin() + b.off,
                               img.begin() + b.off + b.size);
          ++fst_merged_blocks;
        } else {
          trailer.insert(trailer.end(), img.begin() + b.off,
                         img.begin() + b.off + b.size);
        }
      }
      size_t total = blocks[0].size + fst_merged_vc.size() +
                     trailer.size();
      if (total > WHAT_FST_SNAPSHOT_CAP) {
        fst_merged_overflow = true;
        fst_merged_vc.clear();
        fst_merged_vc.shrink_to_fit();
      } else if (!trailer.empty()) {
        std::vector<uint8_t> out;
        out.reserve(total);
        out.insert(out.end(), img.begin(),
                   img.begin() + blocks[0].size);
        put_be64(&out[9], 0);  // start_time
        // end_time is the last dumped time (ROM settle cycles run
        // past the halt instant); pause_time rides the import args
        // as the halt cursor time.
        put_be64(&out[17], ctx->time());
        put_be64(&out[65], fst_merged_blocks);
        out.insert(out.end(), fst_merged_vc.begin(),
                   fst_merged_vc.end());
        out.insert(out.end(), trailer.begin(), trailer.end());
        fst_snapshot(out.data(), (int)out.size(), cause, pause_seq,
                     (int32_t)(uint32_t)pause_time,
                     (int32_t)(uint32_t)(pause_time >> 32));
        ring_store(R_SNAPSHOT_DONE_SEQ, pause_seq);
        last_snapshot_seq = pause_seq;
        last_snapshot_cycle = cycles;
        sent = true;
      }
    }
    // Next segment: a fresh VerilatedFstC, not a reopen of the
    // closed one -- the vendored runtime's VerilatedFst keeps its
    // enum-type map across close/open and asserts on the second
    // traceInit's declDTypeEnum (observed in wasm). The old object
    // is destroyed (unregistering its flush/exit callbacks) and
    // never dumped again; the model re-registers its decl/dump
    // callbacks with the new object, assigning the same handles in
    // the same order. No dump here (a same-time dump is ignored
    // with a warning by some runtimes); open() arms a full dump,
    // so the next tick's dump carries every signal's current value
    // and the merged VC blocks stay continuous.
    tfp = std::make_unique<VerilatedFstC>();
    top->trace(tfp.get(), 99);
    tfp->open("wave.fst");
    return sent;
  }

  // ---- Pause publishing -------------------------------------------
  // Wait until the ROM reaches its mailbox poll AND its save
  // stores have drained through the core write buffer into the ROM
  // array: pc_commit reaches the poll loop while the s0/t0/t1 save
  // stores are still in flight, and a snapshot (or worse, a host
  // poke of a save slot) taken then reads/clobbers stale slots --
  // the in-flight store lands after the poke and overwrites it.
  // The drain wait is a fixed generous bound (the ROM stores are
  // the only AXI traffic while halted); bounded overall, and on
  // timeout the snapshot is published anyway (ROM broken / parked).
  void settle_rom() {
#if WHAT_ROM_SETTLE_FIXED_CYCLES > 0
    // Some cores omit Debug ROM instructions from their commit trace.
    // Their project may request a bounded fixed wait instead.
    for (int i = 0; i < WHAT_ROM_SETTLE_FIXED_CYCLES; ++i) tick();
#else
    // Count poll-loop observations, not consecutive PC samples: a core
    // may expose a speculative PC just beyond the loop on each branch.
    int poll_samples = 0;
    for (int i = 0; i < 100000; ++i) {
      uint64_t pc = top->dbg_pc_commit;
      uint64_t decode_pc = top->dbg_pc;
      bool poll_pc = (pc >= WHAT_ROM_POLL_LO && pc < WHAT_ROM_POLL_HI) ||
                     (top->dbg_pc_valid && decode_pc >= WHAT_ROM_POLL_LO &&
                      decode_pc < WHAT_ROM_POLL_HI);
      if (poll_pc &&
          top->dbg_mbox_rdata == 0) {
        if (++poll_samples >= 500) return;
      } else if (top->dbg_mbox_rdata != 0) {
        poll_samples = 0;
      }
      tick();
    }
#endif
  }
  // substitute=true while halted in the ROM (s0/t0/t1 live cells
  // hold ROM scratch); false for terminal reports while running,
  // where live regs are true and pc is the commit PC, not stale dpc.
  void write_snapshot(int cause, int hit_id, uint64_t hit_addr,
                      uint64_t pause_time, bool substitute = true) {
    uint64_t pc = substitute ? top->dbg_dpc : top->dbg_pc_commit;
    store64(R_TIME_LO, R_TIME_HI, pause_time);
    store64(R_PC_LO, R_PC_HI, pc);
    for (int r = 0; r < 32; ++r) {
      uint64_t v = read_reg(r);
#ifndef WHAT_VEER_DMI
      if (substitute && r == 8) v = read_word(WHAT_SAVE_S0);
      if (substitute && r == 5) v = read_word(WHAT_SAVE_T0);
      if (substitute && r == 6) v = read_word(WHAT_SAVE_T1);
#endif
      if (r == 0) v = 0;
      store64(R_REGS_LO + r, R_REGS_HI + r, v);
    }
    ring_store(R_CAUSE, cause);
    ring_store(R_HIT_ID, hit_id);
    store64(R_HIT_ADDR_LO, R_HIT_ADDR_HI, hit_addr);
    ring_store(R_DCSR, (int32_t)top->dbg_dcsr);
    store64(R_COUNT_LO, R_COUNT_HI, instr_count);
    ring_store(R_FLAGS, top->done ? 1 : 0);
    ring_store(R_SEQ, seq);
  }

  // Apply one poke while paused; mirrors the v1 handshake
  // (status/readback, clear req, bump count, control=2, notify).
  void apply_poke() {
    int req = ring_load(R_POKE_REQ);
    uint64_t arg1 = load64(R_POKE_ARG1_LO, R_POKE_ARG1_HI);
    uint64_t arg2 = load64(R_POKE_ARG2_LO, R_POKE_ARG2_HI);
    int size = ring_load(R_POKE_SIZE);
    int status = POKE_ERROR;
    uint64_t readback = 0;
    switch (req) {
      case 1: {  // reg (size = access width, low bytes merged)
        if (arg1 > 31) break;
        if (size != 1 && size != 2 && size != 4 && size != 8) break;
        int r = (int)arg1;
#ifdef WHAT_VEER_DMI
        // The VeeR wrapper exposes GPR reads, but its write port is not wired.
        if (r != 0) { status = POKE_UNSUPPORTED; break; }
#endif
        uint64_t mask = size == 8 ? ~0ull : ((1ull << (size * 8)) - 1);
        if (r == 0) {
          status = POKE_OK; readback = 0;
        } else if (r == 8 || r == 5 || r == 6) {
          uint64_t slot = r == 8 ? WHAT_SAVE_S0
                          : r == 5 ? WHAT_SAVE_T0 : WHAT_SAVE_T1;
          uint64_t v = (read_word(slot) & ~mask) | (arg2 & mask);
          write_word(slot, v, 0xff);
          readback = read_word(slot);
          status = POKE_OK;
        } else {
          uint64_t v = (read_reg(r) & ~mask) | (arg2 & mask);
          write_reg(r, v);
          readback = read_reg(r);
          status = POKE_OK;
        }
        if (status == POKE_OK)
          store64(R_REGS_LO + r, R_REGS_HI + r, readback);
        break;
      }
      case 2: {  // mem write
        if (size != 1 && size != 2 && size != 4 && size != 8) break;
        if (!addr_in_range(arg1, (uint64_t)size)) {
          status = POKE_UNSUPPORTED; break;
        }
        mem_write(arg1, arg2, size);
        readback = mem_read(arg1, size);
        status = POKE_OK;
        break;
      }
      case 4: {  // csr read: dcsr / dpc / dscratch0 only
        if (arg1 == 0x7b0) { readback = top->dbg_dcsr; status = POKE_OK; }
        else if (arg1 == 0x7b1) { readback = top->dbg_dpc; status = POKE_OK; }
        else if (arg1 == 0x7b2) {
#ifdef WHAT_VEER_DMI
          // VeeR EH2 has no dscratch0 and does not use the Debug ROM.
          status = POKE_UNSUPPORTED;
#else
          // Saved s0; the ROM restores from this slot, so it is the
          // value dscratch0 semantics promise the host.
          readback = read_word(WHAT_SAVE_S0); status = POKE_OK;
#endif
        } else status = POKE_UNSUPPORTED;
        break;
      }
      case 5:  // noop
        status = POKE_OK;
        break;
      case 6: {  // mem read, size bytes zero-extended
        if (size != 1 && size != 2 && size != 4 && size != 8) break;
        if (!addr_in_range(arg1, (uint64_t)size)) {
          status = POKE_UNSUPPORTED; break;
        }
        readback = mem_read(arg1, size);
        status = POKE_OK;
        break;
      }
      case 3: case 7: case 8:  // pc pokes: refused, never ignored
        status = POKE_UNSUPPORTED;
        break;
      default:
        break;
    }
    ring_store(R_POKE_STATUS, status);
    store64(R_READBACK_LO, R_READBACK_HI, readback);
    ring_store(R_POKE_REQ, 0);
    ring_store(R_POKE_COUNT, ++poke_count);
    ring_store(R_CONTROL, 2);
    ring_notify(R_CONTROL);
  }

  // Publish a pause and block until resume/abort. Returns
  // resume_mode (0 resume, 1 step) or -1 on abort.
  int pause_wait(int cause, int hit_id, uint64_t hit_addr,
                 uint64_t pause_time) {
    // A poke pending at pause entry was issued while running:
    // refuse it, never apply (v1 rule).
    if (ring_load(R_POKE_REQ) != 0) {
      ring_store(R_POKE_STATUS, POKE_REFUSED);
      ring_store(R_POKE_REQ, 0);
    }
    ++seq;
    // Baseline the halt counter at publish: requests up to here
    // are satisfied by this pause; any later increment (e.g. a
    // Halt tap landing after Resume but before exit_debug runs)
    // stays outstanding and lands in the run loop.
    halt_baseline = ring_load(R_HALT_REQ);
    ring_store(R_HALT_CONSUMED, halt_baseline);
    write_snapshot(cause, hit_id, hit_addr, pause_time);
    bool forced = false;
    if (!snapshot_req_baselined) {
      last_options_req = options_load(1);
      last_snapshot_req = ring_load(R_SNAPSHOT_REQ);
      snapshot_req_baselined = true;
    } else if (options_load(1) != last_options_req ||
               ring_load(R_SNAPSHOT_REQ) != last_snapshot_req) {
      // Immediate-snapshot request raised while running: honor it
      // at this pause (v1), even a step pause.
      last_options_req = options_load(1);
      last_snapshot_req = ring_load(R_SNAPSHOT_REQ);
      forced = true;
    }
    // Snapshot before publishing, so wave refresh and pause land
    // together (v1). Step pauses are excepted unless forced.
    if (forced || (cause != CAUSE_STEP && options_load(0) != 0))
      snapshot_fst(cause, seq, pause_time);
    ring_store(R_CONTROL, 2);
    ring_notify(R_CONTROL);
    for (;;) {
      ring_wait(R_CONTROL, 2);
      int control = ring_load(R_CONTROL);
      if (control == 5) { apply_poke(); continue; }
      if (control == 3) return -1;
      if (control == 1) {
        int mode = ring_load(R_RESUME_MODE);
        return mode == 1 ? 1 : 0;
      }
      if (control == 2) {
        // Notify without a control change: immediate-snapshot
        // request (options[1] counter or ring[77]).
        int oreq = options_load(1);
        int sreq = ring_load(R_SNAPSHOT_REQ);
        if (oreq != last_options_req || sreq != last_snapshot_req) {
          last_options_req = oreq;
          last_snapshot_req = sreq;
          snapshot_fst(cause, seq, pause_time);
        }
        continue;
      }
      // control 0/4 or anything else: treat as resume (v1 did).
      return 0;
    }
  }

  void publish_terminal(int cause, uint64_t pause_time,
                        bool substitute = false) {
    ++seq;
    write_snapshot(cause, -1, 0, pause_time, substitute);
    if (options_load(0) != 0) snapshot_fst(cause, seq, pause_time);
    ring_store(R_CONTROL, 4);
    ring_notify(R_CONTROL);
  }

  // Resume/step out of a pause: deassert debug_req first, then the
  // core-specific resume command, then wait for debug-mode exit. Returns
  // false if the ROM never exits (bounded).
  bool exit_debug(int resume_mode) {
    top->dbg_debug_req = 0;
    top->eval();
    // The halt counter is never cleared here: pause_wait already
    // baselined every request that predates the publish, and a
    // request raised after it (Halt tapped right after Resume,
    // before this exit ran) must still land in the run loop.
    // Wrong-path auto-resume publishes no pause, so its baseline
    // is the previous publish and a pending halt lands the same
    // way.
    reload_bps_if_changed();
    suppress_pc = top->dbg_dpc;
    wp_suppress = top->dbg_mem_valid != 0;
#ifdef WHAT_VEER_DMI
    if (!veer_trigger_suppressed) program_veer_triggers();
    if (resume_mode == 1 && !dmi_set_step(true)) return false;
    dmi_write(0x10, 0x40000001u);  // resumereq=1, haltreq=0, dmactive=1.
#else
    mbox_cmd(resume_mode == 1 ? 1 : 2);
#endif
    for (int i = 0; i < 1000000; ++i) {
      if (!top->dbg_debug_mode) return true;
#ifdef WHAT_VEER_DMI
      // VeeR can transition from the native Debug Module halt directly
      // back to Debug mode on the single-step trap without exposing a
      // full sampled cycle with dbg_debug_mode low.
      if (resume_mode == 1 && ((top->dbg_dcsr >> 6) & 7) == 4) return true;
#endif
      tick();
    }
    return !top->dbg_debug_mode;
  }
};

}  // namespace

int main(int argc, char** argv) {
  Verilated::commandArgs(argc, argv);
  Harness h;
  h.ctx = std::make_unique<VerilatedContext>();
  h.top = std::make_unique<WHAT_TOP_CLASS>(h.ctx.get(), WHAT_TOP_NAME);
  auto& top = h.top;
  auto& ctx = h.ctx;

  // Ring metadata slots (xlen/ram/entry) are DM/worker-published;
  // the host also presets BP/WP and halt_req (entry halt) before
  // launch. The harness owns only its counters below and must not
  // clear host presets.
  ring_store(R_SEQ, 0);
  ring_store(R_POKE_COUNT, 0);
  ring_store(R_SNAPSHOT_DONE_SEQ, 0);
  ring_store(R_FLAGS, 0);
  h.reload_bps_if_changed();

  top->rst = 1;
  top->clk = 0;
  top->dbg_debug_req = 0;
#ifdef WHAT_VEER_DMI
  top->dbg_jtag_tck = 0;
  top->dbg_jtag_tms = 1;
  top->dbg_jtag_tdi = 0;
#endif
  top->dbg_mbox_we = 0;
  top->dbg_mbox_wdata = 0;
  top->dbg_reg_addr = 0;
  top->dbg_reg_we = 0;
  top->dbg_reg_wdata = 0;
  top->dbg_ram_addr = 0;
  top->dbg_ram_we = 0;
  top->dbg_ram_wstrb = 0;
  top->dbg_ram_wdata = 0;
  top->eval();

  // Trace always on (snapshot on halt). Segments are closed and
  // reopened at snapshot pauses; see snapshot_fst.
  ctx->traceEverOn(true);
  h.tfp = std::make_unique<VerilatedFstC>();
  top->trace(h.tfp.get(), 99);
  h.tfp->open("wave.fst");
  h.tfp->dump(0);

  // Reset, then entry halt.
  for (uint64_t i = 0; i < (uint64_t)WHAT_RESET_CYCLES; ++i) h.tick();
#ifdef WHAT_VEER_DMI
  // Activate VeeR's DMI and request reset-halt before releasing the core.
  h.dmi_write(0x10, 0x00000001u);
  h.dmi_write(0x10, 0x80000001u);
  top->dbg_debug_req = 0;
#else
  top->rst = 0;
  top->dbg_debug_req = 1;
#endif
  top->rst = 0;
  top->eval();
  while (!top->dbg_debug_mode && !h.timed_out()) h.tick();
  if (!top->dbg_debug_mode) {
    h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
    std::printf("\nWHAT_TIMEOUT cycles=%llu\n",
                (unsigned long long)h.cycles);
    h.tfp->close();
    top->final();
    return 2;
  }
  uint64_t pause_time = ctx->time();
  h.settle_rom();
  // Entry preset / queued halt intent: baselined by pause_wait.
  int action = h.pause_wait(CAUSE_HALT, -1, 0, pause_time);

  int result = 0;
  const char* final_line = "WHAT_DONE";
  while (action >= 0) {
#ifdef WHAT_VEER_DMI
    if (h.veer_bp_hit_idx >= 0) {
      int hit_idx = h.veer_bp_hit_idx;
      h.veer_bp_hit_idx = -1;
      h.veer_trigger_suppressed = true;
      h.dmi_write_csr(0x7a0, (uint32_t)hit_idx);
      h.dmi_write_csr(0x7a1, 0u);
      h.veer_programmed_gen = -1;
      if (action == 0) {
        if (!h.veer_step_once()) {
          h.publish_terminal(CAUSE_TIMEOUT, ctx->time(), true);
          final_line = "WHAT_TIMEOUT";
          result = 2;
          break;
        }
        h.veer_trigger_suppressed = false;
        h.program_veer_triggers();
      }
    }
#endif
    if (!h.exit_debug(action)) {
      // ROM never exited: terminal timeout rather than a hang.
      h.publish_terminal(CAUSE_TIMEOUT, ctx->time(), true);
      final_line = "WHAT_TIMEOUT";
      result = 2;
      break;
    }
    if (action == 1) {
      // Step: wait for debug re-entry (cause 4 in dcsr). Done can
      // assert under the stepped instruction; entry still wins if
      // it comes, else terminal done after a bounded wait.
      int done_wait = 0;
      while (!top->dbg_debug_mode && !h.timed_out()) {
        h.tick();
        if (top->done && ++done_wait > 10000) break;
      }
      if (!top->dbg_debug_mode) {
        bool done = top->done != 0;
        h.publish_terminal(done ? CAUSE_DONE : CAUSE_TIMEOUT,
                           ctx->time());
        final_line = done ? "WHAT_DONE" : "WHAT_TIMEOUT";
        result = done ? 0 : 2;
        break;
      }
      pause_time = ctx->time();
      h.settle_rom();
#ifdef WHAT_VEER_DMI
      if (!h.dmi_set_step(false)) {
        h.publish_terminal(CAUSE_TIMEOUT, ctx->time(), true);
        final_line = "WHAT_TIMEOUT";
        result = 2;
        break;
      }
      if (h.veer_trigger_suppressed) {
        h.veer_trigger_suppressed = false;
        h.veer_programmed_gen = -1;
        h.program_veer_triggers();
      }
#endif
      action = h.pause_wait(CAUSE_STEP, -1, 0, pause_time);
      continue;
    }
    // Resume: run until BP/WP/halt trigger, unexpected debug entry
    // (ebreak), done, or timeout.
    int pending_cause = -1;  // trigger asserted, awaiting entry
    int pending_hit = -1;
    uint64_t pending_addr = 0;
    bool terminal = false;
    while (!terminal) {
      if (top->done) {
        h.publish_terminal(CAUSE_DONE, ctx->time());
        final_line = "WHAT_DONE";
        result = 0;
        terminal = true;
        break;
      }
      if (h.timed_out()) {
        h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
        final_line = "WHAT_TIMEOUT";
        result = 2;
        terminal = true;
        break;
      }
      if (top->dbg_debug_mode) {
        pause_time = ctx->time();
        h.settle_rom();
        if (pending_cause == CAUSE_BP && top->dbg_dpc != pending_addr) {
          // Wrong-path speculative decode: auto-resume and rearm,
          // no pause published.
          if (!h.exit_debug(0)) {
            h.publish_terminal(CAUSE_TIMEOUT, ctx->time(), true);
            final_line = "WHAT_TIMEOUT";
            result = 2;
            terminal = true;
          }
          pending_cause = -1;
          pending_hit = -1;
          continue;
        }
        int cause = pending_cause;
        if (cause < 0) {
          // Entry without our request: ebreak (dcsr.cause 1) maps
          // to breakpoint cause; anything else is a halt.
          unsigned shim = (top->dbg_dcsr >> 6) & 7;
          cause = shim == 1 ? CAUSE_BP : CAUSE_HALT;
        }
#ifdef WHAT_VEER_DMI
        if (((top->dbg_dcsr >> 6) & 7) == 2) {
          uint64_t dpc = top->dbg_dpc;
          for (int i = 0; i < 4; ++i) {
            if (h.bps[i] != 0 && h.bps[i] == dpc) {
              cause = CAUSE_BP;
              pending_hit = i;
              pending_addr = dpc;
              h.veer_bp_hit_idx = i;
              break;
            }
          }
        }
#endif
        if (cause == CAUSE_WP) {
          store64(R_WP_HIT_ADDR_LO, R_WP_HIT_ADDR_HI, pending_addr);
          // Hit data was stored at trigger time (below).
        }
        action = h.pause_wait(cause, pending_hit, pending_addr,
                              pause_time);
        break;  // back to the outer resume/step loop
      }
      h.tick();
      if (top->rst || top->dbg_debug_mode) continue;
      // Trigger checks on the post-edge sample, as prototyped.
      if (h.suppress_pc != 0 && top->dbg_pc_valid &&
          top->dbg_pc != h.suppress_pc)
        h.suppress_pc = 0;
      if (!top->dbg_mem_valid) h.wp_suppress = false;
      if (pending_cause >= 0) continue;
      h.reload_bps_if_changed();
#ifndef WHAT_VEER_DMI
      // Breakpoint: decode-PC match.
      if (top->dbg_pc_valid) {
        for (int i = 0; i < 32; ++i) {
          if (h.bps[i] != 0 && h.bps[i] == top->dbg_pc &&
              h.bps[i] != h.suppress_pc) {
            pending_cause = CAUSE_BP;
            pending_hit = i;
            pending_addr = h.bps[i];
            h.request_halt();
            break;
          }
        }
      }
#endif
      // Watchpoint: exact addr, byte-lane-0 write strobe.
      if (pending_cause < 0 && !h.wp_suppress && top->dbg_mem_valid &&
          (top->dbg_mem_wstrb & 1)) {
        uint64_t arm = load64(R_WP_ARM_LO, R_WP_ARM_HI);
        if (arm != 0 && top->dbg_mem_addr == arm) {
          pending_cause = CAUSE_WP;
          pending_hit = -1;
          pending_addr = arm;
          store64(R_WP_HIT_DATA_LO, R_WP_HIT_DATA_HI,
                  top->dbg_mem_wdata);
          h.request_halt();
        }
      }
      // Halt request from the main thread: any sequence past the
      // pause-publish baseline is outstanding.
      if (pending_cause < 0 &&
          ring_load(R_HALT_REQ) != h.halt_baseline) {
        h.halt_baseline = ring_load(R_HALT_REQ);
        ring_store(R_HALT_CONSUMED, h.halt_baseline);
        pending_cause = CAUSE_HALT;
        pending_hit = -1;
        pending_addr = 0;
        h.request_halt();
      }
    }
    if (terminal) break;
  }
  if (action < 0) {
    h.publish_terminal(CAUSE_ABORTED, ctx->time(), true);
    final_line = "WHAT_ABORTED";
    result = 0;
  }
  h.tfp->close();
  top->final();
  std::printf("\n%s cycles=%llu\n", final_line,
              (unsigned long long)h.cycles);
  return result;
}
