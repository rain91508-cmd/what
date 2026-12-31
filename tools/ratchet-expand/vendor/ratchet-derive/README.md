# Vendored ratchet-derive

Verbatim copy of `crates/ratchet-derive` from the ratchet repository
(commit pinned in `web-client/public/ratchet/PIN.json`), vendored so
`ratchet-expand` builds without a ratchet checkout. Only `Cargo.toml`
differs from upstream: workspace-inherited `edition`/`license`/`lints`
are spelled out and dependency versions are exact-pinned to match
`tools/ratchet-expand/Cargo.lock`. `src/lib.rs` and `src/elab.rs` are unmodified.

License: MIT OR Apache-2.0 (upstream workspace license); texts in
`LICENSE-MIT` and `LICENSE-APACHE` in this directory.

Update procedure: see `web-client/public/ratchet/README.md`
(re-vendor seed + this crate together, rebuild the wasm, re-run the
vendor script so `PIN.json` records the new commit and wasm hash).
