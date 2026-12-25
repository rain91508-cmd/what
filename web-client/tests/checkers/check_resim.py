#!/usr/bin/env python3
"""Regression: re-simulation must not serve stale waveform data
(user report 2026-12-07: 'when a new simulation is done, the
wave tabs have cached data, which makes some zoom level has
stale data').

Flow (no server connection, service workers blocked):
import os
import the clock zip, simulate, add sec to a waveform tab and
read its value at the cursor (run A: sec counts +1 per tick).
Then edit the DUT so sec counts +2 per tick, save, simulate
again, and read sec at the same cursor position in the wave
tab: it must show run B's value, not the cached run A value.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
from check_splitorigin import menu, wait_for, show_hierarchy
from check_reopen import simlog_text, ensure_wave_tab, add_signal
from playwright.sync_api import sync_playwright

from project_zip import project_zip
ZIP = project_zip("digital-clock")

DUT_A = None  # filled from the zip in main
DUT_B = None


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
    return wait_for(lambda: (lambda x: x if x not in (None, "", "0x0", "0")
                             else None)(probe()), timeout=25)


def edit_dut(pg, ck, new_text):
    # switch the left panel to the Files view, then open the live
    # DUT tab from the project file rows
    pg.evaluate("""() => {
      const b = [...document.querySelectorAll('button, [role=tab], div, span')]
        .find(e => (e.innerText || '').trim() === 'Files');
      if (b) b.click();
    }""")
    wait_for(lambda: pg.query_selector(".project-file-row"), timeout=10)
    time.sleep(0.5)
    box = pg.evaluate("""() => {
      const rows = [...document.querySelectorAll('.project-file-row')]
        .filter(e => (e.innerText || '').trim().split('\\n')[0] === 'digital_clock.v');
      const t = rows[rows.length - 1];
      if (!t) return null;
      const r = t.getBoundingClientRect();
      return {x: r.x + r.width / 2, y: r.y + r.height / 2};
    }""")
    if not box:
        return False
    pg.mouse.dblclick(box["x"], box["y"])
    ok = wait_for(lambda: pg.evaluate("""() => {
      return document.querySelector(
        '.project-source-window[data-file="digital_clock.v"]') ? true : null;
    }""") or None, timeout=10)
    if not ok:
        return False
    pg.click('.project-source-window[data-file="digital_clock.v"] .monaco-editor')
    time.sleep(0.6)
    pg.keyboard.press("Control+a")
    pg.evaluate("(t) => navigator.clipboard.writeText(t)", new_text)
    pg.keyboard.press("Control+v")
    time.sleep(0.8)
    pg.keyboard.press("Control+s")
    time.sleep(1.0)
    return True


def simulate_and_pass(pg):
    pg.click(".toolbar-compile-btn")
    wait_for(lambda: show_hierarchy(pg), timeout=120)
    pg.click(".toolbar-simulate-btn")
    return wait_for(lambda: ("CLOCK TEST PASSED" in simlog_text(pg))
                    or None, timeout=90)


def simulate_and_finish(pg):
    # Run B's design counts +2/tick, so the self-checking TB
    # reports failures by design; what matters is the sim ran
    # to $finish and produced a new wave.
    pg.click(".toolbar-simulate-btn")
    return wait_for(lambda: ("$finish called" in simlog_text(pg))
                    or None, timeout=90)


def main():
    global DUT_A, DUT_B
    import zipfile
    with zipfile.ZipFile(ZIP) as z:
        DUT_A = z.read("src/digital_clock.v").decode()
    assert "sec <= sec + 6'd1;" in DUT_A
    DUT_B = DUT_A.replace("sec <= sec + 6'd1;", "sec <= sec + 6'd2;")

    ck = Checker("resim")
    pw = sync_playwright().start()
    browser = pw.chromium.launch(headless=True, args=["--headless=new"])
    ctx = browser.new_context(
        viewport={"width": 1600, "height": 950}, service_workers="block",
        permissions=["clipboard-read", "clipboard-write"])
    pg = ctx.new_page()
    logs = []
    pg.on("console", lambda m: logs.append(m.text))
    pg.goto(harness2.URL)
    pg.wait_for_load_state("networkidle")
    time.sleep(2.0)
    close = pg.query_selector(".dialog .dialog-close")
    if close:
        close.click()
        time.sleep(0.5)

    zi = pg.locator("input[type=file][accept='.zip']")
    assert menu(pg, "Import Project...", bar="Project")
    zi.first.set_input_files(ZIP)
    chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"),
                    timeout=15)
    ck.report("import-opens-project", bool(chip), "project chip after import")

    ck.report("sim-a-passed", bool(simulate_and_pass(pg)), "run A passed")
    node = show_hierarchy(pg)
    if node:
        node.click()
        time.sleep(1)
    ensure_wave_tab(pg)
    add_signal(pg, ck, "sec")
    va = sec_value_at_cursor(pg)
    ck.report("run-a-value", va is not None, f"sec at cursor after run A: {va}")

    ck.report("edit-dut", edit_dut(pg, ck, DUT_B), "DUT edited to +2 and saved")
    ck.report("sim-b-ran", bool(simulate_and_finish(pg)), "run B ran to $finish")

    ensure_wave_tab(pg)
    names = pg.evaluate("""() => [...document.querySelectorAll(
      '.waveform-signal-name')].map(e => (e.innerText || '').trim())""")
    if not any("sec" in n for n in names):
        # The KDB re-registration after run B can briefly empty
        # the signal panel; re-select the DUT and retry.
        for _ in range(3):
            node = show_hierarchy(pg)
            if node:
                node.click()
                time.sleep(1)
            if add_signal(pg, ck, "sec"):
                break
            time.sleep(2)
    vb = sec_value_at_cursor(pg)
    ck.report("run-b-value", vb is not None, f"sec at cursor after run B: {vb}")
    ck.report("no-stale-data", vb is not None and va is not None and vb != va,
              f"run A sec={va} vs run B sec={vb} (must differ: +1 vs +2 counting)")

    with open(os.path.dirname(os.path.abspath(__file__)) + "/resim-console.log", "w") as f:
        f.write("\n".join(logs))
    ck.summary()
    browser.close()
    pw.stop()


if __name__ == "__main__":
    main()
