// Synthesis wrapper for the PicoRV32 used by the SoC demo.
// Parameters match the existing soc_tb configuration; unused interfaces
// are tied off so Yosys can synthesize this focused RTL top.
module picorv32_gate_top (
    input wire clk,
    input wire resetn,
    output wire trap,
    output wire mem_valid,
    output wire mem_instr,
    input wire mem_ready,
    output wire [31:0] mem_addr,
    output wire [31:0] mem_wdata,
    output wire [3:0] mem_wstrb,
    input wire [31:0] mem_rdata
);
    picorv32 #(
        .ENABLE_MUL(1),
        .ENABLE_DIV(1),
        .COMPRESSED_ISA(0),
        .CATCH_ILLINSN(1),
        .PROGADDR_RESET(32'h00000000),
        .STACKADDR(32'h00020000)
    ) cpu (
        .clk(clk),
        .resetn(resetn),
        .trap(trap),
        .mem_valid(mem_valid),
        .mem_instr(mem_instr),
        .mem_ready(mem_ready),
        .mem_addr(mem_addr),
        .mem_wdata(mem_wdata),
        .mem_wstrb(mem_wstrb),
        .mem_rdata(mem_rdata),
        .pcpi_wr(1'b0),
        .pcpi_rd(32'b0),
        .pcpi_wait(1'b0),
        .pcpi_ready(1'b0),
        .irq(32'b0),
        .dbg_halt_req(1'b0)
    );
endmodule
