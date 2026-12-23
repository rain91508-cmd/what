# ratchet-expand

Syntactic pre-expansion of Ratchet proc macros to plain Rust, so WHAT's
in-browser rustc (which cannot load proc macros) can compile Ratchet
models. It parses one `.rs` file at a time with `syn` and calls the
same `ratchet-derive` entry points the proc-macro shell calls, so the
expansion matches what rustc + `ratchet-macros` would produce for the
supported constructs. Comments are lost; doc comments survive as
`#[doc]` attributes. Output is unformatted token-stream text — run
rustfmt if a human will read it.

## Usage

```
ratchet-expand <in.rs> <out.rs>
ratchet-expand --out-dir <dir> <in.rs> [<in.rs> ...]
```

`--out-dir` writes each output under `<dir>` keeping the input's
basename (duplicate basenames are an error), creating `<dir>` if
needed. Every input is attempted; per file a one-line expansion census
goes to stderr (`<in.rs>: cl_component=1 cl_impl=2 ...`), failures are
reported as `<in.rs>: ERROR: ...`, and the exit status is non-zero if
any input failed.

## What it expands

- `#[cl_component(..)]` / `#[cl_impl(..)]` / `#[cl_interface]` /
  `#[cl_pure]` (any path prefix, matched on the last segment): the
  attribute is removed, the remaining item is passed to the matching
  `ratchet_derive::expand_*_item`, and the resulting items are spliced
  in place and processed recursively.
- `#[derive(.., ClTrace, ..)]`: `ClTrace` is removed from the derive
  list (the attribute is dropped if it empties) and the
  `expand_trace_derive_item` output is appended after the item.
- `#[invariant]` / `#[assert_prop]` / `#[assume_prop]` /
  `#[cover_prop]` written above any `cl_*` attribute: census-validated
  via `expand_formal_attr_item` (item still carrying later attributes,
  mirroring proc-macro order), then stripped. Below a `cl_*` attribute
  they are left in place, so the `cl_*` expander rejects them exactly
  as rustc would.
- `#[requires]` / `#[ensures]`: inside `#[cl_impl]` they are left for
  `expand_impl` to census-validate and strip; elsewhere (plain
  impl/trait/free fn) they are census-validated and stripped here.
- `sva!{..}` in expression/statement position, including nested inside
  other macro invocations' tokens: expanded via `expand_sva`. The
  expansion references `::ratchet_formal::prop::*`.
- `use ratchet::{cl_*, ClTrace, invariant, sva, requires, ...}`: the
  macro names are pruned (renames included); the `use` is dropped if
  it empties. Any `use ratchet_macros::...` (including `pub`
  re-exports) is dropped.
- `macro_rules!` definitions whose body contains `cl_*` attributes:
  invocations in the same item list are expanded here (simple fragment
  matcher: `ident`/`literal`/`tt`/`path`, no repetitions) and recursed
  into; the definition is dropped if no unexpanded invocation remains
  in that list. Clean `macro_rules!` are kept verbatim.
- `#[cfg_attr(.., cl_*/ClTrace/formal..)]`: hard error — expanding it
  soundly would need cfg evaluation.

This is syntactic expansion only: the Ratchet compiler driver's
semantic checks (elaboration, schedule ambiguity, behavior walk) do
not run here.

## Build

```
./build.sh
```

builds `--release --locked --target wasm32-wasip1`, installs the
result as `web-client/public/ratchet/ratchet-expand.wasm`, and prints
its size and sha256. Dependencies are exact-pinned in `Cargo.toml`
and locked in the committed `Cargo.lock`. `ratchet-derive` is a
vendored copy under `vendor/ratchet-derive/` (see its README); keep it
in sync with the seed pin in `web-client/public/ratchet/PIN.json`.
After rebuilding, re-run `web-client/scripts/vendor-ratchet.py` so
`PIN.json` records the new wasm hash.

Native build for local testing: `cargo build --release --locked`.
