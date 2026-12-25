# WHAT browser regression checkers

These Playwright scripts exercise the built WHAT client in Chromium. Each checker prints one `PASS` or `FAIL` line per assertion and a final summary; failed checks and checks that run no assertions exit nonzero. Logs and result files are written beside the checker scripts.

## Prerequisites

Install the Python dependencies and browser once:

```sh
python3 -m pip install playwright pillow
python3 -m playwright install chromium
```

Build the client before testing code changes:

```sh
cd web-client
npm run build
```

Most checkers can use an already-running WHAT host. Checkers that start an isolated local WHAT server also need the Rust server binary:

```sh
cargo build --release --manifest-path server/Cargo.toml
```

The default binary path is `server/target/release/what-server`. `WHAT_SERVER_BIN` and `WHAT_DIST_DIR` can point to alternate local build outputs.

## Host configuration

The shared harness defaults to `http://127.0.0.1:18081/`. To test a different built client host, set `WHAT_URL`:

```sh
WHAT_URL=http://localhost:8080/ python3 check_toolbar.py
```

When the API port differs from the port inferred from `WHAT_URL` or a checker's normal default, set `WHAT_API_PORT` as well. This is useful for a split-origin deployment. Checkers that start their own isolated server select their own available port and do not need this override.

```sh
WHAT_URL=http://my-test-host:8080/ WHAT_API_PORT=18080 python3 check_toolbar.py
```

No checker requires a particular SSH host, tunnel alias, or shared remote `/tmp` directory. Static-mode checkers create temporary local manifests and CORS-enabled file servers; fixture files created for a run are isolated and cleaned up automatically.

## Fixture configuration

Fixture variables accept local file paths. Defaults are used where available; missing required inputs are reported with the variable name to set.

| Variable | Used for |
| --- | --- |
| `WHAT_DIST_DIR` | Built client distribution directory for local WHAT servers. Defaults to `web-client/dist`. |
| `WHAT_SERVER_BIN` | Local WHAT server executable. Defaults to `server/target/release/what-server`. |
| `WHAT_CVA6_KDB` | cva6 KDB for local-wave/static checks; defaults to `examples/cva6_test.kdb` where applicable. |
| `WHAT_CVA6_FST` | Matching cva6 waveform for local-wave, static, and waveform checks. |
| `WHAT_KIND_KDB` | Kind-annotated cva6 KDB for driver-kind, trace-path, and related checks. |
| `WHAT_CVA6_KIND_KDB` | Optional override for the cva6 kind KDB used by the diagram checker. |
| `WHAT_C910_KDB` | c910 KDB used by the diagram checker. |
| `WHAT_PICORV32_KDB` / `WHAT_PICORV32_FST` | Matching PicoRV32 KDB and FST for blob-wave checks. |
| `WHAT_STATIC_KDB` | KDB used by the static-host default-tab check; defaults to `examples/cva6_test.kdb`. |
| `WHAT_GOLDEN_LOG` | Structural client check ground truth; defaults to `golden.log` beside the scripts. |
| `WHAT_DTYPE_GOLDEN_LOG` | Dtype client ground truth; defaults to `dtype_golden.log` beside the scripts. |
| `WHAT_DBG_LOADS_SCRIPT` | Optional `dbg_loads.py` helper used by `check_loads.py` and `check_tabui.py`. |
| `WHAT_DBG_LOADS_WAVE_SCRIPT` | Optional `dbg_loads3.py` helper used by `check_loads_wave.py`. |
| `WHAT_DBG_SNAP_SCRIPT` | Optional `dbg_snap1.py` helper used by `check_snap.py`. |

Demo projects are tracked in git as unzipped trees under `examples/projects/<name>/`, never as `.zip` files. Checkers that import a project call `project_zip.project_zip(name)` (`project_zip.py` in this directory), which packs the tree deterministically (via the repo's `examples/pack_projects.py`) into a temp cache and returns the zip path. `check_staticproj.py` and `check_staticproj_default.py` generate their project fixtures from the packed `picorv32-hello` archive. `check_localsim.py` also extracts the PicoRV32 source from that packed archive. The `dbg_loads.py`, `dbg_loads3.py`, and `dbg_snap1.py` helpers are included here; the matching `WHAT_DBG_*` variables can override their paths. Golden logs, FST files, and kind-annotated KDBs still need local fixture paths for the checks that use them.

The ditdah-a1 family (`check_ditdah.py`, `check_ditdah_debug.py`, `check_bp_source.py`, `check_disasm.py`) imports the in-repo `examples/projects/ditdah-a1-hello/` tree (packed on demand) and builds it in the browser. The shipped project verilates with `--trace-depth 99`, whose in-browser C++ build needs a machine with enough RAM to finish the final link; on low-memory machines these checks stall at that step. `check_bp_source.py` and `check_disasm.py` build on `check_ditdah_debug.py`'s session helpers. In this VM, run Playwright with `TMPDIR` on a roomy filesystem (the default tmpfs is too small for the browser profile's OPFS during the build).

The e203 family (`check_e203.py`, `check_e203_debug.py`, `check_e203_gate.py`) imports the in-repo `examples/projects/e203-hello/` tree (packed on demand; E203 Hummingbird v2, Icarus flow: tcc32 + iverilog) and builds it in the browser. `check_e203_debug.py` builds on `check_e203.py`'s OPFS helpers and the ditdah family's debug session helpers. `check_e203_gate.py` additionally runs the gate-level flow (`make synth-gates`, `make compile-gates`, `make sim-gates`); the shell's `yosys` command loads `@yowasp/yosys` through the configured toolchain base (CDN by default). In this VM, run Playwright with `TMPDIR` on a roomy filesystem, as for the ditdah family.

The Verilator demo families (`check_cv32e40p.py`, `check_ibex.py`, `check_veer.py` and their `_debug` / `_gate` siblings) import the in-repo `examples/projects/<name>/` trees and share `verilator_demo.py`. The demo gates run the browser Verilator flow (`verilator` + `what-kdb` + `clang++`, then `make sim`), check the UART greeting, KDB hierarchy, waveform and export round-trip. The debug gates set a source breakpoint before Debug, verify resolution, entry pause, register read, single-step, breakpoint hit, step-off (no immediate re-hit), resume to UART completion and restart; they need a cross-origin-isolated host (`WHAT_URL` pointing at a COOP/COEP server). The gate checkers run `make synth-gates`, `make compile-gates` and `make sim-gates` against the project's Yosys script. In-browser Yosys is memory-hungry: the CV32E40P and Ibex gate checkers need roughly 4 GB of free RAM, and the VeeR gate synthesis can exceed an 8 GB machine (the VeeR README already notes that full CMOS mapping is not claimed successful).

## CI regression suites

`.github/workflows/regression.yml` builds the web client and WHAT server, then runs the browser regression suites through `run_regression.py`. The runner starts the WHAT server on `127.0.0.1:18080` with `examples/cva6_test.kdb` exposed as `cva6`, and a COOP/COEP reverse proxy on `127.0.0.1:18081` so debug checkers get a cross-origin-isolated page while API calls still reach the server.

```sh
python3 run_regression.py --suite basic
python3 run_regression.py --suite project-verilator-sim
```

Suites cover the basic checkers that run with the in-repo `cva6_test.kdb` fixture and the in-repo demo projects (`digital-clock`, `picorv32-hello`, `e203-hello`, `ditdah-a1-hello`, `cv32e40p-hello`, `ibex-hello`, `veer-eh2-hello`). Checkers that require external fixtures not tracked in git (`cva6` FST/kind KDB, `struct_test`/`dtype_test` KDB+FST and golden logs, `picorv32` KDB/FST, `ditdah` KDB, `c910` KDB) are intentionally not in the CI suites; run them locally with the `WHAT_*` variables above.

The GitHub-hosted runner has less RAM than the heaviest in-repo demos need, so CI omits the `project-ditdah` suite (the ditdah-a1 browser C++ link stalls on low-memory machines) and passes `--ci` to skip `check_veer_gate.py` (VeeR EH2 gate synthesis can exceed 8 GB). Run those locally with `python3 run_regression.py --suite project-ditdah` and `python3 run_regression.py --suite project-verilator-gate` on a machine with enough memory.

## Running checks

Run an individual checker from this directory:

```sh
cd web-client/tests/checkers
python3 check_toolbar.py
```

Or run it from any working directory by giving its path:

```sh
python3 /path/to/what/web-client/tests/checkers/check_toolbar.py
```

`check_widths.py` is browser-free and accepts one or more raw KDB files:

```sh
python3 check_widths.py path/to/design.kdb [more.kdb ...]
```

Checkers that need special fixtures include `check_blobwave.py`, `check_driverkind.py`, `check_tracepath.py`, `check_diagram.py`, `check_hierarchy.py`, `check_static.py`, `check_client.py`, `check_dtype_client.py`, `check_dtype_table.py`, `check_loads.py`, `check_loads_wave.py`, `check_snap.py`, and `check_tabui.py`. Set the corresponding variables above before running them. Each checker starts its own isolated local server when its assertions require server-side fixture manipulation.

## Maintenance notes

Keep the assertion when repairing a checker for UI changes; update selectors or geometry to reflect the current UI rather than deleting coverage. A checker result is green only when the process exits with status 0 and its summary shows all assertions passed.
