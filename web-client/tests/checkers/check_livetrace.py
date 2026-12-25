#!/usr/bin/env python3
"""Regression: driver trace from a LIVE project source tab
(user report 2026-12-07: 'driver trace still not working — I
traced by dbl click on the signal in the source tab').

The checkers previously only traced from the waveform window.
In project mode every jump lands in the live tab, which had no
word-click wiring at all. This checker: import the clock zip,
simulate, open the live digital_clock.v tab from the Files
panel, double-click the word 'clk' in the editor (via Monaco
Find to locate it), and assert the trace fires — the first
driver of dut.clk is the testbench's clk (PORT driver), so the
live tb_digital_clock.v tab must open and become active.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
from check_splitorigin import menu, wait_for
from check_reopen import simlog_text
from playwright.sync_api import sync_playwright

from project_zip import project_zip
ZIP = project_zip("digital-clock")


def open_live_file(pg, name):
    pg.evaluate("""() => {
      const b = [...document.querySelectorAll('.design-browser-panel button')]
        .find(x => (x.innerText || '').trim() === 'Files');
      if (b) b.click();
    }""")
    wait_for(lambda: pg.query_selector('.project-file-row'), timeout=10)
    time.sleep(0.5)
    box = pg.evaluate("""(name) => {
      const rows = [...document.querySelectorAll(
        '.project-file-row, .project-files-panel *')];
      const el = rows.find(e => e.children.length === 0 ||
        [...e.childNodes].some(n => n.nodeType === 3 &&
          (n.textContent || '').includes(name))) ;
      const cand = [...document.querySelectorAll('div, span')]
        .filter(e => (e.innerText || '').trim() === name);
      const t = cand[cand.length - 1];
      if (!t) return null;
      const r = t.getBoundingClientRect();
      return {x: r.x + r.width / 2, y: r.y + r.height / 2};
    }""", name)
    if not box:
        return False
    pg.mouse.dblclick(box["x"], box["y"])
    ok = wait_for(lambda: pg.evaluate("""(name) => {
      const w = document.querySelector(
        `.project-source-window[data-file="${name}"]`);
      return w ? true : null;
    }""", name) or None, timeout=10)
    return bool(ok)


def dblclick_word(pg, word):
    """Find `word` with Monaco's Find and double-click the match."""
    pg.click(".project-source-window .monaco-editor")
    time.sleep(0.5)
    pg.keyboard.press("Control+f")
    time.sleep(0.5)
    pg.keyboard.type(word)
    pg.keyboard.press("Enter")
    time.sleep(0.8)
    box = pg.evaluate("""() => {
      const el = document.querySelector('.monaco-editor .currentFindMatch')
        || document.querySelector('.monaco-editor .findMatch');
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return {x: r.x + r.width / 2, y: r.y + r.height / 2};
    }""")
    pg.keyboard.press("Escape")
    time.sleep(0.3)
    if not box:
        return False
    pg.mouse.dblclick(box["x"], box["y"])
    return True


def main():
    ck = Checker("livetrace")
    pw = sync_playwright().start()
    browser = pw.chromium.launch(headless=True, args=["--headless=new"])
    ctx = browser.new_context(viewport={"width": 1600, "height": 950},
                              service_workers="block")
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

    pg.click(".toolbar-compile-btn")
    compiled = wait_for(lambda: base.show_hierarchy(pg), timeout=120)
    ck.report("compiled", bool(compiled), "design.kdb compiled and hierarchy shown")

    pg.click(".toolbar-simulate-btn")
    passed = wait_for(lambda: ("CLOCK TEST PASSED" in simlog_text(pg))
                      or None, timeout=90)
    ck.report("sim-passed", bool(passed), "CLOCK TEST PASSED in sim log")

    opened = open_live_file(pg, "digital_clock.v")
    ck.report("live-tab-open", opened, "live digital_clock.v tab open")

    clicked = dblclick_word(pg, "clk") if opened else False
    ck.report("word-located", clicked, "double-clicked 'clk' in the editor")

    jumped = wait_for(lambda: pg.evaluate("""() => {
      const t = [...document.querySelectorAll('.tab-button')]
        .find(b => (b.innerText || '').includes('tb_digital_clock.v'));
      return t && t.className.includes('active') ? true : null;
    }""") or None, timeout=12) if clicked else None
    ck.report("live-trace-jumps-to-driver", bool(jumped),
              "trace clk -> live tb_digital_clock.v tab (PORT driver)")

    traced = any("handleWordClick" in l or "driverLocations" in l
                 for l in logs)
    ck.say("trace handler fired (console):", traced)

    with open(os.path.dirname(os.path.abspath(__file__)) + "/livetrace-console.log",
              "w") as f:
        f.write("\n".join(logs))
    ck.summary()
    browser.close()
    pw.stop()


if __name__ == "__main__":
    main()
