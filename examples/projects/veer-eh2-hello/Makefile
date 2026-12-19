TOP := soc_tb
BUILD := build
ROOT := $(CURDIR)
CROSS ?= riscv64-unknown-elf-
VERILATOR ?= verilator
VFLAGS := -g2012 -gno-assertions -I$(ROOT)/veer_gen -I$(ROOT)/design/include -I$(ROOT)/design/lib -DRV_TARGET=default -DRV_BUILD_AXI4 -DRV_OPEN_SOURCE -DRV_XLEN=32 -DRV_XLENW=32 -s $(TOP)
VERILATOR_FLAGS := --timing --language 1800-2012 --Wno-fatal -I$(ROOT)/veer_gen -I$(ROOT)/design/include -I$(ROOT)/design/lib -DRV_TARGET=default -DRV_BUILD_AXI4 -DRV_OPEN_SOURCE -DRV_XLEN=32 -DRV_XLENW=32
NATIVE_DEBUG_FLAGS := $(VERILATOR_FLAGS) -DRV_FPGA_OPTIMIZE
RTL := veer_gen/what_preamble.sv $(shell sed -e 's|^\$$RV_ROOT/||' design/flist)
TB := soc_tb.sv axi_lsu_dma_bridge.sv ahb_lsu_dma_bridge.sv ahb_sif.sv
VERILATOR_RTL := $(RTL) $(TB) SimJTAG.v
NATIVE_DEBUG_TB := tests/veer_native_debug_tb.sv
NATIVE_DEBUG_CXX := $(ROOT)/tests/jtag_tick_stub.cc
.PHONY: all firmware debug-firmware compile sim synth-gates compile-gates sim-gates clean verilator-lint native-debug
all: firmware compile
firmware: $(BUILD)/firmware.elf $(BUILD)/firmware.hex
$(BUILD):
	mkdir -p $@

$(BUILD)/firmware.elf: include/firmware/hello.S include/firmware/link.ld | $(BUILD)
	$(CROSS)gcc -march=rv32imc -mabi=ilp32 -nostdlib -nostartfiles -ffreestanding -O0 -g -Wl,--build-id=none -T include/firmware/link.ld $< -o $@

$(BUILD)/firmware.hex: $(BUILD)/firmware.elf
	$(CROSS)objcopy -O verilog --verilog-data-width 4 $< $@.raw
	sed '/^@/d' $@.raw > $@
	rm -f $@.raw

$(BUILD)/debug-test.elf: include/firmware/debug-test.S include/firmware/link.ld | $(BUILD)
	$(CROSS)gcc -march=rv32imc -mabi=ilp32 -nostdlib -nostartfiles -ffreestanding -O0 -g -Wl,--build-id=none -T include/firmware/link.ld $< -o $@

include/firmware/debug-test.hex: $(BUILD)/debug-test.elf
	$(CROSS)objcopy -O verilog --verilog-data-width 4 $< $@.raw
	sed '/^@/d' $@.raw > $@
	rm -f $@.raw

debug-firmware: include/firmware/debug-test.hex

$(BUILD)/design.vvp: $(RTL) $(TB) | $(BUILD)
	iverilog $(VFLAGS) -o $@ $(RTL) $(TB)

compile: $(BUILD)/design.vvp

sim: $(BUILD)/design.vvp $(BUILD)/firmware.hex
	vvp $< +firmware=$(BUILD)/firmware.hex +timeout_cycles=200000

verilator-lint:
	$(VERILATOR) --lint-only $(VERILATOR_FLAGS) --top-module $(TOP) $(VERILATOR_RTL)

# Native Verilator Debug regression. Transparent clock gating avoids relying
# on technology ICG latch timing in the behavioral simulator; the C++ stub
# leaves JTAG idle and the test drives native DMI requests from SystemVerilog.
native-debug: include/firmware/debug-test.hex $(NATIVE_DEBUG_TB) $(NATIVE_DEBUG_CXX) soc_tb.sv $(RTL) $(TB) SimJTAG.v
	mkdir -p $(BUILD)/verilator-native-debug
	$(VERILATOR) --binary $(NATIVE_DEBUG_FLAGS) --top-module veer_native_debug_tb --Mdir $(BUILD)/verilator-native-debug $(VERILATOR_RTL) $(NATIVE_DEBUG_TB) $(NATIVE_DEBUG_CXX)
	$(BUILD)/verilator-native-debug/Vveer_native_debug_tb +firmware=include/firmware/debug-test.hex +timeout_cycles=200000

$(BUILD)/synth-gates.v: synth-gates.ys $(RTL) include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib | $(BUILD)
	@command -v yosys >/dev/null 2>&1 || { echo 'Yosys is required for synth-gates.' >&2; exit 2; }
	yosys -s synth-gates.ys

synth-gates: $(BUILD)/synth-gates.v

compile-gates:
	@echo "Gate compile unavailable: no VeeR EH2 gate-level testbench is bundled" >&2
	@exit 2
sim-gates: compile-gates

clean:
	rm -rf $(BUILD)
