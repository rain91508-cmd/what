#!/usr/bin/env python3
"""Regression: local waves keep working when the service worker
is not serving (blocked / broken install / no SW support).

User report (2026-12-07): on the production site in the user's
Chrome profile the wave service worker was registered, activated
and controlling, yet it never served the local-sim waveform —
every signal add popped 'The signal does not exist on the
server' because the requests fell through to the remote server,
which has no 'dump' wave. Fix: apiService retries failed
wave-data requests against the same wave core running in the
page (localWaveCore), fed from the same byte sources.

This checker blocks service workers entirely (Playwright
service_workers='block'), which reproduces the failure class:
pre-fix the signal add fails with the Signal Not Found dialog;
post-fix the in-page fallback serves the wave and tracing works.
"""
import os
import sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
from playwright.sync_api import sync_playwright

harness2.URL = harness2.configured_url("http://127.0.0.1:18099/")
ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def main():
    ck = Checker("wavefallback")
    pw = sync_playwright().start()
    browser = pw.chromium.launch()
    ctx = browser.new_context(
        viewport={"width": 1600, "height": 950}, service_workers="block")
    pg = ctx.new_page()
    pg.on("console", lambda m: ck.log.write(f"[{m.type}] {m.text}\n"))
    pg.on("pageerror", lambda e: ck.log.write(f"[pageerror] {e}\n"))
    try:
        harness2.connect(pg, port="18099")
        close = pg.query_selector(".dialog .dialog-close")
        if close:
            close.click()
            time.sleep(0.5)

        controlled = pg.evaluate("() => !!navigator.serviceWorker.controller")
        ck.report("sw-not-controlling", not controlled,
                  f"controller present: {controlled}")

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

        # The drawing provider runs in its own worker and fetches
        # wave data itself; with service workers blocked its only
        # path is the page relay (worker fetch shim). Assert the
        # canvas is actually painted, not just that values loaded.
        def canvas_ink():
            try:
                target, best = None, 0
                for c in pg.query_selector_all("canvas"):
                    try:
                        bb = c.bounding_box()
                    except Exception:
                        bb = None
                    if bb and bb["width"] * bb["height"] > best:
                        best = bb["width"] * bb["height"]
                        target = c
                if not target:
                    return 0
                import base64 as b64
                data_url = ("data:image/png;base64,"
                            + b64.b64encode(target.screenshot()).decode())
                return pg.evaluate("""async (url) => {
                  const img = new Image();
                  await new Promise((res, rej) => {
                    img.onload = res; img.onerror = rej; img.src = url;
                  });
                  const cv = document.createElement('canvas');
                  cv.width = img.width; cv.height = img.height;
                  const cx = cv.getContext('2d');
                  cx.drawImage(img, 0, 0);
                  const d = cx.getImageData(0, 0, cv.width, cv.height).data;
                  const bg = [d[0], d[1], d[2]];
                  let ink = 0;
                  for (let i = 0; i < d.length; i += 4) {
                    if (Math.abs(d[i]-bg[0]) + Math.abs(d[i+1]-bg[1])
                        + Math.abs(d[i+2]-bg[2]) > 60) ink++;
                  }
                  return ink;
                }""", data_url)
            except Exception as e:
                ck.say(f"canvas ink probe failed: {e}")
                return 0
        ink = base.wait_for(
            lambda: (lambda v: v if v and v > 300 else None)(canvas_ink()),
            timeout=30) or 0
        ck.report("provider-draws-wave", ink > 300,
                  f"canvas ink pixels: {ink}")

        # The fallback engagement must be surfaced in Messages.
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
