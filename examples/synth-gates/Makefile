# WHAT runs this recipe asynchronously in a dedicated YoWASP/Yosys worker.
# The project manifest supplies the ordered source list, top, language,
# defines and include directories. Keep these files at the project root.
.PHONY: all compile synth-gates

# Preserve the normal Compile button behavior for this example project.
all: compile

compile:
	iverilog -g2005 -t kdb -s comb_top -o build/design.kdb src/comb.v
	iverilog -g2005 -s comb_top -o build/sim.vvp src/comb.v

synth-gates:
	__what_yosys_synth_gates cmos_cells.lib cmos_cells.v
