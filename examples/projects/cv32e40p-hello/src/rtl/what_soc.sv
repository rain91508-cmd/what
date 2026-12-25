// SPDX-License-Identifier: MIT
// WHAT browser Verilator wrapper for the real CV32E40P core.
// Cycle-based contract: clk/rst in, UART byte strobe/data and done out.
module soc (
  input  logic        clk,
  input  logic        rst,
  output logic        uart_valid,
  output logic [7:0]  uart_data,
  output logic        done,
  input  logic        dbg_debug_req,
  input  logic        dbg_mbox_we,
  input  logic [31:0] dbg_mbox_wdata,
  output logic [31:0] dbg_mbox_rdata,
  input  logic [4:0]  dbg_reg_addr,
  input  logic        dbg_reg_we,
  input  logic [63:0] dbg_reg_wdata,
  output logic [63:0] dbg_reg_rdata,
  input  logic [31:0] dbg_ram_addr,
  input  logic        dbg_ram_we,
  input  logic [7:0]  dbg_ram_wstrb,
  input  logic [63:0] dbg_ram_wdata,
  output logic [63:0] dbg_ram_rdata,
  output logic        dbg_debug_mode,
  output logic [31:0] dbg_dpc,
  output logic [31:0] dbg_dcsr,
  output logic [31:0] dbg_pc,
  output logic        dbg_pc_valid,
  output logic [31:0] dbg_pc_commit,
  output logic [1:0]  dbg_commit_ack,
  output logic [31:0] dbg_mem_addr,
  output logic        dbg_mem_valid,
  output logic [3:0]  dbg_mem_wstrb,
  output logic [31:0] dbg_mem_wdata
);
  localparam logic [31:0] RAM_BYTES = 32'h0002_0000;
  localparam logic [31:0] ROM_BASE = 32'h4000_0000;
  localparam logic [31:0] ROM_BYTES = 32'h0000_1000;
  localparam int ROM_WORDS = ROM_BYTES / 4;
  localparam int MAILBOX_WORD = 'h900 / 4;
  logic rst_ni;
  assign rst_ni = ~rst;

  logic instr_req, instr_gnt, instr_rvalid;
  logic [31:0] instr_addr, instr_rdata;
  logic data_req, data_gnt, data_rvalid, data_we;
  logic [3:0] data_be;
  logic [31:0] data_addr, data_wdata, data_rdata;
  logic instr_valid_id;
  logic instr_rvalid_q, data_rvalid_q;
  logic [31:0] instr_rdata_q, data_rdata_q;
  logic [31:0] memory [0:32767];
  logic [31:0] rom [0:ROM_WORDS-1];

  assign instr_gnt = instr_req;
  assign data_gnt = data_req;
  assign instr_rvalid = instr_rvalid_q;
  assign data_rvalid = data_rvalid_q;
  assign instr_rdata = instr_rdata_q;
  assign data_rdata = data_rdata_q;
  assign dbg_mbox_rdata = rom[MAILBOX_WORD];
  assign dbg_debug_mode = cpu.core_i.debug_mode;
  assign dbg_dpc = cpu.core_i.depc;
  assign dbg_dcsr = cpu.core_i.cs_registers_i.dcsr_q;
  assign dbg_pc = cpu.core_i.pc_id;
  assign instr_valid_id = cpu.core_i.id_valid && cpu.core_i.is_decoding;
  assign dbg_pc_valid = instr_valid_id;
  assign dbg_pc_commit = cpu.core_i.pc_id;
  assign dbg_commit_ack = {1'b0, instr_valid_id};
  assign dbg_mem_addr = data_addr;
  assign dbg_mem_valid = data_req && data_we;
  assign dbg_mem_wstrb = data_be;
  assign dbg_mem_wdata = data_wdata;
  assign dbg_reg_rdata = {32'b0, cpu.core_i.id_stage_i.register_file_i.cpuregs[dbg_reg_addr]};

  always_comb begin
    dbg_ram_rdata = 64'b0;
    if (dbg_ram_addr < RAM_BYTES) begin
      dbg_ram_rdata = {memory[(dbg_ram_addr + 32'd4) >> 2], memory[dbg_ram_addr >> 2]};
    end else if (dbg_ram_addr >= ROM_BASE && dbg_ram_addr + 32'd4 < ROM_BASE + ROM_BYTES) begin
      dbg_ram_rdata = {rom[(dbg_ram_addr - ROM_BASE + 32'd4) >> 2],
                       rom[(dbg_ram_addr - ROM_BASE) >> 2]};
    end
  end

  cv32e40p_top #(.COREV_PULP(0), .COREV_CLUSTER(0), .FPU(0), .NUM_MHPMCOUNTERS(1)) cpu (
    .clk_i(clk), .rst_ni(rst_ni), .pulp_clock_en_i(1'b1), .scan_cg_en_i(1'b0),
    .boot_addr_i(32'h0000_0000), .mtvec_addr_i(32'h0000_0000),
    .dm_halt_addr_i(ROM_BASE + 32'h0000_0800), .hart_id_i(32'h0),
    .dm_exception_addr_i(ROM_BASE + 32'h0000_0808),
    .instr_req_o(instr_req), .instr_gnt_i(instr_gnt), .instr_rvalid_i(instr_rvalid),
    .instr_addr_o(instr_addr), .instr_rdata_i(instr_rdata),
    .data_req_o(data_req), .data_gnt_i(data_gnt), .data_rvalid_i(data_rvalid),
    .data_we_o(data_we), .data_be_o(data_be), .data_addr_o(data_addr),
    .data_wdata_o(data_wdata), .data_rdata_i(data_rdata),
    .irq_i(32'b0), .irq_ack_o(), .irq_id_o(), .debug_req_i(dbg_debug_req),
    .debug_havereset_o(), .debug_running_o(), .debug_halted_o(),
    .fetch_enable_i(1'b1), .core_sleep_o(), .debug_instr_valid_o()
  );

  initial begin
    $readmemh("firmware.hex", memory);
    for (int i = 0; i < ROM_WORDS; i++) rom[i] = 32'b0;
    rom['h800/4] = 32'h0200006f;
    rom['h808/4] = 32'h00100073;
    rom['h820/4] = 32'h7b241073;
    rom['h824/4] = 32'h40001437;
    rom['h828/4] = 32'h90040413;
    rom['h82c/4] = 32'h00542423;
    rom['h830/4] = 32'h00642823;
    rom['h834/4] = 32'h7b2022f3;
    rom['h838/4] = 32'h00542c23;
    rom['h83c/4] = 32'h00042283;
    rom['h840/4] = 32'hfe028ee3;
    rom['h844/4] = 32'h00100313;
    rom['h848/4] = 32'h00628a63;
    rom['h84c/4] = 32'h00200313;
    rom['h850/4] = 32'h00628c63;
    rom['h854/4] = 32'h00042023;
    rom['h858/4] = 32'hfe5ff06f;
    rom['h85c/4] = 32'h7b0022f3;
    rom['h860/4] = 32'h0042e293;
    rom['h864/4] = 32'h00c0006f;
    rom['h868/4] = 32'h7b0022f3;
    rom['h86c/4] = 32'hffb2f293;
    rom['h870/4] = 32'h00008337;
    rom['h874/4] = 32'h0062e2b3;
    rom['h878/4] = 32'h7b029073;
    rom['h87c/4] = 32'h00042023;
    rom['h880/4] = 32'h0ff0000f;
    rom['h884/4] = 32'h0000100f;
    rom['h888/4] = 32'h00842283;
    rom['h88c/4] = 32'h01042303;
    rom['h890/4] = 32'h01842403;
    rom['h894/4] = 32'h7b200073;
  end

  always_ff @(posedge clk) begin
    if (rst) begin
      instr_rvalid_q <= 1'b0;
      data_rvalid_q <= 1'b0;
      instr_rdata_q <= 32'b0;
      data_rdata_q <= 32'b0;
      uart_valid <= 1'b0;
      uart_data <= 8'b0;
      done <= 1'b0;
    end else begin
      instr_rvalid_q <= instr_req;
      data_rvalid_q <= data_req;
      instr_rdata_q <= 32'b0;
      data_rdata_q <= 32'b0;
      uart_valid <= 1'b0;
      if (instr_req && instr_addr < RAM_BYTES)
        instr_rdata_q <= memory[instr_addr[16:2]];
      else if (instr_req && instr_addr >= ROM_BASE && instr_addr < ROM_BASE + ROM_BYTES)
        instr_rdata_q <= rom[(instr_addr - ROM_BASE) >> 2];
      if (data_req && data_addr < RAM_BYTES) begin
        data_rdata_q <= memory[data_addr[16:2]];
        if (data_we) begin
          if (data_be[0]) memory[data_addr[16:2]][7:0] <= data_wdata[7:0];
          if (data_be[1]) memory[data_addr[16:2]][15:8] <= data_wdata[15:8];
          if (data_be[2]) memory[data_addr[16:2]][23:16] <= data_wdata[23:16];
          if (data_be[3]) memory[data_addr[16:2]][31:24] <= data_wdata[31:24];
        end
      end else if (data_req && data_addr >= ROM_BASE && data_addr < ROM_BASE + ROM_BYTES) begin
        data_rdata_q <= rom[(data_addr - ROM_BASE) >> 2];
        if (data_we) begin
          if (data_be[0]) rom[(data_addr - ROM_BASE) >> 2][7:0] <= data_wdata[7:0];
          if (data_be[1]) rom[(data_addr - ROM_BASE) >> 2][15:8] <= data_wdata[15:8];
          if (data_be[2]) rom[(data_addr - ROM_BASE) >> 2][23:16] <= data_wdata[23:16];
          if (data_be[3]) rom[(data_addr - ROM_BASE) >> 2][31:24] <= data_wdata[31:24];
        end
      end else if (data_req && data_addr == 32'h1000_0000 && data_we && data_be[0]) begin
        uart_valid <= 1'b1;
        uart_data <= data_wdata[7:0];
      end else if (data_req && data_addr == 32'h2000_0000 && data_we) begin
        done <= 1'b1;
      end

      if (dbg_mbox_we) rom[MAILBOX_WORD] <= dbg_mbox_wdata;
      if (dbg_ram_we) begin
        for (int b = 0; b < 8; b++) begin
          if (dbg_ram_wstrb[b]) begin
            if (dbg_ram_addr + b < RAM_BYTES)
              memory[(dbg_ram_addr + b) >> 2][((dbg_ram_addr + b) & 3) * 8 +: 8] <= dbg_ram_wdata[b*8 +: 8];
            else if (dbg_ram_addr + b >= ROM_BASE && dbg_ram_addr + b < ROM_BASE + ROM_BYTES)
              rom[(dbg_ram_addr + b - ROM_BASE) >> 2][((dbg_ram_addr + b) & 3) * 8 +: 8] <= dbg_ram_wdata[b*8 +: 8];
          end
        end
      end
      if (dbg_reg_we && dbg_reg_addr != 0)
        cpu.core_i.id_stage_i.register_file_i.cpuregs[dbg_reg_addr] <= dbg_reg_wdata[31:0];
    end
  end
endmodule
