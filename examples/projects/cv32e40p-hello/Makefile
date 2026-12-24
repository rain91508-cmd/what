# CV32E40P WHAT demo: browser Verilator is the default flow.
# Paths below are post-import paths: WHAT materializes manifest files under src/.
.DEFAULT_GOAL := all
TOP := soc
CORE := src/core
WRAPPER := src/rtl/what_soc.sv
CORE_SRCS := $(CORE)/cv32e40p_sim_clock_gate.sv $(CORE)/include/cv32e40p_apu_core_pkg.sv $(CORE)/include/cv32e40p_fpu_pkg.sv $(CORE)/include/cv32e40p_pkg.sv \
 $(CORE)/cv32e40p_if_stage.sv $(CORE)/cv32e40p_cs_registers.sv $(CORE)/cv32e40p_register_file_ff.sv \
 $(CORE)/cv32e40p_load_store_unit.sv $(CORE)/cv32e40p_id_stage.sv $(CORE)/cv32e40p_aligner.sv \
 $(CORE)/cv32e40p_decoder.sv $(CORE)/cv32e40p_compressed_decoder.sv $(CORE)/cv32e40p_fifo.sv \
 $(CORE)/cv32e40p_prefetch_buffer.sv $(CORE)/cv32e40p_hwloop_regs.sv $(CORE)/cv32e40p_mult.sv \
 $(CORE)/cv32e40p_int_controller.sv $(CORE)/cv32e40p_ex_stage.sv $(CORE)/cv32e40p_alu_div.sv \
 $(CORE)/cv32e40p_alu.sv $(CORE)/cv32e40p_ff_one.sv $(CORE)/cv32e40p_popcnt.sv $(CORE)/cv32e40p_apu_disp.sv \
 $(CORE)/cv32e40p_controller.sv $(CORE)/cv32e40p_obi_interface.sv $(CORE)/cv32e40p_prefetch_controller.sv \
 $(CORE)/cv32e40p_sleep_unit.sv $(CORE)/cv32e40p_core.sv $(CORE)/cv32e40p_top.sv
DESIGN := $(CORE_SRCS) $(WRAPPER)
VFLAGS := --top-module $(TOP) -O2 --x-assign fast --x-initial fast -Wno-fatal -Wno-BLKANDNBLK -Wno-UNOPTFLAT -Mdir build/obj -I$(CORE)/include
CXXFLAGS := -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 -DWHAT_TRACE_FST=1 -DWHAT_RESET_CYCLES=10 -DWHAT_TIMEOUT_CYCLES=200000 -include cstdint -Ibuild/obj -Ibuild -Iwhat-verilator/runtime -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
RUNTIME := what-verilator/runtime/verilated.cpp what-verilator/runtime/verilated_threads.cpp what-verilator/runtime/verilated_fst_c.cpp what-verilator/deps/compress_shim.cpp what-verilator/harness/harness.cpp
DEBUG_VFLAGS = $(subst build/obj,build/debug-obj,$(VFLAGS))
DEBUG_CXXFLAGS = $(subst -Ibuild/obj,-Ibuild/debug-obj,$(CXXFLAGS)) -DWHAT_XLEN=32 -DWHAT_RAM_BASE=0x0ull -DWHAT_RAM_SIZE=0x20000ull -DWHAT_ENTRY=0x0ull -DWHAT_ROM_BASE=0x40000000ull -DWHAT_ROM_SIZE=0x1000ull -Wl,--allow-undefined
DEBUG_RUNTIME := $(filter-out what-verilator/harness/harness.cpp,$(RUNTIME)) what-verilator/harness/harness_debug.cpp
.PHONY: all compile sim debug native-debug clean check-synth-inputs synth-gates compile-gates sim-gates

# Keep the conversion dependency list explicit and checked before every gate action.
SYNTH_INPUTS := src/core/vendor/pulp_platform_fpnew/src/fpnew_pkg.sv src/core/include/cv32e40p_apu_core_pkg.sv src/core/include/cv32e40p_fpu_pkg.sv src/core/include/cv32e40p_pkg.sv src/core/cv32e40p_aligner.sv src/core/cv32e40p_alu.sv src/core/cv32e40p_alu_div.sv src/core/cv32e40p_apu_disp.sv src/core/cv32e40p_compressed_decoder.sv src/core/cv32e40p_controller.sv src/core/cv32e40p_core.sv src/core/cv32e40p_cs_registers.sv src/core/cv32e40p_decoder.sv src/core/cv32e40p_ex_stage.sv src/core/cv32e40p_ff_one.sv src/core/cv32e40p_fifo.sv src/core/cv32e40p_fp_wrapper.sv src/core/cv32e40p_hwloop_regs.sv src/core/cv32e40p_id_stage.sv src/core/cv32e40p_if_stage.sv src/core/cv32e40p_int_controller.sv src/core/cv32e40p_load_store_unit.sv src/core/cv32e40p_mult.sv src/core/cv32e40p_obi_interface.sv src/core/cv32e40p_popcnt.sv src/core/cv32e40p_prefetch_buffer.sv src/core/cv32e40p_prefetch_controller.sv src/core/cv32e40p_register_file_ff.sv src/core/cv32e40p_sim_clock_gate.sv src/core/cv32e40p_sleep_unit.sv src/core/cv32e40p_top.sv src/cv32e40p_gate_top.sv tools/sv2v-source-list.txt synth/cv32e40p-gate-rtl.v include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib

check-synth-inputs: $(SYNTH_INPUTS) tools/generated-hashes tools/check-synth-inputs.js
	mkdir -p build
	sha256sum $(SYNTH_INPUTS) > build/generated-hashes
	js tools/check-synth-inputs.js
all: build/design.kdb build/sim.wasm build/firmware.hex
compile: all
build/hello.elf: include/firmware/hello.elf
	mkdir -p build
	cp $< $@
build/firmware.hex: build/hello.elf
	mkdir -p build
	elf2hex --base 0x00000000 --size 131072 $< $@
build/obj/Vsoc.cpp: Makefile $(DESIGN)
	mkdir -p build/obj
	verilator --cc $(VFLAGS) --trace-fst --trace-depth 99 $(DESIGN)
build/design.kdb: Makefile $(DESIGN)
	mkdir -p build/obj
	verilator --json-only $(VFLAGS) $(DESIGN)
	what-kdb --top $(TOP) build/obj/Vsoc.tree.json build/obj/Vsoc.tree.meta.json -o $@
build/what_top.h:
	mkdir -p build
	printf '#pragma once\n#define WHAT_TOP_HEADER "Vsoc.h"\n#define WHAT_TOP_CLASS Vsoc\n#define WHAT_TOP_NAME "soc"\n#include WHAT_TOP_HEADER\n' > $@
build/sim.wasm: build/obj/Vsoc.cpp build/what_top.h
	clang++ $(CXXFLAGS) build/obj/*.cpp $(RUNTIME) -o $@
sim: build/sim.wasm build/firmware.hex
	cp build/firmware.hex firmware.hex
	wasirun build/sim.wasm
	mv wave.fst build/dump.fst
debug: build/sim-debug.wasm
build/debug-obj/Vsoc.cpp: Makefile $(DESIGN)
	mkdir -p build/debug-obj
	verilator --cc $(DEBUG_VFLAGS) --trace-fst --trace-depth 99 $(DESIGN)
build/sim-debug.wasm: build/debug-obj/Vsoc.cpp build/what_top.h
	clang++ $(DEBUG_CXXFLAGS) build/debug-obj/*.cpp $(DEBUG_RUNTIME) -o $@
# Native Verilator regression remains separate from the interactive browser Debug target.
VERILATOR_NATIVE_DIR := build/verilator-native-debug
VERILATOR_NATIVE_TOP := cv32e40p_native_debug_tb
VERILATOR_NATIVE_TB := tests/cv32e40p_native_debug_tb.sv
VERILATOR_NATIVE_FLAGS := --binary --timing --top-module $(VERILATOR_NATIVE_TOP) --Mdir $(VERILATOR_NATIVE_DIR) -I$(CORE)/include -Wno-fatal -Wno-BLKANDNBLK -Wno-UNOPTFLAT
NATIVE_FIRMWARE_HEX := build/native-debug-firmware.hex
NATIVE_OBJCOPY ?= riscv64-unknown-elf-objcopy
$(NATIVE_FIRMWARE_HEX): build/hello.elf tools/ihex_to_words.py
	mkdir -p build
	$(NATIVE_OBJCOPY) -O ihex $< $@.ihex
	python3 tools/ihex_to_words.py $@.ihex $@
	rm -f $@.ihex
native-debug: build/hello.elf $(NATIVE_FIRMWARE_HEX) $(CORE_SRCS) src/rtl/soc_tb.sv $(VERILATOR_NATIVE_TB)
	verilator $(VERILATOR_NATIVE_FLAGS) $(CORE_SRCS) src/rtl/soc_tb.sv $(VERILATOR_NATIVE_TB)
	$(VERILATOR_NATIVE_DIR)/V$(VERILATOR_NATIVE_TOP) +firmware=$(NATIVE_FIRMWARE_HEX) +timeout_cycles=10000
build/synth-gates.v: $(SYNTH_INPUTS) tools/generated-hashes tools/check-synth-inputs.js synth-gates.ys
	mkdir -p build
	sha256sum $(SYNTH_INPUTS) > build/generated-hashes
	js tools/check-synth-inputs.js
	yosys -s synth-gates.ys
synth-gates: check-synth-inputs build/synth-gates.v
build/gates.kdb: build/synth-gates.v include/gates/tb_cv32e40p_gates.sv include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2012 -t kdb -o $@ -s tb_cv32e40p_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_cv32e40p_gates.sv
build/gates.vvp: build/synth-gates.v include/gates/tb_cv32e40p_gates.sv include/synth-gates/cmos_cells.v
	mkdir -p build
	iverilog -g2012 -o $@ -s tb_cv32e40p_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_cv32e40p_gates.sv
compile-gates: check-synth-inputs build/gates.kdb build/gates.vvp
sim-gates: check-synth-inputs build/gates.vvp build/firmware.hex
	vvp build/gates.vvp +firmware=build/firmware.hex
clean:
	rm -rf build firmware.hex wave.fst
