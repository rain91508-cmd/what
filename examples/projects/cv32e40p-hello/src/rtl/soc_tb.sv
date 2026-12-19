// SPDX-License-Identifier: MIT
// WHAT CV32E40P demo glue. The upstream core files under src/core retain
// their original Solderpad license and copyright notices.
`timescale 1ns/1ps
module soc_tb;
  logic clk = 1'b0;
  logic resetn = 1'b0;
  wire trap = 1'b0;
  always #5 clk = ~clk;
  initial begin repeat (10) @(posedge clk); resetn <= 1'b1; end

  // Driven only by the WHAT VPI module (force). The core sees this request.
  reg dbg_vpi_halt_r = 1'b0;
  wire dbg_halt_req = dbg_vpi_halt_r;
  // Driven only by WHAT VPI; firmware/debug ROM reads it at 0x2000000c.
  reg resume_flag = 1'b0;
  // Separate debug ROM storage, deliberately not part of program RAM.
  reg [31:0] rom [0:63];
  // Program RAM: 128 KiB at address 0.
  reg [31:0] memory [0:32767];

  wire instr_req, instr_gnt, instr_rvalid;
  wire [31:0] instr_addr, instr_rdata;
  wire data_req, data_gnt, data_rvalid, data_we;
  wire [3:0] data_be;
  wire [31:0] data_addr, data_wdata, data_rdata;
  reg [31:0] instr_rdata_r = 32'b0;
  reg [31:0] data_rdata_r = 32'b0;
  reg instr_rvalid_r = 1'b0;
  reg data_rvalid_r = 1'b0;
  assign instr_gnt = instr_req;
  assign data_gnt = data_req;
  assign instr_rvalid = instr_rvalid_r;
  assign data_rvalid = data_rvalid_r;
  assign instr_rdata = instr_rdata_r;
  assign data_rdata = data_rdata_r;

  cv32e40p_top #(.COREV_PULP(0), .COREV_CLUSTER(0), .FPU(0), .NUM_MHPMCOUNTERS(1)) cpu (
    .clk_i(clk), .rst_ni(resetn), .pulp_clock_en_i(1'b1), .scan_cg_en_i(1'b0),
    .boot_addr_i(32'h00000000), .mtvec_addr_i(32'h00000000),
    .dm_halt_addr_i(32'h40000000), .hart_id_i(32'h0),
    .dm_exception_addr_i(32'h40000000),
    .instr_req_o(instr_req), .instr_gnt_i(instr_gnt), .instr_rvalid_i(instr_rvalid),
    .instr_addr_o(instr_addr), .instr_rdata_i(instr_rdata),
    .data_req_o(data_req), .data_gnt_i(data_gnt), .data_rvalid_i(data_rvalid),
    .data_we_o(data_we), .data_be_o(data_be), .data_addr_o(data_addr),
    .data_wdata_o(data_wdata), .data_rdata_i(data_rdata),
    .irq_i(32'b0), .irq_ack_o(), .irq_id_o(), .debug_req_i(dbg_halt_req),
    .debug_havereset_o(dbg_havereset), .debug_running_o(dbg_running),
    .debug_halted_o(dbg_halted),
    .fetch_enable_i(1'b1), .core_sleep_o()
  );

  // Exact WHAT alias surface. CV32E40P's native Sdext state is used; no shim
  // or mirrored register array is inserted.
  wire dbg_debug_mode = cpu.core_i.debug_mode;
  wire dbg_havereset;
  wire dbg_running;
  wire dbg_halted;
  wire [2:0] dbg_dcsr_cause = cpu.core_i.debug_cause;
  wire [31:0] dbg_dpc = cpu.core_i.depc;
  wire [31:0] dbg_dcsr = cpu.core_i.cs_registers_i.dcsr_q;
  wire [31:0] dbg_dscratch0 = cpu.core_i.cs_registers_i.dscratch0_q;
  // Native Sdext controls used by the CV32E40P debug ROM.  Resume is the
  // native DRET path (armed through resume_flag/MMIO), while step and EBREAK
  // behavior are controlled by these live DCSR-derived core signals.
  wire dbg_dcsr_step = cpu.core_i.debug_single_step;
  wire dbg_dcsr_ebreakm = cpu.core_i.debug_ebreakm;
  wire dbg_dcsr_ebreaku = cpu.core_i.debug_ebreaku;
  wire [31:0] dbg_pc = cpu.core_i.pc_if;
  wire [63:0] dbg_count_instr = retired_count;
  wire [31:0] dbg_mem_addr = data_addr;
  wire dbg_mem_valid = data_req;
  wire [3:0] dbg_mem_wstrb = data_we ? data_be : 4'b0;
  wire [31:0] dbg_mem_wdata = data_wdata;
  wire dbg_mem_instr = instr_req;

  // Shared-VPI support consumes this packed string and deposits into the
  // actual storage array (not an assign-driven alias):
  // soc_tb.cpu.core_i.id_stage_i.register_file_i.cpuregs[0..31]
  reg [8*96-1:0] dbg_gpr_path = "soc_tb.cpu.core_i.id_stage_i.register_file_i.cpuregs";

  reg [63:0] retired_count = 64'b0;
  integer timeout_cycles = 200000;
  integer wd_cnt = 0;
  reg [8*256-1:0] firmware_file;
  integer fw_handle;
  integer i;
  initial begin
    if (!$value$plusargs("timeout_cycles=%d", timeout_cycles)) timeout_cycles = 200000;
    if (!$value$plusargs("firmware=%s", firmware_file)) firmware_file = "build/firmware.hex";
    for (i = 0; i < 64; i = i + 1) rom[i] = 32'b0;
    fw_handle = $fopen(firmware_file, "r");
    if (!fw_handle) begin $display("ERROR: cannot open firmware %0s", firmware_file); $finish; end
    $fclose(fw_handle);
    $readmemh(firmware_file, memory);
    memory[32'h3008 >> 2] = 32'b0;
    memory[32'h3010 >> 2] = 32'b0;
    memory[32'h3014 >> 2] = 32'b0;
  end

  always @(posedge clk) begin
    instr_rvalid_r <= instr_req;
    data_rvalid_r <= data_req;
    instr_rdata_r <= 32'b0;
    data_rdata_r <= 32'b0;
    if (instr_req) begin
      if ((instr_addr < 32'h00020000)) instr_rdata_r <= memory[instr_addr[17:2]];
      else if ((instr_addr >= 32'h40000000) && (instr_addr < 32'h40000100)) instr_rdata_r <= rom[(instr_addr - 32'h40000000) >> 2];
    end
    if (data_req) begin
      if (data_addr < 32'h00020000) begin
        data_rdata_r <= memory[data_addr[17:2]];
        if (data_we) begin
          if (data_be[0]) memory[data_addr[17:2]][7:0] <= data_wdata[7:0];
          if (data_be[1]) memory[data_addr[17:2]][15:8] <= data_wdata[15:8];
          if (data_be[2]) memory[data_addr[17:2]][23:16] <= data_wdata[23:16];
          if (data_be[3]) memory[data_addr[17:2]][31:24] <= data_wdata[31:24];
        end
      end else if ((data_addr >= 32'h40000000) && (data_addr < 32'h40000100)) begin
        data_rdata_r <= rom[(data_addr - 32'h40000000) >> 2];
      end else if (data_addr == 32'h2000000c) begin
        data_rdata_r <= {31'b0, resume_flag};
      end else if (data_addr == 32'h10000000) begin
        if (data_we && data_be[0]) $write("%c", data_wdata[7:0]);
      end else if (data_addr == 32'h20000000) begin
        if (data_we && data_be[0]) begin $display("\nDONE: program signalled completion"); $finish; end
      end
    end
    if (!dbg_debug_mode) begin
      wd_cnt <= wd_cnt + 1;
      if (instr_rvalid) retired_count <= retired_count + 1;
    end
    if (wd_cnt >= timeout_cycles) begin $display("\nTIMEOUT: program did not finish"); $finish; end
  end

  initial begin
    $dumpfile("dump.fst");
    $dumpvars(0, soc_tb);
  end
endmodule
