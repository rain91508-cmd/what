# c910-hello — C910 (single-core patched extract) simulate + wave,
# built with the standard Verilator + Clang shell commands, like
# cva6-hello. C1 scope: Simulate and a depth-1 waveform only.
# There is deliberately NO `debug` target: the C910 debug unit is
# the proprietary HAD (JTAG TAP), not RISC-V Sdext, so the Debug
# tab refuses this project by name (HAD debug is phase C3).
#
# Top is openC910 itself with the project harness
# (harness/harness.cpp: AXI RAM 1 MiB at 0x0, rvba = 0, UART
# 0x60000000, done 0x60000008), not a Tier A soc wrapper, so
# --trace-depth 1 records the 556 top-level pad_*/biu_pad_* port
# signals. Depth 2 would already be full-depth on this flattened
# hierarchy (260,461 trace decls, ~100 trace TUs) and is not a
# viable browser build; do not raise the depth casually.
# what-verilator/ is seeded by the shell on first use (vendored
# Verilator runtime); only the runtime is used here, the harness
# is a project file.
TOP      = openC910
VSRC     = $(wildcard src/*.v)
VFLAGS   = --top-module $(TOP) -O3 --x-assign fast --x-initial fast \
           -Wno-fatal
CXXFLAGS = -O2 -std=c++17 -fno-exceptions -fno-threadsafe-statics \
           -DVL_IGNORE_UNKNOWN_ARCH -DVM_TRACE=1 -DVM_TRACE_FST=1 \
           -include cstdint \
           -Ibuild/obj -Iwhat-verilator/runtime \
           -Iwhat-verilator/runtime/vltstd -Iwhat-verilator/deps
RUNTIME  = what-verilator/runtime/verilated.cpp \
           what-verilator/runtime/verilated_threads.cpp \
           what-verilator/runtime/verilated_fst_c.cpp \
           what-verilator/deps/compress_shim.cpp
.PHONY: all compile sim clean
all: build/sim.wasm build/firmware.hex build/kdb-attempt.stamp
compile: all
build/obj/VopenC910.cpp: c910.f Makefile $(VSRC)
	mkdir -p build/obj
	verilator --cc $(VFLAGS) --trace-fst --trace-depth 1 -Mdir build/obj -f c910.f
# One clang++ invocation over all generated TUs (~98 at depth 1):
# the shell compiles it per-TU across a pool of up to 4 workers
# with progress lines, instead of one serial unity compile.
build/sim.wasm: build/obj/VopenC910.cpp harness/harness.cpp
	clang++ $(CXXFLAGS) build/obj/*.cpp $(RUNTIME) \
	  harness/harness.cpp -o $@
# KDB attempt, honest refusal expected: --json-only on this design
# emits ~167 MiB of AST JSON (tree ~144 MiB + meta ~23 MiB), over
# the 64 MiB KDB cap, so what-kdb refuses by name and no
# build/design.kdb is produced. The attempt is non-fatal (the `-`
# recipe prefix): Compile still succeeds and Simulate/wave work;
# only the hierarchy/source viewer is unavailable (phase C2).
# The stamp records the attempt so recompiles do not re-emit
# 167 MiB of JSON every time; the JSON itself is deleted. Delete
# build/kdb-attempt.stamp (or make clean) to retry, e.g. after a
# cap raise.
build/kdb-attempt.stamp: c910.f Makefile $(VSRC)
	mkdir -p build/kdb-obj
	-verilator --json-only $(VFLAGS) -Mdir build/kdb-obj -f c910.f
	-what-kdb --top $(TOP) build/kdb-obj/VopenC910.tree.json build/kdb-obj/VopenC910.tree.meta.json -o build/design.kdb
	-rm -rf build/kdb-obj
	printf 'KDB attempted at compile time; see the compile log for the result (expected: refused, AST JSON over the 64 MiB cap). Delete this stamp to retry.\n' > $@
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
build/firmware.hex: build/hello.elf
	elf2hex --base 0 --size 1048576 --64 $< $@
sim: build/sim.wasm build/firmware.hex
	cp build/firmware.hex firmware.hex
	wasirun build/sim.wasm
	mv wave.fst build/dump.fst
clean:
	rm -rf build firmware.hex wave.fst
