# Browser rustc (phase 1: shell command)

Stable rustc 1.98.1 compiled to `wasm32-wasip1-threads`
(light.yukibana.dev rust pack; LLVM 22 + lld inside), exposed as
the shell `rustc` command. Grill G1–G6 (2026-12-23): shell
command + ratchet backend (backend is phase 2), lazy-tools
prerelease split assets, ratchet-derive expansion (phase 2),
driver check stated not run, OPFS rlib cache (phase 2), stdlib
pipeline demo (phase 2).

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
