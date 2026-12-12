# Release Notes — v1.4.0
**Release date:** 2026-12-12
**Previous release:** v1.3.0

This release brings Yosys gate-level synthesis and CMOS-cell inspection into WHAT's local project workflow. The bundled PicoRV32 and digital-clock projects include synthesis examples, and recognized CMOS cells are shown as familiar symbols in the block diagram and exports.

---
## Features
- **Gate-level synthesis and simulation** — run the Yosys-based `synth-gates` flow from a local project, map against a Liberty cell library, and compile/simulate the resulting netlist. The example recipes and CMOS cell models are based on Yosys's example CMOS library.
- **Updated synthesis projects** — the PicoRV32 and digital-clock demo projects include gate-synthesis targets and cell models; the PicoRV32 example can synthesize and compile its gate-level design.
- **CMOS gate symbols** — BUF, NOT, NAND, NOR, DFF, and DFFSR instances render with familiar logic-gate or flip-flop symbols and fixed named-port anchors in the diagram, wire routing, SVG, and draw.io exports. Other modules remain generic blocks.

## Bug Fixes
- **KDB source boundaries** — bounded source reads no longer extend into the next source file.
- **KDB reload freshness** — replacing or reopening a KDB invalidates stale read and signal-definition caches, allowing gate symbols to resolve against fresh module and port metadata.

## Validation
TypeScript checks, the production build, both browser integration suites, and fresh PicoRV32 synthesis tests passed. The PicoRV32 run recognized 23,376 gate instances.

## Example package
`examples_kdb_waves.tar.xz` retains its `kdb/` and `waves/` data and adds `projects/` containing the updated `digital-clock.zip` and `picorv32-hello.zip` demo projects.

---
**Full Changelog**: https://github.com/rain91508-cmd/what/compare/v1.3.0...v1.4.0
