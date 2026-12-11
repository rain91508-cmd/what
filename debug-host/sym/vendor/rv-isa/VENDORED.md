# Vendored crate: rv-isa

RISC-V instruction table, encoder, and decoder (RV32I + RV64I with
M and C), vendored as source into the WHAT debugger's symbol-layer
module (`host_sym`) for disassembly, per the Phase 5 grill 6 /
UI-13 decision. The user approved this vendoring explicitly on
2026-12-11.

## Provenance

- Upstream: https://github.com/juanmmm21/rvscope
- Path in upstream: `crates/rv-isa`
- Commit: `169ea6dd0f247bd2c5741529aefad3815cfa06b1`
  (2026-12-01, "fix(web): cheat sheet title names rv32/rv64, m and c")
- Crate version: 0.1.0 (upstream workspace version)
- License: MIT — see `LICENSE` in this directory, copied verbatim
  from the upstream repository root.
  Copyright (c) 2026 Juan Martos Cuevas (juanmmm21)

## Local modifications

- `src/*.rs` (10 files, 4,430 lines): **unmodified**, byte-identical
  to upstream at the commit above (md5-verified at vendor time).
  Comments and instruction descriptions are in Spanish upstream;
  the debugger formats mnemonic/operands from the structured
  decode and never surfaces the description strings in the UI.
- `Cargo.toml`: rewritten. Upstream inherits every field from its
  workspace (`version.workspace = true`, etc.); the vendored copy
  spells out the same values concretely (version 0.1.0, edition
  2024, license MIT, repository, authors, rust-version 1.85) and
  the same dependencies (serde 1 with derive, thiserror 2). The
  upstream workspace lint table is not carried over.
- `LICENSE` and this file are additions; upstream keeps its
  license at the repository root.

## Updating

Re-fetch upstream, replace `src/*.rs` wholesale, re-verify the
license text, and update the commit recorded above. Do not edit
the vendored sources locally — wrap them in `host_sym` instead, so
an update stays a file replacement.
