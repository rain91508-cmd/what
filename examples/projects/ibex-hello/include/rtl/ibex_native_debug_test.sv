// Native Ibex Debug smoke test for Verilator. This drives the core's direct
// debug request and ROM interface; it does not emulate WHAT's WASM/VPI host.
module ibex_native_debug_test;
  localparam logic [31:0] DCSR_STEP_SET   = 32'h7b026073;
  localparam logic [31:0] DCSR_STEP_CLEAR = 32'h7b027073;
  localparam logic [31:0] DRET            = 32'h7b200073;
  localparam logic [31:0] ROM_LOOP        = 32'h0000006f;

  soc_tb dut();
  integer i, timeout;

  initial begin
    for (i = 0; i < 64; i = i + 1) dut.rom[i] = ROM_LOOP;
    wait (dut.resetn === 1'b1);
    if (dut.memory[32] !== 32'h01100293) $fatal(1, "firmware image not at reset PC");

    // Request halt at the first firmware instruction.
    dut.dbg_vpi_halt_r = 1'b1;
    timeout = 0;
    while (!dut.dbg_debug_mode && timeout < 100) begin
      @(posedge dut.clk);
      timeout = timeout + 1;
    end
    if (!dut.dbg_debug_mode) $fatal(1, "halt request did not enter debug mode");
    #1;
    if (dut.dbg_dcsr_cause !== 3) $fatal(1, "halt cause=%0d", dut.dbg_dcsr_cause);
    if (dut.dbg_dpc !== 32'h80) $fatal(1, "halt DPC=%08x", dut.dbg_dpc);
    if (dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5] !== 0)
      $fatal(1, "x5 before step=%08x", dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5]);

    // Multiple set-bit instructions tolerate the current debug fetch slot.
    // The final DRET returns to firmware with DCSR.step armed.
    dut.rom[0] = DCSR_STEP_SET;
    dut.rom[1] = DCSR_STEP_SET;
    dut.rom[2] = DCSR_STEP_SET;
    dut.rom[3] = DCSR_STEP_SET;
    dut.rom[4] = DRET;
    dut.dbg_vpi_halt_r = 1'b0;

    timeout = 0;
    while (dut.dbg_debug_mode && timeout < 100) begin
      @(posedge dut.clk);
      timeout = timeout + 1;
    end
    if (dut.dbg_debug_mode) $fatal(1, "DRET did not leave debug mode");
    // The step exception vector is 0x40000008; park in that ROM slot.
    dut.rom[2] = ROM_LOOP;
    timeout = 0;
    while (!dut.dbg_debug_mode && timeout < 100) begin
      @(posedge dut.clk);
      timeout = timeout + 1;
    end
    if (!dut.dbg_debug_mode) $fatal(1, "single-step did not re-enter debug mode");
    #1;
    if (dut.dbg_dcsr_cause !== 4) $fatal(1, "step cause=%0d", dut.dbg_dcsr_cause);
    if (dut.dbg_dpc !== 32'h84) $fatal(1, "step DPC=%08x", dut.dbg_dpc);
    if (!dut.dbg_dcsr[2]) $fatal(1, "DCSR.step is clear after step");
    if (dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5] !== 32'd17)
      $fatal(1, "x5 after step=%08x", dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5]);

    // Clear step in the debug ROM and DRET to verify ordinary resume.
    dut.rom[2] = DCSR_STEP_CLEAR;
    dut.rom[3] = DCSR_STEP_CLEAR;
    dut.rom[4] = DRET;
    timeout = 0;
    while (dut.dbg_debug_mode && timeout < 100) begin
      @(posedge dut.clk);
      timeout = timeout + 1;
    end
    if (dut.dbg_debug_mode) $fatal(1, "resume DRET did not leave debug mode");
    repeat (10) @(posedge dut.clk);
    #1;
    if (dut.dbg_debug_mode) $fatal(1, "debug mode re-entered on normal resume");
    if (dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5] !== 32'd18)
      $fatal(1, "x5 after resume=%08x", dut.cpu.gen_regfile_ff.register_file_i.g_plain_rf.rf_reg_q[5]);

    $display("IBEX_NATIVE_DEBUG_PASS halt=1 step=1 resume=1 dpc=00000084 x5=00000012");
    $finish;
  end
endmodule
