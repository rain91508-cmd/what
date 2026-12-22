`include "common_defines.vh"
`ifndef RV_BUS_WIDTH
`define RV_BUS_WIDTH 64
`define RV_BUS_BYTES 8
`define RV_LSU_BUS_TAG 4
`define RV_IFU_BUS_TAG 4
`define RV_SB_BUS_TAG 1
`define RV_DMA_BUS_TAG 1
`define RV_DCCM_FDATA_WIDTH 39
`define RV_ICCM_SADR 32'hee000000
`define RV_ICCM_EADR 32'hee00ffff
`define RV_DCCM_SADR 32'hf0040000
`define RV_DCCM_EADR 32'hf004ffff
`endif
// SPDX-License-Identifier: Apache-2.0
// Copyright 2019 Western Digital Corporation or its affiliates.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//
`ifdef RV_BUILD_AHB_LITE

module ahb_sif (
input logic [`RV_BUS_WIDTH-1:0] HWDATA,
input logic HCLK,
input logic HSEL,
input logic [3:0] HPROT,
input logic HWRITE,
input logic [1:0] HTRANS,
input logic [2:0] HSIZE,
input logic HREADY,
input logic HRESETn,
input logic [`RV_XLEN-1:0] HADDR,
input logic [2:0] HBURST,

output logic HREADYOUT,
output logic HRESP,
output logic [`RV_BUS_WIDTH-1:0] HRDATA
);

parameter MAILBOX_ADDR = {{(`RV_XLEN-32){1'b0}}, 32'hD0580000};

logic write;
logic [`RV_XLEN-1:0] laddr, addr;
logic [`RV_BUS_BYTES-1:0] strb_lat;
logic [`RV_BUS_WIDTH-1:0] rdata;

bit [7:0] mem [bit[`RV_XLEN-1:0]];
bit [7:0] wscnt;
int dws = 0;
int iws = 0;
bit dws_rand;
bit iws_rand;
bit ok;

// Wires
wire [`RV_BUS_WIDTH-1:0] WriteData = HWDATA;
wire [`RV_BUS_BYTES-1:0] strb =         HSIZE == 3'b000 ? `RV_BUS_BYTES'('h1) << HADDR[`RV_BUS_ADDR_OFF-1:0] :
                                        HSIZE == 3'b001 ? `RV_BUS_BYTES'('h3) << {HADDR[`RV_BUS_ADDR_OFF-1:1],1'b0} :
                                        HSIZE == 3'b010 ? `RV_BUS_BYTES'('hf) << {HADDR[`RV_BUS_ADDR_OFF-1:2],2'b0} :
                                        HSIZE == 3'b011 ? (`RV_BUS_WIDTH == 64 ? `RV_BUS_BYTES'('hff) : `RV_BUS_BYTES'('hff) << {HADDR[`RV_BUS_ADDR_OFF-1], 3'b0}) :
                                        HSIZE == 3'b100 & `RV_BUS_WIDTH == 128 ? `RV_BUS_BYTES'('hffff) : 0;

wire mailbox_write = write && HSEL && HREADY && laddr==MAILBOX_ADDR;


initial begin
`ifdef WHAT_BROWSER
    // Browser simulations cannot consume simulator plusargs; use the normal
    // zero-wait-state defaults.
    iws = 0;
    dws = 0;
`else
    if ($value$plusargs("iws=%d", iws));
    if ($value$plusargs("dws=%d", dws));
`endif
    dws_rand = dws < 0;
    iws_rand = iws < 0;
end

always @ (negedge HCLK ) begin
    if(HREADY)
        addr = HADDR;
    if (write & HREADY) begin
        for (int i=0; i<`RV_BUS_BYTES; i++) begin
            if (strb_lat[i]) mem[{laddr[`RV_XLEN-1:3], 3'(i)}] = HWDATA[i*8 +: 8];
        end
    end
    if(HREADY & HSEL & |HTRANS) begin
    `ifdef VERILATOR
        if(iws_rand & ~HPROT[0])
            iws = $random & 15;
        if(dws_rand & HPROT[0])
            dws = $random & 15;
    `else
        if(iws_rand & ~HPROT[0])
            ok = std::randomize(iws) with {iws dist {0:=10, [1:3]:/2, [4:15]:/1};};
        if(dws_rand & HPROT[0])
            ok = std::randomize(dws) with {dws dist {0:=10, [1:3]:/2, [4:15]:/1};};
    `endif
    end
end

assign HRDATA = HREADY ? rdata : ~rdata;
assign HREADYOUT = wscnt == 0;
assign HRESP = 0;

always @(posedge HCLK or negedge HRESETn) begin
    if(~HRESETn) begin
        laddr <= {`RV_XLEN{1'b0}};
        write <= 1'b0;
        rdata <= '0;
        wscnt <= 0;
    end
    else begin
        if(HREADY & HSEL) begin
            laddr <= HADDR;
            write <= HWRITE & |HTRANS;
            if(|HTRANS & ~HWRITE) begin
                for (int i=0; i<`RV_BUS_BYTES; i++) begin
                    rdata[i*8 +: 8] = mem[{addr[`RV_XLEN-1:3], 3'(i)}];
                end
            end
            strb_lat <= strb;
        end
    end
    if(HREADY & HSEL & |HTRANS)
        wscnt <= HPROT[0] ? dws[7:0] : iws[7:0];
    else if(wscnt != 0)
        wscnt <= wscnt-1;
end

endmodule
`endif

`ifdef RV_BUILD_AXI4
module axi_slv #(parameter TAGW=1, parameter IFU=0) (
input aclk, input rst_l, input arvalid, output reg arready,
input [`RV_XLEN-1:0] araddr, input [TAGW-1:0] arid, input [7:0] arlen,
input [1:0] arburst, input [2:0] arsize, output reg rvalid, input rready,
output reg [`RV_BUS_WIDTH-1:0] rdata, output reg [1:0] rresp,
output reg [TAGW-1:0] rid, output rlast, input awvalid, output awready,
input [`RV_XLEN-1:0] awaddr, input [TAGW-1:0] awid, input [7:0] awlen,
input [1:0] awburst, input [2:0] awsize, input [`RV_BUS_WIDTH-1:0] wdata,
input [`RV_BUS_BYTES-1:0] wstrb, input wvalid, output wready,
output reg bvalid, input bready, output reg [1:0] bresp, output reg [TAGW-1:0] bid
);
  // WHAT map: RAM [0,0x20000), Debug ROM 0x40000000, DM-reserved
  // words 0x3008..0x3014, UART 0x10000000, done 0x20000000,
  // resume flag 0x2000000c. IFU and LSU share soc_tb.memory.
  assign arready = 1'b1; assign awready = 1'b1; assign wready = 1'b1;
  assign rlast = 1'b1;
  function automatic [31:0] what_read(input [31:0] a);
    begin
      if (a >= 32'h40000000 && a < 32'h40001000)
        what_read = soc_tb.rom[(a - 32'h40000000) >> 2];
      else if (a == 32'h2000000c)
        what_read = {31'b0, soc_tb.resume_flag};
      else if (a < 32'h00020000)
        what_read = soc_tb.memory[a >> 2];
      else
        what_read = 32'b0;
    end
  endfunction
  always @(posedge aclk or negedge rst_l) begin
    if (!rst_l) begin rvalid<=0; bvalid<=0; rdata<=0; rresp<=0; bresp<=0; rid<=0; bid<=0; end
    else begin
      // Register the response payload on the AR handshake, then advertise it
      // on the following cycle.  The LSU samples RDATA when RVALID/RREADY
      // meet at the clock edge; asserting RVALID in the same edge that
      // updates RDATA otherwise lets it capture the previous (zero) value.
      if (rvalid && rready)
        rvalid <= 1'b0;
      if (arvalid && arready) begin
        // IFU requests are 8-byte aligned and consume both 32-bit lanes.
        // Both IFU and LSU use a 64-bit AXI data beat.  LSU ARADDR is
        // aligned to the beat, so the byte/half/word lane is selected by
        // the core from both returned 32-bit words.
        rdata <= {what_read(araddr[31:0] + 32'd4), what_read(araddr[31:0])};
        rid <= arid;
        rresp <= 0;
        rvalid <= 1'b1;
      end
      bvalid <= awvalid & wvalid; bid <= awid; bresp <= 0;
    end
  end
  always @(negedge aclk) begin
`ifdef WHAT_BROWSER
    soc_tb.uart_valid = 1'b0;
`endif
    if (awvalid && wvalid) begin
      if (awaddr == 32'h10000000) begin
`ifdef WHAT_BROWSER
        soc_tb.uart_valid = 1'b1;
        soc_tb.uart_data = wdata[7:0];
`else
        $write("%c", wdata[7:0]);
`endif
      end else if (awaddr == 32'h20000000) begin
        if (wdata[7:0] == 8'hff) begin
`ifdef WHAT_BROWSER
          soc_tb.done = 1'b1;
`else
          $display("TEST_PASSED"); $finish;
`endif
        end else if (wdata[7:0] == 8'h01) begin
`ifdef WHAT_BROWSER
          soc_tb.done = 1'b1;
`else
          $display("TEST_FAILED"); $finish;
`endif
        end
      end else if (awaddr == 32'h2000000c) begin
        soc_tb.resume_flag = wdata[0];
      end else if (awaddr >= 32'h40000000 && awaddr < 32'h40001000) begin
        soc_tb.rom[(awaddr - 32'h40000000) >> 2] = wdata[31:0];
      end else if (awaddr < 32'h00020000) begin
        for (integer b=0; b<`RV_BUS_BYTES; b=b+1)
          if (wstrb[b] && ((awaddr+b)>>2) < 32768)
            soc_tb.memory[(awaddr+b)>>2][((awaddr+b)&3)*8 +: 8] = wdata[b*8 +: 8];
      end
    end
  end
endmodule
`endif
