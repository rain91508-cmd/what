 /*                                                                      |
 | Copyright 2018-2020 Nuclei System Technology, Inc.                     |
 |                                                                        |
 | Licensed under the Apache License, Version 2.0 (the "License");        |
 | you may not use this file except in compliance with the License.       |
 | You may obtain a copy of the License at                                |
 |     http://www.apache.org/licenses/LICENSE-2.0                         |
 |  Unless required by applicable law or agreed to in writing, software   |
 | distributed under the License is distributed on an "AS IS" BASIS,      |
 | WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or       |
 | implied. See the License for the specific language governing           |
 | permissions and limitations under the License.                       |
 |========================================================================|
 | WHAT DEMO PATCH (e203-hello) -- this file differs from upstream        |
 | e203_hbirdv2 (commit 9f3e34f) rtl/e203/core/e203_exu_regfile.v.        |
 |                                                                        |
 | Upstream, the register storage is 32 discrete sirv_gnrl_dffl flip-     |
 | flops whose outputs form the wire array rf_r inside this module.       |
 | The WHAT debug contract (docs/debug-contract.md) requires the core's   |
 | register file to be a real reg array reachable for VPI deposit at      |
 | the fixed path soc_tb.cpu.cpuregs[0..31]; a wire array of flop         |
 | outputs five hierarchy levels deep can never satisfy that.             |
 |                                                                        |
 | The patch moves the storage, not the interface: this module keeps      |
 | its exact ports and combinational read behaviour, but rf_r[i] is        |
 | driven from soc_tb.cpu.cpuregs[i] (the array declared in the           |
 | e203_dbg_wrap wrapper, which soc_tb instantiates as `cpu`), and        |
 | the wrapper performs the write on posedge clk from this module's       |
 | wbck_dest_* inputs, with the same enable/index/data and the same       |
 | x0-suppression the generate loop below implemented. Writes are         |
 | therefore cycle-identical to upstream; reads return the wrapper        |
 | array, which the wrapper initialises to zero (upstream flops are       |
 | uninitialised X until first written -- the only behavioural            |
 | difference, and it only removes X propagation).                        |
 |========================================================================|
 */

//=====================================================================
// Designer   : Bob Hu
//
// Description:
//  The Regfile module to implement the core's general purpose registers file
//
// ====================================================================
// [WHAT] `include "e203_defines.v" removed: the defines are hoisted into what_defines.v (first unit).
module e203_exu_regfile(
  input  [`E203_RFIDX_WIDTH-1:0] read_src1_idx,
  input  [`E203_RFIDX_WIDTH-1:0] read_src2_idx,
  output [`E203_XLEN-1:0] read_src1_dat,
  output [`E203_XLEN-1:0] read_src2_dat,

  input  wbck_dest_wen,
  input  [`E203_RFIDX_WIDTH-1:0] wbck_dest_idx,
  input  [`E203_XLEN-1:0] wbck_dest_dat,

  output [`E203_XLEN-1:0] x1_r,

  input  test_mode,
  input  clk,
  input  rst_n
  );

  wire [`E203_XLEN-1:0] rf_r [`E203_RFREG_NUM-1:0];

  // WHAT DEMO PATCH: storage lives in soc_tb.cpu.cpuregs (see the
  // banner above). x0 is constant zero, exactly as upstream.
  genvar i;
  generate
      for (i=0; i<`E203_RFREG_NUM; i=i+1) begin:regfile
        if(i==0) begin: rf0
            assign rf_r[i] = `E203_XLEN'b0;
        end
        else begin: rfno0
            assign rf_r[i] = soc_tb.cpu.cpuregs[i];
        end
      end
  endgenerate

  assign read_src1_dat = rf_r[read_src1_idx];
  assign read_src2_dat = rf_r[read_src2_idx];

  assign x1_r = rf_r[1];

endmodule
