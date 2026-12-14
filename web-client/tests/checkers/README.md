# WHAT browser regression checkers

One Playwright checker per user-found WHAT issue — the standing
rule is that every issue found in the app gets a checker here, and
a fix counts only when its checker is green. Each checker drives
the real built client in Chromium, asserts what the user would
see, prints one `PASS`/`FAIL` line per assertion plus a
`SUMMARY <name>: N/N passed` line, and writes `<name>.txt` and
`<name>-console.log` next to the scripts.

## Files

- `harness2.py` — the shared harness: the `Checker` reporter,
  `start_browser` (fresh profile, empty OPFS), and `connect`.
  Checkers also import helpers from each other (e.g.
  `check_splitorigin.wait_for`, `check_reopen.add_signal`), and
  four of them (`check_loads`, `check_loads_wave`, `check_snap`,
  `check_tabui`) read and exec the proven `dbg_loads.py` /
  `dbg_loads3.py` / `dbg_snap1.py` flows in this directory.
- `check_*.py` — the gates, one per issue or feature.
- `cors_static_server.py` — a tiny CORS static file server used
  to host the static-mode fixtures below.
- `kdb_oracle.py` — a raw-KDB field walker used by the one
  browser-free checker, `check_widths.py`.

## Prerequisites

```sh
python3 -m pip install playwright pillow
python3 -m playwright install chromium
```

## The app under test

Checkers drive the app at `http://127.0.0.1:18081`
(`harness2.URL`). The usual setup is the what-server on the dev
host **whss5** (it serves `web-client/dist` on port 8080),
reached through a tunnel:

```sh
ssh -N -L 18081:127.0.0.1:8080 whss5
```

Two variations to know about:

- The load-tracing family — `check_loads`, `check_loads_wave`,
  `check_snap`, `check_tabui`, and also `check_cva6`,
  `check_search`, `check_toolbar` — points at the same server
  through port **18080** instead. Forward both ports
  (`-L 18080:127.0.0.1:8080` too) when running those.
- `check_jumpreuse`, `check_splitorigin`, `check_wavefallback`
  (and checkers importing them) point at a scratch what-server
  on whss5 port **18099**, serving a scratch data directory;
  forward it the same way (`-L 18099:127.0.0.1:18099`).
  `check_localsim` starts its own scratch server and tunnel.

Rebuild `web-client` (`npm run build`) so the served dist matches
the sources you mean to test. Serving a built `dist` locally on
port 18081 instead also works — edit `harness2.URL` if you serve
it elsewhere. Several checkers additionally shell out to
`ssh`/`scp` against the `whss5` host alias (your `~/.ssh/config`)
to start their own tunnels or a scratch server on the host; that
is the arrangement they were written under.

Demo projects come from this repo: checkers import the zips in
`examples/projects/` by repo-relative path.

## Static-host fixtures

`check_staticproj`, `check_staticproj_default` and `check_static`
test static mode, where a plain file host replaces the API. Serve
a directory containing `kdb_fst/what-index.json` (generate the
index with `examples/make_static_index.py`) with
`cors_static_server.py`, and tunnel it like the app:

- port **18101** — an index listing only the PicoRV32 project;
- port **18102** — an index listing one design (any `.kdb`) plus
  the PicoRV32 project.

## Checkers with special inputs

- `check_blobwave` needs `fixtures/pickedpico.fst` and
  `fixtures/pickedpico2.fst` next to the scripts (PicoRV32 demo
  FSTs, ~14 MB each; not committed — simulate the demo and save
  its `dump.fst`).
- `check_client` and `check_dtype_client` compare against golden
  logs supplied through the `WHAT_GOLDEN_LOG` and
  `WHAT_DTYPE_GOLDEN_LOG` environment variables (a plain file
  named `golden.log` / `dtype_golden.log` in this directory is
  the default).
- `check_driverkind` needs a kind-annotated cva6 KDB on whss5 at
  `/Local/chenpeng/rebuild/out/cva6_kind.kdb`.
- `check_widths` needs no browser: `python3 check_widths.py
  <raw.kdb> [more.kdb ...]`.

## Running

```sh
cd web-client/tests/checkers
python3 check_<name>.py
```

## Notes

Checkers encode the UI as it was when their issue was fixed.
When the UI moves, selector or geometry drift is the usual
failure mode — repair the checker, don't delete the assertion.
(`check_dtype_client` is currently in that state.)
