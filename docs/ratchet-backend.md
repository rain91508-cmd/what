# Ratchet backend (cycle-level Rust models, Makefile-based)

Status: phase 2 + Debug. Grill G1–G6 (2026-12-23): shell `rustc`
command + ratchet backend, lazy-tools prerelease split assets,
ratchet-derive expansion, driver check stated not run, OPFS rlib
cache, stdlib pipeline demo (superseded same day by the
ratchet-picorv32 demo). Debug support routes ratchet Makefile
projects into the ring-v2 debug session (generic contract in
docs/debug-contract.md, "Ratchet backend"). Phase 1 (the `rustc`
shell command) is docs/rustc-wasm.md; this doc is the backend
built on it.

Ratchet is a cycle-level hardware modeling library in plain Rust
(components, interfaces, tick simulator, FST tracing, KDB emission
for WHAT hierarchy browsing). The demos' function simulation
defaults to the Variant B frontend (`ratchet-frontend` +
`ratchet-run`, no rustc); the rustc path compiles a ratchet model
to `wasm32-wasip1` in the browser and runs it with `wasirun` for
Debug/CRG/formal. Either way the model writes
`build/dump.fst` + `build/design.kdb`,
which WHAT adopts automatically like any Makefile build's outputs.

## Shape: Makefile-based, by design

Unlike the Verilator backend there is no built-in project flow:
ratchet projects are Makefile projects. Selecting backend
`ratchet` in project settings records intent (and the manifest
value round-trips), but Compile/Simulate delegate to the project's
`compile`/`sim` make targets exactly as for any Makefile project
(G6: Makefile settings always win), and Debug delegates to its
`debug` target (below). A `ratchet` project **without** a Makefile
refuses by name — `ratchet backend needs a Makefile — see
ratchet-picorv32 demo` — instead of falling through to Icarus, for
Debug as for Compile/Simulate. Copy the demo's Makefile as the
starting point for a new design.

## Architecture

Shell commands do the work, all lazy-loaded on first use and
cached after (nothing downloads on page load or project import):

- `ratchet-expand --out-dir <dir> <files...>` — rewrites the
  ratchet proc-macros (`#[cl_component]`, `#[cl_impl]`, `ClTrace`,
  …) into plain Rust. The browser has no cargo and no proc-macro
  support, so expansion is a syntactic source-to-source pass that
  runs before rustc; anything it cannot expand refuses by name.
- `rustc` — stable rustc compiled to WASM (docs/rustc-wasm.md),
  default target `wasm32-wasip1`. `--extern`/`-L` paths are
  remapped into the project VFS, and compiled rlibs are cached in
  OPFS keyed by inputs, so repeat builds of unchanged crates are
  cache hits instead of recompiles.
- `wasirun` — runs the model WASM under the WASI host; project
  files are the filesystem, so `build/design.kdb`/`build/dump.fst`
  land in the project and are adopted by WHAT.
- `ratchet-frontend <args...>` — the Variant B frontend
  (`ratchet-frontend.wasm`, ~6.4 MB, lazy-fetched like
  ratchet-expand): `emit-tb-wasm <model.rs> <out.wasm>` compiles a
  CL model straight to a host-driven wasm plus its
  `<out.wasm>.json` sidecar descriptor table, no rustc, no rlibs.
  The shipped wasm is built from a patched copy of the frontend
  tree (`tools/ratchet-frontend/patch-frontend.py`): upstream
  `emit_wasm` computes its parse-cache dir via
  `std::env::temp_dir()`, which panics on wasm32-wasip1, so the
  unpatched wasm traps under a WASI host; the patch caches in
  `.ratchet-frontend-cache/` inside the preopen (filtered out of
  project writeback), native behaviour unchanged.
- `ratchet-run <model.wasm> <firmware.hex> [dump.fst]
  [design.kdb]` — executes a frontend-emitted model under the
  vendored JS host
  (`ratchet/host/{ratchet-host,elab,fst,kdb}.mjs`): construct,
  elaborate, tick loop, UART streamed to stdout, FST/KDB
  returned as bytes and written back to the project. It drives
  the SocCL construct contract (`SocCL::construct(&mut Sim,
  Vec<u32>)` registering a `cpu` component of any type — its
  descriptor is discovered from the registered component and
  its layout read as `s_<desc.name>`, with
  reg_pc/count_instr/trap fields, count_cycle optional — plus
  `tb` SocTbCL with code/uart/uart_len/done/resetn fields; the
  summary line is labelled by cpu descriptor, `picorv32` for
  Picorv32CL and `cv32e40p` for a CV32E40P component) and
  refuses by name when the plain method, components, or fields
  are missing (construct deposits the firmware Vec into
  `tb.code` itself; the canonical Vec header is
  {cap, ptr, len}). The browser host's FST
  stores its time table raw (no zlib), so dumps are valid but
  somewhat larger than the rustc path's.

The ratchet sources are **seeded** into the project as
`what-ratchet/` on first use (like `what-verilator/`):

```
what-ratchet/
  src/ratchet/*.rs          ratchet crate
  src/ratchet_derive/*.rs   ratchet-derive (elab core; runtime
                            dependency of the ratchet crate)
  src/ratchet_stdlib/*.rs   ratchet-stdlib crate
  src/ratchet_kdb/*.rs      ratchet-kdb crate (KDB writer)
  src/ratchet_sv/*.rs       ratchet-sv (formal's dependency)
  src/ratchet_compose/*.rs  ratchet-compose (formal's dependency)
  src/ratchet_formal/*.rs   ratchet-formal (SMT encoding, CRG,
                            discharge; patched, see below)
  src/ratchet_verify/*.rs   ratchet-verify, `crg` feature
                            (patched doc only)
  ratchet-stdlib/src/*.rs   duplicates for formal corpus.rs's
                            ../../ratchet-stdlib/src include_str!s
  deps/<crate>/src/...      adler2, miniz_oxide, twox-hash,
                            lz4_flex, fst-writer, unicode-ident,
                            proc-macro2, quote, syn
```

The seed is pinned in `web-client/public/ratchet/PIN.json`
(ratchet @f9eed09, dependency versions/checksums, every patch,
the solver-bridge protocol, the ratchet-expand.wasm /
ratchet-frontend.wasm / host-JS hashes, and the
update procedure via `web-client/scripts/vendor-ratchet.py`);
updating WHAT reseeds it. Because the make planner only
tracks project files, seed paths appear only in Makefile recipes,
never as prerequisites — seed-backed rules depend on the Makefile
instead, so after a WHAT update, `make clean` once to rebuild
expansions/rlibs against the new seed.

Each crate compiles by hand in dependency order (no cargo):
adler2 → miniz_oxide, twox_hash → lz4_flex, then fst_writer
(edition 2024; the rest edition 2021), unicode_ident →
proc_macro2 → quote → syn, then the ratchet crates, then the
model binary. ratchet/ratchet-stdlib/ratchet-kdb/ratchet-verify
pass through `ratchet-expand` first; ratchet-derive, ratchet-sv,
ratchet-compose and ratchet-formal contain no ratchet macros and
compile straight from the seed. Since the elaboration core moved into
ratchet-derive, the ratchet crate depends on it at runtime, so
the syn chain is part of every build now, not only crg/formal. Feature cfgs match the upstream dependency graph
(e.g. miniz_oxide `with-alloc`, lz4_flex `std`/`frame`/…, syn
`full`/`parsing`/`printing`/`visit`/`derive`/`clone-impls`) with one
deliberate divergence: the `proc-macro` feature of
proc-macro2/quote/syn is off (no libproc_macro in
wasm32-wasip1; proc-macro2's fallback implementation runs).
The demo Makefile is the reference recipe, with
`-O -C overflow-checks=on` throughout. The syn/derive/formal/sv/verify
rlibs are large and slow to compile first time; formal/sv/verify
are only built for targets that depend on them (`make crg`/
`make formal` in the demo), while syn + ratchet-derive are
needed by Simulate/Debug too (OPFS-cached after the first build).

Known issue (2027-01-01): that formal rlib does not currently
compile in the browser at all. Browser rustc 1.98.1
(wasm32-wasip1-threads) ICEs on `libratchet_formal.rlib`
after ~2 minutes (`thread 'rustc' panicked at
/rust/deps/stacker-0.1.21/src/alloc_stack_restore_guard.rs:24:9`,
then a thread `unreachable` trap), so `make formal` and
`make crg` in both ratchet demos fail at that crate and
neither demo runs in the browser yet. Per-crate Makefile
flag overrides tried on ratchet_formal only, all still ICE:
`-C codegen-units=1`; `-C opt-level=1` and `-C opt-level=0`,
each with `-C overflow-checks=off -C codegen-units=1
-C debuginfo=0`; plus `-C debug-assertions=off`,
`-C embed-bitcode=no`, `-C codegen-units=64` and
`-Z threads=1` variants. No override is kept in the demo
Makefiles, since none fixes it; Compile/Simulate/Debug do
not build ratchet-formal and are unaffected. The fix needs
the upstream/frontend side (a smaller or split
ratchet-formal crate — the seeded crate is ~122k lines — or
a larger browser-rustc worker stack). Remove this note once
browser E2E shows `make formal` printing `formal demo done:
3 properties proved` and `make crg` printing `all 32
samples legal`.

## Driver check: not run in the browser

Every ratchet build states it plainly: **the ratchet driver check
is not run in the browser** (syntactic checks only — expansion and
rustc type/borrow checking). The driver (the semantic
multiple-driver / interface discipline check) stays native/CI. A
model that compiles and simulates here can still fail the driver
check there; treat the browser as the fast loop, CI as the gate.

## Solver discharge: single-solver z3 via `env.smt_eval`

ratchet-formal's SMT discharge and CRG sampling, and
ratchet-verify's CRG adapter over them, run in the browser on
exactly one solver: z3 behind the synchronous host import
`env.smt_eval(ptr, len, outPtr, outCap) -> len` (docs/z3.md),
provided by `wasirun` and not by Simulate. Upstream discharges
through solver subprocesses with z3+cvc5 pair agreement; the
vendored seed patches that out (PIN.json lists every patch):
`smt.rs` discharge, `crg.rs`'s incremental Session (now a
bounded transcript replayed per query), and `solver.rs`
configuration (default single-engine z3; pair/non-z3 shapes
refuse by name, including via `RATCHET_FORMAL_SOLVERS`/
`RATCHET_FORMAL_AGREEMENT`). **No two-solver agreement is
claimed from a browser run** — a verdict is z3's alone, and
summaries label it single-solver. The host z3 context is shared
per guest run, so every query starts with `(reset)` and replays
its declarations/assertions for isolation; CRG push/pop are
guest-side transcript truncation. Per-query timeouts are z3's
`:timeout` option (the host call cannot be interrupted from the
guest); `unknown` is never a proof. Binaries using the bridge
link with `--allow-undefined` so `env.smt_eval` stays an import.
The formal SV-tool legs (yosys/sby subprocesses, CL↔SV
refinement) have no browser equivalent and skip/refuse by name.
Native builds of the vendored seed compile, but discharge is a
named error there — use upstream ratchet-formal natively.

## Demos: ratchet-picorv32 and ratchet-cv32e40p

`examples/projects/ratchet-picorv32/` — PicoRV32 converted to
ratchet CL components, running the same `hello.c` firmware as the
picorv32-hello RTL demo (`Hello from PicoRV32! fib(12) = 144`).
`Picorv32CL` transliterates `picorv32.v` at that demo's
configuration (slow PCPI mul/div, no compressed ISA, dualport
regs, two-stage shift); `SocTbCL` mirrors `soc_tb.v` (128 KB RAM,
UART at `0x10000000`, done at `0x20000000`, 10-cycle reset,
watchdog, trap watcher; debug ROM omitted). The Makefile builds
the firmware with `riscv-clang` + `elf2hex` (dense layout at 0).
Function simulation defaults to the Variant B frontend: Compile
(`make compile`) emits `build/model.wasm` and Simulate
(`make sim`) runs it under `ratchet-run`; WHAT adopts
`build/dump.fst` for the waveform tab and hierarchy/signals are
browsed from the FST itself (try `TOP.cpu.reg_pc[31:0]`). Trace-compared against the RTL under
Verilator: 29905/29905 cycles identical (state, pc, memory
interface, trap, count_instr), plus one final cycle acknowledging
the DONE write that soc_tb `$finish`es on. The model does not use
ratchet-stdlib, so its Makefile skips that rlib. Testbench RAM is
a 128-word code array plus a sparse 128-word write overlay —
larger firmware/write footprints refuse by name.

`make crg` runs `src/crg_main.rs`: constrained-random OP-IMM
stimulus (ratchet-verify CRG adapter; hard legality, `dist`,
soft, solve-before) printed with encodings, legality re-checked
per sample. `make formal` runs `src/formal_main.rs`: three
PicoRV32-shaped properties proved by negation plus a SAT model
check, single-solver z3 as above. Both build the
verify/formal/sv/syn rlib chain on first use (minutes, OPFS-cached
after) and run under `wasirun` with the `env.smt_eval` bridge.

The frontend path (`ratchet-frontend emit-tb-wasm src/model.rs
build/model.wasm`, 0 fallbacks, then `ratchet-run`; `make
frontend` is an alias for `make sim`) prints the same UART and
29906 cycles / pc=0x000000b8 / count_instr=5458 summary as the
rustc path and writes `build/dump.fst` for the waveform tab plus
`build/design.kdb` (host `emitKdb` after elaboration, from the
elaborated registration state joined with the sidecar tables)
for hierarchy browsing and driver tracing. Rebuilding
`build/model.wasm` removes `build/design.kdb` so a stale KDB is
never paired with a changed model (WHAT clears the loaded KDB
on adoption; the next Simulate rewrites it). `make rustc-sim`
keeps the old expand+rustc+wasirun batch path, writing the same
`build/design.kdb` + `build/dump.fst`; `make
debug`/`crg`/`formal` are unchanged rustc targets.

`examples/projects/ratchet-cv32e40p/` is the same shape with a
CV32E40P cpu component in place of `Picorv32CL`: the same SocCL
construct contract and `ratchet-run` flow (above), with the cpu
descriptor discovered from the registered `cpu` component
(reg_pc/count_instr/trap fields) and the summary line labelled
`cv32e40p:` instead of `picorv32:`.

Debug works on the ratchet-picorv32 demo: the Makefile `debug`
target builds `build/sim-debug.wasm` (the same model plus a
debug harness implementing the ring-v2 contract) and
`build/hello.elf`, and the
Debug tab pauses at the firmware entry, with breakpoints,
single-step, halt, one write watchpoint, register/memory pokes
and a waveform snapshot on halt. `ebreak` in firmware pauses as a
breakpoint. The contract is generic — docs/debug-contract.md
"Ratchet backend" is what another ratchet RISC-V model implements
to get the same Debug tab; nothing demo-specific is wired into
WHAT.

## Honest limits

- **No cargo, no proc-macros beyond ratchet's.** Dependencies are
  the seeded set, compiled as explicit rlib rules; adding a crate
  means seeding its source and writing its rule (feature cfgs and
  `--extern`s by hand). Other proc-macro attributes refuse by name.
- **Debug is contract-scoped.** Debug needs a Makefile `debug`
  target building `build/sim-debug.wasm` with the ring-v2 env
  imports plus `build/hello.elf`; without a Makefile, without
  that target, or with missing imports the Debug tab refuses by
  name. V1 geometry is fixed: RV32, RAM 128 KiB at 0, pause
  between ticks at an instruction boundary, 32 breakpoints, one
  write watchpoint, no PC/CSR writes (docs/debug-contract.md
  "Ratchet backend").
- **Frontend path scope.** `ratchet-run` drives the SocCL
  construct contract only (above) — any cpu component type
  carrying reg_pc/count_instr/trap, but the SocTbCL testbench
  shape; other testbench shapes refuse by name until the host
  contract grows. It produces no debug
  artifact; Debug still runs the rustc path. KDB generation is
  field-level driver derivation with a 48M-pair guard: very
  large designs refuse by name instead of OOMing the host.
- **Compile time.** The demo's default frontend compile/simulate
  downloads only the frontend + riscv-clang assets (lazy, cached
  after) and emits in seconds. The first rustc-path build
  (`rustc-sim`/`debug`/`crg`/`formal`) downloads the rustc
  toolchain (split lazy-tools assets, cached in OPFS after) and
  compiles the dependency crates — minutes; the OPFS rlib cache
  makes repeat builds fast. `make crg`/`make formal` add the large
  syn/formal/sv/verify chain on first use, and the first solver
  call downloads the z3 assets (docs/z3.md).
- **Cross-origin isolation required** (SharedArrayBuffer for the
  rustc host, as in docs/rustc-wasm.md): without COOP/COEP —
  notably in-app WebViews and some Safari contexts — the toolchain
  refuses by name; open WHAT in a full browser (Chrome/Firefox).
- Cycle-level only: ratchet ticks are the time model; there is no
  `#delay` timing and no Verilog co-simulation in v1.
