#!/usr/bin/env python3
"""Batch 2 #6 regression: source jumps REUSE an open tab.

User report: "signal panel dbl click still opens new source tab, no
reuse. same with other source jumps". The audit found every panel /
driver / load / search / bookmark jump already routes through
setSourceDisplay (which reuses), except the waveform window's
trace-driver jump (handleWaveformSignalTraceDriver), which always
created a new tab — that handler now routes through setSourceDisplay
too. This checker drives the digital-clock project on :18099:

  1. signal-panel jumps to two signals of the same module land in
     ONE live tab (no tab growth, jump line shown);
  2. waveform trace-driver jumps (double-clicking signal names in
     the waveform view) likewise open no new tabs.
"""
import os
import sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker, start_browser

harness2.URL = harness2.configured_url("http://127.0.0.1:18099/")
ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def wait_for(fn, timeout=30, poll=0.5):
    deadline = time.time() + timeout
    while time.time() < deadline:
        v = fn()
        if v:
            return v
        time.sleep(poll)
    return None


def menu(pg, item, bar="File"):
    pg.evaluate("""(bar) => {
      const el = [...document.querySelectorAll('.menu-bar-item')]
        .find(e => (e.innerText || '').trim() === bar);
      if (el) el.click();
    }""", bar)
    time.sleep(0.5)
    deadline = time.time() + 8
    while time.time() < deadline:
        ok = pg.evaluate("""(item) => {
          const d = document.querySelector('.menu-dropdown');
          if (!d) return false;
          const el = [...d.querySelectorAll('.menu-dropdown-item')]
            .find(c => (c.innerText || '').trim() === item);
          if (!el) return false;
          el.click();
          return true;
        }""", item)
        if ok:
            return True
        time.sleep(0.4)
    return False


def show_message_tab(pg, kind):
    if kind in ("compile", "simulate"):
        btn_sel = f".message-tab-btn.sim-tab-{kind}"
        item_sel = f".message-tab-menu-item.sim-tab-{kind}"
    else:
        btn_sel = f".message-tab-btn[data-tab=\"{kind}\"]"
        item_sel = f".message-tab-menu-item[data-tab=\"{kind}\"]"
    clicked = pg.evaluate(
        f"() => {{ const b = document.querySelector('{btn_sel}'); "
        "if (b) { b.click(); return true; } return false; }")
    if not clicked:
        pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
        time.sleep(0.3)
        pg.evaluate(f"() => document.querySelector('{item_sel}')?.click()")
    time.sleep(0.3)


def tab_count(pg):
    return pg.evaluate("() => document.querySelectorAll('.tab-button').length")


def show_hierarchy(pg):
    """Switch the DesignBrowser to the Hierarchy view and wait until
    the tree renders (the first click can race the post-compile
    re-render, so retry the click while waiting)."""
    deadline = time.time() + 25
    while time.time() < deadline:
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.design-browser-panel button')]
            .find(x => (x.innerText || '').trim() === 'Hierarchy');
          if (b) b.click();
        }""")
        node = pg.query_selector('span[title="work@tb_digital_clock.dut"]')
        if node:
            return node
        time.sleep(1.5)
    return pg.query_selector('span[title="work@tb_digital_clock.dut"]')


def panel_row(pg, name):
    return pg.evaluate("""(name) => {
      const root = document.querySelector('.signal-panel');
      if (!root) return null;
      const els = [...root.querySelectorAll('*')].filter(e =>
        e.children.length <= 2 && (e.innerText || '').trim().startsWith(name));
      if (!els.length) return null;
      const el = els[els.length - 1];
      const r = el.getBoundingClientRect();
      return {x: r.x + 10, y: r.y + r.height / 2};
    }""", name)


def main():
    ck = Checker("jumpreuse")
    pw, browser, pg = start_browser(ck)
    try:
        harness2.connect(pg, port="18099")
        close = pg.query_selector(".dialog .dialog-close")
        if close:
            close.click()
            time.sleep(0.5)

        # ---- import + compile the clock project ----
        menu(pg, "Import Project...", bar="Project")
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"), timeout=15)
        ck.report("project-imported", bool(chip), "digital-clock project opened")
        pg.click(".toolbar-compile-btn")
        kdb_row = wait_for(lambda: pg.query_selector(
            ".project-artifact-row[data-artifact='design.kdb']"), timeout=60)
        ck.report("compiled", bool(kdb_row), "design.kdb artifact listed")

        # ---- 1. signal-panel jumps reuse one live tab ----
        dut = show_hierarchy(pg)
        ck.report("dut-node", bool(dut), "dut instance in the hierarchy")
        if dut:
            dut.click()
            time.sleep(1.2)
        row = wait_for(lambda: panel_row(pg, "sec"), timeout=10)
        ck.report("sec-row", bool(row), "sec row in the signal panel")
        tabs_before = tab_count(pg)
        if row:
            pg.mouse.dblclick(row["x"], row["y"])
            live = wait_for(lambda: pg.query_selector(
                ".project-source-window[data-file='digital_clock.v']"), timeout=10)
            ck.report("panel-jump-lands-live", bool(live),
                      "sec jump lands in the live digital_clock.v tab")
        tabs_after_first = tab_count(pg)
        row2 = wait_for(lambda: panel_row(pg, "min"), timeout=10)
        if row2:
            pg.mouse.dblclick(row2["x"], row2["y"])
            time.sleep(2.0)
        tabs_after_second = tab_count(pg)
        ck.report("panel-jump-reuses-tab",
                  tabs_after_second == tabs_after_first,
                  f"tabs {tabs_before} -> {tabs_after_first} -> {tabs_after_second}")
        jump_line = wait_for(lambda: pg.evaluate(
            "() => document.querySelectorAll('.project-source-window .what-jump-line').length") or None,
            timeout=10)
        ck.report("panel-jump-shows-line", bool(jump_line),
                  "the second jump's line is highlighted in the reused tab")

        # ---- simulate, then the waveform trace-driver jumps ----
        pg.click(".toolbar-simulate-btn")
        passed = wait_for(lambda: (
            show_message_tab(pg, "simulate"),
            pg.evaluate("""() => {
              const el = document.querySelector('.sim-log-simulate');
              return el && (el.innerText || '').includes('CLOCK TEST PASSED') ? true : null;
            }"""))[1], timeout=90)
        ck.report("simulated", bool(passed), "clock TB passed")

        # Open a waveform tab. The click is retried while waiting:
        # the post-simulate wave registration closes waveform tabs,
        # so a click that lands before it settles is undone.
        wave_tab = None
        for _ in range(10):
            wave_tab = pg.evaluate("""() => [...document.querySelectorAll('.tab-button')]
              .find(b => (b.innerText || '').includes('Waveform')) || null""")
            if wave_tab:
                break
            pg.evaluate("() => document.querySelector('button[title=\"Add Waveform Tab\"]')?.click()")
            time.sleep(1.5)
        ck.report("wave-tab-open", bool(wave_tab), "waveform tab opened")
        wave_names = lambda: pg.evaluate(
            "() => [...document.querySelectorAll('.waveform-signal-name')]"
            ".map(e => (e.innerText || '').trim())")
        # add clk + sec to the waveform from the signal panel (the
        # waveform tab must be the active one for a panel double-click
        # to mean add-to-wave; retry the double-click while polling)
        for nm in ("clk", "sec"):
            pg.evaluate("""() => {
              const b = [...document.querySelectorAll('.tab-button')]
                .find(x => (x.innerText || '').includes('Waveform'));
              if (b) b.click();
            }""")
            wait_for(lambda: pg.evaluate(
                "() => (document.querySelector('.tab-button.active')?.innerText || '')"
                ".includes('Waveform') ? true : null"), timeout=10)
            before = len(wave_names())
            added = False
            for _attempt in range(3):
                # Re-activate the waveform tab and wait for the
                # PANEL to actually be in add mode (its row title
                # is the ground truth): the tab button can read
                # active while a late registration step re-activates
                # the source tab, and a double-click that lands in
                # jump mode is lost.
                pg.evaluate("""() => {
                  const b = [...document.querySelectorAll('.tab-button')]
                    .find(x => (x.innerText || '').includes('Waveform'));
                  if (b) b.click();
                }""")
                wait_for(lambda: pg.evaluate("""() => {
                  const el = [...document.querySelectorAll('.signal-panel [title]')]
                    .find(e => (e.getAttribute('title') || '').includes('Double-click: Add'));
                  return el ? true : null;
                }""") or None, timeout=10)
                r = wait_for(lambda: panel_row(pg, nm), timeout=10)
                if not r:
                    ck.say(f"panel row for {nm} not found")
                    break
                pg.mouse.dblclick(r["x"], r["y"])
                for _ in range(8):
                    for el in pg.query_selector_all("button"):
                        try:
                            if (el.inner_text() or "").strip() in ("Confirm", "OK") and el.is_visible():
                                el.click()
                        except Exception:
                            pass
                    if len(wave_names()) > before:
                        added = True
                        break
                    time.sleep(1.0)
                if added:
                    break
        names = wave_names()
        ck.report("wave-signals-added", len(names) >= 2, f"waveform signals: {names}")

        def trace_wave_signal(target):
            # The trace activates the source tab, which unmounts the
            # waveform view — switch back before each trace. The
            # window re-renders on activation, so a double-click can
            # land on a stale name element and never reach the
            # handler; retry until the trace's effect (the source
            # tab becoming active) is observed.
            for _attempt in range(3):
                pg.evaluate("""() => {
                  const b = [...document.querySelectorAll('.tab-button')]
                    .find(x => (x.innerText || '').includes('Waveform'));
                  if (b) b.click();
                }""")
                time.sleep(1.2)
                el = None
                for cand in pg.query_selector_all(".waveform-signal-name"):
                    try:
                        if (cand.inner_text() or "").strip().startswith(target):
                            el = cand
                            break
                    except Exception:
                        pass
                if not el:
                    ck.say(f"waveform signal {target} not found")
                    return False
                box = el.bounding_box()
                pg.mouse.dblclick(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
                fired = wait_for(lambda: pg.evaluate("""() => {
                  const a = document.querySelector('.tab-button.active');
                  return a && (a.innerText || '').includes('.v') ? true : null;
                }""") or None, timeout=8)
                if fired:
                    return True
            return False

        tabs_before_trace = tab_count(pg)
        trace_wave_signal("sec")   # driver lives in digital_clock.v (tab open)
        tabs_after_sec = tab_count(pg)
        ck.report("wave-trace-reuses-tab",
                  tabs_after_sec == tabs_before_trace,
                  f"tabs {tabs_before_trace} -> {tabs_after_sec} on the sec trace")
        trace_wave_signal("clk")   # driver lives in the TB file (not open yet)
        tabs_after_clk = tab_count(pg)
        tb_tab = pg.evaluate("""() => [...document.querySelectorAll('.tab-button')]
          .some(b => (b.innerText || '').includes('tb_digital_clock.v'))""")
        ck.report("wave-trace-opens-driver-file-once",
                  tabs_after_clk <= tabs_after_sec + 1 and bool(tb_tab),
                  f"tabs {tabs_after_sec} -> {tabs_after_clk}, tb tab open: {tb_tab}")
        trace_wave_signal("clk")   # same trace again: must reuse, not duplicate
        tabs_after_clk2 = tab_count(pg)
        ck.report("wave-trace-reuses-tab-again",
                  tabs_after_clk2 == tabs_after_clk,
                  f"tabs {tabs_after_clk} -> {tabs_after_clk2} on the repeated clk trace")
        drivers_label = pg.evaluate("""() => {
          const b = document.querySelector('.message-tab-btn[data-tab="drivers"]');
          return b ? (b.innerText || '').trim() : '';
        }""")
        ck.report("wave-trace-added-driver-group", "(0)" not in drivers_label and drivers_label != "",
                  f"drivers view after traces: {drivers_label!r}")
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == "__main__":
    main()
