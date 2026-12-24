# ratchet-picorv32 — PicoRV32 as ratchet CL components (cycle-level
# Rust model), built with the WHAT shell toolchain: ratchet-expand +
# rustc + wasirun, running the same hello.c firmware as the
# picorv32-hello RTL demo. See docs/ratchet-backend.md.
#
# Flow: what-ratchet/ is seeded by the shell on first use (the
# ratchet / ratchet_stdlib / ratchet_kdb sources plus their small
# dependency crates). There is no cargo and no proc-macro support in
# the browser, so each crate is built by hand, in dependency order:
#   1. ratchet-expand rewrites the #[cl_component]/#[cl_impl] derives
#      (and friends) into plain Rust under build/expanded/<crate>/;
#   2. rustc compiles each crate to an rlib in build/ (the shell
#      caches rlibs in OPFS, so repeat builds are fast);
#   3. the model (src/main.rs, also expanded, so you can define your
#      own components in it) links against the three ratchet rlibs
#      as build/sim.wasm; `make sim` runs it with wasirun. The model
#      writes build/design.kdb + build/dump.fst, which WHAT adopts
#      automatically for hierarchy browsing and the waveform tab.
#
# Seed files (what-ratchet/...) appear only in recipes, never as
# prerequisites: the make planner only tracks project files, so the
# seed-backed rules depend on this Makefile instead. After a WHAT
# update reseeds what-ratchet/, run `make clean` once so stale
# expansions/rlibs are rebuilt against the new seed.
#
# Note: the ratchet driver check is not run in the browser
# (syntactic checks only); the ratchet driver stays native/CI.
# There is no Debug support for the ratchet backend — Compile,
# Simulate and the waveform tab only.
#
# First build downloads the rustc toolchain (lazy, cached after)
# and compiles eight crates; expect minutes the first time.

# --cap-lints allow: expanded stdlib code warns thousands of times;
# the warnings are not actionable in the browser and flood the log.
RFLAGS = --target wasm32-wasip1 -O -C overflow-checks=on --cap-lints allow -L dependency=build

.PHONY: all compile sim clean
all: compile
compile: build/sim.wasm
sim: compile build/firmware.hex
	wasirun build/sim.wasm
# Same hello.c as picorv32-hello, built with riscv-clang (dense
# layout at 0; tcc32's sparse layout would need a sparse code
# array in the testbench and bloats the KDB).
build/firmware.hex: include/firmware/hello.c include/firmware/link.ld
	mkdir -p build
	riscv-clang --target=riscv32-unknown-elf -march=rv32im -mabi=ilp32 -nostdlib -Os -ffreestanding -fuse-ld=lld -B/usr/bin -Wl,--no-relax -Wl,-T,include/firmware/link.ld include/firmware/hello.c -o build/hello.elf
	elf2hex --size 131072 build/hello.elf $@
clean:
	rm -rf build

# --- dependency crates (seeded sources, feature cfgs as upstream) ---
build/libadler2.rlib: Makefile
	mkdir -p build
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name adler2 what-ratchet/deps/adler2/src/lib.rs -o $@
build/libminiz_oxide.rlib: build/libadler2.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name miniz_oxide --cfg 'feature="with-alloc"' --extern adler2=build/libadler2.rlib what-ratchet/deps/miniz_oxide/src/lib.rs -o $@
build/libtwox_hash.rlib: Makefile
	mkdir -p build
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name twox_hash --cfg 'feature="xxhash32"' what-ratchet/deps/twox-hash/src/lib.rs -o $@
build/liblz4_flex.rlib: build/libtwox_hash.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name lz4_flex --cfg 'feature="std"' --cfg 'feature="alloc"' --cfg 'feature="safe-encode"' --cfg 'feature="safe-decode"' --cfg 'feature="frame"' --cfg 'feature="checked-decode"' --extern twox_hash=build/libtwox_hash.rlib what-ratchet/deps/lz4_flex/src/lib.rs -o $@
build/libfst_writer.rlib: build/liblz4_flex.rlib build/libminiz_oxide.rlib Makefile
	rustc $(RFLAGS) --edition 2024 --crate-type rlib --crate-name fst_writer --extern lz4_flex=build/liblz4_flex.rlib --extern miniz_oxide=build/libminiz_oxide.rlib what-ratchet/deps/fst-writer/src/lib.rs -o $@

# --- ratchet crates: expand the derives, then compile the rlib ---
# The lib.rs target stands for the whole expanded crate directory.
build/expanded/ratchet/lib.rs: Makefile
	mkdir -p build/expanded/ratchet
	ratchet-expand --out-dir build/expanded/ratchet what-ratchet/src/ratchet/*.rs
build/libratchet.rlib: build/expanded/ratchet/lib.rs build/libfst_writer.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet --extern fst_writer=build/libfst_writer.rlib build/expanded/ratchet/lib.rs -o $@
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_stdlib --extern ratchet=build/libratchet.rlib build/expanded/ratchet_stdlib/lib.rs -o $@
build/expanded/ratchet_kdb/lib.rs: Makefile
	mkdir -p build/expanded/ratchet_kdb
	ratchet-expand --out-dir build/expanded/ratchet_kdb what-ratchet/src/ratchet_kdb/*.rs
build/libratchet_kdb.rlib: build/expanded/ratchet_kdb/lib.rs build/libratchet.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_kdb --extern ratchet=build/libratchet.rlib build/expanded/ratchet_kdb/lib.rs -o $@

# --- the model ---
build/expanded/model/main.rs: src/main.rs Makefile
	mkdir -p build/expanded/model
	ratchet-expand --out-dir build/expanded/model src/main.rs
build/sim.wasm: build/expanded/model/main.rs build/libratchet.rlib build/libratchet_kdb.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type bin --crate-name model --extern ratchet=build/libratchet.rlib --extern ratchet_kdb=build/libratchet_kdb.rlib build/expanded/model/main.rs -o $@
