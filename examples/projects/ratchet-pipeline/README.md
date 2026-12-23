# ratchet-pipeline — ratchet backend demo

The ratchet-stdlib pipeline design (fetch → decode → execute →
retire, with redirect/flush) running its demo program for 64 ticks,
built and simulated entirely in the browser with the ratchet
backend: `ratchet-expand` + `rustc` (to `wasm32-wasip1`) +
`wasirun`, driven by the project `Makefile`. See
`docs/ratchet-backend.md` in the WHAT repo for the architecture.

## Run it

Import the project, then **Compile** (builds `build/sim.wasm`) and
**Simulate** (runs it). The model prints the final
`pc`/`halted`/`retired` state and writes `build/design.kdb` +
`build/dump.fst`, which WHAT adopts automatically — browse the
hierarchy, open the waveform, and try driver tracing
(execute → redirect → fetch is the chain to try first). In the
shell, `make`, `make sim` and `make clean` do the same.

First use downloads the rustc toolchain (lazy, cached after) and
compiles nine crates by hand — expect minutes the first time;
repeat builds hit the OPFS rlib cache. After a WHAT update reseeds
`what-ratchet/`, run `make clean` once.

## Layout

- `src/main.rs` — the harness: construct `TopPipelineCL` with
  `demo_program()`, elaborate, write the KDB, trace FST over
  `tick_reset()` + 64 ticks, print the final state. Edit it (or
  define your own `#[cl_component]`s in it — it is expanded too)
  and Simulate rebuilds what changed.
- `Makefile` — the whole build: dependency rlibs in order
  (adler2, miniz_oxide, twox_hash, lz4_flex, fst_writer), then
  expand + compile `ratchet`, `ratchet_stdlib`, `ratchet_kdb`,
  then the model. The comments explain each step.
- `what-ratchet/` — seeded by the shell on first use (ratchet
  sources + dependency crates); not part of the project zip.

## Limits

No cargo and no proc-macros beyond the ratchet derives
(`ratchet-expand` rewrites those to plain Rust); no Debug support
(Compile/Simulate/waveform only); the ratchet driver check is
**not run in the browser** (syntactic checks only) — the driver
stays native/CI, so a design that builds here can still fail the
driver check there.
