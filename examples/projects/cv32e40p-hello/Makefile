# CV32E40P WHAT demo. Core RTL is OpenHW Group Solderpad licensed;
# see src/core/LICENSE. The project glue is MIT-style example code.
TOP := soc_tb
CORE := src/core
RTL := src/rtl/soc_tb.sv
CORE_SRCS := $(CORE)/cv32e40p_sim_clock_gate.sv $(CORE)/include/cv32e40p_apu_core_pkg.sv $(CORE)/include/cv32e40p_fpu_pkg.sv $(CORE)/include/cv32e40p_pkg.sv \
 $(CORE)/cv32e40p_if_stage.sv $(CORE)/cv32e40p_cs_registers.sv $(CORE)/cv32e40p_register_file_ff.sv \
 $(CORE)/cv32e40p_load_store_unit.sv $(CORE)/cv32e40p_id_stage.sv $(CORE)/cv32e40p_aligner.sv \
 $(CORE)/cv32e40p_decoder.sv $(CORE)/cv32e40p_compressed_decoder.sv $(CORE)/cv32e40p_fifo.sv \
 $(CORE)/cv32e40p_prefetch_buffer.sv $(CORE)/cv32e40p_hwloop_regs.sv $(CORE)/cv32e40p_mult.sv \
 $(CORE)/cv32e40p_int_controller.sv $(CORE)/cv32e40p_ex_stage.sv $(CORE)/cv32e40p_alu_div.sv \
 $(CORE)/cv32e40p_alu.sv $(CORE)/cv32e40p_ff_one.sv $(CORE)/cv32e40p_popcnt.sv $(CORE)/cv32e40p_apu_disp.sv \
 $(CORE)/cv32e40p_controller.sv $(CORE)/cv32e40p_obi_interface.sv $(CORE)/cv32e40p_prefetch_controller.sv \
 $(CORE)/cv32e40p_sleep_unit.sv $(CORE)/cv32e40p_core.sv $(CORE)/cv32e40p_top.sv
VFLAGS := -g2012 -I$(CORE)/include -s $(TOP)
VERILATOR_NATIVE_DIR := build/verilator-native-debug
VERILATOR_NATIVE_TOP := cv32e40p_native_debug_tb
VERILATOR_NATIVE_TB := tests/cv32e40p_native_debug_tb.sv
VERILATOR_NATIVE_FLAGS := --binary --timing --top-module $(VERILATOR_NATIVE_TOP) --Mdir $(VERILATOR_NATIVE_DIR) -I$(CORE)/include -Wno-fatal -Wno-BLKANDNBLK -Wno-UNOPTFLAT

.PHONY: all compile sim native-debug clean synth-gates compile-gates sim-gates
all: build/sim.vvp build/firmware.hex build/hello.elf
compile: all

build/hello.elf: include/firmware/start.S include/firmware/hello.c include/firmware/link.ld
	mkdir -p build
	riscv64-unknown-elf-gcc -march=rv32imc -mabi=ilp32 -nostdlib -nostartfiles -ffreestanding -O0 -g -Wl,--build-id=none -T include/firmware/link.ld include/firmware/start.S include/firmware/hello.c -o $@

build/firmware.hex: build/hello.elf
	mkdir -p build
	riscv64-unknown-elf-objcopy -O ihex --change-addresses=-0x0 build/hello.elf $@.ihex
	python3 tools/ihex_to_words.py $@.ihex $@

build/sim.vvp: $(CORE_SRCS) $(RTL)
	mkdir -p build
	iverilog $(VFLAGS) -o $@ $(CORE_SRCS) $(RTL)

sim: build/sim.vvp build/firmware.hex
		vvp build/sim.vvp +firmware=build/firmware.hex +timeout_cycles=200000

# Native Verilator debug smoke test. The warning suppressions are limited to
# known upstream CV32E40P constructs; no WHAT WASM/VPI parity is claimed here.
native-debug: build/hello.elf build/firmware.hex $(CORE_SRCS) $(RTL) $(VERILATOR_NATIVE_TB)
		mkdir -p build
		verilator $(VERILATOR_NATIVE_FLAGS) $(CORE_SRCS) $(RTL) $(VERILATOR_NATIVE_TB)
		$(VERILATOR_NATIVE_DIR)/V$(VERILATOR_NATIVE_TOP) +firmware=build/firmware.hex +timeout_cycles=10000

build/synth-gates.v: synth-gates.ys $(CORE_SRCS) include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib
	mkdir -p build
	@if ! command -v yosys >/dev/null 2>&1; then echo "Yosys unavailable: cannot build the CMOS-mapped gate netlist" >&2; exit 2; fi
	yosys -s synth-gates.ys
synth-gates: build/synth-gates.v

# A synthesized CV32E40P netlist still needs a gate-level harness and a
# simulator supporting the mapped cell library; neither is claimed by this
# draft.  Fail explicitly instead of reporting a false gate result.
compile-gates:
	@echo "Gate compile unavailable: no CV32E40P gate-level testbench is bundled" >&2
	@exit 2
sim-gates: compile-gates
clean:
	rm -rf build
