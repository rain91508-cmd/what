module soc (
    input logic clk, input logic rst,
    output logic uart_valid, output logic [7:0] uart_data, output logic done,
    input logic dbg_debug_req,
    input logic dbg_jtag_tck, input logic dbg_jtag_tms,
    input logic dbg_jtag_tdi,
    input logic dbg_mbox_we, input logic [31:0] dbg_mbox_wdata,
    output logic [31:0] dbg_mbox_rdata,
    input logic [4:0] dbg_reg_addr, input logic dbg_reg_we,
    input logic [63:0] dbg_reg_wdata, output logic [63:0] dbg_reg_rdata,
    input logic [31:0] dbg_ram_addr, input logic dbg_ram_we,
    input logic [7:0] dbg_ram_wstrb, input logic [63:0] dbg_ram_wdata,
    output logic [63:0] dbg_ram_rdata,
    output logic dbg_debug_mode,
    output logic [31:0] dbg_dpc, output logic [31:0] dbg_dcsr,
    output logic [31:0] dbg_pc, output logic dbg_pc_valid,
    output logic [31:0] dbg_pc_commit, output logic [1:0] dbg_commit_ack,
    output logic [31:0] dbg_mem_addr, output logic dbg_mem_valid,
    output logic [3:0] dbg_mem_wstrb, output logic [31:0] dbg_mem_wdata
);
  // Keep browser FSTs at the top interface: some Verilator versions
  // still trace deep hierarchy despite --trace-depth.
`ifdef WHAT_BROWSER
  /* verilator tracing_off */
`endif
  soc_tb u_soc_tb (
    .core_clk(clk), .browser_reset(rst),
    .mem_signature_begin(32'b0), .mem_signature_end(32'b0),
    .uart_valid(uart_valid), .uart_data(uart_data), .done(done),
    .dbg_debug_req(dbg_debug_req),
    .dbg_jtag_tck(dbg_jtag_tck), .dbg_jtag_tms(dbg_jtag_tms),
    .dbg_jtag_tdi(dbg_jtag_tdi), .dbg_mbox_we(dbg_mbox_we),
    .dbg_mbox_wdata(dbg_mbox_wdata), .dbg_mbox_rdata(dbg_mbox_rdata),
    .dbg_reg_addr(dbg_reg_addr), .dbg_reg_we(dbg_reg_we),
    .dbg_reg_wdata(dbg_reg_wdata), .dbg_reg_rdata(dbg_reg_rdata),
    .dbg_ram_addr(dbg_ram_addr), .dbg_ram_we(dbg_ram_we),
    .dbg_ram_wstrb(dbg_ram_wstrb), .dbg_ram_wdata(dbg_ram_wdata),
    .dbg_ram_rdata(dbg_ram_rdata), .dbg_debug_mode(dbg_debug_mode),
    .dbg_dpc(dbg_dpc), .dbg_dcsr(dbg_dcsr), .dbg_pc(dbg_pc),
    .dbg_pc_valid(dbg_pc_valid), .dbg_pc_commit(dbg_pc_commit),
    .dbg_commit_ack(dbg_commit_ack), .dbg_mem_addr(dbg_mem_addr),
    .dbg_mem_valid(dbg_mem_valid), .dbg_mem_wstrb(dbg_mem_wstrb),
    .dbg_mem_wdata(dbg_mem_wdata)
  );
`ifdef WHAT_BROWSER
  /* verilator tracing_on */
`endif
endmodule
