`include "logic_mode.vh"

module meta_top(
    input logic a,
    input logic b,
    output logic y
);
`ifdef USE_NAND
    assign y = ~(a & b);
`else
    assign y = a | b;
`endif
endmodule
