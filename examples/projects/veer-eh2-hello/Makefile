TOP := soc_tb
BUILD := build
CROSS ?= riscv64-unknown-elf-
VERILATOR ?= verilator

# Imported manifest sources live below src/; include files live below include/.
VFLAGS := -g2012 -gno-assertions -I. -Iinclude -Iveer_gen -Idesign/include -Idesign/lib -DRV_TARGET=default -DRV_BUILD_AXI4 -DRV_OPEN_SOURCE -DRV_XLEN=32 -DRV_XLENW=32 -s $(TOP)
VERILATOR_FLAGS := --timing --language 1800-2012 --Wno-fatal -I. -Iinclude -Iveer_gen -Idesign/include -Idesign/lib -DRV_TARGET=default -DRV_BUILD_AXI4 -DRV_OPEN_SOURCE -DRV_XLEN=32 -DRV_XLENW=32
NATIVE_DEBUG_FLAGS := $(VERILATOR_FLAGS) -DRV_FPGA_OPTIMIZE

# Keep the upstream source order explicit: WHAT's shell make does not support
# dynamic shell expansion, so native targets list files explicitly.
BROWSER_RTL := \
 src/veer_gen/what_preamble.sv \
 src/design/include/eh2_def.sv \
 src/design/eh2_veer_wrapper.sv \
 src/design/eh2_mem.sv \
 src/design/eh2_pic_ctrl.sv \
 src/design/eh2_veer.sv \
 src/design/eh2_dma_ctrl.sv \
 src/design/ifu/eh2_ifu_aln_ctl.sv \
 src/design/ifu/eh2_ifu_compress_ctl.sv \
 src/design/ifu/eh2_ifu_ifc_ctl.sv \
 src/design/ifu/eh2_ifu_bp_ctl.sv \
 src/design/ifu/eh2_ifu_ic_mem.sv \
 src/design/ifu/eh2_ifu_mem_ctl.sv \
 src/design/ifu/eh2_ifu_iccm_mem.sv \
 src/design/ifu/eh2_ifu_btb_mem.sv \
 src/design/ifu/eh2_ifu.sv \
 src/design/dec/eh2_dec_decode_ctl.sv \
 src/design/dec/eh2_dec_gpr_ctl.sv \
 src/design/dec/eh2_dec_ib_ctl.sv \
 src/design/dec/eh2_dec_tlu_ctl.sv \
 src/design/dec/eh2_dec_tlu_top.sv \
 src/design/dec/eh2_dec_csr.sv \
 src/design/dec/eh2_dec_trigger.sv \
 src/design/dec/eh2_dec.sv \
 src/design/exu/eh2_exu_alu_ctl.sv \
 src/design/exu/eh2_exu_mul_ctl.sv \
 src/design/exu/eh2_exu_div_ctl.sv \
 src/design/exu/eh2_exu.sv \
 src/design/lsu/eh2_lsu.sv \
 src/design/lsu/eh2_lsu_clkdomain.sv \
 src/design/lsu/eh2_lsu_addrcheck.sv \
 src/design/lsu/eh2_lsu_lsc_ctl.sv \
 src/design/lsu/eh2_lsu_stbuf.sv \
 src/design/lsu/eh2_lsu_bus_buffer.sv \
 src/design/lsu/eh2_lsu_bus_intf.sv \
 src/design/lsu/eh2_lsu_ecc.sv \
 src/design/lsu/eh2_lsu_dccm_mem.sv \
 src/design/lsu/eh2_lsu_dccm_ctl.sv \
 src/design/lsu/eh2_lsu_trigger.sv \
 src/design/lsu/eh2_lsu_amo.sv \
 src/design/dbg/eh2_dbg.sv \
 src/design/dmi/dmi_wrapper.v \
 src/design/dmi/dmi_jtag_to_core_sync.v \
 src/design/dmi/rvjtag_tap.v \
 src/design/lib/eh2_lib.sv \
 src/design/lib/beh_lib.sv \
 src/design/lib/mem_lib.sv \
 src/design/lib/ahb_to_axi4.sv \
 src/design/lib/axi4_to_ahb.sv \
 src/axi_lsu_dma_bridge.sv \
 src/ahb_lsu_dma_bridge.sv \
 src/ahb_sif.sv
TB := src/soc_tb.sv src/axi_lsu_dma_bridge.sv src/ahb_lsu_dma_bridge.sv src/ahb_sif.sv src/SimJTAG.v
RTL := $(BROWSER_RTL)
VERILATOR_RTL := $(BROWSER_RTL)
# The normalized WHAT import has no src/ prefix; keep browser variables above
# unchanged and derive root-relative inputs only for the native-debug target.
NATIVE_DEBUG_RTL := $(BROWSER_RTL:src/%=%)
NATIVE_DEBUG_TB_FILES := soc_tb.sv axi_lsu_dma_bridge.sv ahb_lsu_dma_bridge.sv ahb_sif.sv SimJTAG.v
NATIVE_DEBUG_TB := tests/veer_native_debug_tb.sv
NATIVE_DEBUG_CXX := tests/jtag_tick_stub.cc

.PHONY: all firmware debug-firmware compile sim debug native-compile native-sim browser-compile browser-sim synth-gates compile-gates sim-gates clean verilator-lint native-debug
all: compile

firmware: $(BUILD)/firmware.elf $(BUILD)/firmware.hex
$(BUILD):
	mkdir -p $@
$(BUILD)/firmware.elf: include/firmware/hello.S include/firmware/link.ld $(BUILD)
	$(CROSS)gcc -march=rv32imc -mabi=ilp32 -nostdlib -nostartfiles -ffreestanding -O0 -g -Wl,--build-id=none -T include/firmware/link.ld $< -o $@
$(BUILD)/firmware.hex: $(BUILD)/firmware.elf
	$(CROSS)objcopy -O verilog --verilog-data-width 4 $< $@.raw
	sed '/^@/d' $@.raw > $@
	rm -f $@.raw
$(BUILD)/debug-test.elf: include/firmware/debug-test.S include/firmware/link.ld $(BUILD)
	$(CROSS)gcc -march=rv32imc -mabi=ilp32 -nostdlib -nostartfiles -ffreestanding -O0 -g -Wl,--build-id=none -T include/firmware/link.ld $< -o $@
include/firmware/debug-test.hex: $(BUILD)/debug-test.elf
	$(CROSS)objcopy -O verilog --verilog-data-width 4 $< $@.raw
	sed '/^@/d' $@.raw > $@
	rm -f $@.raw
debug-firmware: include/firmware/debug-test.hex

# Native Icarus flow retained under distinct names for host regression tests.
$(BUILD)/design.vvp: $(RTL) $(TB) $(BUILD)
	iverilog $(VFLAGS) -o $@ $(RTL) $(TB)
native-compile: $(BUILD)/design.vvp
native-sim: $(BUILD)/design.vvp $(BUILD)/firmware.hex
	vvp $< +firmware=$(BUILD)/firmware.hex +timeout_cycles=200000

verilator-lint:
	$(VERILATOR) --lint-only $(VERILATOR_FLAGS) --top-module $(TOP) $(VERILATOR_RTL) $(TB)

# Native Verilator Debug regression. Transparent clock gating avoids relying
# on technology ICG latch timing in the behavioral simulator; the C++ stub
# leaves JTAG idle and the test drives native DMI requests from SystemVerilog.
native-debug: include/firmware/debug-test.hex $(NATIVE_DEBUG_TB) $(NATIVE_DEBUG_CXX) $(NATIVE_DEBUG_TB_FILES) $(NATIVE_DEBUG_RTL)
	mkdir -p $(BUILD)/verilator-native-debug
	$(VERILATOR) --binary $(NATIVE_DEBUG_FLAGS) --top-module veer_native_debug_tb --Mdir $(BUILD)/verilator-native-debug $(NATIVE_DEBUG_RTL) $(NATIVE_DEBUG_TB_FILES) $(NATIVE_DEBUG_TB) $(abspath $(NATIVE_DEBUG_CXX))
	$(BUILD)/verilator-native-debug/Vveer_native_debug_tb +firmware=include/firmware/debug-test.hex +timeout_cycles=200000

# The shared WHAT toolbar entrypoints intentionally select this browser flow.
BROWSER_TOP := soc
BROWSER_TRACE_DEPTH := 2
BROWSER_FLAGS := --top-module $(BROWSER_TOP) -O3 --x-assign fast --x-initial fast -Wno-fatal -DWHAT_BROWSER -DRV_TARGET=default -DRV_BUILD_AXI4 -DRV_OPEN_SOURCE -DRV_XLEN=32 -DRV_XLENW=32 -I. -Iinclude -Iinclude/veer_gen -Isrc/veer_gen -Isrc/design/include -Isrc/design/lib -Mdir build/browser-obj
BROWSER_CXXFLAGS := -O0 -std=c++17 -fno-exceptions -fno-threadsafe-statics -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 -DWHAT_TRACE_FST=1 -DWHAT_RESET_CYCLES=10 -DWHAT_TIMEOUT_CYCLES=1000000 -include cstdint -Ibuild/browser-obj -Ibuild -Iwhat-verilator/runtime -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
BROWSER_RUNTIME := what-verilator/runtime/verilated.cpp what-verilator/runtime/verilated_threads.cpp what-verilator/runtime/verilated_fst_c.cpp what-verilator/deps/compress_shim.cpp what-verilator/harness/harness.cpp
DEBUG_FLAGS := $(subst build/browser-obj,build/debug-obj,$(BROWSER_FLAGS))
DEBUG_CXXFLAGS := $(subst -Ibuild/browser-obj,-Ibuild/debug-obj,$(BROWSER_CXXFLAGS)) -DWHAT_XLEN=32 -DWHAT_RAM_BASE=0x0ull -DWHAT_RAM_SIZE=0x20000ull -DWHAT_ENTRY=0x0ull -DWHAT_ROM_BASE=0x40000000ull -DWHAT_ROM_SIZE=0x1000ull -DWHAT_VEER_DMI=1 -DWHAT_ROM_SETTLE_FIXED_CYCLES=2048 -Wl,--allow-undefined
DEBUG_RUNTIME := $(filter-out what-verilator/harness/harness.cpp,$(BROWSER_RUNTIME)) what-verilator/harness/harness_debug.cpp

browser-compile: build/design.kdb build/sim.wasm build/browser-firmware.hex
build/browser-obj/Vsoc.cpp: veer-browser.f Makefile
	mkdir -p build/browser-obj
	verilator --cc $(BROWSER_FLAGS) --trace-fst --trace-depth $(BROWSER_TRACE_DEPTH) -f veer-browser.f
build/design.kdb: build/browser-obj/Vsoc.cpp
	verilator --json-only $(BROWSER_FLAGS) -f veer-browser.f
	what-kdb --top soc build/browser-obj/Vsoc.tree.json build/browser-obj/Vsoc.tree.meta.json -o $@
build/what_top.h:
	mkdir -p build
	printf '#pragma once\n#define WHAT_TOP_HEADER "Vsoc.h"\n#define WHAT_TOP_CLASS Vsoc\n#define WHAT_TOP_NAME "soc"\n#include WHAT_TOP_HEADER\n' > $@
build/sim.wasm: build/browser-obj/Vsoc.cpp build/what_top.h
	clang++ $(BROWSER_CXXFLAGS) build/browser-obj/*.cpp $(BROWSER_RUNTIME) -o $@
build/browser-firmware.hex: include/firmware/hello.elf
	elf2hex --base 0x0 --size 131072 include/firmware/hello.elf $@

browser-sim: browser-compile
	cp build/browser-firmware.hex firmware.hex
	wasirun build/sim.wasm
	mv wave.fst build/dump.fst
debug: build/sim-debug.wasm
build/debug-obj/Vsoc.cpp: veer-browser.f Makefile
	mkdir -p build/debug-obj
	verilator --cc $(DEBUG_FLAGS) --trace-fst --trace-depth $(BROWSER_TRACE_DEPTH) -f veer-browser.f
build/sim-debug.wasm: build/debug-obj/Vsoc.cpp build/what_top.h
	clang++ $(DEBUG_CXXFLAGS) build/debug-obj/*.cpp $(DEBUG_RUNTIME) -o $@
compile: browser-compile
sim: browser-sim

RAM_MODELS := synth/veer-eh2-ram-models.v

$(RAM_MODELS): synth/veer-eh2-converted-core.v tools/generate-veer-ram-models.js
	js tools/generate-veer-ram-models.js synth/veer-eh2-converted-core.v $@

.PHONY: check-veer-ram-models
check-veer-ram-models: $(RAM_MODELS)
	js tools/generate-veer-ram-models.js synth/veer-eh2-converted-core.v $(RAM_MODELS) --check

VEER_SYNTH_INPUTS := src/veer_gen/what_preamble.sv src/design/include/eh2_def.sv src/design/eh2_veer_wrapper.sv src/design/eh2_mem.sv src/design/eh2_pic_ctrl.sv src/design/eh2_veer.sv src/design/eh2_dma_ctrl.sv src/design/ifu/eh2_ifu_aln_ctl.sv src/design/ifu/eh2_ifu_compress_ctl.sv src/design/ifu/eh2_ifu_ifc_ctl.sv src/design/ifu/eh2_ifu_bp_ctl.sv src/design/ifu/eh2_ifu_ic_mem.sv src/design/ifu/eh2_ifu_mem_ctl.sv src/design/ifu/eh2_ifu_iccm_mem.sv src/design/ifu/eh2_ifu_btb_mem.sv src/design/ifu/eh2_ifu.sv src/design/dec/eh2_dec_decode_ctl.sv src/design/dec/eh2_dec_gpr_ctl.sv src/design/dec/eh2_dec_ib_ctl.sv src/design/dec/eh2_dec_tlu_ctl.sv src/design/dec/eh2_dec_tlu_top.sv src/design/dec/eh2_dec_csr.sv src/design/dec/eh2_dec_trigger.sv src/design/dec/eh2_dec.sv src/design/exu/eh2_exu_alu_ctl.sv src/design/exu/eh2_exu_mul_ctl.sv src/design/exu/eh2_exu_div_ctl.sv src/design/exu/eh2_exu.sv src/design/lsu/eh2_lsu.sv src/design/lsu/eh2_lsu_clkdomain.sv src/design/lsu/eh2_lsu_addrcheck.sv src/design/lsu/eh2_lsu_lsc_ctl.sv src/design/lsu/eh2_lsu_stbuf.sv src/design/lsu/eh2_lsu_bus_buffer.sv src/design/lsu/eh2_lsu_bus_intf.sv src/design/lsu/eh2_lsu_ecc.sv src/design/lsu/eh2_lsu_dccm_mem.sv src/design/lsu/eh2_lsu_dccm_ctl.sv src/design/lsu/eh2_lsu_trigger.sv src/design/lsu/eh2_lsu_amo.sv src/design/dbg/eh2_dbg.sv src/design/dmi/dmi_wrapper.v src/design/dmi/dmi_jtag_to_core_sync.v src/design/dmi/rvjtag_tap.v src/design/lib/eh2_lib.sv src/design/lib/beh_lib.sv src/design/lib/mem_lib.sv src/design/lib/ahb_to_axi4.sv src/design/lib/axi4_to_ahb.sv src/axi_lsu_dma_bridge.sv src/ahb_lsu_dma_bridge.sv src/ahb_sif.sv include/veer_gen/common_defines.vh include/veer_gen/eh2_param.vh include/veer_gen/eh2_pdef.vh include/veer_gen/pic_map_auto.svh tools/veer-eh2-source-list.txt tools/regenerate-veer-eh2-converted.sh tools/veer-eh2-conversion.patch tools/veer-eh2-ram-partition.patch tools/veer-eh2-ram-width-partition.patch tools/test-veer-eh2-ram-width.sh synth/veer-eh2-converted-core.v include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib
.PHONY: check-veer-synth-inputs
check-veer-synth-inputs:
	mkdir -p build
	sha256sum $(VEER_SYNTH_INPUTS) > build/veer-source-hashes
	js tools/check-veer-synth-inputs.js

$(BUILD)/synth-gates.v: synth-gates.ys synth/veer-eh2-converted-core.v synth/veer-eh2-ram-models.v include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib tools/source-hashes tools/generate-veer-ram-models.js
	mkdir -p build
	sha256sum $(VEER_SYNTH_INPUTS) > build/veer-source-hashes
	js tools/check-veer-synth-inputs.js
	yosys -s synth-gates.ys
synth-gates: check-veer-synth-inputs check-veer-ram-models $(BUILD)/synth-gates.v

# Compile both the Yosys-mapped core and its standalone AXI/firmware harness.
GATE_TB := include/gates/tb_veer_gates.sv
GATE_NETLIST := $(BUILD)/synth-gates.v
GATE_CELLS := include/synth-gates/cmos_cells.v
GATE_RAM_MODELS := synth/veer-eh2-ram-models.v
GATE_FIRMWARE := $(BUILD)/browser-firmware.hex
$(BUILD)/gates.kdb: $(GATE_NETLIST) $(GATE_CELLS) $(GATE_RAM_MODELS) $(GATE_TB)
	mkdir -p $(BUILD)
	iverilog -g2012 -t kdb -o $@ -s tb_veer_gates $(GATE_NETLIST) $(GATE_CELLS) $(GATE_RAM_MODELS) $(GATE_TB)
$(BUILD)/gates.vvp: $(BUILD)/gates.kdb
	mkdir -p $(BUILD)
	iverilog -g2012 -o $@ -s tb_veer_gates $(GATE_NETLIST) $(GATE_CELLS) $(GATE_RAM_MODELS) $(GATE_TB)
compile-gates: check-veer-synth-inputs check-veer-ram-models $(BUILD)/gates.vvp
sim-gates: check-veer-synth-inputs check-veer-ram-models $(BUILD)/gates.vvp $(GATE_FIRMWARE)
	vvp $(BUILD)/gates.vvp +firmware=$(GATE_FIRMWARE) +timeout_cycles=200000
clean:
	rm -rf build firmware.hex wave.fst
