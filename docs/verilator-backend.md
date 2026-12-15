# Verilator backend (cycle-based WASM toolchain)

Status: phase 1 (toolchain worker + vendoring). Simulate-flow
integration is phase 2; debug is phase 4. Icarus remains the default
backend; Verilator is selected per project in project settings.
Projects with a Makefile always follow the Makefile settings.

The backend verilates SystemVerilog in the browser
(`verilator-wasm`, pinned), compiles the generated C++ with
`@yowasp/clang` (pinned, fetched silently on first use, ~29 MB
gzip), and runs the resulting sim WASM. Compiled models are cached
in OPFS (`model-cache/`, default-on, capped, keyed by source +
flags + toolchain pins). Pins and the vendored runtime live in
`web-client/public/verilator/` (`PIN.json`, `README.md`).

## Honest limits

- Cycle-based only: no `#delay` timing, no timing checks, 2-state
  X handling (`--x-assign fast --x-initial fast`). Timing
  testbenches do not port; X-propagation debugging stays Icarus.
- Synthesizable subset; one clock domain in the harness contract
  (multi-clock only if the wrapper derives clocks from the tick).
- Compile latency: ~15–25 s small design, minutes at CVA6 scale,
  first use plus the toolchain download. Cached rebuilds of
  unchanged RTL are instant; firmware-only changes do not
  invalidate the model.
- wasm32 caps apply per module; very large designs refuse with a
  named memory error.
- Waveform: FST via `--trace-fst` (selective depth from project
  settings). SAIF/SystemC tracing is not supported (vendored
  runtime trace stack is the v5.050 transplant; see
  `public/verilator/README.md`).

## Wrapper contract

Both tiers expose the same top-level ports; the WHAT harness
(`public/verilator/harness/harness.cpp`) drives them:

```systemverilog
module soc (
  input  logic       clk,
  input  logic       rst,        // active high, held resetCycles
  output logic       uart_valid, // byte strobe, sampled on clk edge
  output logic [7:0] uart_data,
  output logic       done        // assert to end the run
);
```

UART bytes go to the Simulate console. The run ends on `done`,
`$finish`, or the cycle budget (`timeoutCycles`, default
10,000,000), and reports `WHAT_DONE cycles=<n>` or
`WHAT_TIMEOUT cycles=<n>`.

- **Tier A (generic SoC wrapper)**: WHAT template shape — core +
  RAM + UART/done MMIO, firmware image derived from the ELF as in
  the Icarus flow. (Template packaging lands with phase 2.)
- **Tier B (user wrapper)**: write your own cycle-based top with
  the ports above and verilate it as-is. This is the general
  escape hatch for arbitrary designs.

## Project settings (`what-project.json`, additive)

```json
{
  "backend": "icarus | verilator",
  "verilator": {
    "trace": true,
    "traceDepth": 1,
    "timeoutCycles": 10000000,
    "resetCycles": 10
  }
}
```

Absent fields default to Icarus / the values above; old projects
and zips are unchanged.
