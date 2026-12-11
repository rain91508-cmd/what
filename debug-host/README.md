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
