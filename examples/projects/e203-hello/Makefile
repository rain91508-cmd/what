# e203-hello -- Nuclei E203 Hummingbird v2 in WHAT, picorv32-hello
# style: Icarus flow (KDB + vvp + tcc32 firmware), one testbench
# (src/soc_tb.v) serving both Simulate and Debug.
TOP  = soc_tb
VSRC = src/what_defines.v src/soc_tb.v src/e203_dbg_wrap.v src/e203_exu_regfile.v src/e203_biu.v src/e203_clk_ctrl.v src/e203_clkgate.v src/e203_core.v src/e203_cpu.v src/e203_cpu_top.v src/e203_dtcm_ctrl.v src/e203_dtcm_ram.v src/e203_extend_csr.v src/e203_exu.v src/e203_exu_alu.v src/e203_exu_alu_bjp.v src/e203_exu_alu_csrctrl.v src/e203_exu_alu_dpath.v src/e203_exu_alu_lsuagu.v src/e203_exu_alu_muldiv.v src/e203_exu_alu_rglr.v src/e203_exu_branchslv.v src/e203_exu_commit.v src/e203_exu_csr.v src/e203_exu_decode.v src/e203_exu_disp.v src/e203_exu_excp.v src/e203_exu_longpwbck.v src/e203_exu_nice.v src/e203_exu_oitf.v src/e203_exu_wbck.v src/e203_ifu.v src/e203_ifu_ifetch.v src/e203_ifu_ift2icb.v src/e203_ifu_litebpu.v src/e203_ifu_minidec.v src/e203_irq_sync.v src/e203_itcm_ctrl.v src/e203_itcm_ram.v src/e203_lsu.v src/e203_lsu_ctrl.v src/e203_reset_ctrl.v src/e203_srams.v src/e203_subsys_nice_core.v src/sirv_1cyc_sram_ctrl.v src/sirv_debug_csr.v src/sirv_gnrl_bufs.v src/sirv_gnrl_dffs.v src/sirv_gnrl_icbs.v src/sirv_gnrl_ram.v src/sirv_gnrl_xchecker.v src/sirv_sim_ram.v src/sirv_sram_icb_ctrl.v

.PHONY: all compile sim synth-gates compile-gates sim-gates
all: build/design.kdb build/sim.vvp build/firmware.hex

build/firmware.hex: include/firmware/hello.c
	mkdir -p build
	tcc32 -nostdlib -gdwarf include/firmware/hello.c -o build/hello.elf
	elf2hex --size 131072 build/hello.elf $@

build/design.kdb: $(VSRC)
	mkdir -p build
	iverilog -t kdb -o $@ -s $(TOP) -g2005-sv $(VSRC)

build/sim.vvp: $(VSRC)
	mkdir -p build
	iverilog -o $@ -s $(TOP) -g2005-sv $(VSRC)

compile: all

sim: build/sim.vvp build/firmware.hex
	vvp build/sim.vvp +firmware=build/firmware.hex

# Gate-level flow, mirroring picorv32-hello's targets: synth-gates
# runs Yosys on the synthesizable wrapper (src/e203_gate_top.v,
# see synth-gates.ys for the E203 specifics), compile-gates builds
# the netlist against the demo CMOS library plus the vendor's
# behavioural sirv_sim_ram model for the blackboxed ITCM/DTCM
# storage, and sim-gates runs the same firmware on the netlist.
synth-gates: build/synth-gates.v
build/synth-gates.v: synth-gates.ys src/e203_gate_top.v include/gates/e203_exu_regfile_gates.v include/synth-gates/cmos_cells.lib include/synth-gates/cmos_cells.v $(VSRC)
	mkdir -p build
	yosys -s synth-gates.ys
compile-gates: build/gates.kdb build/gates.vvp
build/gates.kdb: build/synth-gates.v include/gates/tb_e203_gates.v include/synth-gates/cmos_cells.v src/sirv_sim_ram.v
	mkdir -p build
	iverilog -g2005 -t kdb -o $@ -s tb_e203_gates build/synth-gates.v include/synth-gates/cmos_cells.v src/sirv_sim_ram.v include/gates/tb_e203_gates.v
build/gates.vvp: build/synth-gates.v include/gates/tb_e203_gates.v include/synth-gates/cmos_cells.v src/sirv_sim_ram.v
	mkdir -p build
	iverilog -g2005 -o $@ -s tb_e203_gates build/synth-gates.v include/synth-gates/cmos_cells.v src/sirv_sim_ram.v include/gates/tb_e203_gates.v
sim-gates: build/gates.vvp build/firmware.hex
	vvp build/gates.vvp +firmware=build/firmware.hex
