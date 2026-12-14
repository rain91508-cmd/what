#!/usr/bin/env python3
"""Regression: source-tab value back-annotation in project mode
(user report 2026-12-07: 'the source tab value back annotate
does not work').

The live project source tab must offer the same line expansion
as the snapshot window: clicking the glyph-margin icon on a
signal line opens a value zone showing the signal's value at
the waveform cursor time, and the values follow the cursor.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker
import check_splitorigin as base
from check_splitorigin import menu, wait_for, show_hierarchy
from check_reopen import ensure_wave_tab, add_signal
from check_resim import sec_value_at_cursor, simulate_and_pass
from playwright.sync_api import sync_playwright

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def open_live_dut(pg):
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
    return wait_for(lambda: pg.evaluate("""() => {
      return document.querySelector(
        '.project-source-window[data-file="digital_clock.v"]') ? true : null;
    }""") or None, timeout=10)


def glyph_click_point(pg, needle):
    """Coordinates of the glyph margin at the editor line whose
    text contains `needle`, plus whether an expand icon is
    rendered there."""
    return pg.evaluate("""(needle) => {
      const ed = document.querySelector(
        '.project-source-window[data-file="digital_clock.v"] .monaco-editor');
      if (!ed) return null;
      const lines = [...ed.querySelectorAll('.view-lines .view-line')];
      const norm = (t) => (t || '').replace(/ /g, ' ');
      const line = lines.find(l => norm(l.innerText).includes(needle));
      if (!line) return null;
      const lr = line.getBoundingClientRect();
      const icons = [...ed.querySelectorAll('.signal-expand-icon, .signal-collapse-icon')];
      let best = null;
      for (const i of icons) {
        const r = i.getBoundingClientRect();
        const d = Math.abs(r.y + r.height / 2 - (lr.y + lr.height / 2));
        if (d < lr.height && (!best || d < best.d)) {
          best = {x: r.x + r.width / 2, y: r.y + r.height / 2, d};
        }
      }
      if (!best) return {x: 0, y: 0, icon: false};
      return {x: best.x, y: best.y, icon: true};
    }""", needle)


def zone_text(pg):
    return pg.evaluate("""() => {
      const z = document.querySelector('.signal-value-zone');
      return z ? z.innerText : null;
    }""")


def main():
    ck = Checker("annotate")
    pw = sync_playwright().start()
    browser = pw.chromium.launch()
    ctx = browser.new_context(
        viewport={"width": 1600, "height": 950}, service_workers="block")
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
    ck.report("sim-passed", bool(simulate_and_pass(pg)), "simulation passed")
    node = show_hierarchy(pg)
    if node:
        node.click()
        time.sleep(1)
    ensure_wave_tab(pg)
    add_signal(pg, ck, "sec")
    wave_val = sec_value_at_cursor(pg)
    ck.report("wave-value", wave_val is not None, f"sec at cursor: {wave_val}")

    ck.report("live-tab-open", bool(open_live_dut(pg)), "live DUT tab opened")
    pt = wait_for(lambda: (lambda p: p if p and p["icon"] else None)(
        glyph_click_point(pg, "[5:0] sec")), timeout=15)
    ck.report("expand-icon-present", bool(pt),
              "glyph expand icon on the sec declaration line")
    if pt:
        pg.mouse.click(pt["x"], pt["y"])
        zone = wait_for(lambda: (lambda z: z if z and "sec" in z else None)(
            zone_text(pg)), timeout=30)
        ck.report("zone-shows-sec", bool(zone),
                  f"zone: {(zone or '')[:120]!r}")
        if zone:
            # The zone reads LoD0-exact values at the stored
            # cursor; the wave panel shows downsampled bucket
            # values, so exact equality with the panel is not
            # expected - require a plausible sec value (0..59).
            import re
            m = re.search(r"sec\s+(0x[0-9A-Fa-f]+)", zone)
            ck.report("zone-has-wave-value",
                      bool(m) and int(m.group(1), 16) <= 59,
                      f"sec value in zone: {m.group(1) if m else None}")
            ck.report("zone-no-error", "Failed to load" not in zone
                      and "No data fetched" not in zone, "no error text")
            # values follow the cursor: move the wave cursor to a
            # different time back in the waveform tab, then check
            # the zone in the source tab again
            tabs = pg.query_selector_all(".tab-button")
            for tb in tabs:
                if "Waveform" in (tb.inner_text() or ""):
                    tb.click()
                    break
            time.sleep(1)
            box = None
            for cv in pg.query_selector_all("canvas.waveform-canvas"):
                box = cv.bounding_box()
            if box:
                pg.mouse.click(box["x"] + box["width"] * 0.25,
                               box["y"] + box["height"] * 0.5)
                time.sleep(2.5)
            tabs = pg.query_selector_all(".tab-button")
            for tb in tabs:
                if "digital_clock.v" in (tb.inner_text() or ""):
                    tb.click()
                    break
            time.sleep(1.5)
            zone2 = wait_for(lambda: (lambda z: z if z and "sec" in z
                                      else None)(zone_text(pg)), timeout=20)
            ck.report("zone-follows-cursor",
                      bool(zone2) and zone2 != zone,
                      f"zone after cursor move: {(zone2 or '')[:120]!r}")
            # collapse
            pt2 = glyph_click_point(pg, "[5:0] sec")
            if pt2:
                pg.mouse.click(pt2["x"], pt2["y"])
                time.sleep(1.5)
            ck.report("zone-collapses", zone_text(pg) is None,
                      "zone removed after second click")

    with open(os.path.dirname(os.path.abspath(__file__)) + "/annotate-console.log", "w") as f:
        f.write("\n".join(logs))
    ck.summary()
    browser.close()
    pw.stop()


if __name__ == "__main__":
    main()
