# cva6-hello — CVA6 (low-memory config) built with the standard
# Verilator + Clang shell commands, like picorv32-hello's Icarus flow.
# what-verilator/ is seeded by the shell on first use: the vendored
# Verilator runtime, harnesses and Tier A SoC template (RAM/UART/done
# wrapper around the core, plus dbg_* debug ports). `make debug`
# builds build/sim-debug.wasm (+ design.kdb, so the halt
# waveform snapshot has a hierarchy to add signals from)
# for the Debug tab (phase 4); see
# docs/verilator-backend.md and docs/debug-contract.md.
TOP      = soc
VSRC     = $(wildcard src/*.sv) $(wildcard include/headers/*.svh)
TEMPLATE = what-verilator/templates/what_tier_a_cva6.sv
VFLAGS   = --top-module $(TOP) -O3 --x-assign fast --x-initial fast \
           -Wno-fatal -DXSIM +incdir+include/headers -Mdir build/obj
CXXFLAGS = -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics \
           -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 \
           -DWHAT_TRACE_FST=1 -DWHAT_RESET_CYCLES=10 \
           -DWHAT_TIMEOUT_CYCLES=1000000 -DWHAT_DBG_PORTS=1 \
           -include cstdint \
           -Ibuild/obj -Ibuild -Iwhat-verilator/runtime \
           -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
RUNTIME  = what-verilator/runtime/verilated.cpp \
           what-verilator/runtime/verilated_threads.cpp \
           what-verilator/runtime/verilated_fst_c.cpp \
           what-verilator/deps/compress_shim.cpp
.PHONY: all compile sim debug clean
all: build/design.kdb build/sim.wasm build/firmware64.hex
compile: all
build/obj/Vsoc.cpp: cva6.f Makefile $(VSRC)
	mkdir -p build/obj
	verilator --cc $(VFLAGS) --trace-fst --trace-depth 99 -f cva6.f $(TEMPLATE)
build/design.kdb: cva6.f Makefile $(VSRC)
	mkdir -p build/obj
	verilator --json-only $(VFLAGS) -f cva6.f $(TEMPLATE)
	what-kdb --top $(TOP) build/obj/Vsoc.tree.json build/obj/Vsoc.tree.meta.json -o $@
build/what_top.h:
	mkdir -p build
	printf '#pragma once\n#define WHAT_TOP_HEADER "Vsoc.h"\n#define WHAT_TOP_CLASS Vsoc\n#define WHAT_TOP_NAME "soc"\n#include WHAT_TOP_HEADER\n' > $@
build/sim.wasm: build/obj/Vsoc.cpp build/what_top.h
	clang++ $(CXXFLAGS) build/obj/*.cpp $(RUNTIME) \
	  what-verilator/harness/harness.cpp -o $@
# Debug variant: same verilated model (the template always carries
# the dbg_* ports; the simulate harness ties them off), debug
# harness swapped in, env.ring_*/bp_*/options_*/fst_snapshot left
# as imports for the debug sim worker. The generated TU list is
# only known after verilate, so this is a second serial clang++
# invocation (minutes at CVA6 scale) on first Debug start.
build/sim-debug.wasm: build/obj/Vsoc.cpp build/what_top.h
	clang++ $(CXXFLAGS) -Wl,--allow-undefined build/obj/*.cpp \
	  $(RUNTIME) what-verilator/harness/harness_debug.cpp -o $@
debug: build/sim-debug.wasm build/firmware64.hex build/design.kdb
# Firmware compiles in-browser with riscv-clang (firmware-only
# RISC-V clang, lazy-loaded on first use, cached thereafter);
# hello.c/start.S/link.ld are the source -- edit hello.c and
# `make` rebuilds only the ELF + hex. -g keeps DWARF for source
# breakpoints; source paths are project-relative so DWARF names
# include/firmware/hello.c. No RISC-V libc/compiler-rt: startup
# and linker script are the project's.
build/hello.elf: include/firmware/hello.c include/firmware/start.S include/firmware/link.ld Makefile
	mkdir -p build
	riscv-clang --target=riscv64-unknown-elf -march=rv64imac -mabi=lp64 \
	  -mcmodel=medany -O2 -g -ffreestanding -nostdlib -fuse-ld=lld \
	  -B/usr/bin -Wl,--no-relax -Wl,-T,include/firmware/link.ld \
	  include/firmware/start.S include/firmware/hello.c -o $@
build/firmware64.hex: build/hello.elf
	elf2hex --base 0x80000000 --size 1048576 --64 $< $@
sim: build/sim.wasm build/firmware64.hex
	cp build/firmware64.hex firmware64.hex
	wasirun build/sim.wasm
	mv wave.fst build/dump.fst
clean:
	rm -rf build firmware64.hex wave.fst
