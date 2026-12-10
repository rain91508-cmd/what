`timescale 1ns/1ps
module tb;
  reg clk = 0, rst = 1;
  wire [3:0] count;
  smoke_design dut(.clk(clk), .rst(rst), .count(count));
  always #5 clk = ~clk;
  initial begin
    $dumpfile("smoke.fst");
    $dumpvars(0, tb);
    #20 rst = 0;
    #100 $display("SMOKE count=%0d", count);
    $finish;
  end
endmodule
