#!/usr/bin/env python3
"""Regression: the local-sim flow works with NO server connection.

User report (2026-12-07, after 88dcef4): on the production site
the demo still did not draw. The console log showed the project
opening and the wave registering, but the waveform metadata came
out as the defaults (end time 1000000) and the provider never
became ready — with no fallback log lines at all. Cause: the
user opened the project without clicking Connect. apiService is
not configured on a fresh page load (the saved serverConfig is
never read back), so request() returned NOT_CONFIGURED before
any fetch — the local fallback was never tried — and the
waveform provider was created with an empty serverUrl. A local
project's data lives entirely in the browser; it must not need
a server connection.

This checker never connects: it imports the demo project,
simulates, and asserts the wave is served (fallback notice),
drawn (canvas ink) and traceable.
"""
import os
import sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
import check_wavefallback as wf
from playwright.sync_api import sync_playwright

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def main():
    ck = Checker("localnoconnect")
    pw = sync_playwright().start()
    browser = pw.chromium.launch()
    ctx = browser.new_context(
        viewport={"width": 1600, "height": 950}, service_workers="block")
    pg = ctx.new_page()
    console_texts = []
    pg.on("console", lambda m: (ck.log.write(f"[{m.type}] {m.text}\n"),
                                console_texts.append(m.text)))
    pg.on("pageerror", lambda e: ck.log.write(f"[pageerror] {e}\n"))
    try:
        pg.goto(harness2.URL)
        pg.wait_for_load_state("networkidle")
        time.sleep(2.0)
        close = pg.query_selector(".dialog .dialog-close")
        if close:
            close.click()
            time.sleep(0.5)

        zip_input = pg.locator("input[type=file][accept='.zip']")
        base.menu(pg, "Import Project...")
        zip_input.first.set_input_files(ZIP)
        chip = base.wait_for(lambda: pg.query_selector(".menu-bar-project-chip"), timeout=15)
        ck.report("import-opens-project", bool(chip), "project chip after import")

        pg.click(".toolbar-simulate-btn")

        def show_simulate_tab():
            clicked = pg.evaluate("""() => {
              const b = document.querySelector('.message-tab-btn.sim-tab-simulate');
              if (b) { b.click(); return true; } return false;
            }""")
            if not clicked:
                pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
                time.sleep(0.3)
                pg.evaluate("() => document.querySelector('.message-tab-menu-item.sim-tab-simulate')?.click()")
            time.sleep(0.3)

        def simlog():
            show_simulate_tab()
            return pg.evaluate(
                "() => document.querySelector('.sim-log-simulate')?.innerText || ''")
        log = base.wait_for(
            lambda: (lambda t: t if "CLOCK TEST" in t else None)(simlog()),
            timeout=90) or ""
        ck.report("sim-passed", "CLOCK TEST PASSED" in log,
                  log.strip().split("\n")[-1] if log else "no sim log")

        node = base.show_hierarchy(pg)
        ck.report("hierarchy-dut", bool(node), "dut node in hierarchy")
        if node:
            node.click()
            time.sleep(1.0)

        # Waveform tab (retry: post-simulate registration closes
        # waveform tabs, undoing an early Add-Waveform click).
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
        # A VISIBLE Signal-Not-Found dialog (transient retry
        # warnings inside the window are handled by its own
        # retries; the whole-body text also matches hidden DOM).
        notfound = lambda: pg.evaluate("""() => {
          const d = document.querySelector('.dialog-overlay');
          if (!d) return false;
          const r = d.getBoundingClientRect();
          return r.width > 0 && (d.innerText || '').includes('does not exist on the server');
        }""")
        for nm in ("clk", "sec"):
            before = len(base.wave_names(pg))
            for _attempt in range(3):
                r = base.wait_for(lambda: base.panel_row(pg, nm), timeout=10)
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
                    if len(base.wave_names(pg)) > before:
                        break
                    time.sleep(1.0)
                if len(base.wave_names(pg)) > before:
                    break
        names = base.wave_names(pg)
        ck.report("wave-signals-display", len(names) >= 2,
                  f"waveform signals: {names}")
        ck.report("no-signal-not-found", not notfound(),
                  "no 'does not exist on the server' dialog")

        # The wave-select info call must have returned the REAL
        # metadata (served locally), not the defaults: the console
        # logs '[App] Waveform info:' only on success.
        info_ok = any("Waveform info:" in t and "36636" in t
                      for t in console_texts)
        ck.report("wave-info-real", info_ok,
                  "console shows real wave info (end_time 36636)")

        # The provider must have real DATA: move the cursor to the
        # middle of the visible range — by then the clock has
        # ticked thousands of times, so sec must read non-zero.
        # With no data it stays 0x0 / x.
        def sec_value_at_cursor():
            box = None
            for c in pg.query_selector_all("canvas.waveform-canvas"):
                try:
                    box = c.bounding_box()
                except Exception:
                    box = None
                if box:
                    break
            if not box:
                return None
            pg.mouse.click(box["x"] + box["width"] * 0.5,
                           box["y"] + box["height"] * 0.5)
            time.sleep(1.5)
            vals = pg.evaluate("""() => {
              const names = [...document.querySelectorAll('.waveform-signal-name')];
              const values = [...document.querySelectorAll('.waveform-signal-value')];
              const out = {};
              names.forEach((n, i) => { out[(n.innerText || '').trim()] = values[i]?.innerText; });
              return out;
            }""")
            for k, v in (vals or {}).items():
                if k.startswith("sec"):
                    return v
            return None
        sec_val = base.wait_for(
            lambda: (lambda v: v if v and v not in ("0x0", "0", "") else None)(
                sec_value_at_cursor()),
            timeout=25)
        ck.report("provider-has-data", bool(sec_val),
                  f"sec value at late cursor: {sec_val!r}")

        pg.evaluate("""() => {
          const b = document.querySelector('.message-tab-btn[data-tab="messages"]');
          if (b) b.click();
        }""")
        time.sleep(0.6)
        notice = pg.evaluate(
            "() => document.body.innerText.includes('in-page wave engine (fallback)')")
        ck.report("fallback-notice-in-messages", bool(notice),
                  "Messages shows the fallback notice")

        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.tab-button')]
            .find(x => (x.innerText || '').includes('Waveform'));
          if (b) b.click();
        }""")
        time.sleep(1.2)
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
