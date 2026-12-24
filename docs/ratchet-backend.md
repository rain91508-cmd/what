# Ratchet backend (cycle-level Rust models, Makefile-based)

Status: phase 2. Grill G1–G6 (2026-12-23): shell `rustc` command +
ratchet backend, lazy-tools prerelease split assets, ratchet-derive
expansion, driver check stated not run, OPFS rlib cache, stdlib
pipeline demo (superseded same day by the ratchet-picorv32 demo). Phase 1 (the `rustc` shell command) is
docs/rustc-wasm.md; this doc is the backend built on it.

Ratchet is a cycle-level hardware modeling library in plain Rust
(components, interfaces, tick simulator, FST tracing, KDB emission
for WHAT hierarchy browsing). The backend compiles a ratchet model
to `wasm32-wasip1` in the browser and runs it with `wasirun`; the
model writes `build/design.kdb` + `build/dump.fst`, which WHAT
adopts automatically like any Makefile build's outputs.

## Shape: Makefile-based, by design

Unlike the Verilator backend there is no built-in project flow:
ratchet projects are Makefile projects. Selecting backend
`ratchet` in project settings records intent (and the manifest
value round-trips), but Compile/Simulate delegate to the project's
`compile`/`sim` make targets exactly as for any Makefile project
(G6: Makefile settings always win). A `ratchet` project **without**
a Makefile refuses by name — `ratchet backend needs a Makefile —
see ratchet-picorv32 demo` — instead of falling through to Icarus.
Copy the demo's Makefile as the starting point for a new design.

## Architecture

Three shell commands do the work, all lazy-loaded on first use and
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

The ratchet sources are **seeded** into the project as
`what-ratchet/` on first use (like `what-verilator/`):

```
what-ratchet/
  src/ratchet/*.rs          ratchet crate
  src/ratchet_stdlib/*.rs   ratchet-stdlib crate
  src/ratchet_kdb/*.rs      ratchet-kdb crate (KDB writer)
  deps/<crate>/src/...      adler2, miniz_oxide, twox-hash,
                            lz4_flex, fst-writer
```

The seed is pinned in `web-client/public/ratchet/PIN.json`
(ratchet @140f569, dependency versions/checksums, the one
fst-writer thiserror patch, the ratchet-expand.wasm hash, and the
update procedure via `web-client/scripts/vendor-ratchet.py`);
updating WHAT reseeds it. Because the make planner only
tracks project files, seed paths appear only in Makefile recipes,
never as prerequisites — seed-backed rules depend on the Makefile
instead, so after a WHAT update, `make clean` once to rebuild
expansions/rlibs against the new seed.

Each crate compiles by hand in dependency order (no cargo):
adler2 → miniz_oxide, twox_hash → lz4_flex, then fst_writer
(edition 2024; the rest edition 2021), then the three ratchet
crates (expanded first), then the model binary. Feature cfgs match
the upstream dependency graph (e.g. miniz_oxide `with-alloc`,
lz4_flex `std`/`frame`/…); the demo Makefile is the reference
recipe, with `-O -C overflow-checks=on` throughout.

## Driver check: not run in the browser

Every ratchet build states it plainly: **the ratchet driver check
is not run in the browser** (syntactic checks only — expansion and
rustc type/borrow checking). The driver (the semantic
multiple-driver / interface discipline check) stays native/CI. A
model that compiles and simulates here can still fail the driver
check there; treat the browser as the fast loop, CI as the gate.

## Demo: ratchet-picorv32

`examples/projects/ratchet-picorv32/` — PicoRV32 converted to
ratchet CL components, running the same `hello.c` firmware as the
picorv32-hello RTL demo (`Hello from PicoRV32! fib(12) = 144`).
`Picorv32CL` transliterates `picorv32.v` at that demo's
configuration (slow PCPI mul/div, no compressed ISA, dualport
regs, two-stage shift); `SocTbCL` mirrors `soc_tb.v` (128 KB RAM,
UART at `0x10000000`, done at `0x20000000`, 10-cycle reset,
watchdog, trap watcher; debug ROM omitted). The Makefile builds
the firmware with `riscv-clang` + `elf2hex` (dense layout at 0) and the model as
`build/sim.wasm`; Simulate runs it and WHAT adopts the KDB/FST
for hierarchy browsing, waveform and driver tracing (try
`TOP.cpu.reg_pc[31:0]`). Trace-compared against the RTL under
Verilator: 29905/29905 cycles identical (state, pc, memory
interface, trap, count_instr), plus one final cycle acknowledging
the DONE write that soc_tb `$finish`es on. The model does not use
ratchet-stdlib, so its Makefile skips that rlib. Testbench RAM is
a 128-word code array plus a sparse 128-word write overlay —
larger firmware/write footprints refuse by name.

## Honest limits

- **No cargo, no proc-macros beyond ratchet's.** Dependencies are
  the seeded set, compiled as explicit rlib rules; adding a crate
  means seeding its source and writing its rule (feature cfgs and
  `--extern`s by hand). Other proc-macro attributes refuse by name.
- **No Debug support.** There is no debug target or DM contract;
  the Debug tab refuses ratchet projects by name. Compile,
  Simulate and the waveform tab only.
- **Compile time.** First build downloads the rustc toolchain
  (split lazy-tools assets, cached in OPFS after) and compiles
  eight crates — minutes. The OPFS rlib cache makes repeat builds
  fast; editing `main.rs` recompiles only the model.
- **Cross-origin isolation required** (SharedArrayBuffer for the
  rustc host, as in docs/rustc-wasm.md): without COOP/COEP —
  notably in-app WebViews and some Safari contexts — the toolchain
  refuses by name; open WHAT in a full browser (Chrome/Firefox).
- Cycle-level only: ratchet ticks are the time model; there is no
  `#delay` timing and no Verilog co-simulation in v1.
