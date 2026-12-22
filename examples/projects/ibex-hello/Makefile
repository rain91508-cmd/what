# Ibex WHAT demo. Default compile/sim is the browser Verilator flow.
# Native Verilator targets below preserve the original regression/debug smoke test.
#
# The WHAT importer places every manifest files[] member at src/<manifest path>.
# includeFiles remain under include/, so the normalized tree intentionally has
# both src/ibex-core/... (listed RTL) and include/rtl/... (native testbench).
TOP := soc
NATIVE_TOP := soc_tb
BUILD := build
SRCROOT := src
CORE := $(SRCROOT)/ibex-core
RTL := $(CORE)/rtl
PRIM := $(CORE)/prim-rtl
GENERIC := $(CORE)/vendor/lowrisc_ip/ip/prim_generic/rtl
WRAPPER := src/include/rtl/what_soc.sv
CROSS ?= riscv64-unknown-elf-
# Keep both importer-mapped listed paths (src/...) and original unlisted-source paths.
# includeFiles are normalized under src/include/... but retain their archive roots too.
INCLUDES := -I$(CORE) -I$(RTL) -I$(PRIM) -I$(GENERIC) \
            -Iibex-core -Iibex-core/rtl -Iibex-core/prim-rtl \
            -Iibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl \
            -Isrc/include/rtl -Iinclude/rtl
PRIM_PKG_SRCS := src/ibex-core/prim-rtl/prim_count_pkg.sv src/ibex-core/prim-rtl/prim_cipher_pkg.sv src/ibex-core/prim-rtl/prim_mubi_pkg.sv src/ibex-core/prim-rtl/prim_secded_pkg.sv src/ibex-core/prim-rtl/prim_util_pkg.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_ram_1p_pkg.sv
PRIM_SRCS := src/ibex-core/prim-rtl/prim_assert.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_buf.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_flop.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_clock_gating.sv src/ibex-core/prim-rtl/prim_mubi4_sender.sv src/ibex-core/prim-rtl/prim_mubi4_sync.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_ram_1p.sv src/ibex-core/prim-rtl/prim_ram_1p_scr.sv src/ibex-core/prim-rtl/prim_sec_anchor_buf.sv src/ibex-core/prim-rtl/prim_secded_inv_39_32_dec.sv src/ibex-core/prim-rtl/prim_secded_inv_39_32_enc.sv src/ibex-core/prim-rtl/prim_secded_inv_64_57_dec.sv src/ibex-core/prim-rtl/prim_secded_inv_64_57_enc.sv
CORE_SRCS := src/ibex-core/rtl/ibex_pkg.sv src/ibex-core/rtl/ibex_cheriot_pkg.sv src/ibex-core/rtl/ibex_alu.sv src/ibex-core/rtl/ibex_compressed_decoder.sv src/ibex-core/rtl/ibex_controller.sv src/ibex-core/rtl/ibex_counter.sv src/ibex-core/rtl/ibex_cs_registers.sv src/ibex-core/rtl/ibex_csr.sv src/ibex-core/rtl/ibex_decoder.sv src/ibex-core/rtl/ibex_ex_block.sv src/ibex-core/rtl/ibex_fetch_fifo.sv src/ibex-core/rtl/ibex_id_stage.sv src/ibex-core/rtl/ibex_if_stage.sv src/ibex-core/rtl/ibex_load_store_unit.sv src/ibex-core/rtl/ibex_multdiv_slow.sv src/ibex-core/rtl/ibex_multdiv_fast.sv src/ibex-core/rtl/ibex_prefetch_buffer.sv src/ibex-core/rtl/ibex_register_file_ff.sv src/ibex-core/rtl/ibex_core.sv src/ibex-core/rtl/ibex_top.sv
UNLISTED_RTL_SRCS := ibex-core/rtl/ibex_dummy_instr.sv ibex-core/rtl/ibex_cheriot_ex.sv ibex-core/rtl/ibex_pmp.sv ibex-core/rtl/ibex_wb_stage.sv
VSRCS := $(PRIM_PKG_SRCS) $(PRIM_SRCS) $(CORE_SRCS) $(UNLISTED_RTL_SRCS)
NATIVE_SRCS := $(VSRCS) src/include/rtl/soc_tb.sv
WHAT_RUNTIME := what-verilator/runtime/verilated.cpp what-verilator/runtime/verilated_threads.cpp what-verilator/runtime/verilated_fst_c.cpp what-verilator/deps/compress_shim.cpp what-verilator/harness/harness.cpp
DEBUG_VFLAGS = $(subst $(BUILD)/obj,$(BUILD)/debug-obj,$(VFLAGS))
DEBUG_CXXFLAGS = $(subst -I$(BUILD)/obj,-I$(BUILD)/debug-obj,$(CXXFLAGS)) -DWHAT_XLEN=32 -DWHAT_RAM_BASE=0x0ull -DWHAT_RAM_SIZE=0x20000ull -DWHAT_ENTRY=0x0ull -DWHAT_ROM_BASE=0x40000000ull -DWHAT_ROM_SIZE=0x1000ull -Wl,--allow-undefined
DEBUG_RUNTIME := $(filter-out what-verilator/harness/harness.cpp,$(WHAT_RUNTIME)) what-verilator/harness/harness_debug.cpp
CXXFLAGS := -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 -DWHAT_TRACE_FST=1 -DWHAT_RESET_CYCLES=10 -DWHAT_TIMEOUT_CYCLES=1000000 -include cstdint -I$(BUILD)/obj -I$(BUILD) -Iwhat-verilator/runtime -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
VFLAGS := --top-module $(TOP) -O3 --x-assign fast --x-initial fast -Wno-fatal -DRVFI $(INCLUDES) -Mdir $(BUILD)/obj
.PHONY: all compile sim debug clean native-debug verilator-debug-test verilator-lint synth-gates compile-gates sim-gates
all: compile
compile: $(BUILD)/design.kdb $(BUILD)/sim.wasm $(BUILD)/firmware.hex
$(BUILD):
	mkdir -p $@
$(BUILD)/hello.elf: include/firmware/hello.elf
	mkdir -p $(BUILD)
	cp $< $@
$(BUILD)/firmware.hex: include/firmware/hello.hex
	cp $< $@
$(BUILD)/obj/Vsoc.cpp: Makefile $(VSRCS) $(WRAPPER)
	mkdir -p $(BUILD)/obj
	verilator --cc $(VFLAGS) --trace-fst --trace-depth 99 $(VSRCS) $(WRAPPER)
$(BUILD)/design.kdb: Makefile $(VSRCS) $(WRAPPER)
	mkdir -p $(BUILD)/obj
	verilator --json-only $(VFLAGS) $(VSRCS) $(WRAPPER)
	what-kdb --top $(TOP) $(BUILD)/obj/Vsoc.tree.json $(BUILD)/obj/Vsoc.tree.meta.json -o $@
$(BUILD)/what_top.h:
	mkdir -p $(BUILD)
	printf '#pragma once\n#define WHAT_TOP_HEADER "Vsoc.h"\n#define WHAT_TOP_CLASS Vsoc\n#define WHAT_TOP_NAME "soc"\n#include WHAT_TOP_HEADER\n' > $@
$(BUILD)/sim.wasm: $(BUILD)/obj/Vsoc.cpp $(BUILD)/what_top.h
	clang++ $(CXXFLAGS) $(BUILD)/obj/*.cpp $(WHAT_RUNTIME) -o $@
sim: compile
	cp $(BUILD)/firmware.hex firmware.hex
	wasirun $(BUILD)/sim.wasm
	mv wave.fst dump.fst
debug: $(BUILD)/sim-debug.wasm
$(BUILD)/debug-obj/Vsoc.cpp: Makefile $(VSRCS) $(WRAPPER)
	mkdir -p $(BUILD)/debug-obj
	verilator --cc $(DEBUG_VFLAGS) --trace-fst --trace-depth 99 $(VSRCS) $(WRAPPER)
$(BUILD)/sim-debug.wasm: $(BUILD)/debug-obj/Vsoc.cpp $(BUILD)/what_top.h
	clang++ $(DEBUG_CXXFLAGS) $(BUILD)/debug-obj/*.cpp $(DEBUG_RUNTIME) -o $@
verilator-lint:
	verilator --lint-only --timing --Wno-fatal --top-module $(NATIVE_TOP) -DRVFI $(INCLUDES) $(NATIVE_SRCS)
$(BUILD)/verilator/Vsoc_tb: $(NATIVE_SRCS) $(BUILD)
	mkdir -p $(BUILD)/verilator
	verilator --binary --timing --Wno-fatal --top-module $(NATIVE_TOP) -DRVFI $(INCLUDES) --Mdir $(BUILD)/verilator $(NATIVE_SRCS)
verilator-sim: $(BUILD)/verilator/Vsoc_tb $(BUILD)/firmware.hex
	$< +firmware=$(BUILD)/firmware.hex +timeout_cycles=200000
$(BUILD)/verilator-debug/Vibex_native_debug_test: $(NATIVE_SRCS) include/rtl/ibex_native_debug_test.sv $(BUILD)
	mkdir -p $(BUILD)/verilator-debug
	verilator --binary --timing --Wno-fatal --top-module ibex_native_debug_test -DRVFI $(INCLUDES) --Mdir $(BUILD)/verilator-debug $(NATIVE_SRCS) include/rtl/ibex_native_debug_test.sv
native-debug: $(BUILD)/verilator-debug/Vibex_native_debug_test
	$< +firmware=include/firmware/debug-test.hex +timeout_cycles=200000
verilator-debug-test: native-debug
HASH_FILES := src/ibex-core/prim-rtl/prim_count_pkg.sv src/ibex-core/prim-rtl/prim_cipher_pkg.sv src/ibex-core/prim-rtl/prim_mubi_pkg.sv src/ibex-core/prim-rtl/prim_secded_pkg.sv src/ibex-core/prim-rtl/prim_util_pkg.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_ram_1p_pkg.sv src/ibex-core/prim-rtl/prim_assert.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_buf.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_flop.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_clock_gating.sv src/ibex-core/prim-rtl/prim_mubi4_sender.sv src/ibex-core/prim-rtl/prim_mubi4_sync.sv src/ibex-core/vendor/lowrisc_ip/ip/prim_generic/rtl/prim_ram_1p.sv src/ibex-core/prim-rtl/prim_ram_1p_scr.sv src/ibex-core/prim-rtl/prim_sec_anchor_buf.sv src/ibex-core/prim-rtl/prim_secded_inv_39_32_dec.sv src/ibex-core/prim-rtl/prim_secded_inv_39_32_enc.sv src/ibex-core/prim-rtl/prim_secded_inv_64_57_dec.sv src/ibex-core/prim-rtl/prim_secded_inv_64_57_enc.sv src/ibex-core/rtl/ibex_pkg.sv src/ibex-core/rtl/ibex_cheriot_pkg.sv src/ibex-core/rtl/ibex_alu.sv src/ibex-core/rtl/ibex_compressed_decoder.sv src/ibex-core/rtl/ibex_controller.sv src/ibex-core/rtl/ibex_counter.sv src/ibex-core/rtl/ibex_cs_registers.sv src/ibex-core/rtl/ibex_csr.sv src/ibex-core/rtl/ibex_decoder.sv src/ibex-core/rtl/ibex_ex_block.sv src/ibex-core/rtl/ibex_fetch_fifo.sv src/ibex-core/rtl/ibex_id_stage.sv src/ibex-core/rtl/ibex_if_stage.sv src/ibex-core/rtl/ibex_load_store_unit.sv src/ibex-core/rtl/ibex_multdiv_slow.sv src/ibex-core/rtl/ibex_multdiv_fast.sv src/ibex-core/rtl/ibex_prefetch_buffer.sv src/ibex-core/rtl/ibex_register_file_ff.sv src/ibex-core/rtl/ibex_core.sv src/ibex-core/rtl/ibex_top.sv src/ibex_gate_top.sv ibex-core/rtl/ibex_wb_stage.sv ibex-core/prim-rtl/prim_assert_dummy_macros.svh ibex-core/prim-rtl/prim_assert_yosys_macros.svh ibex-core/prim-rtl/prim_assert_standard_macros.svh ibex-core/prim-rtl/prim_assert_sec_cm.svh ibex-core/prim-rtl/prim_flop_macros.sv ibex-core/prim-rtl/prim_util_get_scramble_params.svh ibex-core/prim-rtl/prim_util_memload.svh ibex-core/rtl/dv_fcov_macros.svh tools/ibex-conversion-files.lst tools/regenerate-ibex.sh src/ibex-converted.v
.PHONY: regenerate verify-gate-sources synth-gates compile-gates sim-gates
regenerate:
	SV2V=$(SV2V) tools/regenerate-ibex.sh
verify-gate-sources:
	@mkdir -p build
	@sha256sum $(HASH_FILES) > build/current-hashes
	@js tools/compare-hashes.js tools/source-hashes build/current-hashes
build/synth-gates.v: synth-gates.ys src/ibex-converted.v include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib tools/regenerate-ibex.sh tools/source-hashes $(HASH_FILES)
	@mkdir -p build
	@sha256sum $(HASH_FILES) > build/current-hashes
	@js tools/compare-hashes.js tools/source-hashes build/current-hashes
	@yosys -s synth-gates.ys
synth-gates: verify-gate-sources build/synth-gates.v
build/gates.kdb: build/synth-gates.v include/gates/tb_ibex_gates.sv include/synth-gates/cmos_cells.v
	@mkdir -p build
	@iverilog -g2012 -t kdb -o $@ -s tb_ibex_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_ibex_gates.sv
build/gates.vvp: build/synth-gates.v include/gates/tb_ibex_gates.sv include/synth-gates/cmos_cells.v
	@iverilog -g2012 -o $@ -s tb_ibex_gates build/synth-gates.v include/synth-gates/cmos_cells.v include/gates/tb_ibex_gates.sv
compile-gates: verify-gate-sources build/gates.kdb build/gates.vvp
sim-gates: verify-gate-sources build/gates.vvp build/firmware.hex
	vvp build/gates.vvp +firmware=build/firmware.hex

clean:
	rm -rf $(BUILD) firmware.hex dump.fst wave.fst
