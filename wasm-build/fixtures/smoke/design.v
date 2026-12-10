// Minimal 4-bit counter — smoke fixture for test_what_e2e.mjs.
// (Module name must not be `design`: ivl rejects that with a syntax error.)
module smoke_design(input wire clk, input wire rst, output reg [3:0] count);
  always @(posedge clk) begin
    if (rst) count <= 4'b0;
    else count <= count + 1'b1;
  end
endmodule
