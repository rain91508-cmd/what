# Browser rustc (phase 1: shell command; phase 2: ratchet backend)

Stable rustc 1.98.1 compiled to `wasm32-wasip1-threads`
(light.yukibana.dev rust pack; LLVM 22 + lld inside), exposed as
the shell `rustc` command. Grill G1–G6 (2026-12-23): shell
command + ratchet backend, lazy-tools prerelease split assets,
ratchet-derive expansion, driver check stated not run, OPFS rlib
cache, stdlib pipeline demo. Phase 2 (the Makefile-based ratchet
backend, `ratchet-expand`, the `what-ratchet/` seed and the
ratchet-picorv32 demo) is docs/ratchet-backend.md; this doc stays
the rustc toolchain itself.

## Assets

`rustc.wasm` (114 MB) + `sysroot-wasm32-wasip1.tar` (100 MB) are
gzip-split into 16 MiB parts under `/rustc/` (Pages 25 MiB/file
limit), shipped in the lazy-tools prerelease
(`rustc-1.98.1.tar.xz`, manifest `web-client/tools/lazy-tools.json`,
hashes/licenses/update procedure in `rustc/PIN.json` inside the
tarball). Nothing downloads on page load or project import; the
first `rustc` command fetches the parts (shell chip progress),
assembles + gunzips them, and caches the assembled bytes in OPFS
(`rustc-cache/1.98.1/`). `/rustc/*` is immutable-cached.

Licenses: rustc MIT OR Apache-2.0, LLVM Apache-2.0 WITH
LLVM-exception, sysroot official rust-std 1.98.1. The upstream
`runner.js` is **not** used (its own-code license is unverified);
WHAT ships its own WASI host: `src/workers/rustcHostWorker.ts`
(filesystem via vendored @bjorn3/browser_wasi_shim 0.4.2, MIT OR
Apache-2.0, vendored in src/workers/browser-wasi-shim/) + `src/workers/rustcGuestWorker.ts`
(one nested worker per rustc thread, WASI calls proxied to the
host over Atomics). Requires COOP/COEP (SharedArrayBuffer);
refused by name without cross-origin isolation.

## Shell surface

```
rustc hello.rs -o hello.wasm   # default --target wasm32-wasip1
wasirun hello.wasm
rustc --version
```

Project files are the VFS (`/work`), sysroot at `/sysroot`,
outputs written back to the project. No cargo, proc-macros, or
external dependencies in v1 — a `Cargo.toml` with a dependencies
section, or proc-macro attributes in a compiled source, refuse
by name. Every run states: driver check not run in browser
(syntactic checks only); the ratchet driver stays native/CI.

## Phase 2 status

Shipped on top of this toolchain: `ratchet-expand` (ratchet
proc-macros rewritten to plain Rust, since the browser has no
cargo/proc-macro support), `ratchet-frontend` + `ratchet-run`
(the Variant B frontend path, which needs no rustc at all; seed
pinned at ratchet @f9eed09), the OPFS rlib cache for `rustc`
outputs, the seeded `what-ratchet/` sources, backend `ratchet` in
project settings (Makefile-based; without a Makefile it refuses by
name), and the ratchet-picorv32 demo. See
docs/ratchet-backend.md for the architecture, the driver-not-run
notice, and the limits.
