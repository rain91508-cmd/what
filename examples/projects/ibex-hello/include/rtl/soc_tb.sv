// WHAT Ibex system wrapper and debug-contract testbench.
// Copyright (c) 2026 WHAT contributors.
// SPDX-License-Identifier: Apache-2.0
`timescale 1ns/1ps
module soc_tb;
  logic clk = 1'b0;
  logic resetn = 1'b0;
  wire trap;
  always #5 clk = ~clk;
  initial begin repeat (10) @(posedge clk); resetn <= 1'b1; end

  // Driven only by the WHAT VPI module when a debug session is active.
  reg dbg_vpi_halt_r = 1'b0;
  reg resume_flag = 1'b0;
  wire dbg_halt_req = dbg_vpi_halt_r;
  reg [31:0] rom [0:63];
  reg [31:0] memory [0:32767];

  // Shared-VPI register surface: this names the live Ibex integer flops, not a mirror.
  // x1..x31 are writable storage; x0 remains hard-wired to zero by RegFileFF.
  wire [8*256-1:0] dbg_gpr_path =
    "soc_tb.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q";

  integer timeout_cycles = 200000;
  integer wd_cnt = 0;
  reg [8*256-1:0] firmware_file;
  integer fw_handle;
  initial begin
    if (!$value$plusargs("timeout_cycles=%d", timeout_cycles)) timeout_cycles = 200000;
    if (!$value$plusargs("firmware=%s", firmware_file)) firmware_file = "build/firmware.hex";
    fw_handle = $fopen(firmware_file, "r");
    if (fw_handle == 0) begin $display("ERROR: cannot open firmware %0s", firmware_file); $finish; end
    $fclose(fw_handle);
    $readmemh(firmware_file, memory);
    memory[32'h3008 >> 2] = 0;
    memory[32'h3010 >> 2] = 0;
    memory[32'h3014 >> 2] = 0;
  end
  always @(posedge clk) begin
    if (!dbg_debug_mode) wd_cnt <= wd_cnt + 1;
    if (wd_cnt >= timeout_cycles) begin $display("TIMEOUT"); $finish; end
  end

  // Native Ibex, minimal RV32I and flip-flop register file. The debug ROM enters
  // at 0x40000000 and exceptions in debug mode use 0x40000008.
  logic instr_req, instr_gnt, instr_rvalid;
  logic [31:0] instr_addr, instr_rdata;
  logic data_req, data_gnt, data_rvalid, data_we;
  logic [3:0] data_be;
  logic [31:0] data_addr, data_wdata, data_rdata;
  logic [6:0] unused_intg;
  logic [31:0] unused_alert;
  ibex_top #(
    .BaseIsa(ibex_pkg::BaseIsaRV32I), .RV32M(ibex_pkg::RV32MNone),
    // rv32zc_e has no "None" value; RV32Zca is the least-featured supported enum.
    .RV32B(ibex_pkg::RV32BNone), .RV32ZC(ibex_pkg::RV32Zca),
    .RegFile(ibex_pkg::RegFileFF), .PMPEnable(1'b0), .DbgTriggerEn(1'b0),
    .DmHaltAddr(32'h40000000), .DmExceptionAddr(32'h40000008)
  ) cpu (
    .clk_i(clk), .rst_ni(resetn), .test_en_i(1'b0),
    .ram_cfg_icache_tag_i('0), .ram_cfg_icache_data_i('0),
    .cheriot_enable_i(ibex_pkg::IbexMuBiOff), .cheriot_enable_shadow_i(ibex_pkg::IbexMuBiOff),
    .cheriot_enable_cmp_i(ibex_pkg::IbexMuBiOff), .hart_id_i(0), .boot_addr_i(0),
    .trvk_heap_base_addr_i(0), .instr_req_o(instr_req), .instr_gnt_i(instr_gnt),
    .instr_rvalid_i(instr_rvalid), .instr_addr_o(instr_addr), .instr_rdata_i(instr_rdata),
    .instr_rdata_intg_i('0), .instr_err_i(1'b0), .data_req_o(data_req), .data_gnt_i(data_gnt),
    .data_rvalid_i(data_rvalid), .data_we_o(data_we), .data_be_o(data_be), .data_addr_o(data_addr),
    .data_wdata_o(data_wdata), .data_wdata_intg_o(unused_intg), .data_tag_o(), .data_rdata_i(data_rdata),
    .data_rdata_intg_i('0), .data_tag_i(ibex_pkg::IbexMuBiOff), .data_err_i(1'b0),
    .trvk_revbm_req_o(), .trvk_revbm_gnt_i(1'b0), .trvk_revbm_rvalid_i(1'b0), .trvk_revbm_addr_o(),
    .trvk_revbm_rdata_i(0), .trvk_revbm_rdata_intg_i('0), .trvk_revbm_err_i(1'b0),
    .irq_software_i(1'b0), .irq_timer_i(1'b0), .irq_external_i(1'b0), .irq_fast_i('0), .irq_nm_i(1'b0),
    .scramble_key_valid_i(1'b0), .scramble_key_i('0), .scramble_nonce_i('0), .scramble_req_o(),
    .debug_req_i(dbg_halt_req), .crash_dump_o(), .double_fault_seen_o(),
    .fetch_enable_i(ibex_pkg::IbexMuBiOn), .mcounteren_writable_i(ibex_pkg::IbexMuBiOn),
    .alert_minor_o(), .alert_major_internal_o(), .alert_major_bus_o(), .core_sleep_o(), .scan_rst_ni(resetn),
    .lockstep_cmp_en_o(), .data_req_shadow_o(), .data_we_shadow_o(), .data_be_shadow_o(),
    .data_addr_shadow_o(), .data_wdata_intg_shadow_o(), .instr_req_shadow_o(), .instr_addr_shadow_o(),
    .trvk_revbm_req_shadow_o(), .trvk_revbm_addr_shadow_o()
  );

  // WHAT aliases. Ibex's native debug state is exposed through its core instance.
  wire dbg_debug_mode = cpu.u_ibex_core.debug_mode;
  wire [2:0] dbg_dcsr_cause = cpu.u_ibex_core.debug_cause;
  wire [31:0] dbg_dpc = cpu.u_ibex_core.cs_registers_i.depc_q;
  wire [31:0] dbg_dcsr = cpu.u_ibex_core.cs_registers_i.dcsr_q;
  wire [31:0] dbg_dscratch0 = cpu.u_ibex_core.cs_registers_i.dscratch0_q;
  wire [31:0] dbg_pc = cpu.u_ibex_core.pc_if;
  wire [63:0] dbg_count_instr = cpu.u_ibex_core.cs_registers_i.minstret_raw;
  wire [31:0] dbg_mem_addr = data_addr;
  wire dbg_mem_valid = data_req;
  wire [3:0] dbg_mem_wstrb = data_we ? data_be : 4'b0;
  wire [31:0] dbg_mem_wdata = data_wdata;
  wire dbg_mem_instr = instr_req;
  wire dbg_trap = cpu.u_ibex_core.rvfi_trap;
  assign trap = dbg_trap;

  assign instr_gnt = instr_req;
  assign data_gnt = data_req;
  // Grant the current request, then return its data on the next cycle. Ibex's
  // request/grant and response-valid channels are distinct; tying rvalid to req
  // drops the first fetched instruction in this simple model.
  always_ff @(posedge clk or negedge resetn) begin
    if (!resetn) begin
      instr_rvalid <= 1'b0;
      instr_rdata <= 32'h00000013;
      data_rvalid <= 1'b0;
      data_rdata <= 32'b0;
    end else begin
      instr_rvalid <= instr_req;
      if (instr_req) begin
        if (instr_addr < 32'h20000) instr_rdata <= memory[instr_addr[17:2]];
        else if (instr_addr >= 32'h40000000 && instr_addr < 32'h40000100)
          instr_rdata <= rom[(instr_addr - 32'h40000000) >> 2];
        else instr_rdata <= 32'h00000013;
      end

      data_rvalid <= data_req;
      if (data_req) begin
        if (data_addr < 32'h20000) data_rdata <= memory[data_addr[17:2]];
        else if (data_addr >= 32'h40000000 && data_addr < 32'h40000100)
          data_rdata <= rom[(data_addr - 32'h40000000) >> 2];
        else if (data_addr == 32'h2000000c) data_rdata <= {31'b0,resume_flag};
        else data_rdata <= 32'b0;
      end
    end
  end
  always @(posedge clk) begin
    if (data_req && data_we) begin
      if (data_addr < 32'h20000) begin
        if (data_be[0]) memory[data_addr[17:2]][7:0] <= data_wdata[7:0];
        if (data_be[1]) memory[data_addr[17:2]][15:8] <= data_wdata[15:8];
        if (data_be[2]) memory[data_addr[17:2]][23:16] <= data_wdata[23:16];
        if (data_be[3]) memory[data_addr[17:2]][31:24] <= data_wdata[31:24];
      end else if (data_addr == 32'h10000000 && data_be[0]) $write("%c", data_wdata[7:0]);
      else if (data_addr == 32'h20000000 && data_be[0]) begin $display("\nDONE: program signalled completion"); $finish; end
    end
  end
endmodule
