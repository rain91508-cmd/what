// WHAT Verilator debug harness for the ditdah-a1-hello project:
// the design-side half of docs/debug-contract.md "Verilator
// backend (phase 4)", implemented against the core's real RISC-V
// Debug 1.0 module instead of the contract's mailbox debug ROM.
//
// Why a project harness: the seeded harness_debug.cpp drives the
// CVA6 wrapper's dbg_* shim ports — debug-mode is a fake ROM in
// the template, registers are read combinationally off a regfile
// array, and step/resume are single-tick mailbox writes. None of
// that exists here: ditdah-a1 carries a real DM behind a DMI port
// (Decoupled req/resp, core clock domain), and every debug
// operation is a DM transaction sequence that needs model cycles
// to complete (~1,350 cycles for one abstract command — the hart
// makes ~40 debug-window round trips through the CHI fabric).
// This harness owns the eval loop, so it can tick the model while
// the hart is DM-halted; it implements the identical ring v2
// protocol toward the debug sim worker / host DM (slots, causes,
// poke handshake, FST snapshot on halt) and translates each ring
// operation into DMI transactions against the design:
//
//   entry halt   dmactive, haltreq both harts, ndmreset pulse:
//                both harts halt at the reset vector (0x80000000)
//   snapshot     abstract Access Register reads (GPRs, dpc,
//                dcsr, dscratch0, minstret) on the presented hart
//   reg poke     abstract Access Register write + readback
//   csr poke     answered from the pause snapshot (dcsr/dpc/
//                dscratch0 only; anything else is not-supported)
//   mem poke     the template's dbg_ram_* host port into the SoC
//                wrapper's RAM array (RAM-array truth, exactly
//                the contract's stated poke semantics)
//   resume       dcsr.step cleared (abstract write), resumereq
//                per the native smoke sequence, BOTH harts
//   step         dcsr.step set (abstract write), resumereq for
//                the presented hart only; the other hart stays
//                halted, so a step advances one hart
//   halt         haltreq on both harts (dmstatus poll)
//
// Hart model: the ring v2 protocol and the host DM are strictly
// single-hart (debug-host/dm: "HARTSELLEN=0 (only hart 0)"), so
// the tab presents ONE hart — WHAT_PRESENT_HART, 0 in the shipped
// build. Both harts are halted at every pause and resumed
// together on Resume, so the machine the user inspects is always
// coherent; only Step is per-hart. Hart 1 is reachable through
// the identical DMI code path (the native test builds this file
// with WHAT_PRESENT_HART=1 and runs the same script); the tab
// itself has no hart selector, and this harness does not fake
// one.
//
// Two DM timing rules from the design's native verification are
// honored throughout: (1) abstract commands are polled on
// abstractcs.busy with a multi-million-cycle budget — a short
// poll reads busy mid-execution and looks like a wedge; (2) this
// DM DROPS dmcontrol writes issued while abstractcs.busy is set,
// so every halt/resume sequence first polls abstractcs idle.
//
// Breakpoints are SOFTWARE breakpoints: the design implements
// no Sdtrig triggers (triggerCount=0 in its configuration) and
// exposes no decode-PC stream, so the harness patches EBREAK
// over the breakpoint address in RAM and sets dcsr.ebreakm so
// the instruction enters debug mode with cause=breakpoint. The
// patch must go through the hart's own store path (see
// bp_store_word): the template's dbg_ram_* port writes the RAM
// array behind a write-back cache hierarchy, so a port write to
// an already-fetched line is invisible to the hart's fetch —
// measured natively on the real design, as were port-written
// fence.i / satp / pmpcfg invalidation attempts (all stale).
// A hart-executed store is coherent, and the fence.i in the
// same gadget clears the hart's I-cache, so the patched (or
// restored) word is what the hart fetches next. Hits are
// detected by polling dmstatus in the run loop; the hit is
// published through the normal ring v2 pause with CAUSE_BP and
// the breakpoint's address. Step-over on continue is the
// standard sequence (restore, single-step the harts that hit,
// re-patch), with every word transfer done by the store
// gadget. Still not supported (stated in the project README):
// the write watchpoint — the wrapper exposes no LSU-issue
// stream, so it has no source signal.
//
// FST snapshot on halt uses the same close/merge/reopen segment
// scheme as harness_debug.cpp (a flushed-but-open FST is not
// readable); trace depth is the build's --trace-depth (1 in this
// project's Makefile, so snapshots carry top-level signals).
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>
#include <vector>
#include "verilated.h"
#ifndef WHAT_TRACE_FST
#error "harness_debug_dmi.cpp requires WHAT_TRACE_FST (verilate --trace-fst, link verilated_fst_c.cpp + deps/compress_shim.cpp); waveform snapshot on halt is part of the debug contract"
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
#ifndef WHAT_RAM_BASE
#define WHAT_RAM_BASE 0x80000000ull
#endif
#ifndef WHAT_RAM_SIZE
#define WHAT_RAM_SIZE 0x100000ull
#endif
#ifndef WHAT_PRESENT_HART
#define WHAT_PRESENT_HART 0
#endif
#define WHAT_NHARTS 2
#define WHAT_FST_SNAPSHOT_CAP (32u * 1024u * 1024u)

// Cycle budgets (model cycles). Abstract commands take ~1,350
// cycles on this design; every budget is orders of magnitude
// past that so a slow command never reads as a wedge.
#define DMI_GUARD_CYCLES   100000ull
#define ABSTRACT_BUDGET    4000000ull
#define HALT_BUDGET        4000000ull
#define RESUME_BUDGET      4000000ull
#define HALT_SETTLE_CYCLES 600

// Software-breakpoint constants: EBREAK (the patch word and
// the gadget's return), fence.i, sw a5, 0(a4) (the gadget's
// store), and the gadget's home — the top page of RAM, far
// above the firmware image and its stacks.
#define BP_EBREAK_WORD  0x00100073u
#define BP_FENCE_I_WORD 0x0000100fu
#define BP_SW_WORD      0x00f72023u
#define BP_GADGET_ADDR  (WHAT_RAM_BASE + WHAT_RAM_SIZE - 0x1000ull)

// WASI libc++ has no exception runtime; Verilator runtime
// references this symbol for thread-local statics (same as
// harness.cpp).
extern "C" int __cxa_thread_atexit(void (*)(void*), void*, void*) { return 0; }

// Host imports (see harness_debug.cpp header). Declared plain so
// a native test build can substitute a stub TU; in wasm these
// are env.* imports and their presence marks the artifact
// debug-capable.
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

// Ring slot indices (v2 layout; identical to harness_debug.cpp).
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

// DMI / DM map (RISC-V Debug 1.0; sequences mirror the design's
// native DMI smoke test, dmi_smoke_tb3 in the ditdah-a1 work).
enum {
  DM_DATA0 = 0x04, DM_DATA1 = 0x05, DM_DMCONTROL = 0x10,
  DM_DMSTATUS = 0x11, DM_ABSTRACTCS = 0x16, DM_COMMAND = 0x17,
};
const uint32_t DMCONTROL_DMACTIVE  = 1u;
const uint32_t DMCONTROL_NDMRESET  = 1u << 1;
const uint32_t DMCONTROL_RESUMEREQ = 1u << 30;
const uint32_t DMCONTROL_HALTREQ   = 1u << 31;
const uint32_t DMSTATUS_ALLHALTED  = 1u << 9;
const uint32_t ABSTRACTCS_BUSY     = 1u << 12;
// CSR numbers reachable through abstract Access Register.
const uint32_t CSR_DSCRATCH0 = 0x7b2, CSR_DPC = 0x7b1,
               CSR_DCSR = 0x7b0, CSR_MINSTRET = 0xb02;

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
  uint64_t cycles = 0;       // all model cycles (trace time /2)
  uint64_t run_cycles = 0;   // cycles in the run loop (budget)
  uint64_t cycle_budget = (uint64_t)WHAT_TIMEOUT_CYCLES;
  int seq = 0;
  int poke_count = 0;
  int last_snapshot_req = 0;
  int last_options_req = 0;
  bool snapshot_req_baselined = false;
  int halt_baseline = 0;
  // FST snapshot segment-merge state (see snapshot_fst).
  std::vector<uint8_t> fst_merged_vc;
  uint64_t fst_merged_blocks = 0;
  bool fst_merged_overflow = false;
  uint64_t last_snapshot_cycle = ~0ull;
  int last_snapshot_seq = -1;
  // DM state.
  int cur_hartsel = -1;             // selection as last written
  bool haltreq_desired[WHAT_NHARTS] = {false, false};
  bool step_maybe_set = false;      // presented hart's dcsr.step
  // Pause snapshot of the presented hart (latched by
  // read_snapshot before pause_wait publishes it).
  uint64_t snap_regs[32] = {};
  uint64_t snap_dpc = 0;
  uint32_t snap_dcsr = 0;
  uint64_t snap_dscratch0 = 0;
  uint64_t snap_count = 0;          // minstret of presented hart
  bool minstret_ok = false;
  bool snap_valid = false;          // snap_* holds a real pause
  // Software-breakpoint state (see the header comment).
  struct BpPatch { uint64_t addr = 0; uint32_t orig = 0;
                   bool active = false; };
  BpPatch bp_patches[32];
  int bp_gen_seen = -1;             // BP SAB generation consumed
  bool bp_stepover_pending[WHAT_NHARTS] = {false, false};
  uint64_t bp_stepover_addr[WHAT_NHARTS] = {0, 0};
  bool bp_stepover_open = false;    // presented hart stepped out
  uint64_t bp_stepover_open_addr = 0;  // of a patch (bp_before_step)
  uint64_t bp_last_resume_cycle = 0;  // run_cycles at last resume

  // One clock cycle: rising edge (UART sampled), then falling
  // edge. Trace dumps both half-cycles, 1 time unit each,
  // matching harness.cpp.
  void tick() {
    top->clk = 1;
    top->eval();
    ctx->timeInc(1);
    tfp->dump(ctx->time());
    if (!top->rst && top->uart_valid) {
      std::fputc((int)(top->uart_data & 0xff), stdout);
      std::fflush(stdout);
    }
    top->clk = 0;
    top->eval();
    ctx->timeInc(1);
    tfp->dump(ctx->time());
    ++cycles;
  }
  void tick_n(uint64_t n) { for (uint64_t i = 0; i < n; ++i) tick(); }

  // ---- DMI transport (Decoupled req/resp, core clock domain) --
  // Drive valid with the payload; the transfer completes on the
  // clock edge where valid && ready are both seen in the settled
  // pre-edge state. Same for the response with roles swapped.
  bool dmi_transact(bool write, uint32_t addr, uint32_t data,
                    uint32_t* resp_data) {
    const bool trace = std::getenv("DMI_TRACE") != nullptr;
    auto fail = [&](const char* phase) {
      if (trace)
        std::fprintf(stderr, "[dmi] %s addr=%02x data=%08x FAIL %s "
                             "at cycle %llu\n",
                     write ? "wr" : "rd", addr, data, phase,
                     (unsigned long long)cycles);
      return false;
    };
    top->dmi_request_bits_address = (uint8_t)addr;
    top->dmi_request_bits_data = data;
    top->dmi_request_bits_op = write ? 2 : 1;
    top->dmi_request_valid = 1;
    top->eval();
    uint64_t guard = 0;
    for (;;) {
      if (top->dmi_request_ready) { tick(); break; }
      tick();
      if (++guard > DMI_GUARD_CYCLES) {
        top->dmi_request_valid = 0;
        top->eval();
        return fail("req-guard");
      }
    }
    top->dmi_request_valid = 0;
    top->eval();
    top->dmi_response_ready = 1;
    top->eval();
    guard = 0;
    uint32_t value = 0, status = 0;
    for (;;) {
      if (top->dmi_response_valid) {
        value = top->dmi_response_bits_data;
        status = top->dmi_response_bits_status;
        tick();
        break;
      }
      tick();
      if (++guard > DMI_GUARD_CYCLES) {
        top->dmi_response_ready = 0;
        top->eval();
        return fail("resp-guard");
      }
    }
    top->dmi_response_ready = 0;
    top->eval();
    if (status != 0) return fail("status");
    if (trace)
      std::fprintf(stderr, "[dmi] %s addr=%02x data=%08x ok "
                           "resp=%08x at cycle %llu\n",
                   write ? "wr" : "rd", addr, data, value,
                   (unsigned long long)cycles);
    if (resp_data) *resp_data = value;
    return true;
  }
  bool dmi_write(uint32_t addr, uint32_t data) {
    return dmi_transact(true, addr, data, nullptr);
  }
  bool dmi_read(uint32_t addr, uint32_t* out) {
    return dmi_transact(false, addr, 0, out);
  }

  // ---- DM register helpers -------------------------------------
  // Full dmcontrol write for hart h (dmactive always set). The
  // request bits are per-hart state in the DM; a write naming
  // hart h touches only hart h's bits.
  bool dmcontrol_write(int h, uint32_t bits) {
    uint32_t v = DMCONTROL_DMACTIVE | ((uint32_t)h << 16) | bits;
    if (!dmi_write(DM_DMCONTROL, v)) return false;
    cur_hartsel = h;
    return true;
  }
  bool dmstatus_read(uint32_t* out) {
    return dmi_read(DM_DMSTATUS, out);
  }
  // Poll dmstatus (selection must already be hart h) until
  // allhalted == want, within a cycle budget.
  bool poll_halted(int h, bool want, uint64_t budget) {
    if (cur_hartsel != h) {
      if (!dmcontrol_write(h, haltreq_desired[h]
                                  ? DMCONTROL_HALTREQ : 0))
        return false;
    }
    uint64_t start = cycles;
    while (cycles - start < budget) {
      uint32_t s = 0;
      // A failed transact (e.g. a request dropped while the DM
      // was still in reset) is retried, not fatal: the poll's
      // cycle budget is the only deadline.
      if (!dmstatus_read(&s)) continue;
      if (((s & DMSTATUS_ALLHALTED) != 0) == want) return true;
    }
    return false;
  }
  bool abstractcs_read(uint32_t* out) {
    return dmi_read(DM_ABSTRACTCS, out);
  }
  // Wait until abstractcs.busy clears. Mandatory before any
  // dmcontrol write: this DM drops dmcontrol updates issued
  // while an abstract command is busy.
  bool abstract_idle(uint64_t budget) {
    uint64_t start = cycles;
    while (cycles - start < budget) {
      uint32_t a = 0;
      if (!abstractcs_read(&a)) continue;  // dropped transact: retry
      if (!(a & ABSTRACTCS_BUSY)) return true;
    }
    return false;
  }
  bool abstract_clear_cmderr() {
    uint32_t a = 0;
    if (!abstractcs_read(&a)) return false;
    uint32_t cmderr = (a >> 8) & 7;
    if (cmderr == 0) return true;
    // cmderr is W1C in abstractcs.
    return dmi_write(DM_ABSTRACTCS, cmderr << 8);
  }
  // Issue one abstract command; on completion check cmderr.
  bool abstract_cmd(uint32_t command) {
    if (!abstract_clear_cmderr()) return false;
    if (!dmi_write(DM_COMMAND, command)) return false;
    // busy asserts a few cycles after the command lands; wait
    // for the assertion first, so the idle poll below cannot
    // mistake the not-yet-started window for completion (with
    // fast DMI reads the next write would otherwise land on top
    // of a command that has not started yet).
    {
      uint64_t start = cycles;
      while (cycles - start < ABSTRACT_BUDGET) {
        uint32_t a = 0;
        if (!abstractcs_read(&a)) continue;
        if (a & ABSTRACTCS_BUSY) break;
        if (((a >> 8) & 7) != 0) break;
      }
    }
    if (!abstract_idle(ABSTRACT_BUDGET)) return false;
    uint32_t a = 0;
    if (!abstractcs_read(&a)) return false;
    if (((a >> 8) & 7) != 0) {
      abstract_clear_cmderr();
      return false;
    }
    return true;
  }
  // Access Register read: regno < 0x1000 is a CSR, 0x1000+n a
  // GPR. aarsize 3 = 64-bit (data1:data0), 2 = 32-bit (data0).
  bool abstract_read(uint32_t regno, int aarsize, uint64_t* out) {
    uint32_t cmd = ((uint32_t)aarsize << 20) | (1u << 17) | regno;
    if (!abstract_cmd(cmd)) return false;
    uint32_t lo = 0, hi = 0;
    if (!dmi_read(DM_DATA0, &lo)) return false;
    if (aarsize == 3 && !dmi_read(DM_DATA1, &hi)) return false;
    *out = (uint64_t)lo | ((uint64_t)hi << 32);
    return true;
  }
  bool abstract_write(uint32_t regno, int aarsize, uint64_t v) {
    if (aarsize == 3 && !dmi_write(DM_DATA1, (uint32_t)(v >> 32)))
      return false;
    if (!dmi_write(DM_DATA0, (uint32_t)v)) return false;
    uint32_t cmd = ((uint32_t)aarsize << 20) | (1u << 17) |
                   (1u << 16) | regno;
    return abstract_cmd(cmd);
  }
  // ---- Hart control (sequences mirror the native smoke) -------
  // Precondition for both: hart h is the abstract selection
  // target — abstract ops below run with cur_hartsel == h.
  bool select_hart(int h) {
    if (cur_hartsel == h) return true;
    return dmcontrol_write(h, haltreq_desired[h]
                                  ? DMCONTROL_HALTREQ : 0);
  }
  bool halt_hart(int h) {
    if (!abstract_idle(ABSTRACT_BUDGET)) return false;
    haltreq_desired[h] = true;
    if (!dmcontrol_write(h, DMCONTROL_HALTREQ)) return false;
    if (!poll_halted(h, true, HALT_BUDGET)) return false;
    // allhalted is the mode bit; the hart still has to reach its
    // debug park before abstract commands are safe (the native
    // smoke waits 400 cycles; 600 here), then confirm idle.
    tick_n(HALT_SETTLE_CYCLES);
    return abstract_idle(ABSTRACT_BUDGET);
  }
  bool resume_hart(int h) {
    // Never write dmcontrol while an abstract command is busy:
    // the write would be silently dropped by this DM.
    if (!abstract_idle(ABSTRACT_BUDGET)) return false;
    haltreq_desired[h] = false;
    if (!dmcontrol_write(h, 0)) return false;
    tick_n(100);
    if (!dmcontrol_write(h, DMCONTROL_RESUMEREQ)) return false;
    tick_n(100);
    if (!poll_halted(h, false, RESUME_BUDGET)) return false;
    // Drop resumereq again (spec: clear after the resume ack).
    return dmcontrol_write(h, 0);
  }
  // dcsr.step read-modify-write via abstract CSR access
  // (aarsize 2: dcsr is a 32-bit CSR).
  bool set_step(int h, bool on) {
    if (!select_hart(h)) return false;
    uint64_t dcsr = 0;
    if (!abstract_read(CSR_DCSR, 2, &dcsr)) return false;
    uint32_t v = (uint32_t)dcsr;
    v = on ? (v | 4u) : (v & ~4u);
    if ((uint32_t)dcsr == v) { step_maybe_set = on; return true; }
    if (!abstract_write(CSR_DCSR, 2, v)) return false;
    step_maybe_set = on;
    return true;
  }

  // ---- Pause snapshot -------------------------------------------
  // Read the presented hart's architectural state into snap_*.
  // Both harts are halted whenever this runs (harness invariant),
  // so the other hart's state cannot move under the reads either.
  bool read_snapshot(int h) {
    if (!select_hart(h)) return false;
    uint64_t v = 0;
    if (abstract_read(CSR_DPC, 3, &v)) snap_dpc = v;
    if (abstract_read(CSR_DCSR, 2, &v)) snap_dcsr = (uint32_t)v;
    if (abstract_read(CSR_DSCRATCH0, 2, &v)) snap_dscratch0 = v;
    if (abstract_read(CSR_MINSTRET, 3, &v)) {
      snap_count = v;
      minstret_ok = true;
    } else if (!minstret_ok) {
      // minstret unreachable through this DM: fall back to the
      // run-cycle count rather than publishing a fabricated
      // instruction count (stated in the project README).
      snap_count = run_cycles;
    }
    snap_regs[0] = 0;
    for (int r = 1; r < 32; ++r)
      if (abstract_read(0x1000 + (uint32_t)r, 3, &v))
        snap_regs[r] = v;
    snap_valid = true;
    return true;
  }
  // Destination GPR of a 32-bit instruction: the register
  // index, -1 for "writes no GPR", -2 for "cannot decide here
  // — take the full snapshot". RV64IMAFD + Zicsr; compressed
  // instructions are disabled in this design's configuration.
  static int decode_step_rd(uint32_t insn) {
    if ((insn & 3) != 3) return -2;
    uint32_t op = insn & 0x7f;
    uint32_t rd = (insn >> 7) & 31;
    switch (op) {
      case 0x37: case 0x17:  // lui, auipc
      case 0x6f: case 0x67:  // jal, jalr
      case 0x03:             // loads
      case 0x13: case 0x1b:  // op-imm, op-imm-32
      case 0x33: case 0x3b:  // op, op-32
      case 0x2f:             // atomics (lr/sc/amo write rd)
        return (int)rd;
      case 0x73: {           // system: CSR ops write rd; ecall/
        uint32_t f3 = (insn >> 12) & 7;  // ebreak/mret/… are
        return f3 != 0 ? (int)rd : -2;   // not plain steps
      }
      case 0x63:             // branches
      case 0x23:             // stores
      case 0x0f:             // fence
      case 0x07: case 0x27:  // fp load/store (fpr, not gpr)
      case 0x43: case 0x47: case 0x4b: case 0x4f:  // fp ops
        return -1;
      default:
        return -2;
    }
  }
  // Fast snapshot for a step pause. A single stepped
  // instruction can change only pc, minstret, dcsr and at most
  // one GPR (its rd); re-read exactly those from the DM and
  // carry everything else from the previous pause's snapshot
  // (the other hart is halted and cannot move). The full
  // snapshot costs ~37 abstract commands ≈ 50k cycles, which
  // overruns the debug worker's 3 s step watchdog at this
  // model's in-browser speed; the fast path is ~6 commands.
  // Any doubt — no prior snapshot, undecodable instruction
  // (read from the RAM array; this firmware is not
  // self-modifying), a failed read — falls back to the full
  // snapshot. (Progbuf batching was evaluated and rejected for
  // this design: stores issued in debug mode never leave the
  // debug aperture — they reach neither RAM nor the console —
  // and csrr of dpc/dcsr inside progbuf raises cmderr=3.)
  bool read_snapshot_step(int h) {
    if (!snap_valid || !addr_in_range(snap_dpc, 4))
      return read_snapshot(h);
    uint32_t insn = (uint32_t)mem_read(snap_dpc, 4);
    int rd = decode_step_rd(insn);
    if (rd < -1) return read_snapshot(h);
    if (!select_hart(h)) return read_snapshot(h);
    uint64_t v = 0, new_dpc = 0, new_count = 0, new_rd = 0;
    if (!abstract_read(CSR_DPC, 3, &new_dpc))
      return read_snapshot(h);
    if (!abstract_read(CSR_DCSR, 2, &v)) return read_snapshot(h);
    uint32_t new_dcsr = (uint32_t)v;
    if (minstret_ok && !abstract_read(CSR_MINSTRET, 3, &new_count))
      return read_snapshot(h);
    if (rd > 0 && !abstract_read(0x1000 + (uint32_t)rd, 3, &new_rd))
      return read_snapshot(h);
    snap_dpc = new_dpc;
    snap_dcsr = new_dcsr;
    if (minstret_ok) snap_count = new_count;
    if (rd > 0) snap_regs[rd] = new_rd;
    return true;
  }
  void write_snapshot(int cause, int hit_id, uint64_t hit_addr,
                      uint64_t pause_time) {
    store64(R_TIME_LO, R_TIME_HI, pause_time);
    store64(R_PC_LO, R_PC_HI, snap_dpc);
    for (int r = 0; r < 32; ++r)
      store64(R_REGS_LO + r, R_REGS_HI + r, snap_regs[r]);
    ring_store(R_CAUSE, cause);
    ring_store(R_HIT_ID, hit_id);
    store64(R_HIT_ADDR_LO, R_HIT_ADDR_HI, hit_addr);
    ring_store(R_DCSR, (int32_t)snap_dcsr);
    store64(R_COUNT_LO, R_COUNT_HI, snap_count);
    ring_store(R_FLAGS, top->done ? 1 : 0);
    ring_store(R_SEQ, seq);
  }

  // ---- RAM host port (template dbg_ram_*) -----------------------
  uint64_t read_word(uint64_t addr) {  // aligned word, RAM only
    top->dbg_ram_addr = addr & ~7ull;
    top->eval();
    return top->dbg_ram_rdata;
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
  bool addr_in_range(uint64_t addr, uint64_t size) const {
    return addr >= WHAT_RAM_BASE &&
           addr + size <= WHAT_RAM_BASE + WHAT_RAM_SIZE &&
           addr + size >= addr;
  }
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

  // ---- FST snapshot (segment merge) -----------------------------
  // Identical scheme to harness_debug.cpp: close the trace (the
  // only point where fstcpp writes a complete, readable FST),
  // merge this segment's value-change blocks onto earlier
  // segments', hand the assembled whole-run FST to the host,
  // then continue with a fresh trace object on a new wave.fst.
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
    std::vector<uint8_t> buf(65536);
    size_t n;
    out->clear();
    while ((n = std::fread(buf.data(), 1, buf.size(), f)) > 0)
      out->insert(out->end(), buf.begin(), buf.begin() + n);
    std::fclose(f);
    return true;
  }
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
    // Fresh VerilatedFstC for the next segment (reopening the
    // closed object asserts in the vendored runtime).
    tfp = std::make_unique<VerilatedFstC>();
    top->trace(tfp.get(), 99);
    tfp->open("wave.fst");
    return sent;
  }


  // ---- Software breakpoints ------------------------------------
  // The patch transport is a fixed gadget planted in RAM at
  // session start (bp_setup), far above the firmware image:
  //   sw a5, 0(a4) ; fence.i ; ebreak
  // A gadget run sets a4=addr / a5=word by abstract GPR writes,
  // points dpc at the gadget and resumes the hart freely; the
  // hart stores the word through its own coherent store path,
  // invalidates its I-cache, and ebreaks back into debug mode
  // (dcsr.ebreakm is set, so the landing is gadget+8 with
  // dcsr.cause=breakpoint). dpc and a4/a5 are then restored.
  // The word's bytes never change, so a cached copy of the
  // gadget line is always correct.
  bool dcsr_mod(int h, uint32_t set, uint32_t clear) {
    if (!select_hart(h)) return false;
    uint64_t dcsr = 0;
    if (!abstract_read(CSR_DCSR, 2, &dcsr)) return false;
    uint32_t v = ((uint32_t)dcsr | set) & ~clear;
    if (v == (uint32_t)dcsr) return true;
    return abstract_write(CSR_DCSR, 2, v);
  }
  bool bp_gadget_store(int h, uint64_t addr, uint32_t val) {
    if (!select_hart(h)) return false;
    uint64_t sdpc = 0, sa4 = 0, sa5 = 0;
    if (!abstract_read(CSR_DPC, 3, &sdpc)) return false;
    if (!abstract_read(0x1000 + 14, 3, &sa4)) return false;
    if (!abstract_read(0x1000 + 15, 3, &sa5)) return false;
    // A stale dcsr.step (the presented hart keeps it set after
    // a step pause until the next resume clears it) would make
    // the free-running gadget halt after its first instruction
    // — the store lands but the fence.i never executes, so the
    // patch never becomes fetch-visible. Neutralize the bit
    // for the gadget run and restore it afterwards.
    bool step_was_set = false;
    {
      uint64_t dc = 0;
      if (!abstract_read(CSR_DCSR, 2, &dc)) return false;
      if ((dc & 4u) != 0) {
        step_was_set = true;
        if (!abstract_write(CSR_DCSR, 2, dc & ~(uint64_t)4u))
          return false;
      }
    }
    bool ok = abstract_write(0x1000 + 14, 3, addr) &&
              abstract_write(0x1000 + 15, 3, (uint64_t)val) &&
              abstract_write(CSR_DPC, 3, BP_GADGET_ADDR);
    if (ok) ok = resume_hart(h);
    if (ok) ok = poll_halted(h, true, HALT_BUDGET);
    if (ok) {
      tick_n(HALT_SETTLE_CYCLES);
      ok = abstract_idle(ABSTRACT_BUDGET);
    }
    if (ok) {
      uint64_t nd = 0, nc = 0;
      ok = select_hart(h) && abstract_read(CSR_DPC, 3, &nd) &&
           abstract_read(CSR_DCSR, 2, &nc) &&
           nd == BP_GADGET_ADDR + 8 && (((nc >> 6) & 7) == 1);
    }
    // Restore the hart's context (it is halted at the gadget's
    // ebreak whenever ok got past the resume), then re-latch
    // haltreq so the desired-state bookkeeping matches a normal
    // pause.
    bool rest = select_hart(h) &&
                abstract_write(0x1000 + 14, 3, sa4) &&
                abstract_write(0x1000 + 15, 3, sa5) &&
                abstract_write(CSR_DPC, 3, sdpc);
    if (rest && step_was_set) {
      uint64_t dc = 0;
      rest = abstract_read(CSR_DCSR, 2, &dc) &&
             abstract_write(CSR_DCSR, 2, dc | 4u);
    }
    if (rest) halt_hart(h);
    return ok && rest;
  }
  // Write one instruction word at addr into the hart-visible
  // memory image: the store gadget on BOTH harts (the store is
  // coherent, so either hart's copy reaches every fetch; the
  // fence.i each hart executes clears its own I-cache). The
  // dbg_ram_* port is the fallback if a gadget run fails — it
  // is exact for lines the hierarchy has never cached.
  bool bp_store_word(uint64_t addr, uint32_t val) {
    bool ok0 = bp_gadget_store(0, addr, val);
    bool ok1 = bp_gadget_store(1, addr, val);
    if (!ok0 || !ok1) mem_write(addr, val, 4);
    return ok0 && ok1;
  }
  int bp_patch_find(uint64_t addr) const {
    for (int i = 0; i < 32; ++i)
      if (bp_patches[i].active && bp_patches[i].addr == addr)
        return i;
    return -1;
  }
  int bp_slot_for_addr(uint64_t addr) {
    for (int i = 0; i < 32; ++i) {
      uint64_t a = (uint64_t)(uint32_t)bp_load(i) |
                   ((uint64_t)(uint32_t)bp_load(33 + i) << 32);
      if (a == addr) return i;
    }
    return -1;
  }
  // Reconcile the patch table with the client's BP SAB: patch
  // newly added addresses, restore removed ones. Runs only
  // with both harts halted (entry halt, a pause, or the run
  // loop's mid-run halt). Addresses outside RAM, unaligned
  // addresses and the gadget line itself cannot be patched
  // and are skipped.
  void bp_sync_from_sab() {
    int gen = bp_load(32);
    uint64_t want[32];
    int nw = 0;
    for (int i = 0; i < 32; ++i) {
      uint64_t a = (uint64_t)(uint32_t)bp_load(i) |
                   ((uint64_t)(uint32_t)bp_load(33 + i) << 32);
      if (a == 0 || (a & 3) != 0 || !addr_in_range(a, 4)) continue;
      if (a >= BP_GADGET_ADDR && a < BP_GADGET_ADDR + 12) continue;
      bool dup = false;
      for (int j = 0; j < nw; ++j) dup = dup || want[j] == a;
      if (!dup) want[nw++] = a;
    }
    for (int i = 0; i < 32; ++i) {
      if (!bp_patches[i].active) continue;
      bool keep = false;
      for (int j = 0; j < nw; ++j)
        keep = keep || want[j] == bp_patches[i].addr;
      if (keep) continue;
      bp_store_word(bp_patches[i].addr, bp_patches[i].orig);
      bp_patches[i].active = false;
      for (int h = 0; h < WHAT_NHARTS; ++h)
        if (bp_stepover_pending[h] &&
            bp_stepover_addr[h] == bp_patches[i].addr)
          bp_stepover_pending[h] = false;
    }
    for (int j = 0; j < nw; ++j) {
      if (bp_patch_find(want[j]) >= 0) continue;
      int slot = -1;
      for (int i = 0; i < 32; ++i)
        if (!bp_patches[i].active) { slot = i; break; }
      if (slot < 0) break;  // table full (client caps at 32)
      bp_patches[slot].addr = want[j];
      bp_patches[slot].orig = (uint32_t)mem_read(want[j], 4);
      bp_patches[slot].active = true;
      bp_store_word(want[j], BP_EBREAK_WORD);
    }
    bp_gen_seen = gen;
  }
  bool bp_gen_changed() { return bp_load(32) != bp_gen_seen; }
  // Entry setup, both harts halted at the reset vector: plant
  // the gadget (port writes are exact — no hart has fetched
  // that line), set dcsr.ebreakm on both harts (later dcsr
  // read-modify-writes preserve it), and arm the breakpoints
  // the client set before the session started.
  bool bp_setup() {
    mem_write(BP_GADGET_ADDR, BP_SW_WORD, 4);
    mem_write(BP_GADGET_ADDR + 4, BP_FENCE_I_WORD, 4);
    mem_write(BP_GADGET_ADDR + 8, BP_EBREAK_WORD, 4);
    bool ok = dcsr_mod(0, 1u << 15, 0);
    ok = dcsr_mod(1, 1u << 15, 0) && ok;
    bp_sync_from_sab();
    return ok;
  }
  // Run-loop event scan. Read-only unless a hart has halted on
  // its own: then both harts are halted and the halts are
  // classified. Returns 0 = no self-halt, 1 = breakpoint hit
  // (*hit_id / *hit_addr set, step-over pendings latched),
  // 2 = other self-halt (e.g. an EBREAK in the program at an
  // unpatched address; *hit_addr is that hart's dpc).
  int bp_scan_and_halt(int* hit_id, uint64_t* hit_addr) {
    *hit_id = -1;
    *hit_addr = 0;
    bool any = false;
    for (int h = 0; h < WHAT_NHARTS; ++h) {
      uint32_t st = 0;
      if (select_hart(h) && dmstatus_read(&st) &&
          (st & DMSTATUS_ALLHALTED))
        any = true;
    }
    if (!any) return 0;
    bool ok = halt_hart(0);
    ok = halt_hart(1) && ok;
    if (!ok) return 2;
    bool hit = false;
    uint64_t trap_addr = 0;
    for (int h = 0; h < WHAT_NHARTS; ++h) {
      uint64_t dpc = 0, dcsr = 0;
      if (!select_hart(h)) continue;
      if (!abstract_read(CSR_DPC, 3, &dpc)) continue;
      if (!abstract_read(CSR_DCSR, 2, &dcsr)) continue;
      uint32_t cause = (uint32_t)((dcsr >> 6) & 7);
      if (cause != 1) continue;
      if (bp_patch_find(dpc) >= 0) {
        bp_stepover_pending[h] = true;
        bp_stepover_addr[h] = dpc;
        if (!hit) {
          hit = true;
          *hit_addr = dpc;
          *hit_id = bp_slot_for_addr(dpc);
        }
      } else if (trap_addr == 0) {
        trap_addr = dpc;
      }
    }
    if (hit) return 1;
    *hit_addr = trap_addr;
    return 2;
  }
  // One hitter's step-over: restore the original word, single-
  // step hart h over it, re-patch. dcsr.step is driven through
  // dcsr_mod so the presented hart's step bookkeeping in
  // set_step is not disturbed for the other hart.
  void bp_stepover_hart(int h, uint64_t addr) {
    int idx = bp_patch_find(addr);
    if (idx < 0) return;
    bp_store_word(addr, bp_patches[idx].orig);
    bool ok = dcsr_mod(h, 4u, 0) && resume_hart(h) &&
              poll_halted(h, true, HALT_BUDGET);
    if (ok) {
      tick_n(HALT_SETTLE_CYCLES);
      abstract_idle(ABSTRACT_BUDGET);
    }
    dcsr_mod(h, 0, 4u);
    bp_store_word(addr, BP_EBREAK_WORD);
  }
  // Pre-resume hook (main, after pause_wait returns Resume):
  // consume any breakpoint-table change posted while paused,
  // then step every hart that hit a breakpoint over its
  // patched instruction before the general resume.
  void bp_before_resume() {
    bp_sync_from_sab();
    for (int h = 0; h < WHAT_NHARTS; ++h) {
      if (!bp_stepover_pending[h]) continue;
      uint64_t a = bp_stepover_addr[h];
      bp_stepover_pending[h] = false;
      if (bp_patch_find(a) >= 0) bp_stepover_hart(h, a);
    }
  }
  // Pre-step hook (main, after pause_wait returns Step): if
  // the presented hart is parked on a breakpoint it hit,
  // restore the original word so main's single step executes
  // the real instruction; bp_after_step re-patches.
  void bp_before_step() {
    bp_sync_from_sab();
    bp_stepover_open = false;
    const int h = WHAT_PRESENT_HART;
    if (!bp_stepover_pending[h]) return;
    uint64_t a = bp_stepover_addr[h];
    int idx = bp_patch_find(a);
    if (idx < 0) {  // removed while paused; word already back
      bp_stepover_pending[h] = false;
      return;
    }
    bp_store_word(a, bp_patches[idx].orig);
    bp_stepover_open = true;
    bp_stepover_open_addr = a;
  }
  void bp_after_step() {
    if (!bp_stepover_open) return;
    bp_stepover_open = false;
    if (bp_patch_find(bp_stepover_open_addr) >= 0)
      bp_store_word(bp_stepover_open_addr, BP_EBREAK_WORD);
    bp_stepover_pending[WHAT_PRESENT_HART] = false;
  }
  // Restore every patched word (session abort paths; both
  // harts halted). Terminal done/timeout paths end the
  // instance instead — the patches live in the model's cache
  // hierarchy and die with it.
  void bp_unpatch_all() {
    for (int i = 0; i < 32; ++i) {
      if (!bp_patches[i].active) continue;
      bp_store_word(bp_patches[i].addr, bp_patches[i].orig);
      bp_patches[i].active = false;
    }
    bp_stepover_pending[0] = bp_stepover_pending[1] = false;
    bp_stepover_open = false;
  }

  // ---- Pokes ------------------------------------------------------
  // Mirror of harness_debug.cpp's handshake: status/readback,
  // clear req, bump count, control=2, notify.
  void apply_poke() {
    int req = ring_load(R_POKE_REQ);
    uint64_t arg1 = load64(R_POKE_ARG1_LO, R_POKE_ARG1_HI);
    uint64_t arg2 = load64(R_POKE_ARG2_LO, R_POKE_ARG2_HI);
    int size = ring_load(R_POKE_SIZE);
    int status = POKE_ERROR;
    uint64_t readback = 0;
    const int h = WHAT_PRESENT_HART;
    switch (req) {
      case 1: {  // reg write (host DM keeps the read cache; the
                 // readback here is its write verification)
        if (arg1 > 31) break;
        if (size != 1 && size != 2 && size != 4 && size != 8) break;
        int r = (int)arg1;
        if (r == 0) {
          status = POKE_OK; readback = 0;
        } else if (select_hart(h) &&
                   abstract_write(0x1000 + (uint32_t)r, 3, arg2) &&
                   abstract_read(0x1000 + (uint32_t)r, 3, &readback)) {
          snap_regs[r] = readback;
          status = POKE_OK;
        }
        if (status == POKE_OK)
          store64(R_REGS_LO + r, R_REGS_HI + r, readback);
        break;
      }
      case 2: {  // mem write (template RAM array)
        if (size != 1 && size != 2 && size != 4 && size != 8) break;
        if (!addr_in_range(arg1, (uint64_t)size)) {
          status = POKE_UNSUPPORTED; break;
        }
        mem_write(arg1, arg2, size);
        readback = mem_read(arg1, size);
        status = POKE_OK;
        if (size >= 4) {
          int pi = bp_patch_find(arg1);
          if (pi >= 0) bp_patches[pi].orig = (uint32_t)arg2;
        }
        break;
      }
      case 4: {  // csr read: dcsr / dpc / dscratch0 only, served
                 // from the pause snapshot (exact while halted)
        if (arg1 == CSR_DCSR) { readback = snap_dcsr; status = POKE_OK; }
        else if (arg1 == CSR_DPC) { readback = snap_dpc; status = POKE_OK; }
        else if (arg1 == CSR_DSCRATCH0) {
          readback = snap_dscratch0; status = POKE_OK;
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

  // ---- Pause publish / wait ---------------------------------------
  // The caller has already latched snap_* (read_snapshot) — DM
  // reads need model cycles and must finish before the pause is
  // published, exactly like the stock harness's settle phase.
  // Returns resume_mode (0 resume, 1 step) or -1 on abort.
  int pause_wait(int cause, int hit_id, uint64_t hit_addr,
                 uint64_t pause_time) {
    if (ring_load(R_POKE_REQ) != 0) {
      // A poke pending at pause entry was issued while running:
      // refuse it, never apply (v1 rule).
      ring_store(R_POKE_STATUS, POKE_REFUSED);
      ring_store(R_POKE_REQ, 0);
    }
    ++seq;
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
      last_options_req = options_load(1);
      last_snapshot_req = ring_load(R_SNAPSHOT_REQ);
      forced = true;
    }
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
        int oreq = options_load(1);
        int sreq = ring_load(R_SNAPSHOT_REQ);
        if (oreq != last_options_req || sreq != last_snapshot_req) {
          last_options_req = oreq;
          last_snapshot_req = sreq;
          snapshot_fst(cause, seq, pause_time);
        }
        continue;
      }
      return 0;  // control 0/4 or anything else: resume (v1 did)
    }
  }

  void publish_terminal(int cause, uint64_t pause_time) {
    ++seq;
    write_snapshot(cause, -1, 0, pause_time);
    if (options_load(0) != 0) snapshot_fst(cause, seq, pause_time);
    ring_store(R_CONTROL, 4);
    ring_notify(R_CONTROL);
  }

  // Best-effort truthful terminal state: halt the presented hart
  // and re-read its snapshot; on any DM failure keep the last
  // pause's values rather than fabricating new ones.
  void refresh_terminal_snapshot() {
    if (halt_hart(WHAT_PRESENT_HART)) read_snapshot(WHAT_PRESENT_HART);
  }
};

}  // namespace

int main(int argc, char** argv) {
  Verilated::commandArgs(argc, argv);
  Harness h;
  auto& top = h.top;
  auto& ctx = h.ctx;
  // The debug sim worker passes timeout_cycles=<n> as argv[1]
  // (the session's cycle budget); the compile-time define is the
  // fallback for native runs.
  for (int i = 1; i < argc; ++i) {
    if (std::strncmp(argv[i], "timeout_cycles=", 15) == 0)
      h.cycle_budget = std::strtoull(argv[i] + 15, nullptr, 10);
  }
  h.ctx = std::make_unique<VerilatedContext>();
  h.top = std::make_unique<WHAT_TOP_CLASS>(h.ctx.get(), WHAT_TOP_NAME);

  // Ring metadata slots (xlen/ram/entry) are DM/worker-published;
  // the harness owns only its counters and must not clear host
  // presets. The BP table may already be committed before the
  // session starts; bp_setup consumes it at the entry halt.
  ring_store(R_SEQ, 0);
  ring_store(R_POKE_COUNT, 0);
  ring_store(R_SNAPSHOT_DONE_SEQ, 0);
  ring_store(R_FLAGS, 0);

  top->rst = 1;
  top->clk = 0;
  top->dmi_request_valid = 0;
  top->dmi_request_bits_address = 0;
  top->dmi_request_bits_data = 0;
  top->dmi_request_bits_op = 0;
  top->dmi_response_ready = 0;
  top->dbg_ram_addr = 0;
  top->dbg_ram_we = 0;
  top->dbg_ram_wstrb = 0;
  top->dbg_ram_wdata = 0;
  top->eval();

  ctx->traceEverOn(true);
  h.tfp = std::make_unique<VerilatedFstC>();
  top->trace(h.tfp.get(), 99);
  h.tfp->open("wave.fst");
  h.tfp->dump(0);

  for (uint64_t i = 0; i < (uint64_t)WHAT_RESET_CYCLES; ++i) h.tick();
  top->rst = 0;
  top->eval();
  // Let the reset fully settle through the DM before the first
  // DMI transaction: a request presented while the DM is still
  // coming out of reset is accepted by the queue but its
  // response is never produced (measured natively; the design's
  // own DMI smoke also idles 500 cycles after reset release).
  h.tick_n(500);

  // ---- Entry: reset-halt through the real DM -------------------
  // dmactive first (the harts run a handful of instructions
  // meanwhile; the ndmreset below wipes that), haltreq latched
  // for BOTH harts, then an ndmreset pulse: both harts come out
  // of reset with haltreq already set and halt at the reset
  // vector before executing — the spec reset-halt, with dpc =
  // ELF entry read back in the snapshot.
  bool entry_ok = h.dmi_write(DM_DMCONTROL, DMCONTROL_DMACTIVE);
  if (entry_ok) {
    h.cur_hartsel = 0;
    entry_ok = h.dmcontrol_write(1, DMCONTROL_HALTREQ);
    h.haltreq_desired[1] = true;
  }
  if (entry_ok) {
    entry_ok = h.dmcontrol_write(0, DMCONTROL_HALTREQ);
    h.haltreq_desired[0] = true;
  }
  if (entry_ok)
    entry_ok = h.dmcontrol_write(0, DMCONTROL_HALTREQ |
                                    DMCONTROL_NDMRESET);
  if (entry_ok) {
    h.tick_n(50);
    entry_ok = h.dmcontrol_write(0, DMCONTROL_HALTREQ);
    if (entry_ok) h.tick_n(100);  // DM settle after ndmreset release
  }
  if (entry_ok) entry_ok = h.poll_halted(0, true, HALT_BUDGET);
  if (entry_ok) entry_ok = h.poll_halted(1, true, HALT_BUDGET);
  if (entry_ok) {
    h.tick_n(HALT_SETTLE_CYCLES);
    entry_ok = h.abstract_idle(ABSTRACT_BUDGET);
  }
  if (!entry_ok) {
    h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
    std::printf("\nWHAT_TIMEOUT cycles=%llu\n",
                (unsigned long long)h.cycles);
    h.tfp->close();
    top->final();
    return 2;
  }
  // Arm software breakpoints before the entry pause: gadget
  // planted, dcsr.ebreakm set on both harts, pre-session
  // breakpoints patched (caches are cold at the entry halt).
  if (!h.bp_setup())
    std::fprintf(stderr, "WHAT: dcsr.ebreakm setup failed; "
                         "breakpoints degraded\n");
  h.read_snapshot(WHAT_PRESENT_HART);
  int action = h.pause_wait(CAUSE_HALT, -1, 0, ctx->time());

  int result = 0;
  const char* final_line = "WHAT_DONE";
  bool terminal = false;
  while (action >= 0 && !terminal) {
    // Breakpoint bookkeeping between a pause and the action it
    // returned: consume SAB changes posted while paused and
    // step harts that hit a breakpoint over the restored
    // instruction (Resume), or restore the word under the
    // presented hart's pending hit (Step; bp_after_step
    // re-patches once the step lands).
    if (action == 0) h.bp_before_resume();
    else if (action == 1) h.bp_before_step();
    if (action == 1) {
      // ---- Step: presented hart only; the other stays halted. --
      if (!h.set_step(WHAT_PRESENT_HART, true) ||
          !h.resume_hart(WHAT_PRESENT_HART)) {
        h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
        final_line = "WHAT_TIMEOUT";
        result = 2;
        break;
      }
      // Wait for the step to land (re-halt with dcsr.cause=step).
      // Done can assert under the stepped instruction; it wins
      // only if no re-halt arrives within a bounded extra wait.
      bool rehalted = false;
      int done_wait = 0;
      uint64_t start = h.cycles;
      while (h.cycles - start < HALT_BUDGET) {
        uint32_t s = 0;
        if (h.dmstatus_read(&s) && (s & DMSTATUS_ALLHALTED)) {
          rehalted = true;
          break;
        }
        if (top->done && ++done_wait > 10000) break;
      }
      if (!rehalted) {
        bool done = top->done != 0;
        h.bp_after_step();
        if (done) h.refresh_terminal_snapshot();
        h.publish_terminal(done ? CAUSE_DONE : CAUSE_TIMEOUT,
                           ctx->time());
        final_line = done ? "WHAT_DONE" : "WHAT_TIMEOUT";
        result = done ? 0 : 2;
        break;
      }
      h.tick_n(HALT_SETTLE_CYCLES);
      h.abstract_idle(ABSTRACT_BUDGET);
      h.bp_after_step();
      h.read_snapshot_step(WHAT_PRESENT_HART);
      action = h.pause_wait(CAUSE_STEP, -1, 0, ctx->time());
      continue;
    }
    // ---- Resume: clear a possibly-armed step, run both harts. --
    if (h.step_maybe_set) h.set_step(WHAT_PRESENT_HART, false);
    bool resumed = h.resume_hart(1 - WHAT_PRESENT_HART) &&
                   h.resume_hart(WHAT_PRESENT_HART);
    if (resumed) h.bp_last_resume_cycle = h.run_cycles;
    if (!resumed) {
      h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
      final_line = "WHAT_TIMEOUT";
      result = 2;
      break;
    }
    for (;;) {
      if (top->done) {
        // A breakpoint hit in the final cycles wins over done:
        // the hitting hart is parked in debug mode and the
        // program completes after the user continues.
        int hid = -1; uint64_t haddr = 0;
        int ev = h.bp_scan_and_halt(&hid, &haddr);
        if (ev != 0) {
          h.read_snapshot(WHAT_PRESENT_HART);
          action = h.pause_wait(ev == 1 ? CAUSE_BP : CAUSE_TRAP,
                                hid, haddr, ctx->time());
          break;  // back to the outer pause-action loop
        }
        h.refresh_terminal_snapshot();
        h.publish_terminal(CAUSE_DONE, ctx->time());
        final_line = "WHAT_DONE";
        result = 0;
        terminal = true;
        break;
      }
      if (h.run_cycles >= h.cycle_budget) {
        h.refresh_terminal_snapshot();
        h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
        final_line = "WHAT_TIMEOUT";
        result = 2;
        terminal = true;
        break;
      }
      if (ring_load(R_CONTROL) == 3) {
        // Abort while running (the session normally halts
        // first; honor it directly rather than dropping it).
        h.halt_hart(WHAT_PRESENT_HART);
        h.halt_hart(1 - WHAT_PRESENT_HART);
        h.read_snapshot(WHAT_PRESENT_HART);
        h.bp_unpatch_all();
        h.publish_terminal(CAUSE_ABORTED, ctx->time());
        final_line = "WHAT_ABORTED";
        result = 0;
        terminal = true;
        break;
      }
      if (ring_load(R_HALT_REQ) != h.halt_baseline) {
        h.halt_baseline = ring_load(R_HALT_REQ);
        ring_store(R_HALT_CONSUMED, h.halt_baseline);
        // Halt the whole machine, present the selected hart.
        bool ok = h.halt_hart(WHAT_PRESENT_HART);
        ok = h.halt_hart(1 - WHAT_PRESENT_HART) && ok;
        if (!ok) {
          h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
          final_line = "WHAT_TIMEOUT";
          result = 2;
          terminal = true;
          break;
        }
        h.read_snapshot(WHAT_PRESENT_HART);
        action = h.pause_wait(CAUSE_HALT, -1, 0, ctx->time());
        break;  // back to the outer pause-action loop
      }
      if (h.run_cycles - h.bp_last_resume_cycle >= 1024 &&
          ((h.run_cycles - h.bp_last_resume_cycle) & 0x3FF) == 0) {
        // Breakpoint polling: a mid-run table change (halt,
        // apply, resume) and spontaneous halts (a patched
        // EBREAK entering debug mode). Polling dmstatus costs
        // DMI traffic, so it runs on a coarse cadence; a hit
        // hart simply waits in debug mode meanwhile. The
        // cadence is anchored at the last resume, not at the
        // absolute cycle count: anchored absolutely, the
        // first poll after a breakpoint pause would fire on
        // the very first run-loop iteration (the pause was
        // entered from a poll boundary), find the hart that
        // resumed first already re-halted on the breakpoint,
        // and halt the other hart before it executes a single
        // instruction — with a breakpoint on a spin-lock
        // acquire the lock holder then starves forever and
        // the program never finishes (measured natively).
        int hid = -1; uint64_t haddr = 0;
        int ev = h.bp_scan_and_halt(&hid, &haddr);
        if (ev != 0) {
          h.read_snapshot(WHAT_PRESENT_HART);
          action = h.pause_wait(ev == 1 ? CAUSE_BP : CAUSE_TRAP,
                                hid, haddr, ctx->time());
          break;  // back to the outer pause-action loop
        }
        if (h.bp_gen_changed()) {
          bool ok = h.halt_hart(WHAT_PRESENT_HART);
          ok = h.halt_hart(1 - WHAT_PRESENT_HART) && ok;
          if (ok) {
            h.bp_sync_from_sab();
            ok = h.resume_hart(1 - WHAT_PRESENT_HART) &&
                 h.resume_hart(WHAT_PRESENT_HART);
          }
          if (!ok) {
            h.publish_terminal(CAUSE_TIMEOUT, ctx->time());
            final_line = "WHAT_TIMEOUT";
            result = 2;
            terminal = true;
            break;
          }
          h.bp_last_resume_cycle = h.run_cycles;
          continue;
        }
      }
      h.tick();
      ++h.run_cycles;
    }
  }
  if (action < 0) {
    h.bp_unpatch_all();
    h.publish_terminal(CAUSE_ABORTED, ctx->time());
    final_line = "WHAT_ABORTED";
    result = 0;
  }
  h.tfp->close();
  top->final();
  std::printf("\n%s cycles=%llu\n", final_line,
              (unsigned long long)h.cycles);
  return result;
}
