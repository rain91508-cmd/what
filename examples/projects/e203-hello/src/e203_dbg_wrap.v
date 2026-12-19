// e203_dbg_wrap: the WHAT debug-contract wrapper around the Nuclei
// E203 core (upstream e203_hbirdv2, commit 9f3e34f, Apache-2.0).
// soc_tb instantiates this module as `cpu`, which is what makes the
// contract's fixed paths land here:
//
//   soc_tb.cpu.cpuregs[0..31]  -- the architectural register file
//   (this module's array; see the patched e203_exu_regfile.v for
//   how the core reads it and below for how writes land in it)
//
// Everything else the debugger observes is alias-driven from
// soc_tb; the wrapper exposes the source wires for those aliases
// (dbg_mode_i, dcsr_i, dpc_i, dscratch_i, dbg_pc_i,
// dbg_count_instr_i, dbg_mem_instr_i, trap_i).
//
// Debug-mode machinery: E203 does NOT hold dcsr/dpc/dscratch
// inside the core; upstream they live in sirv_debug_csr (part of
// the vendor debug module), which the core drives through its
// cmt_*/wr_* commit interface. This wrapper instantiates
// sirv_debug_csr next to the core and wires that interface up
// exactly as sirv_debug_module does, so the core's native debug
// behaviour (entry at 0x800, dret resume, step, ebreak) is the
// vendor's own. The WHAT debug ROM is served by soc_tb at the
// core's hardwired entry address 0x800 (and at the contract
// address 0x40000000) from the soc_tb.rom array.
//
// Halt mapping (the one place the vendor cause encoding and the
// WHAT contract encoding meet):
//   E203 cause map (e203_exu_excp.v): ebreak=1, trig=2, dbg_irq=3,
//   step=4, dbg_halt_r=5. The WHAT contract wants halt-request=3
//   and reset-halt=5. So:
//   - a halt request while running drives the core's dbg_irq_a
//     (debug interrupt) -> entry with cause 3 (halt request);
//   - a halt level held through reset is sampled into rhalt and
//     drives the core's dbg_halt_r -> entry with cause 5
//     (reset-halt), dpc = pc_rtvec = 0. rhalt clears on the first
//     debug-mode exit, and it gates dbg_irq_a off so the irq path
//     cannot steal the reset entry's cause.
//   sirv_debug_csr's own dbg_halt_r output (the dcsr.halt bit) is
//   left unconnected: the WHAT debug ROM never sets it, and the
//   host's halt requests arrive on dbg_halt_req, not through dcsr.
//
// Boot: pc_rtvec is tied to 0, so the core fetches its first
// instruction from the flat RAM at address 0, where the WHAT
// client places its jal trampoline to the ELF entry -- the same
// boot convention as the picorv32-hello demo. (Upstream E203
// boots into its ITCM at 0x8000_0000; the ITCM/DTCM are present
// but unused by this demo's firmware.)
// [WHAT] `include "e203_defines.v" removed: the defines are hoisted into what_defines.v (first unit).
module e203_dbg_wrap(
  input clk,
  input resetn,
  input dbg_halt_req,

  // System memory ICB (pass-through to soc_tb's server)
  output        mem_icb_cmd_valid,
  input         mem_icb_cmd_ready,
  output [31:0] mem_icb_cmd_addr,
  output        mem_icb_cmd_read,
  output [31:0] mem_icb_cmd_wdata,
  output [3:0]  mem_icb_cmd_wmask,
  input         mem_icb_rsp_valid,
  output        mem_icb_rsp_ready,
  input         mem_icb_rsp_err,
  input  [31:0] mem_icb_rsp_rdata,

  // PPI ICB (UART lives here: 0x1000_0000 is in the PPI region)
  output        ppi_icb_cmd_valid,
  input         ppi_icb_cmd_ready,
  output [31:0] ppi_icb_cmd_addr,
  output        ppi_icb_cmd_read,
  output [31:0] ppi_icb_cmd_wdata,
  output [3:0]  ppi_icb_cmd_wmask,
  input         ppi_icb_rsp_valid,
  output        ppi_icb_rsp_ready,
  input         ppi_icb_rsp_err,
  input  [31:0] ppi_icb_rsp_rdata,

  // CLINT ICB (dummy server in soc_tb)
  output        clint_icb_cmd_valid,
  input         clint_icb_cmd_ready,
  output [31:0] clint_icb_cmd_addr,
  output        clint_icb_cmd_read,
  output [31:0] clint_icb_cmd_wdata,
  output [3:0]  clint_icb_cmd_wmask,
  input         clint_icb_rsp_valid,
  output        clint_icb_rsp_ready,
  input         clint_icb_rsp_err,
  input  [31:0] clint_icb_rsp_rdata,

  // PLIC ICB (dummy server in soc_tb)
  output        plic_icb_cmd_valid,
  input         plic_icb_cmd_ready,
  output [31:0] plic_icb_cmd_addr,
  output        plic_icb_cmd_read,
  output [31:0] plic_icb_cmd_wdata,
  output [3:0]  plic_icb_cmd_wmask,
  input         plic_icb_rsp_valid,
  output        plic_icb_rsp_ready,
  input         plic_icb_rsp_err,
  input  [31:0] plic_icb_rsp_rdata,

  // FIO ICB (dummy server in soc_tb)
  output        fio_icb_cmd_valid,
  input         fio_icb_cmd_ready,
  output [31:0] fio_icb_cmd_addr,
  output        fio_icb_cmd_read,
  output [31:0] fio_icb_cmd_wdata,
  output [3:0]  fio_icb_cmd_wmask,
  input         fio_icb_rsp_valid,
  output        fio_icb_rsp_ready,
  input         fio_icb_rsp_err,
  input  [31:0] fio_icb_rsp_rdata
  );

  // ---------------------------------------------------------------
  // The register file (contract path soc_tb.cpu.cpuregs).
  // The patched e203_exu_regfile reads this array combinationally;
  // the write below mirrors upstream's sirv_gnrl_dffl storage
  // exactly: same write port (tapped at the regfile instance),
  // same posedge, same x0 suppression. Initialised to zero
  // (upstream flops start as X; see the regfile patch banner).
  // ---------------------------------------------------------------
  reg [31:0] cpuregs [0:31];
  integer gi;
  initial begin
    for (gi = 0; gi < 32; gi = gi + 1) cpuregs[gi] = 32'b0;
    // Stack pointer at the top of the 128 KiB RAM: the role
    // PicoRV32's STACKADDR parameter plays in picorv32-hello.
    // E203 has no such parameter, but the wrapper owns this
    // array, so x2 starts at 0x20000 and the C firmware needs
    // no assembly startup to set it.
    cpuregs[2] = 32'h0002_0000;
  end

  wire        rf_wen  = u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_regfile.wbck_dest_wen;
  wire [4:0]  rf_widx = u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_regfile.wbck_dest_idx;
  wire [31:0] rf_wdat = u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_regfile.wbck_dest_dat;

  always @(posedge clk) begin
    if (rf_wen && (rf_widx != 5'd0))
      cpuregs[rf_widx] <= rf_wdat;
  end

  // ---------------------------------------------------------------
  // Debug CSR block (vendor sirv_debug_csr) + halt mapping.
  // ---------------------------------------------------------------
  wire [31:0] cmt_dpc;
  wire        cmt_dpc_ena;
  wire [2:0]  cmt_dcause;
  wire        cmt_dcause_ena;
  wire        wr_dcsr_ena, wr_dpc_ena, wr_dscratch_ena;
  wire [31:0] wr_csr_nxt;
  wire        core_dbg_irq_r;

  wire [31:0] dcsr_i;
  wire [31:0] dpc_i;
  wire [31:0] dscratch_i;
  wire        dbg_mode_i;
  wire        dbg_step_i;
  wire        dbg_ebreakm_i;
  wire        dbg_stopcycle_i;

  sirv_debug_csr #(.PC_SIZE(32)) u_debug_csr (
    .cmt_dpc        (cmt_dpc        ),
    .cmt_dpc_ena    (cmt_dpc_ena    ),
    .cmt_dcause     (cmt_dcause     ),
    .cmt_dcause_ena (cmt_dcause_ena ),
    .dbg_irq_r      (core_dbg_irq_r ),
    .wr_dcsr_ena    (wr_dcsr_ena    ),
    .wr_dpc_ena     (wr_dpc_ena     ),
    .wr_dscratch_ena(wr_dscratch_ena),
    .wr_csr_nxt     (wr_csr_nxt     ),
    .dcsr_r         (dcsr_i         ),
    .dpc_r          (dpc_i          ),
    .dscratch_r     (dscratch_i     ),
    .dbg_mode       (dbg_mode_i     ),
    .dbg_halt_r     (               ),
    .dbg_step_r     (dbg_step_i     ),
    .dbg_ebreakm_r  (dbg_ebreakm_i  ),
    .dbg_stopcycle  (dbg_stopcycle_i),
    .clk            (clk            ),
    .rst_n          (resetn         )
  );

  // Reset-halt latch: sample the halt level while reset is held;
  // clear it on the first debug-mode exit (dret). See the banner.
  reg rhalt;
  reg dbg_mode_d;
  always @(posedge clk or negedge resetn) begin
    if (!resetn) begin
      rhalt      <= dbg_halt_req;
      dbg_mode_d <= 1'b0;
    end else begin
      dbg_mode_d <= dbg_mode_i;
      if (dbg_mode_d && !dbg_mode_i)
        rhalt <= 1'b0;
    end
  end

  wire core_dbg_halt_r = rhalt;
  wire core_dbg_irq_a  = dbg_halt_req & resetn & ~rhalt;

  // ---------------------------------------------------------------
  // Alias sources for soc_tb's dbg_* wires.
  // ---------------------------------------------------------------
  wire [31:0] dbg_pc_i;
  wire [63:0] dbg_count_instr_i =
      {u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_csr.minstreth_r,
       u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_csr.minstret_r};
  // High while the transaction on the system-memory ICB is an
  // instruction fetch accepted by the BIU (IFU side handshaking).
  wire dbg_mem_instr_i =
      u_core.u_e203_cpu.u_e203_core.u_e203_biu.ifu2biu_icb_cmd_valid &
      u_core.u_e203_cpu.u_e203_core.u_e203_biu.ifu2biu_icb_cmd_ready;
  // trap_i must mean "a genuine exception was taken": the
  // core's commit_trap output is its excpirq_taken_ena, which
  // pulses on debug entries and interrupt takes as well, so
  // wiring it verbatim would end the simulation at the first
  // debug entry (observed: a held halt request through reset
  // entered Debug Mode correctly, but the pulse killed the
  // run before the debug ROM executed). Take only the
  // exception leg, and never in Debug Mode -- debug-mode
  // faults vector to 0x808 and are the debug ROM's affair,
  // per the contract. The condition is also registered: the
  // raw enable terms glitch combinationally during ordinary
  // pipeline flow (delta-cycle pulses while the core runs on
  // correctly), and the harness's trap watcher is
  // delta-sensitive, so a combinational trap_i reports a
  // phantom trap mid-program. A flop makes trap_i a clean
  // level, one cycle after the take.
  wire excp_taken =
      u_core.u_e203_cpu.u_e203_core.u_e203_exu.u_e203_exu_commit
        .u_e203_exu_excp.excp_taken_ena & ~dbg_mode_i;
  reg trap_r;
  always @(posedge clk or negedge resetn) begin
    if (!resetn) trap_r <= 1'b0;
    else         trap_r <= excp_taken;
  end
  wire trap_i = trap_r;

  // ---------------------------------------------------------------
  // The core.
  // ---------------------------------------------------------------
  e203_cpu_top u_core (
    .inspect_pc            (dbg_pc_i           ),
    .inspect_dbg_irq       (                   ),
    .inspect_mem_cmd_valid (                   ),
    .inspect_mem_cmd_ready (                   ),
    .inspect_mem_rsp_valid (                   ),
    .inspect_mem_rsp_ready (                   ),
    .inspect_core_clk      (                   ),
    .core_csr_clk          (                   ),
    .core_wfi              (                   ),
    .tm_stop               (                   ),
    .pc_rtvec              (32'h0000_0000      ),
    .dbg_irq_r             (core_dbg_irq_r     ),
    .cmt_dpc               (cmt_dpc            ),
    .cmt_dpc_ena           (cmt_dpc_ena        ),
    .cmt_dcause            (cmt_dcause         ),
    .cmt_dcause_ena        (cmt_dcause_ena     ),
    .wr_dcsr_ena           (wr_dcsr_ena        ),
    .wr_dpc_ena            (wr_dpc_ena         ),
    .wr_dscratch_ena       (wr_dscratch_ena    ),
    .wr_csr_nxt            (wr_csr_nxt         ),
    .dcsr_r                (dcsr_i             ),
    .dpc_r                 (dpc_i              ),
    .dscratch_r            (dscratch_i         ),
    .dbg_mode              (dbg_mode_i         ),
    .dbg_halt_r            (core_dbg_halt_r    ),
    .dbg_step_r            (dbg_step_i         ),
    .dbg_ebreakm_r         (dbg_ebreakm_i      ),
    .dbg_stopcycle         (dbg_stopcycle_i    ),
    .dbg_irq_a             (core_dbg_irq_a     ),
    .core_mhartid          (32'b0              ),
    .ext_irq_a             (1'b0               ),
    .sft_irq_a             (1'b0               ),
    .tmr_irq_a             (1'b0               ),
    .tcm_sd                (1'b0               ),
    .tcm_ds                (1'b0               ),

    .ext2itcm_icb_cmd_valid(1'b0               ),
    .ext2itcm_icb_cmd_ready(                   ),
    .ext2itcm_icb_cmd_addr (16'b0              ),
    .ext2itcm_icb_cmd_read (1'b0               ),
    .ext2itcm_icb_cmd_wdata(32'b0              ),
    .ext2itcm_icb_cmd_wmask(4'b0               ),
    .ext2itcm_icb_rsp_valid(                   ),
    .ext2itcm_icb_rsp_ready(1'b0               ),
    .ext2itcm_icb_rsp_err  (                   ),
    .ext2itcm_icb_rsp_rdata(                   ),

    .ext2dtcm_icb_cmd_valid(1'b0               ),
    .ext2dtcm_icb_cmd_ready(                   ),
    .ext2dtcm_icb_cmd_addr (16'b0              ),
    .ext2dtcm_icb_cmd_read (1'b0               ),
    .ext2dtcm_icb_cmd_wdata(32'b0              ),
    .ext2dtcm_icb_cmd_wmask(4'b0               ),
    .ext2dtcm_icb_rsp_valid(                   ),
    .ext2dtcm_icb_rsp_ready(1'b0               ),
    .ext2dtcm_icb_rsp_err  (                   ),
    .ext2dtcm_icb_rsp_rdata(                   ),

    .ppi_icb_cmd_valid     (ppi_icb_cmd_valid  ),
    .ppi_icb_cmd_ready     (ppi_icb_cmd_ready  ),
    .ppi_icb_cmd_addr      (ppi_icb_cmd_addr   ),
    .ppi_icb_cmd_read      (ppi_icb_cmd_read   ),
    .ppi_icb_cmd_wdata     (ppi_icb_cmd_wdata  ),
    .ppi_icb_cmd_wmask     (ppi_icb_cmd_wmask  ),
    .ppi_icb_rsp_valid     (ppi_icb_rsp_valid  ),
    .ppi_icb_rsp_ready     (ppi_icb_rsp_ready  ),
    .ppi_icb_rsp_err       (ppi_icb_rsp_err    ),
    .ppi_icb_rsp_rdata     (ppi_icb_rsp_rdata  ),

    .clint_icb_cmd_valid   (clint_icb_cmd_valid),
    .clint_icb_cmd_ready   (clint_icb_cmd_ready),
    .clint_icb_cmd_addr    (clint_icb_cmd_addr ),
    .clint_icb_cmd_read    (clint_icb_cmd_read ),
    .clint_icb_cmd_wdata   (clint_icb_cmd_wdata),
    .clint_icb_cmd_wmask   (clint_icb_cmd_wmask),
    .clint_icb_rsp_valid   (clint_icb_rsp_valid),
    .clint_icb_rsp_ready   (clint_icb_rsp_ready),
    .clint_icb_rsp_err     (clint_icb_rsp_err  ),
    .clint_icb_rsp_rdata   (clint_icb_rsp_rdata),

    .plic_icb_cmd_valid    (plic_icb_cmd_valid ),
    .plic_icb_cmd_ready    (plic_icb_cmd_ready ),
    .plic_icb_cmd_addr     (plic_icb_cmd_addr  ),
    .plic_icb_cmd_read     (plic_icb_cmd_read  ),
    .plic_icb_cmd_wdata    (plic_icb_cmd_wdata ),
    .plic_icb_cmd_wmask    (plic_icb_cmd_wmask ),
    .plic_icb_rsp_valid    (plic_icb_rsp_valid ),
    .plic_icb_rsp_ready    (plic_icb_rsp_ready ),
    .plic_icb_rsp_err      (plic_icb_rsp_err   ),
    .plic_icb_rsp_rdata    (plic_icb_rsp_rdata ),

    .fio_icb_cmd_valid     (fio_icb_cmd_valid  ),
    .fio_icb_cmd_ready     (fio_icb_cmd_ready  ),
    .fio_icb_cmd_addr      (fio_icb_cmd_addr   ),
    .fio_icb_cmd_read      (fio_icb_cmd_read   ),
    .fio_icb_cmd_wdata     (fio_icb_cmd_wdata  ),
    .fio_icb_cmd_wmask     (fio_icb_cmd_wmask  ),
    .fio_icb_rsp_valid     (fio_icb_rsp_valid  ),
    .fio_icb_rsp_ready     (fio_icb_rsp_ready  ),
    .fio_icb_rsp_err       (fio_icb_rsp_err    ),
    .fio_icb_rsp_rdata     (fio_icb_rsp_rdata  ),

    .mem_icb_cmd_valid     (mem_icb_cmd_valid  ),
    .mem_icb_cmd_ready     (mem_icb_cmd_ready  ),
    .mem_icb_cmd_addr      (mem_icb_cmd_addr   ),
    .mem_icb_cmd_read      (mem_icb_cmd_read   ),
    .mem_icb_cmd_wdata     (mem_icb_cmd_wdata  ),
    .mem_icb_cmd_wmask     (mem_icb_cmd_wmask  ),
    .mem_icb_rsp_valid     (mem_icb_rsp_valid  ),
    .mem_icb_rsp_ready     (mem_icb_rsp_ready  ),
    .mem_icb_rsp_err       (mem_icb_rsp_err    ),
    .mem_icb_rsp_rdata     (mem_icb_rsp_rdata  ),

    .test_mode             (1'b0               ),
    .clk                   (clk                ),
    .rst_n                 (resetn             )
  );

endmodule
