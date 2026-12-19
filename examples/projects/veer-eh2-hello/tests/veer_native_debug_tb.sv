// SPDX-License-Identifier: Apache-2.0
// Native VeeR EH2 Debug regression. DMI transactions traverse the JTAG TAP;
// this validates the core, not the WHAT WASM/VPI host.
`timescale 1ns/1ps
module veer_native_debug_tb;
  localparam logic [31:0] DEBUG_LOOP = 32'h0000006f;
  localparam logic [31:0] DCSR_STEP_SET_COMMAND = 32'h002307b0;

  logic core_clk = 1'b0;
  logic [31:0] x5_at_halt;
  logic [31:0] x5_after_step;
  logic [31:0] x6_at_halt;
  logic [31:0] x6_after_step;
  integer i;
  integer timeout;
  soc_tb dut (
    .core_clk(core_clk),
    .mem_signature_begin(32'b0),
    .mem_signature_end(32'b0)
  );

  always #5 core_clk = ~core_clk;

  task automatic wait_for_halt(input integer limit, input string reason);
    begin
      timeout = 0;
      while (!dut.mpc_debug_halt_ack && timeout < limit) begin
        @(posedge core_clk);
        timeout = timeout + 1;
      end
      if (!dut.mpc_debug_halt_ack) $fatal(1, "%s", reason);
    end
  endtask

  task automatic wait_for_native_halt(input integer limit, input string reason);
    begin
      timeout = 0;
      while ((dut.cpu.veer.dbg.dbg_halted[0] !== 1'b1) && timeout < limit) begin
        @(posedge core_clk);
        timeout = timeout + 1;
      end
      if (dut.cpu.veer.dbg.dbg_halted[0] !== 1'b1) $fatal(1, "%s", reason);
    end
  endtask

  task automatic jtag_cycle(input logic tms_value, input logic tdi_value);
    begin
      force dut.tms = tms_value;
      force dut.tdi = tdi_value;
      #10;
      force dut.tck = 1'b1;
      #10;
      force dut.tck = 1'b0;
    end
  endtask

  task automatic jtag_select_dmi;
    integer bit_index;
    logic [4:0] instruction;
    begin
      instruction = 5'b10001;
      // Run-Test/Idle -> Shift-IR, LSB first, then Update-IR -> Run-Test/Idle.
      jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b0, 1'b0);
      jtag_cycle(1'b0, 1'b0);
      for (bit_index = 0; bit_index < 5; bit_index = bit_index + 1)
        jtag_cycle(bit_index == 4, instruction[bit_index]);
      jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b0, 1'b0);
    end
  endtask

  task automatic dmi_write(input logic [6:0] address, input logic [31:0] data);
    logic [40:0] payload;
    integer bit_index;
    integer wait_count;
    logic write_seen;
    begin
      payload = {address, data, 2'b10};
      // Return the TAP to a known state, then select the DMI data register.
      for (bit_index = 0; bit_index < 5; bit_index = bit_index + 1)
        jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b0, 1'b0);
      jtag_select_dmi();

      // Shift {address[6:0], data[31:0], write-op[1:0]} into the DMI DR.
      jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b0, 1'b0);
      jtag_cycle(1'b0, 1'b0);
      for (bit_index = 0; bit_index < 41; bit_index = bit_index + 1)
        jtag_cycle(bit_index == 40, payload[bit_index]);
      jtag_cycle(1'b1, 1'b0);
      jtag_cycle(1'b0, 1'b0);

      // The DTM synchronizes its write pulse into core_clk before the DM sees it.
      wait_count = 0;
      write_seen = 1'b0;
      while (!write_seen && wait_count < 12) begin
        @(posedge core_clk);
        #1;
        if (dut.cpu.veer.dmi_reg_en && dut.cpu.veer.dmi_reg_wr_en &&
            (dut.cpu.veer.dmi_reg_addr == address)) write_seen = 1'b1;
        wait_count = wait_count + 1;
      end
      if (!write_seen) begin
        $display("VEER_JTAG_DIAG tck=%b tms=%b tdi=%b trst=%b state=%0d ir=%02x sr=%h dr=%h wr_en=%b wr_addr=%02x wr_data=%08x reg_en=%b reg_wr_en=%b core_en=%b core_wr_en=%b", dut.tck, dut.tms, dut.tdi, dut.trstn, dut.cpu.dmi_wrapper.i_jtag_tap.state, dut.cpu.dmi_wrapper.i_jtag_tap.ir, dut.cpu.dmi_wrapper.i_jtag_tap.sr, dut.cpu.dmi_wrapper.i_jtag_tap.dr, dut.cpu.dmi_wrapper.i_jtag_tap.wr_en, dut.cpu.dmi_wrapper.i_jtag_tap.wr_addr, dut.cpu.dmi_wrapper.i_jtag_tap.wr_data, dut.cpu.dmi_reg_en, dut.cpu.dmi_reg_wr_en, dut.cpu.veer.dmi_reg_en, dut.cpu.veer.dmi_reg_wr_en);
        $fatal(1, "DMI write pulse missing for address %02x", address);
      end
      @(posedge core_clk);
      #1;
      $display("VEER_DMI_WRITE addr=%02x data=%08x rst=%b dbg_rst=%b dmactive=%b dmclk=%b clken=%b dmi_en=%b dmi_wr=%b dmi_addr=%02x dm_wren=%b dm_data=%08x data0=%08x command=%08x abstractcs=%08x state=%0d", address, data, dut.cpu.veer.dbg.rst_l, dut.cpu.veer.dbg.dbg_rst_l, dut.cpu.veer.dbg.dmcontrol_reg[0], dut.cpu.veer.dbg.dbg_free_clk, dut.cpu.veer.dbg.dbg_free_clken, dut.cpu.veer.dmi_reg_en, dut.cpu.veer.dmi_reg_wr_en, dut.cpu.veer.dmi_reg_addr, dut.cpu.veer.dbg.dmcontrol_wren, dut.cpu.veer.dmi_reg_wdata, dut.cpu.veer.dbg.data0_reg, dut.cpu.veer.dbg.command_reg, dut.cpu.veer.dbg.abstractcs_reg, dut.cpu.veer.dbg.dbg_state[0]);
    end
  endtask

  task automatic write_dcsr_step(input logic value);
    begin
      dmi_write(7'h04, value ? 32'h00000004 : 32'h00000000);
      dmi_write(7'h17, DCSR_STEP_SET_COMMAND);
      timeout = 0;
      while ((dut.dbg_dcsr[2] !== value) && timeout < 300) begin
        @(posedge core_clk);
        timeout = timeout + 1;
      end
      if (dut.dbg_dcsr[2] !== value) begin
        $display("VEER_DEBUG_DIAG dmcontrol=%08x dmactive=%b dmreset=%b abstractcs=%08x command=%08x data0=%08x state=%0d execute=%b cmd_valid=%b cmd_addr=%08x cmd_wrdata=%08x cmd_done=%b cmd_fail=%b dcsr=%04x", dut.cpu.veer.dbg.dmcontrol_reg, dut.cpu.veer.dbg.dmcontrol_reg[0], dut.cpu.veer.dbg.dbg_dm_rst_l, dut.cpu.veer.dbg.abstractcs_reg, dut.cpu.veer.dbg.command_reg, dut.cpu.veer.dbg.data0_reg, dut.cpu.veer.dbg.dbg_state[0], dut.cpu.veer.dbg.execute_command, dut.cpu.veer.dbg_cmd_valid, dut.cpu.veer.dbg_cmd_addr, dut.cpu.veer.dbg_cmd_wrdata, dut.cpu.veer.core_dbg_cmd_done, dut.cpu.veer.core_dbg_cmd_fail, dut.cpu.veer.dec.tlu.tlumt[0].tlu.dcsr);
        $fatal(1, "abstract DCSR.step write failed: expected=%b DCSR=%08x", value, dut.dbg_dcsr);
      end
    end
  endtask

  task automatic request_run;
    begin
      @(negedge core_clk);
      dut.resume_flag = 1'b1;
      @(posedge core_clk);
      #1;
      dut.resume_flag = 1'b0;
    end
  endtask

  task automatic request_native_resume;
    begin
      dmi_write(7'h10, 32'h40000001); // resumereq=1, haltreq=0, dmactive=1
    end
  endtask

  initial begin
    // Drive the native JTAG pins directly; the idle DPI stub does not release
    // the TAP reset in this standalone test. Park the debug ROM as a loop.
    #1;
    force dut.tck = 1'b0;
    force dut.tms = 1'b1;
    force dut.tdi = 1'b0;
    force dut.trstn = 1'b1;
    force dut.srstn = 1'b0;
    for (i = 0; i < 64; i = i + 1) dut.rom[i] = DEBUG_LOOP;
    dut.dbg_vpi_halt_r = 1'b0;

    // Hold the core in reset while DMI activates the module and requests a
    // native Debug Module halt. The first reset-vector instruction can retire
    // as the core accepts the request, so the test firmware counts each step.
    wait (dut.porst_l === 1'b1);
    $display("VEER_NATIVE_IMAGE word0=%08x word1=%08x word2=%08x word3=%08x", dut.memory[0], dut.memory[1], dut.memory[2], dut.memory[3]);
    if ((dut.memory[0] !== 32'h00128293) || (dut.memory[1] !== 32'h00128293) ||
        (dut.memory[2] !== 32'h00130313) || (dut.memory[3] !== 32'hffdff06f))
      $fatal(1, "unexpected native-debug firmware image");
    dmi_write(7'h10, 32'h00000001); // dmactive
    if (dut.cpu.veer.dbg.dmcontrol_reg[0] !== 1'b1)
      $fatal(1, "dmactive DMI write did not latch; dbg_rst_l=%b", dut.cpu.veer.dbg.dbg_rst_l);
    dmi_write(7'h10, 32'h80000001); // haltreq + dmactive
    if (dut.cpu.veer.dbg.dmcontrol_reg[31] !== 1'b1)
      $fatal(1, "native haltreq DMI write did not latch");

    force dut.srstn = 1'b1;
    wait (dut.rst_l === 1'b1);
    wait_for_native_halt(300, "native Debug Module halt request did not halt the core");
    #1;
    $display("VEER_NATIVE_HALT dpc=%08x pc=%08x x5=%08x x6=%08x mpc_only=%b dm_state=%0d",
             dut.dbg_dpc, dut.dbg_pc,
             dut.cpu.veer.dec.arf[0].arf.gpr[5].gprff.genblock.dff.dout,
             dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout,
             dut.cpu.veer.dec_tlu_mpc_halted_only[0], dut.cpu.veer.dbg.dbg_state[0]);
    if (!dut.dbg_debug_mode) $fatal(1, "core did not enter Debug mode");
    if (dut.dbg_dcsr_cause !== 3) $fatal(1, "halt cause=%0d", dut.dbg_dcsr_cause);
    if (dut.dbg_dpc !== 32'h00000008) $fatal(1, "halt DPC=%08x", dut.dbg_dpc);
    x5_at_halt = dut.cpu.veer.dec.arf[0].arf.gpr[5].gprff.genblock.dff.dout;
    x6_at_halt = dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout;
    if (x5_at_halt !== 32'd2)
      $fatal(1, "halt GPR state mismatch: x5=%08x x6=%08x", x5_at_halt, x6_at_halt);

    // Write DCSR.step through the native abstract-command path while halted.
    dmi_write(7'h16, 32'h00000700); // clear any prior cmderr bits (W1C)
    write_dcsr_step(1'b1);
    request_native_resume();

    timeout = 0;
    while (!((dut.dbg_dcsr_cause === 4) && (dut.dbg_dpc === 32'h0000000c)) && timeout < 500) begin
      @(posedge core_clk);
      timeout = timeout + 1;
    end
    if (!((dut.dbg_dcsr_cause === 4) && (dut.dbg_dpc === 32'h0000000c)))
      $fatal(1, "single-step timeout: cause=%0d DPC=%08x DCSR=%08x", dut.dbg_dcsr_cause, dut.dbg_dpc, dut.dbg_dcsr);
    x5_after_step = dut.cpu.veer.dec.arf[0].arf.gpr[5].gprff.genblock.dff.dout;
    x6_after_step = dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout;
    if ((x5_after_step !== x5_at_halt) || (x6_after_step !== (x6_at_halt + 32'd1)))
      $fatal(1, "single-step GPR state mismatch: x5 halt/step=%08x/%08x x6 halt/step=%08x/%08x", x5_at_halt, x5_after_step, x6_at_halt, x6_after_step);

    write_dcsr_step(1'b0);
    request_native_resume();
    timeout = 0;
    while ((dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout === x6_after_step) && timeout < 500) begin
      @(posedge core_clk);
      timeout = timeout + 1;
    end
    if ((dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout === x6_after_step) ||
        (dut.cpu.veer.dec.arf[0].arf.gpr[5].gprff.genblock.dff.dout !== x5_after_step))
      $fatal(1, "normal resume GPR state mismatch: x5=%08x expected=%08x x6=%08x step=%08x", dut.cpu.veer.dec.arf[0].arf.gpr[5].gprff.genblock.dff.dout, x5_after_step, dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout, x6_after_step);

    // Also smoke-test the host-facing MPC halt/resume path independently of
    // the native DMI halt/resume sequence above.
    dut.dbg_vpi_halt_r = 1'b1;
    wait_for_halt(300, "external MPC halt request did not receive native halt ack");
    dut.dbg_vpi_halt_r = 1'b0;
    request_run();
    timeout = 0;
    while (dut.dbg_debug_mode && timeout < 300) begin
      @(posedge core_clk);
      timeout = timeout + 1;
    end
    if (dut.dbg_debug_mode) $fatal(1, "external MPC resume did not leave Debug mode");

    $display("VEER_NATIVE_DEBUG_PASS native_dm_halt=1 step=1 native_resume=1 external_mpc_halt=1 external_mpc_resume=1 halt_dpc=00000008 step_dpc=0000000c x5_halt=%08x x5_step=%08x x6_halt=%08x x6_step=%08x x6_resume=%08x", x5_at_halt, x5_after_step, x6_at_halt, x6_after_step, dut.cpu.veer.dec.arf[0].arf.gpr[6].gprff.genblock.dff.dout);
    $finish;
  end
endmodule
