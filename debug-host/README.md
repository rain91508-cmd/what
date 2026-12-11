# debug-host — WHAT RISC-V debugger host modules

Rust/WASM sources for the two host-side modules the web client
fetches when a debug session starts (never for batch Simulate):

- `dm/` — crate `host_dm`: the Debug Module (spec-shaped DM state,
  abstract commands, SBA) plus the gdbstub Target, talking to the
  simulation through the SharedArrayBuffer ring serviced by the
  `dbg_vpi` VPI side module (see `../wasm-build/`).
- `sym/` — crate `host_sym`: the symbol layer (ELF/DWARF via
  `object`/`gimli`/`addr2line`) and disassembly (rv-isa, vendored
  as source under `sym/vendor/rv-isa/`; provenance and update
  procedure in its `VENDORED.md`).

Both are raw-ABI cdylibs (no wasm-bindgen): host imports for the
ring/GDB channel in `host_dm`, no imports at all in `host_sym`,
JSON results through a Rust-owned output buffer in `host_sym`.

The DM's breakpoint set is 32 PC-match slots (hit ids 0..31,
table shared with `dbg_vpi` over a dedicated SharedArrayBuffer):
breakpoints are defined freely in the UI but at most 32 can be
enabled, the entry breakpoint uses one slot unless a user
breakpoint at `e_entry` covers it (32 enabled non-entry
breakpoints make entry fall back to reset-halt), and step-over's
temporary return breakpoint needs a free slot — refused honestly,
displacing nothing, when all 32 hold distinct enabled
breakpoints. The watchpoint is one write-only, word-aligned
byte-lane-0 address. What a design must implement to be
debuggable — `soc_tb.dbg_*` alias wires at the testbench top
level, with the register file the single exception
(`soc_tb.cpu.cpuregs[0..31]`) — is the
[debug contract](../docs/debug-contract.md); the user-facing
path is the [adaptation guide](../docs/adapt-a-riscv-core.md).
These modules and the web client are MIT; the simulator
binaries (`vvp`, `dbg_vpi.wasm`) are GPL-2.0.

## Build

```sh
./build.sh
```

Requires stable Rust with the `wasm32-unknown-unknown` target
(`rustup target add wasm32-unknown-unknown`); verified with
cargo/rustc 1.100.1. The script builds each crate in release mode
and copies `host_dm.wasm` / `host_sym.wasm` into
`../web-client/public/debug/`. Equivalent manual commands:

```sh
(cd dm  && cargo build --release --target wasm32-unknown-unknown)
(cd sym && cargo build --release --target wasm32-unknown-unknown)
cp dm/target/wasm32-unknown-unknown/release/host_dm.wasm \
   ../web-client/public/debug/
cp sym/target/wasm32-unknown-unknown/release/host_sym.wasm \
   ../web-client/public/debug/
```

Third-party crates linked into the shipped modules and their
licenses are listed in
`../web-client/public/debug/THIRD-PARTY-NOTICES.txt`.
