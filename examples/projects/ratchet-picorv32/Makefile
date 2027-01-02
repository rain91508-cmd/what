# ratchet-picorv32 — PicoRV32 as ratchet CL components (cycle-level
# Rust model), built with the WHAT shell toolchain, running the
# same hello.c firmware as the picorv32-hello RTL demo. See
# docs/ratchet-backend.md.
#
# Function simulation defaults to the Variant B frontend: the
# Compile button (`make compile`) runs ratchet-frontend
# emit-tb-wasm on src/model.rs -> build/model.wasm (+ .json
# sidecar, 0 fallbacks) and builds the firmware hex; the Simulate
# button (`make sim`, alias `make frontend`) executes it with
# ratchet-run under the vendored JS host — no ratchet-expand, no
# rustc, no rlibs — writing build/dump.fst + build/design.kdb
# (host emitKdb after elaboration) and printing the UART +
# summary, adopted for hierarchy browsing, driver tracing and
# the waveform tab. Rebuilding build/model.wasm removes any
# build/design.kdb, so a stale KDB is never paired with a
# changed model (WHAT clears the loaded KDB until the next
# Simulate rewrites it). `make rustc-sim` is the old rustc batch
# path and writes the same build/design.kdb + build/dump.fst.
#
# The rustc path (rustc-sim / debug / crg / formal): what-ratchet/
# is seeded by the shell on first use (the ratchet /
# ratchet_stdlib / ratchet_kdb sources plus their small dependency
# crates). There is no cargo and no proc-macro support in the
# browser, so each crate is built by hand, in dependency order:
#   1. ratchet-expand rewrites the #[cl_component]/#[cl_impl] derives
#      (and friends) into plain Rust under build/expanded/<crate>/;
#   2. rustc compiles each crate to an rlib in build/ (the shell
#      caches rlibs in OPFS, so repeat builds are fast);
#   3. the model (src/model.rs, also expanded, so you can define your
#      own components in it) links against the ratchet rlibs with a
#      harness: src/main.rs as build/sim.wasm for `make rustc-sim`
#      (wasirun; writes build/design.kdb + build/dump.fst, adopted
#      automatically for hierarchy browsing, driver tracing and
#      the waveform tab), or src/debug_main.rs as
#      build/sim-debug.wasm for the Debug tab (`make debug`). The
#      debug harness pauses the model between ticks at fetch
#      boundaries and speaks the ring v2 protocol over env.*
#      imports (see src/debug_main.rs); the debug link therefore
#      adds --allow-undefined so those imports stay imports, and
#      wasirun/Simulate refuse the debug artifact by name. Batch
#      Simulate never contains debug code.
#   4. `make crg` / `make formal` additionally build the
#      ratchet-verify (crg feature) + ratchet-formal (+ ratchet-sv,
#      ratchet-compose, fst_writer and the
#      syn/quote/proc-macro2/unicode-ident chain) rlibs
#      and run src/crg_main.rs (constrained-random OP-IMM
#      stimulus) / src/formal_main.rs (small properties proved by
#      negation) as build/crg.wasm / build/formal.wasm. Solver
#      discharge is single-solver z3 through the host import
#      env.smt_eval (docs/z3.md), so those links also add
#      --allow-undefined; wasirun provides the bridge, Simulate
#      does not. There is no cvc5 in the browser and no
#      two-solver agreement claim. These rlibs are large
#      (formal/sv/verify): the first crg/formal build compiles
#      minutes of extra crates. The syn chain + ratchet-derive
#      are needed by rustc-sim/debug too (the ratchet crate calls
#      the elaboration core in ratchet-derive at runtime).
#
# Seed files (what-ratchet/...) appear only in recipes, never as
# prerequisites: the make planner only tracks project files, so the
# seed-backed rules depend on this Makefile instead. After a WHAT
# update reseeds what-ratchet/, run `make clean` once so stale
# expansions/rlibs are rebuilt against the new seed.
#
# Note: the ratchet driver check is not run in the browser
# (syntactic checks only); the ratchet driver stays native/CI.
#
# The default frontend compile/simulate downloads only the
# frontend + riscv-clang assets (lazy, cached after) and emits in
# seconds. The first rustc-path build (rustc-sim/debug/crg/formal)
# downloads the rustc toolchain and compiles the dependency
# crates; expect minutes the first time, OPFS-cached after.

# --cap-lints allow: expanded stdlib code warns thousands of times;
# the warnings are not actionable in the browser and flood the log.
RFLAGS = --target wasm32-wasip1 -O -C overflow-checks=on --cap-lints allow -L dependency=build

.PHONY: all compile sim frontend rustc-sim debug crg formal clean
all: compile
# Default function-simulation compile: Variant B frontend emit
# (build/model.wasm) + firmware hex. No rustc, no rlibs.
compile: build/model.wasm build/firmware.hex
# Simulate button: ratchet-run under the JS host. Writes
# build/dump.fst + build/design.kdb (adopted for the waveform
# tab, hierarchy browsing and driver tracing).
sim: build/model.wasm build/firmware.hex
	ratchet-run build/model.wasm build/firmware.hex build/dump.fst build/design.kdb
frontend: sim
# Rustc batch path (was the old `make sim`): expand + rustc +
# wasirun. Writes the same build/design.kdb + build/dump.fst.
rustc-sim: build/sim.wasm build/firmware.hex
	wasirun build/sim.wasm
build/model.wasm: src/model.rs Makefile
	mkdir -p build
	ratchet-frontend emit-tb-wasm src/model.rs $@
	rm -f build/design.kdb
# Constrained-random OP-IMM stimulus (ratchet-verify CRG over
# ratchet-formal, single-solver z3 via env.smt_eval).
crg: build/crg.wasm
	wasirun build/crg.wasm
# Formal discharge demo: properties proved by negation
# (single-solver z3 via env.smt_eval; no pair agreement).
formal: build/formal.wasm
	wasirun build/formal.wasm
# Debug start runs `make debug`: the debug artifact plus the
# firmware ELF (with DWARF, for source-level debugging) and its
# hex image. The session seeds build/firmware.hex from the ELF
# so RAM and symbols come from one build; the harness reads it.
debug: build/sim-debug.wasm build/hello.elf build/firmware.hex
# Same hello.c as picorv32-hello, built with riscv-clang (dense
# layout at 0; tcc32's sparse layout would need a sparse code
# array in the testbench and bloats the KDB). -g for the Debug
# tab's DWARF line info; the hex image is unchanged by it.
build/hello.elf: include/firmware/hello.c include/firmware/link.ld
	mkdir -p build
	riscv-clang --target=riscv32-unknown-elf -march=rv32im -mabi=ilp32 -nostdlib -Os -g -ffreestanding -fuse-ld=lld -B/usr/bin -Wl,--no-relax -Wl,-T,include/firmware/link.ld include/firmware/hello.c -o $@
build/firmware.hex: build/hello.elf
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
# --- syn/quote/proc-macro2 chain ---
# ratchet-derive (below) needs it, and the ratchet crate depends
# on ratchet-derive at runtime (elab core), so sim/debug build
# this chain too now; ratchet-sv/formal share it for crg/formal.
# The proc-macro feature of proc-macro2/quote/syn is off: there is
# no libproc_macro in wasm32-wasip1, so proc-macro2's fallback
# implementation runs. span_locations is the cfg proc-macro2's
# build.rs emits for its span-locations feature, passed by hand
# (no build scripts in the browser). See PIN.json notes.
build/libunicode_ident.rlib: Makefile
	mkdir -p build
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name unicode_ident what-ratchet/deps/unicode-ident/src/lib.rs -o $@
build/libproc_macro2.rlib: build/libunicode_ident.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name proc_macro2 --cfg 'feature="span-locations"' --cfg span_locations --extern unicode_ident=build/libunicode_ident.rlib what-ratchet/deps/proc-macro2/src/lib.rs -o $@
build/libquote.rlib: build/libproc_macro2.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name quote --extern proc_macro2=build/libproc_macro2.rlib what-ratchet/deps/quote/src/lib.rs -o $@
build/libsyn.rlib: build/libproc_macro2.rlib build/libquote.rlib build/libunicode_ident.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name syn --cfg 'feature="clone-impls"' --cfg 'feature="derive"' --cfg 'feature="full"' --cfg 'feature="parsing"' --cfg 'feature="printing"' --cfg 'feature="visit"' --extern proc_macro2=build/libproc_macro2.rlib --extern quote=build/libquote.rlib --extern unicode_ident=build/libunicode_ident.rlib what-ratchet/deps/syn/src/lib.rs -o $@

# --- ratchet crates: expand the derives, then compile the rlib ---
# ratchet-derive contains no ratchet macros (it is the expansion
# library plus the elaboration core the ratchet crate calls at
# runtime), so it compiles straight from the seed.
build/libratchet_derive.rlib: build/libsyn.rlib build/libproc_macro2.rlib build/libquote.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_derive --extern syn=build/libsyn.rlib --extern proc_macro2=build/libproc_macro2.rlib --extern quote=build/libquote.rlib what-ratchet/src/ratchet_derive/lib.rs -o $@
# The lib.rs target stands for the whole expanded crate directory.
build/expanded/ratchet/lib.rs: Makefile
	mkdir -p build/expanded/ratchet
	ratchet-expand --out-dir build/expanded/ratchet what-ratchet/src/ratchet/*.rs
build/libratchet.rlib: build/expanded/ratchet/lib.rs build/libfst_writer.rlib build/libratchet_derive.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet --extern fst_writer=build/libfst_writer.rlib --extern ratchet_derive=build/libratchet_derive.rlib build/expanded/ratchet/lib.rs -o $@
# This model does not use ratchet-stdlib, so its rlib is not a
# prerequisite of either binary; the rule is here for models
# copied from this Makefile that do (`make
# build/libratchet_stdlib.rlib`, then --extern it into the model
# link).
build/expanded/ratchet_stdlib/lib.rs: Makefile
	mkdir -p build/expanded/ratchet_stdlib
	ratchet-expand --out-dir build/expanded/ratchet_stdlib what-ratchet/src/ratchet_stdlib/*.rs
build/libratchet_stdlib.rlib: build/expanded/ratchet_stdlib/lib.rs build/libratchet.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_stdlib --extern ratchet=build/libratchet.rlib build/expanded/ratchet_stdlib/lib.rs -o $@
build/expanded/ratchet_kdb/lib.rs: Makefile
	mkdir -p build/expanded/ratchet_kdb
	ratchet-expand --out-dir build/expanded/ratchet_kdb what-ratchet/src/ratchet_kdb/*.rs
build/libratchet_kdb.rlib: build/expanded/ratchet_kdb/lib.rs build/libratchet.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_kdb --extern ratchet=build/libratchet.rlib build/expanded/ratchet_kdb/lib.rs -o $@
# ratchet-sv + ratchet-compose + ratchet-formal contain no
# ratchet macros (only source text they parse), so they compile
# straight from the seed without ratchet-expand, like
# ratchet-derive above. formal's corpus.rs include_str!s
# ../../ratchet-stdlib/src/*.rs, seeded as duplicates under
# what-ratchet/ratchet-stdlib/src/ for exactly that path, and
# ucis.rs include_str!s ucis-1.0.xsd beside it in the seed.
build/libratchet_sv.rlib: build/libratchet.rlib build/libsyn.rlib build/libproc_macro2.rlib build/libquote.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_sv --extern ratchet=build/libratchet.rlib --extern syn=build/libsyn.rlib --extern proc_macro2=build/libproc_macro2.rlib --extern quote=build/libquote.rlib what-ratchet/src/ratchet_sv/lib.rs -o $@
build/libratchet_compose.rlib: build/libratchet.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_compose --extern ratchet=build/libratchet.rlib what-ratchet/src/ratchet_compose/lib.rs -o $@
build/libratchet_formal.rlib: build/libratchet_sv.rlib build/libratchet_compose.rlib build/libfst_writer.rlib build/libsyn.rlib build/libproc_macro2.rlib build/libquote.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_formal --extern ratchet_sv=build/libratchet_sv.rlib --extern ratchet_compose=build/libratchet_compose.rlib --extern fst_writer=build/libfst_writer.rlib --extern syn=build/libsyn.rlib --extern proc_macro2=build/libproc_macro2.rlib --extern quote=build/libquote.rlib what-ratchet/src/ratchet_formal/lib.rs -o $@
# ratchet-verify with the crg feature (the example feature is
# off; its expanded example.rs is cfg'd out). Expanded like the
# other macro-using ratchet crates.
build/expanded/ratchet_verify/lib.rs: Makefile
	mkdir -p build/expanded/ratchet_verify
	ratchet-expand --out-dir build/expanded/ratchet_verify what-ratchet/src/ratchet_verify/*.rs
build/libratchet_verify.rlib: build/expanded/ratchet_verify/lib.rs build/libratchet.rlib build/libratchet_formal.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type rlib --crate-name ratchet_verify --cfg 'feature="crg"' --extern ratchet=build/libratchet.rlib --extern ratchet_formal=build/libratchet_formal.rlib build/expanded/ratchet_verify/lib.rs -o $@

# --- the model + harnesses ---
# main.rs / debug_main.rs declare `mod model;`, so each expanded
# directory carries its own expanded model.rs beside the harness.
build/expanded/model/main.rs: src/main.rs src/model.rs Makefile
	mkdir -p build/expanded/model
	ratchet-expand --out-dir build/expanded/model src/main.rs src/model.rs
build/sim.wasm: build/expanded/model/main.rs build/libratchet.rlib build/libratchet_kdb.rlib Makefile
	rustc $(RFLAGS) --edition 2021 --crate-type bin --crate-name model --extern ratchet=build/libratchet.rlib --extern ratchet_kdb=build/libratchet_kdb.rlib build/expanded/model/main.rs -o $@
build/expanded/debug/debug_main.rs: src/debug_main.rs src/model.rs Makefile
	mkdir -p build/expanded/debug
	ratchet-expand --out-dir build/expanded/debug src/debug_main.rs src/model.rs
build/sim-debug.wasm: build/expanded/debug/debug_main.rs build/libratchet.rlib Makefile
	rustc $(RFLAGS) -C link-arg=--allow-undefined --edition 2021 --crate-type bin --crate-name debug_model --extern ratchet=build/libratchet.rlib build/expanded/debug/debug_main.rs -o $@
# --- CRG + formal demos (single-solver z3 via env.smt_eval) ---
# No ratchet macros in either harness, so no expansion; the
# --allow-undefined link leaves env.smt_eval as the one host
# import wasirun provides (docs/z3.md). Simulate does not
# provide it and refuses these artifacts by that import.
build/crg.wasm: src/crg_main.rs build/libratchet_verify.rlib build/libratchet_formal.rlib Makefile
	rustc $(RFLAGS) -C link-arg=--allow-undefined --edition 2021 --crate-type bin --crate-name crg_main --extern ratchet_verify=build/libratchet_verify.rlib --extern ratchet_formal=build/libratchet_formal.rlib src/crg_main.rs -o $@
build/formal.wasm: src/formal_main.rs build/libratchet_formal.rlib Makefile
	rustc $(RFLAGS) -C link-arg=--allow-undefined --edition 2021 --crate-type bin --crate-name formal_main --extern ratchet_formal=build/libratchet_formal.rlib src/formal_main.rs -o $@
