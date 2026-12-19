# WHAT demo project Make targets

The four demo ZIPs in this folder use a shared command interface so the same build and gate-flow examples work across projects.

| Target | PicoRV32 | VeeR EH2 | Ibex | CV32E40P |
| --- | --- | --- | --- | --- |
| `all`, `compile`, `sim` | Present | Present | Present | Present |
| `synth-gates` | Present | Present | Present | Present |
| `compile-gates`, `sim-gates` | Run with bundled gate testbench | Fail explicitly; no bundled gate testbench | Fail explicitly; no bundled gate testbench | Fail explicitly; no bundled gate testbench |
| `native-debug` | No separate native-debug regression | Present | Present | Present |

Ibex keeps `verilator-debug-test` as a compatibility alias for `native-debug`. Project-specific targets such as `verilator-sim`, `verilator-lint`, `firmware`, and `debug-firmware` remain available where applicable. Some RTL revisions cannot be compiled by Icarus; each project README documents the supported simulator path and current limitations.
