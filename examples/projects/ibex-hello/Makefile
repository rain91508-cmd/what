# Ibex WHAT demo. Upstream Apache-2.0 notices are retained in the source tree.
TOP := soc_tb
BUILD := build
CORE := ibex-core
RTL := $(CORE)/rtl
PRIM := $(CORE)/prim-rtl
GENERIC := $(CORE)/vendor/lowrisc_ip/ip/prim_generic/rtl
CROSS ?= riscv64-unknown-elf-
VERILATOR ?= verilator
VFLAGS := -g2012 -DRVFI -I$(CORE) -I$(RTL) -I$(PRIM) -I$(GENERIC)
VERILATOR_FLAGS := --timing --Wno-fatal -DRVFI -I$(CORE) -I$(RTL) -I$(PRIM) -I$(GENERIC)
PRIM_PKG_SRCS := $(PRIM)/prim_count_pkg.sv $(PRIM)/prim_cipher_pkg.sv $(PRIM)/prim_mubi_pkg.sv $(PRIM)/prim_secded_pkg.sv $(PRIM)/prim_util_pkg.sv $(GENERIC)/prim_ram_1p_pkg.sv
PRIM_SRCS := $(PRIM)/prim_assert.sv $(GENERIC)/prim_buf.sv $(GENERIC)/prim_flop.sv $(GENERIC)/prim_clock_gating.sv $(PRIM)/prim_mubi4_sender.sv $(PRIM)/prim_mubi4_sync.sv $(GENERIC)/prim_ram_1p.sv $(PRIM)/prim_ram_1p_scr.sv $(PRIM)/prim_sec_anchor_buf.sv $(PRIM)/prim_secded_inv_39_32_dec.sv $(PRIM)/prim_secded_inv_39_32_enc.sv $(PRIM)/prim_secded_inv_64_57_dec.sv $(PRIM)/prim_secded_inv_64_57_enc.sv
CORE_SRCS := $(RTL)/ibex_pkg.sv $(RTL)/ibex_cheriot_pkg.sv $(RTL)/ibex_alu.sv $(RTL)/ibex_compressed_decoder.sv $(RTL)/ibex_controller.sv $(RTL)/ibex_counter.sv $(RTL)/ibex_cs_registers.sv $(RTL)/ibex_csr.sv $(RTL)/ibex_decoder.sv $(RTL)/ibex_ex_block.sv $(RTL)/ibex_fetch_fifo.sv $(RTL)/ibex_id_stage.sv $(RTL)/ibex_if_stage.sv $(RTL)/ibex_load_store_unit.sv $(RTL)/ibex_multdiv_slow.sv $(RTL)/ibex_multdiv_fast.sv $(RTL)/ibex_prefetch_buffer.sv $(RTL)/ibex_register_file_ff.sv $(RTL)/ibex_core.sv $(RTL)/ibex_top.sv include/rtl/soc_tb.sv
VSRCS := $(PRIM_PKG_SRCS) $(PRIM_SRCS) $(CORE_SRCS)
.PHONY: all compile sim clean synth-gates compile-gates sim-gates verilator-lint verilator-sim native-debug verilator-debug-test
all: build/sim.vvp build/firmware.hex
$(BUILD):
	mkdir -p $@
$(BUILD)/firmware.elf: include/firmware/hello.S include/firmware/link.ld | $(BUILD)
	$(CROSS)gcc -march=rv32i -mabi=ilp32 -nostdlib -nostartfiles -g -T include/firmware/link.ld $< -o $@
$(BUILD)/firmware.hex: $(BUILD)/firmware.elf
	$(CROSS)objcopy -O verilog --verilog-data-width 4 $< $@
$(BUILD)/sim.vvp: $(VSRCS)
	iverilog $(VFLAGS) -s $(TOP) -o $@ $(VSRCS)
compile: $(BUILD)/sim.vvp
sim: $(BUILD)/sim.vvp $(BUILD)/firmware.hex
	vvp $< +firmware=$(BUILD)/firmware.hex +timeout_cycles=200000
$(BUILD)/synth-gates.v: synth-gates.ys $(VSRCS) include/synth-gates/cmos_cells.v include/synth-gates/cmos_cells.lib | $(BUILD)
	@command -v yosys >/dev/null 2>&1 || { echo 'Yosys is required for synth-gates.' >&2; exit 2; }
	yosys -s synth-gates.ys
synth-gates: $(BUILD)/synth-gates.v
compile-gates:
	@echo "Gate compile unavailable: no Ibex gate-level testbench is bundled" >&2
	@exit 2
sim-gates: compile-gates
verilator-lint:
	$(VERILATOR) --lint-only --timing --Wno-fatal --top-module $(TOP) $(VERILATOR_FLAGS) $(VSRCS)
$(BUILD)/verilator/Vsoc_tb: $(VSRCS) | $(BUILD)
	mkdir -p $(BUILD)/verilator
	$(VERILATOR) --binary $(VERILATOR_FLAGS) --top-module $(TOP) --Mdir $(BUILD)/verilator $(VSRCS)
verilator-sim: $(BUILD)/verilator/Vsoc_tb $(BUILD)/firmware.hex
	$< +firmware=$(BUILD)/firmware.hex +timeout_cycles=200000
$(BUILD)/verilator-debug/Vibex_native_debug_test: $(VSRCS) include/rtl/ibex_native_debug_test.sv | $(BUILD)
	mkdir -p $(BUILD)/verilator-debug
	$(VERILATOR) --binary $(VERILATOR_FLAGS) --top-module ibex_native_debug_test --Mdir $(BUILD)/verilator-debug $(VSRCS) include/rtl/ibex_native_debug_test.sv
native-debug: $(BUILD)/verilator-debug/Vibex_native_debug_test
	$< +firmware=include/firmware/debug-test.hex +timeout_cycles=200000
verilator-debug-test: native-debug
clean:
	rm -rf $(BUILD)
