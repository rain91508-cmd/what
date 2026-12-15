// WHAT Tier A generic SoC wrapper: PicoRV32 (phase 2).
// Contract ports (docs/verilator-backend.md): clk/rst in,
// uart_valid/uart_data/done out. Memory map matches the picorv32-hello
// demo: RAM at 0 (WHAT_RAM_SIZE, default 128 KiB, firmware.hex loaded
// with $readmemh from the sim preopen at run time), UART write-only at
// 0x1000_0000, done register at 0x2000_0000. Firmware is seeded per run,
// so firmware-only changes never invalidate the compiled model.
`ifndef WHAT_RAM_SIZE
 `define WHAT_RAM_SIZE 131072
`endif
module soc (
  input  logic       clk,
  input  logic       rst,
  output logic       uart_valid,
  output logic [7:0] uart_data,
  output logic       done
);
  wire        trap;
  wire        mem_valid;
  wire        mem_instr;
  reg         mem_ready;
  wire [31:0] mem_addr;
  wire [31:0] mem_wdata;
  wire [3:0]  mem_wstrb;
  reg  [31:0] mem_rdata;

  picorv32 #(
    .ENABLE_MUL(1),
    .ENABLE_DIV(1),
    .COMPRESSED_ISA(0),
    .CATCH_ILLINSN(1),
    .PROGADDR_RESET(32'h0000_0000),
    .STACKADDR(`WHAT_RAM_SIZE)
  ) cpu (
    .clk(clk),
    .resetn(~rst),
    .trap(trap),
    .mem_valid(mem_valid),
    .mem_instr(mem_instr),
    .mem_ready(mem_ready),
    .mem_addr(mem_addr),
    .mem_wdata(mem_wdata),
    .mem_wstrb(mem_wstrb),
    .mem_rdata(mem_rdata),
    .dbg_halt_req(1'b0)
  );

  localparam int RAM_WORDS = `WHAT_RAM_SIZE / 4;
  localparam int RAM_AW = $clog2(RAM_WORDS);
  reg [31:0] memory [0:RAM_WORDS-1];
  initial begin
    $readmemh("firmware.hex", memory);
  end

  always @(posedge clk) begin
    mem_ready  <= 1'b0;
    uart_valid <= 1'b0;
    if (rst) begin
      done <= 1'b0;
    end else if (trap) begin
      $display("CPU TRAP: illegal instruction or misaligned access");
      done <= 1'b1;
    end else if (mem_valid && !mem_ready) begin
      mem_ready <= 1'b1;
      mem_rdata <= 32'h0;
      if (mem_addr < `WHAT_RAM_SIZE) begin
        mem_rdata <= memory[mem_addr[RAM_AW+1:2]];
        if (mem_wstrb[0]) memory[mem_addr[RAM_AW+1:2]][7:0]   <= mem_wdata[7:0];
        if (mem_wstrb[1]) memory[mem_addr[RAM_AW+1:2]][15:8]  <= mem_wdata[15:8];
        if (mem_wstrb[2]) memory[mem_addr[RAM_AW+1:2]][23:16] <= mem_wdata[23:16];
        if (mem_wstrb[3]) memory[mem_addr[RAM_AW+1:2]][31:24] <= mem_wdata[31:24];
      end else if (mem_addr == 32'h1000_0000) begin
        if (mem_wstrb[0]) begin
          uart_valid <= 1'b1;
          uart_data  <= mem_wdata[7:0];
        end
      end else if (mem_addr == 32'h2000_0000) begin
        if (mem_wstrb[0]) done <= 1'b1;
      end
    end
  end
endmodule
