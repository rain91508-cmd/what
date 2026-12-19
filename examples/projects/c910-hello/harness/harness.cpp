// c910-hello simulate harness (C1: simulate + depth-1 waveform).
//
// The top is openC910 itself (single-core patched extract, see
// src/openC910.v), not a Tier A soc wrapper: tracing at
// --trace-depth 1 then records the 556 top-level pad_*/biu_pad_*
// port signals. A wrapper top would reduce depth 1 to its own
// clk/rst/uart/done ports, and depth 2 on C910 is already
// full-depth (260,461 trace decls; the hierarchy is flattened),
// so the top ports are the waveform this project can afford.
//
// Memory map (baked in here, no RTL change): RAM 1 MiB at 0x0,
// pad_core0_rvba = 0. RAM must sit below 16 MiB -- SYSMAP region 0
// (PA < 16 MiB) is cacheable, while 0x80000000 is device-flagged
// and instruction fetch there faults into a trap loop. UART is a
// byte-store MMIO at 0x60000000, done at 0x60000008; both are
// decoded on the AXI write channel below, as in the spike tb.
// Firmware image: firmware.hex in the working directory, 64-bit
// $readmemh lines (elf2hex --base 0 --size 1048576 --64).
// Waveform: wave.fst (both clock half-cycles dumped), moved to
// build/dump.fst by `make sim`.
// Usage: sim [timeout_cycles] [firmware.hex]
#include "VopenC910.h"
#include "verilated.h"
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>
#ifdef VM_TRACE_FST
#include "verilated_fst_c.h"
#endif

// WASI libc++ has no exception runtime; the Verilator runtime
// references this symbol for thread-local statics.
extern "C" int __cxa_thread_atexit(void (*)(void *), void *, void *) {
  return 0;
}

static const uint64_t kRamSize = 1024 * 1024; // 1 MiB at 0x0
static const uint64_t kUartAddr = 0x60000000ull;
static const uint64_t kDoneAddr = 0x60000008ull;
static std::vector<uint8_t> mem;

static uint64_t mem_read128(uint64_t a, int word) { // word 0 = low 64
  uint64_t base = (a & ~15ull) + (uint64_t)word * 8;
  if (base + 8 <= kRamSize) {
    uint64_t v;
    memcpy(&v, &mem[base], 8);
    return v;
  }
  return 0;
}

int main(int argc, char **argv) {
  Verilated::commandArgs(argc, argv);
  setvbuf(stdout, nullptr, _IOLBF, 0);
  long timeout = argc > 1 ? atol(argv[1]) : 200000;
  const char *hexpath = argc > 2 ? argv[2] : "firmware.hex";
  mem.assign(kRamSize, 0);
  FILE *f = fopen(hexpath, "r");
  if (!f) {
    perror(hexpath);
    return 2;
  }
  char line[256];
  size_t idx = 0;
  while (fgets(line, sizeof line, f)) {
    if (line[0] == '/' || line[0] == '\n' || line[0] == '\r') continue;
    unsigned long long v = 0;
    if (sscanf(line, "%llx", &v) != 1) continue;
    if (idx * 8 + 8 <= mem.size()) memcpy(&mem[idx * 8], &v, 8);
    idx++;
  }
  fclose(f);

  auto *dut = new VopenC910;
#ifdef VM_TRACE_FST
  Verilated::traceEverOn(true);
  auto *tfp = new VerilatedFstC;
  dut->trace(tfp, 99); // depth already limited at verilate time
  tfp->open("wave.fst");
  uint64_t sim_time = 0;
#endif
  // Constant pad inputs. Core 1 is stubbed out of the RTL and also
  // held in reset here.
  dut->axim_clk_en = 1;
  dut->pad_biu_csysreq = 1;
  dut->pad_core0_dbg_mask = 0;
  dut->pad_core0_dbgrq_b = 1;
  dut->pad_core0_hartid = 0;
  dut->pad_core0_rvba = 0; // RAM at 0x0, see header comment
  dut->pad_core1_dbg_mask = 0;
  dut->pad_core1_dbgrq_b = 1;
  dut->pad_core1_hartid = 1;
  dut->pad_core1_rst_b = 0;
  dut->pad_core1_rvba = 0;
  dut->pad_cpu_apb_base = 0x40000000ull;
  dut->pad_cpu_l2cache_flush_req = 0;
  dut->pad_had_jtg_tdi = 0;
  dut->pad_had_jtg_tms = 1;
  dut->pad_l2c_data_mbist_clk_ratio = 0;
  dut->pad_l2c_tag_mbist_clk_ratio = 0;
  for (int i = 0; i < 5; i++) {
    dut->pad_plic_int_cfg[i] = 0;
    dut->pad_plic_int_vld[i] = 0;
  }
  dut->pad_yy_dft_clk_rst_b = 1;
  dut->pad_yy_icg_scan_en = 0;
  dut->pad_yy_mbist_mode = 0;
  dut->pad_yy_scan_enable = 0;
  dut->pad_yy_scan_mode = 0;
  dut->pad_yy_scan_rst_b = 1;

  // AXI slave state (replicates the spike testbench slave).
  int arready = 0, awready = 0, bvalid = 0, rvalid = 0, rlast = 0,
      wready = 0;
  int bid = 0, rid = 0, bresp = 0, rresp = 0;
  uint64_t rdata_lo = 0, rdata_hi = 0;
  uint64_t r_addr = 0;
  int r_len = 0, r_id = 0, r_size = 0, r_active = 0, r_beat = 0;
  uint64_t w_addr = 0;
  int w_id = 0, w_size = 0, w_active = 0;

  long cycles = 0, retires = 0;
  int done = 0;
  for (long iter = 0; iter < timeout + 200 && !done; iter++) {
    int rst_b = iter >= 100 ? 1 : 0; // staggered release is a no-op
    dut->pad_core0_rst_b = rst_b;
    dut->pad_cpu_rst_b = rst_b;
    dut->pad_had_jtg_trst_b = rst_b;
    dut->pad_cpu_sys_cnt = cycles;
    dut->pad_biu_arready = arready;
    dut->pad_biu_awready = awready;
    dut->pad_biu_bid = bid;
    dut->pad_biu_bresp = bresp;
    dut->pad_biu_bvalid = bvalid;
    dut->pad_biu_rdata[0] = (uint32_t)rdata_lo;
    dut->pad_biu_rdata[1] = (uint32_t)(rdata_lo >> 32);
    dut->pad_biu_rdata[2] = (uint32_t)rdata_hi;
    dut->pad_biu_rdata[3] = (uint32_t)(rdata_hi >> 32);
    dut->pad_biu_rid = rid;
    dut->pad_biu_rlast = rlast;
    dut->pad_biu_rresp = rresp;
    dut->pad_biu_rvalid = rvalid;
    dut->pad_biu_wready = wready;
    dut->pll_cpu_clk = 0;
    dut->pad_had_jtg_tclk = 0;
    dut->eval();
#ifdef VM_TRACE_FST
    tfp->dump(sim_time++);
#endif
    // Sample DUT outputs pre-edge, compute next slave state.
    int n_arready = arready, n_awready = awready, n_bvalid = bvalid,
        n_rvalid = rvalid, n_rlast = rlast, n_wready = wready,
        n_bid = bid, n_rid = rid;
    uint64_t n_rdata_lo = rdata_lo, n_rdata_hi = rdata_hi;
    if (!rst_b) {
      n_arready = 0; n_rvalid = 0; n_rlast = 0; r_active = 0;
      n_awready = 0; n_wready = 0; n_bvalid = 0; w_active = 0;
    } else {
      // Read channel.
      n_arready = !r_active && !arready;
      if (dut->biu_pad_arvalid && arready) {
        r_addr = dut->biu_pad_araddr;
        r_len = dut->biu_pad_arlen;
        r_id = dut->biu_pad_arid;
        r_size = dut->biu_pad_arsize;
        r_beat = 0;
        r_active = 1;
        n_arready = 0;
        n_rid = r_id;
        n_rdata_lo = mem_read128(r_addr, 0);
        n_rdata_hi = mem_read128(r_addr, 1);
        n_rvalid = 1;
        n_rlast = (r_len == 0);
      } else if (rvalid && dut->biu_pad_rready) {
        if (r_beat == r_len) {
          n_rvalid = 0; n_rlast = 0; r_active = 0;
        } else {
          r_beat++;
          r_addr += (1ull << r_size);
          n_rdata_lo = mem_read128(r_addr, 0);
          n_rdata_hi = mem_read128(r_addr, 1);
          n_rlast = (r_beat == r_len);
        }
      }
      // Write channel.
      n_awready = !w_active && !awready;
      if (dut->biu_pad_awvalid && awready) {
        w_addr = dut->biu_pad_awaddr;
        w_id = dut->biu_pad_awid;
        w_size = dut->biu_pad_awsize;
        w_active = 1;
        n_awready = 0;
        n_wready = 1;
      } else if (dut->biu_pad_wvalid && wready) {
        uint8_t wbytes[16];
        for (int i = 0; i < 4; i++)
          memcpy(wbytes + i * 4, &dut->biu_pad_wdata[i], 4);
        int wstrb = dut->biu_pad_wstrb;
        if (w_addr >= kUartAddr && w_addr < kUartAddr + 8) {
          for (int bi = 0; bi < 16; bi++)
            if (wstrb & (1 << bi)) putchar(wbytes[bi]);
          fflush(stdout);
        } else if (w_addr >= kDoneAddr && w_addr < kDoneAddr + 8) {
          done = 1;
        } else if (w_addr < kRamSize) {
          for (int bi = 0; bi < 16; bi++)
            if (wstrb & (1 << bi) && w_addr + bi < kRamSize)
              mem[w_addr + bi] = wbytes[bi];
        }
        w_addr += (1ull << w_size);
        if (dut->biu_pad_wlast) {
          n_wready = 0; w_active = 0; n_bid = w_id; n_bvalid = 1;
        }
      }
      if (bvalid && dut->biu_pad_bready) n_bvalid = 0;
    }
    // Rising edge with the old slave inputs.
    dut->pll_cpu_clk = 1;
    dut->pad_had_jtg_tclk = 1;
    dut->eval();
#ifdef VM_TRACE_FST
    tfp->dump(sim_time++);
#endif
    arready = n_arready; awready = n_awready; bvalid = n_bvalid;
    rvalid = n_rvalid; rlast = n_rlast; wready = n_wready;
    bid = n_bid; rid = n_rid;
    rdata_lo = n_rdata_lo; rdata_hi = n_rdata_hi;
    if (rst_b) {
      cycles++;
      retires += dut->core0_pad_retire0 + dut->core0_pad_retire1 +
                 dut->core0_pad_retire2;
      if (cycles >= timeout) break;
    }
  }
  printf("\n%s cycles=%ld retires=%ld\n",
         done ? "WHAT_DONE" : "WHAT_TIMEOUT", cycles, retires);
#ifdef VM_TRACE_FST
  tfp->close();
#endif
  dut->final();
  return done ? 0 : 2;
}
