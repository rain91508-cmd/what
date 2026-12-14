# Browser integration tests

The Yosys suite exercises the real async worker and browser OPFS project store. Start the Vite development server from `web-client` with `npm run dev`, then open `/tests/yosysGates.integration.html`. A green `passed` status means the checks completed; failures include the failing assertion and shell/Yosys output.

Coverage includes flow option/source ordering, combinational and sequential Liberty mapping, persisted `build/synth-gates.v`, Make ordering and exit status, cancellation from shell interrupt and Compile/Simulate buttons, button-flow output routed to Console without Shell scrollback/history, direct Shell output retention, missing-library diagnostics, and an unsupported-cell failure.

For the diagram symbols suite, start Vite in the same way and open `/tests/diagramSymbols.integration.html`. It covers all six CMOS cell contracts, compact 40×40 shapes with flush edge contacts and no connector stubs, definition/source identity and collision rejection, rebuilt-KDB cache invalidation, fixed named endpoints (including merged saved pins), reload/move stability, routing, SVG/draw.io exports, and browser selection and fixed-port interactions.

For the slower real-demo regression, open `/tests/diagramSymbols.pico.integration.html`. It imports the checked-in PicoRV32 demo into a temporary project, runs its original `make synth-gates` and `make compile-gates` targets, checks real KDB instance recognition and port mappings, verifies CPU hierarchy definitions resolve to `/build/synth-gates.v`, validates source-file boundaries and KDB reload cache invalidation, and removes its test project and KDB afterward.

Open `/tests/diagramSymbols.clock.integration.html` to synthesize and compile the checked-in digital-clock demo, then expand the DUT's `sec` output in the browser. It checks the six `DFFSR.Q` drivers in the generated netlist against the diagram's recovered connections and verifies that the gate symbols and wires are drawn. Its temporary project and KDB are removed afterward. The current KDB compiler can omit indexed cell-port edges, so this test exercises the diagram's source-backed compatibility recovery rather than asserting that those raw edges were serialized.

Open `/tests/diagramConnectionCompatibility.integration.html` for focused coverage of source-backed cell connections, direction, invalid bindings and ranges, deduplication, and KDB reload safety.

Open `/tests/projectPreflight.integration.html` for Makefile simulation-target detection, unsaved Makefile edits, and Debug source-path resolution, including ambiguous basenames.

Open `/tests/consoleRouting.integration.html` to verify the single message Console tab combines Compile, Simulate, toolbar and Debug UART output, while Debug remains run-control UI without a Console tab or pane.
