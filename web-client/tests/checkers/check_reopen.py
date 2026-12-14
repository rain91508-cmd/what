#!/usr/bin/env python3
"""Regression: close + re-open a project — the restored waveform
tab must draw again and trace-driver must work in the reopened
session (user report 2026-12-07: 're-open a project and opened
wave tab still don't draw', 'trace driver still don't work').

Same no-connect, service-workers-blocked setup as
check_localnoconnect: import the digital-clock zip, simulate,
add clk/sec to a waveform tab, verify values + trace as a
control, close the project, re-open it, and verify the restored
waveform tab draws (real values at the cursor) and traces.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
from check_splitorigin import menu, wait_for, show_hierarchy, panel_row
from playwright.sync_api import sync_playwright

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def simlog_text(pg):
    # Activate the Simulate message tab once (strip button, else
    # the overflow menu), then read its pane.
    pg.evaluate("""() => {
      if (document.querySelector('.sim-log-simulate')) return;
      const btn = document.querySelector(
        '.message-tab-btn[data-tab="simulate"]');
      if (btn) { btn.click(); return; }
      const menuBtn = document.querySelector('.message-tab-menu-btn');
      if (menuBtn) menuBtn.click();
    }""")
    time.sleep(0.4)
    pg.evaluate("""() => {
      if (document.querySelector('.sim-log-simulate')) return;
      const it = [...document.querySelectorAll('.message-tab-menu-item')]
        .find(i => (i.dataset.tab || '') === 'simulate');
      if (it) it.click();
    }""")
    time.sleep(0.4)
    return pg.evaluate(
        "() => document.querySelector('.sim-log-simulate')?.innerText || ''")


def ensure_wave_tab(pg):
    for _ in range(6):
        pg.evaluate("""() => {
          const t = [...document.querySelectorAll('.tab-button')]
            .find(b => (b.innerText || '').includes('Waveform'));
          if (t) { t.click(); return 'clicked'; }
          return 'none';
        }""")
        time.sleep(0.8)
        if pg.query_selector_all(".waveform-signal-name"):
            return True
        if pg.query_selector("canvas.waveform-canvas"):
            return True
        pg.evaluate("""() => document.querySelector(
          'button[title="Add Waveform Tab"]')?.click()""")
        time.sleep(1.2)
    return bool(pg.query_selector("canvas.waveform-canvas"))


def wave_names(pg):
    return pg.evaluate("""() => [...document.querySelectorAll(
      '.waveform-signal-name')].map(e => (e.innerText || '').trim())""")


def add_signal(pg, ck, name):
    for attempt in range(3):
        names = wave_names(pg)
        if any(name in n for n in names):
            return True
        row = wait_for(lambda: panel_row(pg, name), timeout=8)
        if not row:
            ck.say(f"ADD DEBUG: no panel row for {name}")
            return False
        pg.mouse.dblclick(row["x"], row["y"])
        time.sleep(1.5)
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.dialog button, .dialog-overlay button')]
            .find(x => ['Confirm', 'OK'].includes((x.innerText || '').trim()));
          if (b) b.click();
        }""")
        time.sleep(1.5)
    return any(name in n for n in wave_names(pg))


def sec_value_at_cursor(pg):
    def probe():
        box = None
        for cv in pg.query_selector_all("canvas.waveform-canvas"):
            box = cv.bounding_box()
        if not box:
            return None
        pg.mouse.click(box["x"] + box["width"] * 0.5,
                       box["y"] + box["height"] * 0.5)
        time.sleep(1.5)
        return pg.evaluate("""() => {
          const names = [...document.querySelectorAll('.waveform-signal-name')];
          const values = [...document.querySelectorAll('.waveform-signal-value')];
          for (let i = 0; i < names.length; i++) {
            if ((names[i].innerText || '').includes('sec'))
              return (values[i]?.innerText || '').trim();
          }
          return null;
        }""")
    v = wait_for(lambda: (lambda x: x if x not in (None, "", "0x0", "0")
                          else None)(probe()),
                 timeout=25)
    return v


def trace_sec(pg):
    pg.evaluate("""() => {
      const t = [...document.querySelectorAll('.tab-button')]
        .find(b => (b.innerText || '').includes('Waveform'));
      if (t) t.click();
    }""")
    time.sleep(1.0)
    el = None
    for cand in pg.query_selector_all(".waveform-signal-name"):
        if "sec" in (cand.inner_text() or ""):
            el = cand
            break
    if el is None:
        return False
    el.dblclick()
    ok = wait_for(lambda: pg.evaluate("""() => {
      const t = [...document.querySelectorAll('.tab-button')]
        .find(b => (b.innerText || '').includes('digital_clock.v'));
      return t && t.className.includes('active') ? true : null;
    }""") or None, timeout=12)
    return bool(ok)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = Checker("reopen")
    pw = sync_playwright().start()
    browser = pw.chromium.launch()
    ctx = browser.new_context(viewport={"width": 1600, "height": 950},
                              service_workers="block")
    pg = ctx.new_page()
    logs = []
    pg.on("console", lambda m: logs.append(f"[{m.type}] {m.text}"))
    pg.goto(harness2.URL)
    pg.wait_for_load_state("networkidle")
    time.sleep(2.0)
    wait_for(lambda: pg.query_selector(".menu-bar-item"), timeout=20)
    close = pg.query_selector(".dialog .dialog-close")
    if close:
        close.click()
        time.sleep(0.5)

    zi = pg.locator("input[type=file][accept='.zip']")
    assert menu(pg, "Import Project...", bar="Project"), "menu Import Project"
    zi.first.set_input_files(ZIP)
    chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"),
                    timeout=15)
    ck.report("import-opens-project", bool(chip), "project chip after import")

    pg.click(".toolbar-simulate-btn")
    passed = wait_for(lambda: ("CLOCK TEST PASSED" in simlog_text(pg))
                      or None, timeout=90)
    ck.report("sim-passed", bool(passed), "CLOCK TEST PASSED in sim log")

    node = show_hierarchy(pg)
    if node:
        node.click()
        time.sleep(1)

    ensure_wave_tab(pg)
    add_signal(pg, ck, "clk")
    ok_sec = add_signal(pg, ck, "sec")
    names = wave_names(pg)
    ck.report("first-session-signals", ok_sec and len(names) >= 2,
              f"wave signals: {names}")

    v1 = sec_value_at_cursor(pg)
    ck.report("first-session-draws", v1 is not None,
              f"sec value at cursor (session 1): {v1}")
    ck.report("first-session-trace", trace_sec(pg),
              "trace sec -> digital_clock.v (session 1)")

    # ---- close the project (state auto-saves) ----
    assert menu(pg, "Close Project (digital-clock)", bar="Project"), \
        "Project menu Close"
    gone = wait_for(lambda: (pg.query_selector(".menu-bar-project-chip")
                             is None) or None, timeout=15)
    ck.report("close-project", bool(gone), "chip gone after close")

    # ---- re-open it ----
    assert menu(pg, "Open Project...", bar="Project"), "Project menu Open"
    wait_for(lambda: pg.evaluate("""() => {
      const t = document.querySelector('.dialog')?.innerText || '';
      return t.includes('digital-clock') ? true : null;
    }""") or None, timeout=15)
    # Rows open on double-click; single click selects, then the
    # dialog's Open button confirms.
    pg.evaluate("""() => {
      const rows = [...document.querySelectorAll('.dialog-body span')];
      const s = rows.find(x => (x.innerText || '').trim() === 'digital-clock');
      if (s) s.click();
    }""")
    time.sleep(0.6)
    pg.evaluate("""() => {
      const b = [...document.querySelectorAll('.dialog button')]
        .find(x => (x.innerText || '').trim() === 'Open Project');
      if (b) b.click();
    }""")
    chip2 = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"),
                     timeout=20)
    ck.report("reopen-project", bool(chip2), "chip back after re-open")
    time.sleep(3)

    has_tab = pg.evaluate("""() => [...document.querySelectorAll('.tab-button')]
      .some(b => (b.innerText || '').includes('Waveform'))""")
    ck.report("reopen-restores-wave-tab", bool(has_tab),
              "waveform tab restored from saved state")
    if has_tab:
        ensure_wave_tab(pg)
        names2 = wave_names(pg)
        ck.report("reopen-signals-present", len(names2) >= 2,
                  f"restored wave signals: {names2}")
        v2 = sec_value_at_cursor(pg)
        ck.report("reopen-wave-draws", v2 is not None,
                  f"sec value at cursor (session 2): {v2}")
        ck.report("reopen-trace-driver", trace_sec(pg),
                  "trace sec -> digital_clock.v (session 2)")

    with open(os.path.dirname(os.path.abspath(__file__)) + "/reopen-console.log",
              "w") as f:
        f.write("\n".join(logs))
    ck.summary()
    browser.close()
    pw.stop()


if __name__ == "__main__":
    main()
