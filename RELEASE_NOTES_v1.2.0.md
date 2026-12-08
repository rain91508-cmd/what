# Release Notes — v1.2.0

**Release date:** 2026-12-08
**Previous release:** v1.1.7

This release adds **local Verilog simulation**: WHAT can now manage a
Verilog project entirely in the browser — edit sources, compile and
simulate with an in-page Icarus Verilog (compiled to WebAssembly),
inspect the design through a generated KDB, and view the resulting
FST waveform in the existing waveform framework. No server is
involved: projects live in the browser's local storage (OPFS) and
every tool runs on the page. A custom Icarus target (`tgt-kdb`)
produces a KDB with driver information on par with the Surelog flow,
so hierarchy browsing, source jumps, driver tracing and value
back-annotation all work on locally compiled designs.

---

## Features

- **Local Verilog projects** (`4750f82`) — create, open, close,
  import and export (zip) projects stored in OPFS; a Files panel
  with source editing in Monaco tabs, a project manifest (top
  module, defines, include dirs, file order), and workspace state
  (open tabs, waveform setup) saved and restored with the project.
  Compile and Simulate run as dedicated message tabs; a stale
  indicator tracks edits since the last build, and Simulate
  rebuilds only when sources changed. While a project is open,
  external KDB/waveform loading is disabled so local and server
  data never mix.
- **In-browser Icarus Verilog** (`4750f82`) — Icarus Verilog built
  to WebAssembly (preprocessor, compiler with the `tgt-kdb` and
  vvp targets, and the vvp runtime), one fresh worker per stage.
  Simulation emits FST directly, which loads into the standard
  waveform view.
- **Project toolbar and menus** (`a6e9c13`, `96da7d7`) — Compile,
  Simulate, Stop and project New/Open/Close on the toolbar and in a
  Project menu; a unified Files tree (project files, build outputs,
  other KDB files) replaces the old sub-view toggles; closing a
  project closes its tabs, prompts on unsaved edits, and unloads
  the project's KDB and waveform.
- **Renames everywhere** (`96da7d7`) — renaming a source tab's
  title renames the project file; files also rename in place in
  the Files panel.
- **Message tab strip** (`96da7d7`, `e448baa`, `ff3f8d3`) — the
  message panel's views are real tabs: they fill the strip, spill
  into a dropdown that lists only the hidden tabs, come to the
  front when picked, and can be dragged to reorder. Widening the
  left panels refills the strip from the dropdown.
- **Live-source debugging** (`181100d`, `8b67ef2`) — double-clicking
  a signal in a live project source tab traces its drivers against
  the compiled snapshot (with line re-calibration across edits),
  and the glyph-margin expansion annotates lines with live waveform
  values, following the waveform cursor.

## Bug Fixes

### Local waveforms without a server
- **No connection required** (`240862e`) — a fresh page load starts
  unconfigured, which silently blocked local waveform data; local
  waves are now served even with no server connection.
- **In-page wave engine fallback** (`438589d`, `88dcef4`) — when
  the service worker is not serving local data (e.g. it never
  gained control of the tab), waveform requests — including the
  waveform provider's own fetches — fall back to a wave engine
  running in the page, with a notice in Messages when it engages.

### Waveform freshness and lifetime
- **Re-opened project draws its waveform** (`7700e23`) — the
  waveform provider was not recreated for a restored wave tab
  whose configuration matched the closed one.
- **Re-simulation refreshes in place** (`8b67ef2`, `dba791b`) —
  after a new simulation the open waveform tab now keeps its
  signals and re-renders with the new data at every zoom level;
  persisted tile caches keyed only by wave name are invalidated
  whenever a wave's data is replaced.

### Source navigation
- **Jump tab reuse** (`96da7d7`) — signal-panel and compile-message
  jumps focus the existing tab for a file instead of opening a new
  one each time; hierarchy "open DUT" lands on the definition's
  file; edited-line markers no longer flag freshly edited lines as
  deleted (`a6e9c13`).

## Example data

- **`examples_kdb_waves.tar.xz` re-uploaded** — the seven KDBs and
  six FSTs are unchanged from v1.1.7; the package is attached to
  this release so the deployed site bundles it as usual.

---

**Full Changelog**: https://github.com/rain91508-cmd/what/compare/v1.1.7...v1.2.0
