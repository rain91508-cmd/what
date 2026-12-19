// e203_gate_top: synthesis wrapper for the E203 core, this
// demo's counterpart of picorv32-hello's picorv32_gate_top. It
// instantiates e203_cpu_top (plus the vendor sirv_debug_csr
// block the core's commit/CSR interface expects) and exposes
// the five ICB buses to the gate-level testbench, which serves
// them with the same RAM/UART/done protocol as soc_tb.
//
// Why not synthesize e203_dbg_wrap (the wrapper soc_tb uses)?
// That module is a debug-contract artifact, not synthesizable
// RTL: the register file lives in it as an array that the
// patched e203_exu_regfile reads through the absolute
// hierarchical path soc_tb.cpu.cpuregs, and its alias/trap
// sources are downward hierarchical taps into the core. Neither
// construct crosses a synthesis front end. So, exactly as
// picorv32_gate_top wraps the bare picorv32 core rather than
// the soc_tb wrapper logic, this module wraps the bare
// e203_cpu_top:
//
//   - the register file comes from the synthesis variant of
//     the regfile (include/gates/e203_exu_regfile_gates.v),
//     whose storage is local to the module;
//   - the debug halt inputs are tied off (dbg_halt_r and
//     dbg_irq_a at 0): the gate-level testbench is a batch
//     smoke test like tb_picorv32_gates, with no debug
//     session, so the core never enters Debug Mode. The
//     sirv_debug_csr block is still instantiated and wired
//     exactly as e203_dbg_wrap wires it, because the core's
//     dcsr/dpc/dscratch read path runs through it;
//   - trap is tied to 0. PicoRV32 exports trap as a real core
//     port; E203 does not (the functional wrapper's trap_i is
//     one of the hierarchical taps described above), so the
//     gate testbench's failure signal is the watchdog plus
//     the missing DONE, not a trap indication.
module e203_gate_top(
  input clk,
  input resetn,
  output trap,

  // System memory ICB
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

  // PPI ICB (UART)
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

  // CLINT ICB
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

  // PLIC ICB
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

  // FIO ICB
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

  assign trap = 1'b0;

  // ---------------------------------------------------------------
  // Debug CSR block (vendor sirv_debug_csr), wired exactly as
  // in e203_dbg_wrap; its halt outputs are inert here because
  // the core's halt inputs below are tied off.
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

  // ---------------------------------------------------------------
  // The core. Port connections mirror e203_dbg_wrap's, with
  // the halt sources tied off (see the header).
  // ---------------------------------------------------------------
  e203_cpu_top u_core (
    .inspect_pc            (                   ),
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
    .dbg_halt_r            (1'b0               ),
    .dbg_step_r            (dbg_step_i         ),
    .dbg_ebreakm_r         (dbg_ebreakm_i      ),
    .dbg_stopcycle         (dbg_stopcycle_i    ),
    .dbg_irq_a             (1'b0               ),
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
    .clint_icb_cmd_ready   (clint_icb_cmd_ready ),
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
