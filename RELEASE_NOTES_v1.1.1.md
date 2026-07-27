# Release Notes — v1.1.1

**Release date:** 2026-07-22
**Previous release:** v1.1.0 (693d457)

This release focuses on source-code trace-driver reliability, KDB loading
performance, and a batch of high-severity issues surfaced during the
independent code review.

---

## Features

- **Streaming KDB download + parser** (`c601312`) — eliminates double
  buffering when loading `.kdb` files (review item §3.9), reducing memory
  usage and load time for large waveforms.
- **Open KDB URL / Open Local KDB menu options** (`693d457`) — users can now
  open a KDB file directly from a URL or the local filesystem via the menu.
- **Reassigned waveform double-click actions** (`82019a0`) — cleaner, more
  predictable interaction on the waveform pane.
- **"Signal Not Found" dialog** (`b40ddd3`) — signals that cannot be resolved
  are now surfaced in the UI with a dedicated dialog when auto-removed,
  instead of failing silently.

## Bug Fixes

### Source-code trace driver (the main v1.1.1 fix)
- **Double-click broken after trace-driver jump** (`b1cb1eb`) — Monaco
  attaches its click listeners only once at editor mount, capturing a stale
  module range. After a trace-driver jumped the source to a new module scope,
  every click in the new scope was silently blocked (and no console output was
  produced). Listeners now read the latest callback and module range via refs,
  and double-click is detected reliably via `e.event.detail === 2`.
- **Signal name tracing in source tab** (`7ced66c`, `24b92c2`, `8bdea1f`,
  `5dd5489`, `03824a1`) — fixed cases where double-clicking a signal name in a
  source tab could not trace its driver:
  - `findSignalByName` now also searches the parent module chain, not just
    children (`8bdea1f`).
  - Signal lookup falls back to searching all modules as a last resort
    (`5dd5489`), while still being strictly scoped to the current display
    module for normal resolution (`03824a1`).
  - Line-range check softened so valid signals are not wrongly rejected
    (`24b92c2`).

### High-severity review fixes
- **Remaining high-severity issues** (`42078e7`) — cursor snap, SignalList
  race, epoch handling, navigation timeout, O(n*m) group detection, format-ref
  sync, and `buildWasmSignals` memoization.
- **Infrastructure fixes** (`adc41fd`) — LoD cache key, OPFS write lock, API
  timeout & URL encoding, worker init/dispose, and provider lifecycle.
- **Continuous rAF loop restored** (`95017dc`) — smooth mouse-line tracking on
  the waveform.
- **Duplicate render code eliminated** (`2793031`) — `waveformRenderer` now
  delegates to the shared `waveformDrawing` module (review item §4.1).
- **All remaining code-review issues** (`77a420e`).

## Documentation

- Independent review document moved to `docs/` folder and fix-status table
  updated (`0dd3aa8`).

---

## Upgrade Notes

- No schema or data-format changes. Existing `.kdb`/`.flist` files remain
  compatible.
- `dist/` is gitignored; rebuild the web-client before deploying.
