# Keep the ordinary Compile button behavior for this example project.
.PHONY: all compile synth-gates

all: compile

compile:
	iverilog -g2005 -t kdb -s comb_top -o build/design.kdb src/comb.v
	iverilog -g2005 -s comb_top -o build/sim.vvp src/comb.v

synth-gates:
	mkdir -p build
	yosys -s synth-gates.ys
