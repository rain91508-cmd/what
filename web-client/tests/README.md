# Browser integration tests

The Yosys suite exercises the real async worker and browser OPFS project store. Start the Vite development server from `web-client` with `npm run dev`, then open `/tests/yosysGates.integration.html`. A green `passed` status means the checks completed; failures include the failing assertion and shell/Yosys output.

Coverage includes flow option/source ordering, combinational and sequential Liberty mapping, persisted `build/synth-gates.v`, Make ordering and exit status, cancellation from shell interrupt and Compile/Simulate buttons, button-flow output routed to Console without Shell scrollback/history, direct Shell output retention, missing-library diagnostics, and an unsupported-cell failure.

For the diagram symbols suite, start Vite in the same way and open `/tests/diagramSymbols.integration.html`. It covers all six CMOS cell contracts, compact 40×40 shapes with flush edge contacts and no connector stubs, definition/source identity and collision rejection, rebuilt-KDB cache invalidation, fixed named endpoints (including merged saved pins), reload/move stability, routing, SVG/draw.io exports, and browser selection and fixed-port interactions.

For the slower real-demo regression, open `/tests/diagramSymbols.pico.integration.html`. It imports the checked-in PicoRV32 ZIP through the production project importer, verifies `synth-gates.ys` appears in the project tree and survives export, checks that arbitrary binary files and workspace state round-trip while root `build/` files are excluded on import and export, runs the original `make synth-gates` and `make compile-gates` targets, checks real KDB instance recognition and port mappings, verifies CPU hierarchy definitions resolve to `/build/synth-gates.v`, validates source-file boundaries and KDB reload cache invalidation, and removes its test projects and KDB afterward.
The PicoRV32 browser test also clicks the actual DUT `clk` input, checks that the `mem_addr` output resolves to the CPU core, and repeats the expansion lookup after KDB reload.

Open `/tests/diagramSymbols.clock.integration.html` to synthesize and compile the checked-in digital-clock demo, then expand the DUT's `sec` output in the browser. It checks the six `DFFSR.Q` drivers in the generated netlist against the diagram's recovered connections and verifies that the gate symbols and wires are drawn. Its temporary project and KDB are removed afterward. The current KDB compiler can omit indexed cell-port edges, so this test exercises the diagram's source-backed compatibility recovery rather than asserting that those raw edges were serialized.

Run `WHAT_URL=http://127.0.0.1:3000/ python3 tests/checkers/check_gate_diagram_reopen.py` with the WHAT client available at that URL to verify the digital-clock toolbar synthesis flow, DUT gate expansion, and gate-symbol/wire rendering after closing and reopening the project.

Open `/tests/diagramConnectionCompatibility.integration.html` for focused coverage of source-backed cell connections, direction, invalid bindings and ranges, deduplication, and KDB reload safety.
The suite also asserts that diagram signal definitions and connection caches refresh when the loaded KDB generation changes.

Open `/tests/projectPreflight.integration.html` for Makefile simulation-target detection, unsaved Makefile edits, and Debug source-path resolution, including ambiguous basenames.

Open `/tests/projectUiInteractions.integration.html` to verify Open Project waits for deletion before refreshing its project list and that file-tree folders expand and collapse on a single left click.

Open `/tests/fileContent.integration.html` to check that project files are classified by their first 1 KiB of content, including UTF-8 and UTF-16LE text, binary data, and the OPFS prefix reader.

Open `/tests/consoleRouting.integration.html` to verify the single message Console tab combines Compile, Simulate, toolbar and Debug UART output, while Debug remains run-control UI without a Console tab or pane.

With Vite running, execute `python3 tests/menuHover.e2e.py` to check pointer movement across menu labels and padding, disabled items, and language submenu highlighting. Set `WHAT_URL` to test a different host or `WHAT_BROWSER_EXECUTABLE` to select Chromium.

For the Python Playwright debug-breakpoint regression, install `playwright` and its Chromium binary (`python3 -m pip install playwright && python3 -m playwright install chromium`). The debug worker requires cross-origin isolation: Vite's default server does not add the required headers, so run Vite on 5179, then run this temporary proxy on 5180 from a second terminal:

```sh
# terminal 1, from web-client
npm run dev -- --port 5179

# terminal 2, from web-client; keep this process running
python3 - <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, urlopen

class Proxy(BaseHTTPRequestHandler):
    def do_GET(self):
        target = 'http://127.0.0.1:5179' + self.path
        try:
            with urlopen(Request(target, headers={'Accept-Encoding': 'identity'}), timeout=30) as response:
                body = response.read()
                self.send_response(response.status)
                for key, value in response.headers.items():
                    if key.lower() not in {'connection', 'content-length', 'transfer-encoding'}:
                        self.send_header(key, value)
                self.send_header('Cross-Origin-Opener-Policy', 'same-origin')
                self.send_header('Cross-Origin-Embedder-Policy', 'require-corp')
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        except Exception as error:
            self.send_error(502, str(error))
    def log_message(self, format, *args):
        pass

ThreadingHTTPServer(('127.0.0.1', 5180), Proxy).serve_forever()
PY
```

With the proxy running, execute `python3 tests/debugBreakpoint.e2e.py` from `web-client` (or pass a URL as its first argument; `WHAT_BASE_URL` defaults to `http://localhost:5180`). It imports the checked-in PicoRV32 demo, compiles it through the UI, verifies that a gutter breakpoint on `include/firmware/hello.c:50` resolves to a hexadecimal address, resumes, and verifies the breakpoint is hit at that same source location. The test uses an ephemeral browser profile and prints page errors and UI state on failure. An optional Chromium executable can be supplied with `WHAT_BROWSER_EXECUTABLE`, `BROWSER_EXECUTABLE_PATH`, or `PLAYWRIGHT_BROWSER_EXECUTABLE_PATH`.

## Python regression checkers

The `checkers/` directory holds the Playwright regression suite
(one checker per user-found issue, driven against the built
client). See `checkers/README.md` for how to run them.
