/*====================================================================|
 | WHAT DEMO, SYNTHESIS VARIANT of e203_exu_regfile (see
 | src/e203_exu_regfile.v for the functional-simulation patch).
 |
 | Same module name and ports as the other two versions of this
 | file, but the storage is local to the module, as upstream had
 | it: nothing here references soc_tb.cpu.cpuregs, so the file
 | can cross a synthesis front end. The synth-gates.ys script
 | reads THIS file instead of src/e203_exu_regfile.v; the
 | functional Makefile never reads it. Only one definition of
 | e203_exu_regfile is ever compiled into a given build.
 |
 | Two deliberate differences from upstream's flop storage:
 |   - The array is cleared by rst_n, with x2 (the stack
 |     pointer) initialised to 0x0002_0000, the top of the
 |     demo's 128 KiB RAM. Upstream's flops are uninitialised
 |     and the real SoC's boot code sets the stack pointer;
 |     this demo has no boot code -- in the functional build
 |     the e203_dbg_wrap initial block plays that role, and a
 |     gate-level netlist has no initial block to inherit, so
 |     the reset does it (the role PicoRV32's STACKADDR
 |     parameter plays in picorv32-hello, which also takes
 |     effect at reset).
 |   - x0 is held at zero by the write guard, exactly as
 |     upstream's generate loop arranged.
 |====================================================================*/

// [WHAT] The defines come from src/what_defines.v, read before
// this file in synth-gates.ys (same arrangement as the
// functional build's first compilation unit).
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

  reg [`E203_XLEN-1:0] rf_r [0:`E203_RFREG_NUM-1];

  integer i;
  always @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      for (i = 0; i < `E203_RFREG_NUM; i = i + 1)
        rf_r[i] <= `E203_XLEN'b0;
      // Stack pointer at the top of the 128 KiB RAM (see the
      // banner). Assigned after the loop so it wins over the
      // loop's clear of the same entry.
      rf_r[2] <= 32'h0002_0000;
    end else if (wbck_dest_wen && (wbck_dest_idx != `E203_RFIDX_WIDTH'b0)) begin
      rf_r[wbck_dest_idx] <= wbck_dest_dat;
    end
  end

  assign read_src1_dat = rf_r[read_src1_idx];
  assign read_src2_dat = rf_r[read_src2_idx];

  assign x1_r = rf_r[1];

endmodule
