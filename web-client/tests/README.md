# Browser integration tests

The Yosys suite exercises the real async worker and browser OPFS project store. Start the Vite development server from `web-client` with `npm run dev`, then open `/tests/yosysGates.integration.html`. A green `passed` status means the checks completed; failures include the failing assertion and shell/Yosys output.

Coverage includes flow option/source ordering, combinational and sequential Liberty mapping, persisted `build/synth-gates.v`, Make ordering and exit status, cancellation from shell interrupt and Compile/Simulate buttons, missing-library diagnostics, and an unsupported-cell failure.
