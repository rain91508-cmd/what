// SPDX-License-Identifier: Apache-2.0
// Gate-level smoke test for the Yosys-mapped VeeR EH2 wrapper.
`timescale 1ns/1ps
module tb_veer_gates;
  reg clk = 1'b0;
  reg rst_l = 1'b1;
  reg [31:0] memory [0:32767];
  reg [8*256-1:0] firmware_file;
  integer fw_handle;
  integer timeout_cycles = 200000;
  integer cycle_count = 0;
  integer i;
  always #5 clk = ~clk;

  // The CPU's 64-bit AXI ports use one 64-bit response beat per fetch/data
  // request. The two 32-bit words correspond to the aligned low/high lanes.
  function [31:0] read_word(input [31:0] addr);
    begin
      if (addr < 32'h00020000)
        read_word = memory[addr[16:2]];
      else
        read_word = 32'h00000013;
    end
  endfunction

  wire ifu_arvalid;
  wire ifu_arready;
  wire [3:0] ifu_arid;
  wire [31:0] ifu_araddr;
  wire [7:0] ifu_arlen;
  wire [2:0] ifu_arsize;
  wire [1:0] ifu_arburst;
  wire ifu_rvalid;
  wire ifu_rready;
  wire [3:0] ifu_rid;
  wire [63:0] ifu_rdata;
  wire [1:0] ifu_rresp;
  wire ifu_rlast;
  reg ifu_rvalid_q = 1'b0;
  reg [3:0] ifu_rid_q = 4'b0;
  reg [63:0] ifu_rdata_q = 64'b0;
  assign ifu_arready = ~ifu_rvalid_q;
  assign ifu_rvalid = ifu_rvalid_q;
  assign ifu_rid = ifu_rid_q;
  assign ifu_rdata = ifu_rdata_q;
  assign ifu_rresp = 2'b00;
  assign ifu_rlast = 1'b1;

  wire lsu_arvalid;
  wire lsu_arready;
  wire [3:0] lsu_arid;
  wire [31:0] lsu_araddr;
  wire [7:0] lsu_arlen;
  wire [2:0] lsu_arsize;
  wire [1:0] lsu_arburst;
  wire lsu_rvalid;
  wire lsu_rready;
  wire [3:0] lsu_rid;
  wire [63:0] lsu_rdata;
  wire [1:0] lsu_rresp;
  wire lsu_rlast;
  reg lsu_rvalid_q = 1'b0;
  reg [3:0] lsu_rid_q = 4'b0;
  reg [63:0] lsu_rdata_q = 64'b0;
  assign lsu_arready = ~lsu_rvalid_q;
  assign lsu_rvalid = lsu_rvalid_q;
  assign lsu_rid = lsu_rid_q;
  assign lsu_rdata = lsu_rdata_q;
  assign lsu_rresp = 2'b00;
  assign lsu_rlast = 1'b1;

  wire lsu_awvalid;
  wire lsu_awready;
  wire [3:0] lsu_awid;
  wire [31:0] lsu_awaddr;
  wire [7:0] lsu_awlen;
  wire [2:0] lsu_awsize;
  wire [1:0] lsu_awburst;
  wire lsu_wvalid;
  wire lsu_wready;
  wire [63:0] lsu_wdata;
  wire [7:0] lsu_wstrb;
  wire lsu_wlast;
  wire lsu_bvalid;
  wire lsu_bready;
  wire [3:0] lsu_bid;
  reg lsu_bvalid_q = 1'b0;
  reg [3:0] lsu_bid_q = 4'b0;
  reg aw_pending = 1'b0;
  reg w_pending = 1'b0;
  reg [31:0] awaddr_q = 32'b0;
  reg [3:0] awid_q = 4'b0;
  reg [63:0] wdata_q = 64'b0;
  reg [7:0] wstrb_q = 8'b0;
  wire aw_take = lsu_awvalid && lsu_awready;
  wire w_take = lsu_wvalid && lsu_wready;
  wire write_commit = !lsu_bvalid_q && (aw_pending || aw_take) && (w_pending || w_take);
  wire [31:0] write_addr = aw_pending ? awaddr_q : lsu_awaddr;
  wire [3:0] write_id = aw_pending ? awid_q : lsu_awid;
  wire [63:0] write_data = w_pending ? wdata_q : lsu_wdata;
  wire [7:0] write_strb = w_pending ? wstrb_q : lsu_wstrb;
  assign lsu_awready = ~aw_pending;
  assign lsu_wready = ~w_pending;
  assign lsu_bvalid = lsu_bvalid_q;
  assign lsu_bid = lsu_bid_q;

  wire [1:0] trace_exception;
  eh2_veer_wrapper cpu (
    .clk(clk), .rst_l(rst_l), .dbg_rst_l(rst_l),
    .rst_vec(31'b0), .nmi_int(1'b0), .nmi_vec(31'b0), .jtag_id(31'h45),

    .lsu_axi_awvalid(lsu_awvalid), .lsu_axi_awready(lsu_awready),
    .lsu_axi_awid(lsu_awid), .lsu_axi_awaddr(lsu_awaddr),
    .lsu_axi_awlen(lsu_awlen), .lsu_axi_awsize(lsu_awsize),
    .lsu_axi_awburst(lsu_awburst), .lsu_axi_awregion(), .lsu_axi_awlock(),
    .lsu_axi_awcache(), .lsu_axi_awprot(), .lsu_axi_awqos(),
    .lsu_axi_wvalid(lsu_wvalid), .lsu_axi_wready(lsu_wready),
    .lsu_axi_wdata(lsu_wdata), .lsu_axi_wstrb(lsu_wstrb), .lsu_axi_wlast(lsu_wlast),
    .lsu_axi_bvalid(lsu_bvalid), .lsu_axi_bready(lsu_bready),
    .lsu_axi_bresp(2'b00), .lsu_axi_bid(lsu_bid),
    .lsu_axi_arvalid(lsu_arvalid), .lsu_axi_arready(lsu_arready),
    .lsu_axi_arid(lsu_arid), .lsu_axi_araddr(lsu_araddr),
    .lsu_axi_arlen(lsu_arlen), .lsu_axi_arsize(lsu_arsize),
    .lsu_axi_arburst(lsu_arburst), .lsu_axi_arregion(), .lsu_axi_arlock(),
    .lsu_axi_arcache(), .lsu_axi_arprot(), .lsu_axi_arqos(),
    .lsu_axi_rvalid(lsu_rvalid), .lsu_axi_rready(lsu_rready),
    .lsu_axi_rid(lsu_rid), .lsu_axi_rdata(lsu_rdata),
    .lsu_axi_rresp(lsu_rresp), .lsu_axi_rlast(lsu_rlast),

    .ifu_axi_awready(1'b1), .ifu_axi_wready(1'b1),
    .ifu_axi_bvalid(1'b0), .ifu_axi_bresp(2'b00), .ifu_axi_bid(4'b0),
    .ifu_axi_arvalid(ifu_arvalid), .ifu_axi_arready(ifu_arready),
    .ifu_axi_arid(ifu_arid), .ifu_axi_araddr(ifu_araddr),
    .ifu_axi_arlen(ifu_arlen), .ifu_axi_arsize(ifu_arsize),
    .ifu_axi_arburst(ifu_arburst), .ifu_axi_arregion(), .ifu_axi_arlock(),
    .ifu_axi_arcache(), .ifu_axi_arprot(), .ifu_axi_arqos(),
    .ifu_axi_rvalid(ifu_rvalid), .ifu_axi_rready(ifu_rready),
    .ifu_axi_rid(ifu_rid), .ifu_axi_rdata(ifu_rdata),
    .ifu_axi_rresp(ifu_rresp), .ifu_axi_rlast(ifu_rlast),

    .sb_axi_awready(1'b1), .sb_axi_wready(1'b1),
    .sb_axi_bvalid(1'b0), .sb_axi_bresp(2'b00), .sb_axi_bid(1'b0),
    .sb_axi_arready(1'b0), .sb_axi_rvalid(1'b0), .sb_axi_rid(1'b0),
    .sb_axi_rdata(64'b0), .sb_axi_rresp(2'b00), .sb_axi_rlast(1'b0),

    .dma_axi_awvalid(1'b0), .dma_axi_awid(1'b0), .dma_axi_awaddr(32'b0),
    .dma_axi_awsize(3'b0), .dma_axi_awprot(3'b0), .dma_axi_awlen(8'b0),
    .dma_axi_awburst(2'b0), .dma_axi_wvalid(1'b0), .dma_axi_wdata(64'b0),
    .dma_axi_wstrb(8'b0), .dma_axi_wlast(1'b0), .dma_axi_bready(1'b0),
    .dma_axi_arvalid(1'b0), .dma_axi_arid(1'b0), .dma_axi_araddr(32'b0),
    .dma_axi_arsize(3'b0), .dma_axi_arprot(3'b0), .dma_axi_arlen(8'b0),
    .dma_axi_arburst(2'b0), .dma_axi_rready(1'b0),

    .lsu_bus_clk_en(1'b1), .ifu_bus_clk_en(1'b1),
    .dbg_bus_clk_en(1'b1), .dma_bus_clk_en(1'b1),
    .dccm_ext_in_pkt('0), .iccm_ext_in_pkt('0), .btb_ext_in_pkt('0),
    .ic_data_ext_in_pkt('0), .ic_tag_ext_in_pkt('0),
    .timer_int('0), .soft_int('0), .extintsrc_req('0),
    .jtag_tck(1'b0), .jtag_tms(1'b1), .jtag_tdi(1'b0), .jtag_trst_n(rst_l),
    .core_id('0), .mpc_debug_halt_req('0), .mpc_debug_run_req('0),
    .mpc_reset_run_req('1), .i_cpu_halt_req('0), .i_cpu_run_req('0),
    .scan_mode(1'b0), .mbist_mode(1'b0),
    .trace_rv_i_exception_ip(trace_exception)
  );

  initial begin
    // Generate a real active-low reset edge for the JTAG TAP as well as the core.
    rst_l = 1'b0;
    $dumpfile("dump-gates.fst");
    $dumpvars(0, tb_veer_gates);
    if (!$value$plusargs("firmware=%s", firmware_file))
      firmware_file = "build/browser-firmware.hex";
    if (!$value$plusargs("timeout_cycles=%d", timeout_cycles))
      timeout_cycles = 200000;
    if (timeout_cycles <= 0) timeout_cycles = 200000;
    fw_handle = $fopen(firmware_file, "r");
    if (fw_handle == 0)
      $fatal(1, "Cannot open firmware %0s (build the firmware image first)", firmware_file);
    $fclose(fw_handle);
    for (i = 0; i < 32768; i = i + 1) memory[i] = 32'h00000013;
    $readmemh(firmware_file, memory);
    repeat (10) @(posedge clk);
    rst_l <= 1'b1;
  end

  always @(posedge clk) begin
    if (!rst_l) begin
      ifu_rvalid_q <= 1'b0;
      ifu_rid_q <= 4'b0;
      ifu_rdata_q <= 64'b0;
      lsu_rvalid_q <= 1'b0;
      lsu_rid_q <= 4'b0;
      lsu_rdata_q <= 64'b0;
      lsu_bvalid_q <= 1'b0;
      lsu_bid_q <= 4'b0;
      aw_pending <= 1'b0;
      w_pending <= 1'b0;
      cycle_count <= 0;
    end else begin
      cycle_count <= cycle_count + 1;
      if (cycle_count >= timeout_cycles)
        $fatal(1, "TIMEOUT: synthesized VeeR EH2 did not signal completion");
      if (|trace_exception)
        $fatal(1, "CPU exception in synthesized VeeR EH2");

      if (ifu_rvalid_q && ifu_rready) ifu_rvalid_q <= 1'b0;
      if (ifu_arvalid && ifu_arready) begin
        ifu_rdata_q <= {read_word(ifu_araddr + 32'd4), read_word(ifu_araddr)};
        ifu_rid_q <= ifu_arid;
        ifu_rvalid_q <= 1'b1;
      end
      if (lsu_rvalid_q && lsu_rready) lsu_rvalid_q <= 1'b0;
      if (lsu_arvalid && lsu_arready) begin
        lsu_rdata_q <= {read_word(lsu_araddr + 32'd4), read_word(lsu_araddr)};
        lsu_rid_q <= lsu_arid;
        lsu_rvalid_q <= 1'b1;
      end

      if (lsu_bvalid_q && lsu_bready) lsu_bvalid_q <= 1'b0;
      if (aw_take) begin
        aw_pending <= 1'b1;
        awaddr_q <= lsu_awaddr;
        awid_q <= lsu_awid;
      end
      if (w_take) begin
        w_pending <= 1'b1;
        wdata_q <= lsu_wdata;
        wstrb_q <= lsu_wstrb;
      end
      if (write_commit) begin
        aw_pending <= 1'b0;
        w_pending <= 1'b0;
        lsu_bvalid_q <= 1'b1;
        lsu_bid_q <= write_id;
        if (write_addr == 32'h10000000) begin
          if (write_strb[0]) $write("%c", write_data[7:0]);
          else if (write_strb[1]) $write("%c", write_data[15:8]);
          else if (write_strb[2]) $write("%c", write_data[23:16]);
          else if (write_strb[3]) $write("%c", write_data[31:24]);
          else if (write_strb[4]) $write("%c", write_data[39:32]);
          else if (write_strb[5]) $write("%c", write_data[47:40]);
          else if (write_strb[6]) $write("%c", write_data[55:48]);
          else if (write_strb[7]) $write("%c", write_data[63:56]);
        end else if (write_addr == 32'h20000000) begin
          if (|write_strb) begin
            $display("\nDONE: synthesized VeeR EH2 signalled completion");
            $finish;
          end
        end else begin
          for (i = 0; i < 8; i = i + 1) begin
            if (write_strb[i] && write_addr + i < 32'h00020000)
              memory[(write_addr + i) >> 2][((write_addr + i) & 3) * 8 +: 8] <= write_data[i*8 +: 8];
          end
        end
      end
    end
  end
endmodule
