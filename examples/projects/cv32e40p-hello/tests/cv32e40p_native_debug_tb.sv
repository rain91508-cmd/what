// SPDX-License-Identifier: MIT
// Native CV32E40P debug smoke test.  This is deliberately a Verilator-only
// harness: it drives the core's real debug_req_i path and observes native
// debug state, DPC/PC, and GPR storage through the soc_tb hierarchy.
`timescale 1ns/1ps
module cv32e40p_native_debug_tb;
  localparam logic [31:0] DCSR_STEP_SET   = 32'h7b026073; // csrrsi x0,dcsr,4
  localparam logic [31:0] DCSR_STEP_CLEAR = 32'h7b027073; // csrrci x0,dcsr,4
  localparam logic [31:0] DRET            = 32'h7b200073;
  localparam logic [31:0] DEBUG_LOOP      = 32'h0000006f; // jal x0,0

  soc_tb dut();
  integer i;
  integer timeout;
  integer debug_rom_idx;

  task automatic wait_debug(input logic expected, input integer limit, input string what);
    begin
      timeout = 0;
      while ((dut.dbg_debug_mode !== expected) && (timeout < limit)) begin
        @(posedge dut.clk);
        timeout = timeout + 1;
      end
      if (dut.dbg_debug_mode !== expected)
        $fatal(1, "%s (debug_mode=%b after %0d cycles)", what, dut.dbg_debug_mode, timeout);
    end
  endtask

  initial begin
    // Park every debug-ROM word unless the test explicitly programs it.
    for (i = 0; i < 64; i = i + 1)
      dut.rom[i] = DEBUG_LOOP;

    // Keep the request asserted through reset release so the first debug
    // entry cannot race the first firmware instruction.
    dut.dbg_vpi_halt_r = 1'b1;

    wait (dut.resetn === 1'b1);
    if (dut.memory[0] !== 32'h00020117)
      $fatal(1, "firmware image not loaded at 0x0: %08x", dut.memory[0]);

    // External halt request: this must enter native debug mode and save DPC=0.
    wait_debug(1'b1, 200, "halt request did not enter debug mode");
    #1;
    if (dut.dbg_dcsr[8:6] !== 3)
      $fatal(1, "halt DCSR.cause=%0d expected 3 (halt request)", dut.dbg_dcsr[8:6]);
    if (dut.dbg_dpc !== 32'h00000000)
      $fatal(1, "halt DPC=%08x expected 00000000", dut.dbg_dpc);
    if (dut.cpu.core_i.id_stage_i.register_file_i.cpuregs[2] !== 32'h0)
      $fatal(1, "x2 before step=%08x expected 00000000", dut.cpu.core_i.id_stage_i.register_file_i.cpuregs[2]);

    // The halt vector is the real dm_halt_addr_i (0x40000000).  Set DCSR.step
    // in the debug ROM and return with the architectural DRET instruction.
    debug_rom_idx = (dut.dbg_pc - 32'h40000000) >> 2;
    if ((debug_rom_idx < 0) || (debug_rom_idx > 62))
      $fatal(1, "unexpected debug PC=%08x", dut.dbg_pc);
    $display("CV32E40P_NATIVE_DEBUG_TRACE halt_pc=%08x debug_rom_idx=%0d", dut.dbg_pc, debug_rom_idx);
    // dbg_pc is the currently visible IF PC; the synchronous memory/prefetch
    // path can already be one word ahead, so cover both adjacent entry slots.
    dut.rom[0] = DCSR_STEP_SET;
    dut.rom[1] = DCSR_STEP_SET;
    dut.rom[2] = DRET;
    dut.dbg_vpi_halt_r = 1'b0;
    wait_debug(1'b0, 200, "DRET did not leave debug mode");

    // Single-step must execute exactly the first firmware instruction (auipc x2,
    // 0x20), then re-enter debug mode with DPC at the following instruction.
    // The native debug exception vector is 0x40000000 in this project.
    dut.rom[0] = DEBUG_LOOP;
    wait_debug(1'b1, 200, "single-step did not re-enter debug mode");
    #1;
    if (dut.dbg_dcsr[8:6] !== 4)
      $fatal(1, "step DCSR.cause=%0d expected 4 (single step)", dut.dbg_dcsr[8:6]);
    if (dut.dbg_dpc !== 32'h00000004)
      $fatal(1, "step DPC=%08x expected 00000004", dut.dbg_dpc);
    if (!dut.dbg_dcsr[2])
      $fatal(1, "DCSR.step was not retained after step entry");
    if (dut.cpu.core_i.id_stage_i.register_file_i.cpuregs[2] !== 32'h00020000)
      $fatal(1, "x2 after step=%08x expected 00020000", dut.cpu.core_i.id_stage_i.register_file_i.cpuregs[2]);

    // Clear DCSR.step in debug mode and DRET.  This exercises native DRET resume
    // and verifies that execution is no longer forced back into debug mode.
    dut.rom[0] = DCSR_STEP_CLEAR;
    dut.rom[1] = DCSR_STEP_CLEAR;
    dut.rom[2] = DRET;
    wait_debug(1'b0, 200, "resume DRET did not leave debug mode");
    repeat (8) @(posedge dut.clk);
    #1;
    if (dut.dbg_debug_mode !== 1'b0)
      $fatal(1, "debug mode re-entered after normal resume");
    if (dut.dbg_dcsr[2] !== 1'b0)
      $fatal(1, "DCSR.step remained set after clear");
    if (dut.dbg_pc < 32'h00000004 || dut.dbg_pc >= 32'h00000200)
      $fatal(1, "PC after resume=%08x outside expected firmware range", dut.dbg_pc);

    $display("CV32E40P_NATIVE_DEBUG_PASS halt=1 dret=2 step=1 halt_dpc=00000000 step_dpc=00000004 x2=00020000 step_cleared=1 pc_after_resume=%08x", dut.dbg_pc);
    $finish;
  end
endmodule
