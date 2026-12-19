# Digital clock demo: preserve the original RTL Compile/Simulate flow,
# and add synthesis plus gate-level compile/simulation toolbar targets.
.PHONY: all compile sim synth-gates compile-gates sim-gates

all: compile

compile: build/design.kdb build/sim.vvp

build/design.kdb: src/digital_clock.v include/testbench/tb_digital_clock.v
	mkdir -p build
	iverilog -g2005 -t kdb -s tb_digital_clock -o $@ src/digital_clock.v include/testbench/tb_digital_clock.v

build/sim.vvp: src/digital_clock.v include/testbench/tb_digital_clock.v
	mkdir -p build
	iverilog -g2005 -s tb_digital_clock -o $@ src/digital_clock.v include/testbench/tb_digital_clock.v

sim: build/sim.vvp
	vvp build/sim.vvp

synth-gates: build/synth-gates.v

build/synth-gates.v: synth-gates.ys src/digital_clock.v include/synth-gates/cmos_cells.lib include/synth-gates/cmos_cells.v
	mkdir -p build
	yosys -s synth-gates.ys

compile-gates: build/gates.kdb build/gates.vvp

build/gates.kdb: build/synth-gates.v include/testbench/tb_digital_clock.v include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2005 -t kdb -s tb_digital_clock -o $@ build/synth-gates.v include/synth-gates/cmos_cells.v include/testbench/tb_digital_clock.v

build/gates.vvp: build/synth-gates.v include/testbench/tb_digital_clock.v include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2005 -s tb_digital_clock -o $@ build/synth-gates.v include/synth-gates/cmos_cells.v include/testbench/tb_digital_clock.v

sim-gates: build/gates.vvp
	vvp build/gates.vvp
