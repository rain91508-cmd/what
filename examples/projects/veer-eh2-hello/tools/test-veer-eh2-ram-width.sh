#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
tmp="$(mktemp -d "${TMPDIR:-/tmp}/veer-ram-width.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
python3 - "$tmp" synth/veer-eh2-converted-core.v <<'PY'
from pathlib import Path
import re,sys
out=Path(sys.argv[1]); s=Path(sys.argv[2]).read_text()
# Extract the reusable lane module and partitioned target.
m1=re.search(r'^module eh2_ram_be_width_bank \(.*?^endmodule\n',s,re.M|re.S); assert m1
m2=re.search(r'^module ram_be_512x284 \(.*?^endmodule\n',s,re.M|re.S); assert m2
part=m1.group(0)+'\n'+m2.group(0)
old='''module ram_be_512x284_ref (ADR,D,WEM,Q,WE,ME,CLK,TEST1,RME,RM,LS,DS,SD,TEST_RNM,BC1,BC2,ROP);\ninput wire [8:0] ADR; input wire [283:0] D; input wire [283:0] WEM; output reg [283:0] Q; input wire WE, ME, CLK, TEST1, LS, DS, SD, TEST_RNM, BC1, BC2; input wire RME; input wire [3:0] RM; output wire ROP; reg [283:0] ram_core [511:0];\nalways @(posedge CLK) begin if (ME && WE) begin ram_core[ADR] <= (D & WEM) | (~WEM & ram_core[ADR]); Q <= 1'sbx; end if (ME && ~WE) Q <= ram_core[ADR]; end\nassign ROP = ME; endmodule\n'''
# Include only the two target models; avoid compiling the whole converted core.
out.joinpath('models.v').write_text(old+'\n'+part.replace('module ram_be_512x284 (','module ram_be_512x284_part (',1))
PY
cat > "$tmp/tb.sv" <<'SV'
module tb;
reg [8:0] adr; reg [283:0] d,wem; reg we,me,clk; wire [283:0] q0,q1; wire rop0,rop1;
ram_be_512x284_ref a(adr,d,wem,q0,we,me,clk,0,0,0,0,0,0,0,0,0,rop0);
ram_be_512x284_part b(adr,d,wem,q1,we,me,clk,0,0,0,0,0,0,0,0,0,rop1);
integer i; reg [8:0] addrs [0:7];
task check; begin #1; if ((q0 !== q1) || (rop0 !== rop1)) begin $display("MISMATCH t=%0t adr=%b we=%b me=%b wem=%b q0=%h q1=%h rop=%b/%b",$time,adr,we,me,wem,q0,q1,rop0,rop1); $fatal; end end endtask
initial begin clk=0; adr=0; d=0; wem=0; we=0; me=0; addrs[0]=0; addrs[1]=1; addrs[2]=9'h1ff; addrs[3]=9'h100; addrs[4]=9'h0; addrs[5]=9'h1ff; addrs[6]=9'h055; addrs[7]=9'h1aa;
for(i=0;i<80;i=i+1) begin
  adr = (i<8) ? addrs[i] : $urandom; d={$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom}; wem={$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom,$urandom}; we=$urandom; me=$urandom; #1; clk=1; #1; check; clk=0; #1; check;
end
// Cross-lane and X controls/address cases.
adr=9'h000; d={284{1'b1}}; wem=284'h5555555555555555555555555555555555555555555555555555555555555555; we=1; me=1; #1; clk=1; #1; check; clk=0; #1;
adr=9'h1ff; d={284{1'b0}}; wem={284{1'bx}}; we=1; me=1; #1; clk=1; #1; check; clk=0; #1;
adr=9'bx; d=0; wem=0; we=0; me=1; #1; clk=1; #1; check; clk=0; #1;
adr=9'h055; we=0; me=0; #1; clk=1; #1; check; clk=0; #1;
$display("ram width partition equivalence PASS"); $finish; end
endmodule
SV
iverilog -g2012 -o "$tmp/a.out" "$tmp/models.v" "$tmp/tb.sv"
vvp "$tmp/a.out"
