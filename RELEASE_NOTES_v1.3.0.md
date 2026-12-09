# Release Notes — v1.3.0

**Release date:** 2026-12-09
**Previous release:** v1.2.0

This release turns the file panel into a true project explorer, ships
the PicoRV32 demo end to end, and serves the demo projects from the
GitHub Pages site: a visitor can open https://what.chenp.eu.org,
pick a demo project in the open dialog's Projects tab, and compile
and simulate it in the browser without installing anything. It also
fixes the wave-view stability issues found since v1.2.0, including a
long-standing bug where a single-bit signal could draw as one flat
line across the screen.

---

## Features

- **True file explorer** (`791a4bb`) — the Files panel is a real
  project explorer: full create/rename/delete for files and
  folders, per-language source tabs, binary files open in a
  read-only paged hex viewer, and the project manifest stays the
  compile truth while membership syncs automatically.
- **PicoRV32 demo** (`791a4bb`) — the PicoRV32 SoC demo (Verilog
  SoC + C firmware built by the shell's TCC, booted on the CPU)
  works end to end as a downloadable project.
- **Demo projects on the Pages site** — the two demo projects
  (`picorv32-hello`, `digital-clock`) now live in the repo under
  `examples/projects/`; the deploy workflow bundles them into the
  static site and `make_static_index.py` lists them under
  `projects` in `what-index.json`, so the open dialog offers them
  in its Projects tab for one-click import.
- **Shell and message polish** (`feb91d3`) — a `js` builtin in the
  shell evaluates JavaScript; Compile/Simulate message tabs clear
  at press time and stream `make` output live while the run is
  going; static servers can offer downloadable projects in the
  open dialog (Designs/Projects tabs).
- **Documentation and repo layout** (`ce61668`, `22a613b`) — all
  six READMEs rewritten for the current feature set (local
  simulation, projects, shell, block diagram), and the example-KDB
  generation material moved from the repo root into `examples/`.

## Bug Fixes

### Wave view
- **Flat-line drawing fixed** (`d86b497`) — LoD tiles were stored
  in fetch-arrival order; segment generation assumed ascending
  tile order, so its trailing-gap fill could paint one tile's last
  value across the whole remaining viewport, drawing a single-bit
  signal as one flat line over the correct data. Tiles are now
  sorted by start time when stored, and the gap fills measure
  actual segment coverage. Guarded by the new `check_wavegap`
  regression test.
- **Phantom zoom on click** (`a1a97ff`) — the canvas mousedown
  handler awaited the cursor-snap lookup before arming
  drag-selection, so a quick click could leave a stale selection
  that a later mouse release turned into a bogus zoom. Mousedown
  is now synchronous, with the snap applied as a guarded
  correction.

### Shell
- **Rename data loss** (`feb91d3`) — renames in the shell could
  silently lose file content; renames are now decomposed into
  store primitives, the flush window is widened, and flush errors
  are surfaced instead of swallowed.

## Example data

- **`examples_kdb_waves.tar.xz` re-attached** — the seven KDBs and
  six FSTs are unchanged from v1.2.0; the package is attached to
  this release so the deployed site bundles it as usual.
- **Demo projects** — `picorv32-hello.zip` and
  `digital-clock.zip` are tracked in the repo
  (`examples/projects/`) and bundled into the Pages deployment by
  the deploy workflow; they are not release assets.

---

**Full Changelog**: https://github.com/rain91508-cmd/what/compare/v1.2.0...v1.3.0
