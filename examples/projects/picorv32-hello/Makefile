# picorv32-hello — preserve the original C-to-RISC-V RTL flow and add
# gate-level synthesis/compile/simulation targets for the toolbar.
TOP  = soc_tb
VSRC = src/picorv32.v include/rtl/soc_tb.v
.PHONY: all compile sim synth-gates compile-gates sim-gates
all: build/design.kdb build/sim.vvp build/firmware.hex
build/firmware.hex: include/firmware/hello.c
	mkdir -p build
	tcc32 -nostdlib -gdwarf include/firmware/hello.c -o build/hello.elf
	elf2hex --size 131072 build/hello.elf $@
build/design.kdb: $(VSRC)
	mkdir -p build
	iverilog -t kdb -o $@ -s $(TOP) $(VSRC)
build/sim.vvp: $(VSRC)
	mkdir -p build
	iverilog -o $@ -s $(TOP) $(VSRC)
compile: all
sim: build/sim.vvp build/firmware.hex
	vvp build/sim.vvp +firmware=build/firmware.hex
# The standard Yosys script explicitly selects the synthesizable CPU wrapper.
synth-gates: build/synth-gates.v
build/synth-gates.v: synth-gates.ys src/picorv32.v src/picorv32_gate_top.v include/synth-gates/cmos_cells.lib include/synth-gates/cmos_cells.v
	mkdir -p build
	yosys -s synth-gates.ys
compile-gates: build/gates.kdb build/gates.vvp
build/gates.kdb: build/synth-gates.v include/gates/tb_picorv32_gates.v include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2005 -t kdb -o $@ -s tb_picorv32_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_picorv32_gates.v
build/gates.vvp: build/synth-gates.v include/gates/tb_picorv32_gates.v include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2005 -o $@ -s tb_picorv32_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_picorv32_gates.v
sim-gates: build/gates.vvp build/firmware.hex
	vvp build/gates.vvp +firmware=build/firmware.hex
