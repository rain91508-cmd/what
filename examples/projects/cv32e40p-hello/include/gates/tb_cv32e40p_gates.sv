`timescale 1ns/1ps
module tb_cv32e40p_gates;
 reg clk=0,rst_n=1; always #5 clk=~clk;
 wire ir,dr,dwe; wire [31:0] ia,da,dwd; wire [3:0] dbe; reg iv=0,dv=0; reg [31:0] id=0,dd=0; wire ig=ir,dg=dr;
 reg [31:0] mem[0:32767]; integer cycles,i; reg [1023:0] fw; reg loaded;
 cv32e40p_gate_top dut(.clk_i(clk),.rst_ni(rst_n),.instr_req_o(ir),.instr_addr_o(ia),.instr_gnt_i(ig),.instr_rvalid_i(iv),.instr_rdata_i(id),.data_req_o(dr),.data_we_o(dwe),.data_be_o(dbe),.data_addr_o(da),.data_wdata_o(dwd),.data_gnt_i(dg),.data_rvalid_i(dv),.data_rdata_i(dd));
 initial begin loaded=0; if(!$value$plusargs("firmware=%s",fw)) begin $display("ERROR: use +firmware=PATH"); $fatal(1); end $readmemh(fw,mem); loaded=1; #1; rst_n=0; #49; rst_n=1; end
 always @(posedge clk) begin iv<=ir; dv<=dr; id<= (ia<32'h20000)?mem[ia[16:2]]:32'h00000013; dd<= (da<32'h20000)?mem[da[16:2]]:32'b0; if(dr&&dwe&&da<32'h20000) begin if(dbe[0])mem[da[16:2]][7:0]<=dwd[7:0]; if(dbe[1])mem[da[16:2]][15:8]<=dwd[15:8]; if(dbe[2])mem[da[16:2]][23:16]<=dwd[23:16]; if(dbe[3])mem[da[16:2]][31:24]<=dwd[31:24]; end if(dr&&dwe&&da==32'h10000000&&dbe[0]) $write("%c",dwd[7:0]); if(dr&&dwe&&da==32'h20000000) begin $display("\nDONE: program signalled completion"); $finish; end if(rst_n) begin cycles=cycles+1; if(cycles>200000) begin $display("ERROR: gate simulation timeout"); $fatal(1); end end end
 initial cycles=0;
endmodule
