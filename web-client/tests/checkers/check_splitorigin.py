#!/usr/bin/env python3
"""Regression: local waves in a SPLIT-ORIGIN deployment.

User report (2026-12-07): on the real site (app served from
what.chenp.eu.org, API server at what-server.chenp.eu.org) the
demo's waveform would not load/display and trace driver did not
work: adding any signal to the waveform popped 'The signal does
not exist on the server'. Root cause: wave data requests were
built from apiService.baseUrl (the API origin), but the
local-wave service worker lives on the PAGE origin and can only
intercept same-origin requests — so the locally served 'dump'
wave was never intercepted and the real server, which has no
'dump', answered every lookup. Fix: apiService routes requests
for locally served waves to the page origin (localWaveStore
notes them via noteWaveServedLocally).

This checker reproduces split-origin locally: the page is served
from :18099 while the client connects to the API server on
:18080 (different port = different origin). It imports the
digital-clock project, simulates, adds clk+sec to a waveform tab
and traces sec's driver. On the pre-fix build the signal add
fails with the Signal Not Found dialog and the wave stays empty.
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


def show_hierarchy(pg):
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
    return None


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


def wave_names(pg):
    return pg.evaluate("""() => [...document.querySelectorAll('.waveform-signal-name')]
      .map(e => (e.innerText || '').trim())""")


def main():
    ck = Checker("splitorigin")
    pw, browser, pg = start_browser(ck)
    try:
        # Page from :18099, API connection to :18080 — split origin.
        harness2.connect(pg, port="18080")
        close = pg.query_selector(".dialog .dialog-close")
        if close:
            close.click()
            time.sleep(0.5)

        zip_input = pg.locator("input[type=file][accept='.zip']")
        menu(pg, "Import Project...")
        zip_input.first.set_input_files(ZIP)
        chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"), timeout=15)
        ck.report("import-opens-project", bool(chip),
                  f"chip={(chip.inner_text() or '') if chip else None!r}")

        pg.click(".toolbar-simulate-btn")

        def simlog():
            clicked = pg.evaluate("""() => {
              const b = document.querySelector('.message-tab-btn.sim-tab-simulate');
              if (b) { b.click(); return true; } return false;
            }""")
            if not clicked:
                pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
                time.sleep(0.3)
                pg.evaluate("() => document.querySelector('.message-tab-menu-item.sim-tab-simulate')?.click()")
            time.sleep(0.3)
            return pg.evaluate(
                "() => document.querySelector('.sim-log-simulate')?.innerText || ''")
        log = wait_for(lambda: (lambda t: t if "CLOCK TEST" in t else None)(simlog()),
                       timeout=90) or ""
        ck.report("sim-passed", "CLOCK TEST PASSED" in log,
                  log.strip().split("\n")[-1] if log else "no sim log")

        node = show_hierarchy(pg)
        ck.report("hierarchy-dut", bool(node), "dut node in hierarchy")
        if node:
            node.click()
            time.sleep(1.0)

        # The post-simulate wave registration closes all waveform
        # tabs, so an early Add-Waveform click can be undone by it:
        # retry until a waveform tab exists and stays active.
        def ensure_wave_tab():
            deadline = time.time() + 30
            while time.time() < deadline:
                has = pg.evaluate("""() => {
                  const b = [...document.querySelectorAll('.tab-button')]
                    .find(x => (x.innerText || '').includes('Waveform'));
                  return !!b;
                }""")
                if not has:
                    pg.evaluate("""() => {
                      const b = document.querySelector('button[title="Add Waveform Tab"]');
                      if (b) b.click();
                    }""")
                    time.sleep(1.5)
                    continue
                pg.evaluate("""() => {
                  const b = [...document.querySelectorAll('.tab-button')]
                    .find(x => (x.innerText || '').includes('Waveform'));
                  if (b) b.click();
                }""")
                time.sleep(2.0)
                still = pg.evaluate("""() => {
                  const b = [...document.querySelectorAll('.tab-button')]
                    .find(x => (x.innerText || '').includes('Waveform'));
                  return !!b && b.classList.contains('active');
                }""")
                if still:
                    return True
                time.sleep(1.0)
            return False
        ensure_wave_tab()
        notfound = lambda: pg.evaluate(
            "() => document.body.innerText.includes('does not exist on the server')")
        for nm in ("clk", "sec"):
            before = len(wave_names(pg))
            for _attempt in range(3):
                r = wait_for(lambda: panel_row(pg, nm), timeout=10)
                if not r:
                    ck.say(f"panel row {nm} not found")
                    break
                pg.mouse.dblclick(r["x"], r["y"])
                for _ in range(8):
                    for el in pg.query_selector_all("button"):
                        try:
                            if (el.inner_text() or "").strip() in ("Confirm", "OK") and el.is_visible():
                                el.click()
                        except Exception:
                            pass
                    if len(wave_names(pg)) > before:
                        break
                    time.sleep(1.0)
                if len(wave_names(pg)) > before:
                    break
        # Only the ACTIVE tab is mounted, so bring the waveform tab
        # to the front before reading its signal names (the adds
        # register in wave state regardless of which tab is shown).
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.tab-button')]
            .find(x => (x.innerText || '').includes('Waveform'));
          if (b) b.click();
        }""")
        time.sleep(1.2)
        names = wait_for(lambda: (lambda n: n if len(n) >= 2 else None)(wave_names(pg)),
                         timeout=25) or wave_names(pg)
        if len(names) < 2:
            ck.say("tab state at checkpoint:", pg.evaluate("""() => ({
              tabs: [...document.querySelectorAll('.tab-button')].map(e => ({
                label: (e.innerText || '').trim().slice(0, 30),
                active: e.classList.contains('active')})),
              waveText: (document.querySelector('.waveform-window')?.innerText || '').slice(0, 100),
            })"""))
        ck.report("wave-signals-display", len(names) >= 2,
                  f"waveform signals: {names}")
        ck.report("no-signal-not-found", not notfound(),
                  "no 'does not exist on the server' dialog")

        # trace driver from the waveform (dblclick sec)
        el = None
        for cand in pg.query_selector_all(".waveform-signal-name"):
            try:
                if (cand.inner_text() or "").strip().startswith("sec"):
                    el = cand
                    break
            except Exception:
                pass
        traced = False
        if el:
            box = el.bounding_box()
            pg.mouse.dblclick(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
            time.sleep(3.0)
            traced = True
        active = pg.evaluate(
            "() => (document.querySelector('.tab-button.active')?.innerText || '').trim()")
        ck.report("wave-trace-driver", traced and "digital_clock" in (active or ""),
                  f"traced={traced}, active tab after trace: {active!r}")
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == "__main__":
    main()
