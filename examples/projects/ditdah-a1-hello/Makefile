# ditdah-a1-hello — ditdah-a1 (CHI configuration, reduced test2
# config + DMI debug) built with the standard Verilator + Clang
# shell commands, mirroring cva6-hello. what-verilator/ is seeded
# by the shell on first use: the vendored Verilator runtime and
# harness. The SoC template (AXI RAM/console/done shell around
# DitDahA1) is a project file, src/what_tier_a_ditdah.sv; it also
# passes the core's dmi_* debug ports through to the project
# debug harness (harness/harness_debug_dmi.cpp, `make debug`),
# which drives the core's real RISC-V Debug Module — there are
# no dbg_* shim ports. See README "Debug" and
# docs/verilator-backend.md.
TOP      = soc
VSRC     = $(wildcard src/*.sv)
TEMPLATE = src/what_tier_a_ditdah.sv
VFLAGS   = --top-module $(TOP) -O3 --x-assign fast --x-initial fast \
           -Wno-fatal -Mdir build/obj
CXXFLAGS = -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics \
           -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 \
           -DWHAT_TRACE_FST=1 -DWHAT_RESET_CYCLES=10 \
           -DWHAT_TIMEOUT_CYCLES=1000000 \
           -include cstdint \
           -Ibuild/obj -Ibuild -Iwhat-verilator/runtime \
           -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
RUNTIME  = what-verilator/runtime/verilated.cpp \
           what-verilator/runtime/verilated_threads.cpp \
           what-verilator/runtime/verilated_fst_c.cpp \
           what-verilator/deps/compress_shim.cpp
.PHONY: all compile sim debug clean
all: build/design.kdb build/sim.wasm build/firmware64.hex build/hello.elf
compile: all
build/obj/Vsoc.cpp: ditdah.f Makefile $(VSRC)
	mkdir -p build/obj
	verilator --cc $(VFLAGS) --trace-fst --trace-depth 99 -f ditdah.f $(TEMPLATE)
build/design.kdb: ditdah.f Makefile $(VSRC)
	mkdir -p build/obj
	verilator --json-only $(VFLAGS) -f ditdah.f $(TEMPLATE)
	what-kdb --top $(TOP) build/obj/Vsoc.tree.json build/obj/Vsoc.tree.meta.json -o $@
build/what_top.h:
	mkdir -p build
	printf '#pragma once\n#define WHAT_TOP_HEADER "Vsoc.h"\n#define WHAT_TOP_CLASS Vsoc\n#define WHAT_TOP_NAME "soc"\n#include WHAT_TOP_HEADER\n' > $@
build/sim.wasm: build/obj/Vsoc.cpp build/what_top.h
	clang++ $(CXXFLAGS) build/obj/*.cpp $(RUNTIME) \
	  what-verilator/harness/harness.cpp -o $@
# Debug variant: same verilated model, the project debug harness
# swapped in for the seeded harness_debug.cpp. The harness drives
# the core's real Debug Module through the template's dmi_* ports
# and implements the ring v2 protocol toward the debug sim
# worker; env.ring_*/bp_load/options_load/fst_snapshot stay
# imports for the worker (--allow-undefined). The generated TU
# list is only known after verilate, so this is a second serial
# clang++ invocation (minutes at this scale) on first Debug start.
build/sim-debug.wasm: build/obj/Vsoc.cpp build/what_top.h harness/harness_debug_dmi.cpp
	clang++ $(CXXFLAGS) -Wl,--allow-undefined build/obj/*.cpp \
	  $(RUNTIME) harness/harness_debug_dmi.cpp -o $@
debug: build/sim-debug.wasm build/firmware64.hex build/design.kdb build/hello.elf
# Firmware builds in-browser from the shipped sources with
# riscv-clang (firmware-only RISC-V clang, lazy-loaded on first
# use, cached thereafter): the ditdah-a1 bare-metal runtime
# (runtime/start.S, runtime/console.S, runtime/link.ld) plus the
# console test program (tests/console.c). The -D constants and
# --defsym values are the linux-chi-dmi-test configuration
# values, exactly as the repo's scripts/build_software.py
# derives them from configs/linux-chi-dmi-test.json (2 harts,
# RAM 1 MiB at 0x80000000, console at 0x10000000, local
# interrupt block at 0x02000000, 512-byte per-hart stacks).
# They are the only configuration data the program consumes;
# the configuration hash the repo build records lives in its
# build manifest and is checked by the repo's native
# testbenches, not here. -g keeps DWARF for source breakpoints;
# source paths are project-relative. The march adds the A
# extension over the repo build's rv64i baseline because the
# console test takes an AMO spinlock around each message print
# (see include/firmware/tests/console.c).
FWSRC    = include/firmware/runtime/start.S \
           include/firmware/runtime/console.S \
           include/firmware/tests/console.c
build/software.elf: $(FWSRC) include/firmware/runtime/link.ld Makefile
	mkdir -p build
	riscv-clang --target=riscv64-unknown-elf \
	  -march=rv64ia_zicsr_zifencei_zicntr_zihpm \
	  -DDITDAH_HART_COUNT=2 -DDITDAH_RAM_BASE=2147483648 \
	  -DDITDAH_RAM_BYTES=1048576 -DDITDAH_ASID_BITS=9 \
	  -DDITDAH_PMP_ENTRIES=16 -DDITDAH_HPM_COUNTERS=0 \
	  -DDITDAH_SSTC=1 -DDITDAH_SSNPM=0 -DDITDAH_MISALIGNED=0 \
	  -DDITDAH_CONSOLE_BASE=268435456 \
	  -mabi=lp64 -mcmodel=medany -Os -g -ffreestanding \
	  -fno-builtin -fno-stack-protector -msmall-data-limit=0 \
	  -nostdlib -fuse-ld=lld -B/usr/bin \
	  -Wl,--no-relax -Wl,-T,include/firmware/runtime/link.ld \
	  -Wl,--defsym=__ram_base=2147483648 \
	  -Wl,--defsym=__ram_bytes=1048576 \
	  -Wl,--defsym=__hart_count=2 \
	  -Wl,--defsym=__stack_bytes=512 \
	  -Wl,--defsym=__console_base=268435456 \
	  -Wl,--defsym=__local_interrupt_base=33554432 \
	  $(FWSRC) -o $@
# The debug session resolves the firmware ELF at build/hello.elf
# (its default candidate path); the same image.
build/hello.elf: build/software.elf
	mkdir -p build
	cp build/software.elf $@
build/firmware64.hex: build/software.elf
	elf2hex --base 0x80000000 --size 1048576 --64 $< $@
sim: build/sim.wasm build/firmware64.hex
	cp build/firmware64.hex firmware64.hex
	wasirun build/sim.wasm
	mv wave.fst build/dump.fst
clean:
	rm -rf build firmware64.hex wave.fst
