"""Regression: message tab strip refills when the left panels
are widened (user report, 2026-12-08).

The message panel sits under the left (hierarchy + signal)
panels, so widening them must widen its tab strip and pull
tabs back out of the overflow dropdown. Widening the hierarchy
panel used to be capped once the signal panel hit its minimum
width - the left side never grew, so the strip never refilled.
Now the hierarchy drag grows the left side past that point.

Scenario: project mode (9 message tabs, one overflows at the
default widths) -> drag the hierarchy splitter right -> the
strip widens and all tabs appear; drag back -> restored.
"""
import os
import sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_reopen import simlog_text
from playwright.sync_api import sync_playwright

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def strip_state(pg):
    return pg.evaluate("""() => {
      const strip = document.querySelector('.message-tab-strip');
      const btns = [...document.querySelectorAll(
        '.message-tab-strip .message-tab-btn')];
      const sig = document.querySelector('.signal-panel');
      return {
        width: strip ? strip.clientWidth : -1,
        visible: btns.map(b => b.dataset.tab),
        signal: sig ? Math.round(sig.getBoundingClientRect().width) : -1,
      };
    }""")


def drag(pg, x, y, dx):
    pg.mouse.move(x, y)
    pg.mouse.down()
    pg.mouse.move(x + dx, y, steps=12)
    pg.mouse.up()
    pg.wait_for_timeout(1200)


def main():
    ck = harness2.Checker("msgtabs")
    with sync_playwright() as pw:
        browser = pw.chromium.launch()
        ctx = browser.new_context(viewport={"width": 1600, "height": 950})
        pg = ctx.new_page()
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        assert menu(pg, "Import Project...", bar="Project"), "menu import"
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ok = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"),
                      timeout=20)
        ck.report("import", bool(ok))
        pg.locator(".toolbar-simulate-btn").click()
        passed = wait_for(lambda: ("CLOCK TEST PASSED" in simlog_text(pg))
                          or None, timeout=90)
        ck.report("sim", bool(passed))

        s0 = strip_state(pg)
        ck.report("overflow-at-default",
                  len(s0["visible"]) == 8,
                  f"visible at 708px: {s0['visible']}")

        # The menu lists exactly the hidden tabs, no more.
        pg.locator(".message-tab-menu-btn").click()
        pg.wait_for_timeout(600)
        items = pg.evaluate("""() => [...document.querySelectorAll(
          '.message-tab-menu-item')].map(e => e.dataset.tab)""")
        hidden = [t for t in ("messages", "bookmarks", "wavemarks",
                              "search", "drivers", "loads", "trace",
                              "compile", "simulate", "shell")
                  if t not in s0["visible"]]
        ck.report("menu-lists-only-hidden",
                  items == hidden, f"menu {items} vs hidden {hidden}")
        pg.locator(".message-tab-menu-btn").click()
        pg.wait_for_timeout(400)

        bars = pg.evaluate("""() => [...document.querySelectorAll(
          '.panel-splitter')].map(e => {
            const r = e.getBoundingClientRect();
            return {x: r.x, y: r.y, w: r.width, h: r.height};
          })""")
        inner = [b for b in bars if b["h"] > b["w"] and b["x"] < 500][0]
        x = inner["x"] + inner["w"] / 2
        y = inner["y"] + 150
        drag(pg, x, y, 500)
        s1 = strip_state(pg)
        ck.report("strip-widened-by-hierarchy-drag",
                  s1["width"] >= s0["width"] + 200,
                  f"{s0['width']} -> {s1['width']}")
        ck.report("signal-at-minimum", s1["signal"] <= 105,
                  f"signal width: {s1['signal']}")
        ck.report("tabs-refilled", len(s1["visible"]) == 10,
                  f"visible after widen: {s1['visible']}")

        # With nothing hidden, the menu shows no tabs at all.
        pg.locator(".message-tab-menu-btn").click()
        pg.wait_for_timeout(600)
        items = pg.evaluate("""() => [...document.querySelectorAll(
          '.message-tab-menu-item')].map(e => e.dataset.tab)""")
        ck.report("menu-empty-when-none-hidden", items == [],
                  f"menu items: {items}")

        # Dragging the boundary back: the hierarchy panel follows
        # the pointer and the signal panel absorbs the change
        # (the grown total stays; shrinking it is the outer
        # splitter's job, checked next).
        bars = pg.evaluate("""() => [...document.querySelectorAll(
          '.panel-splitter')].map(e => {
            const r = e.getBoundingClientRect();
            return {x: r.x, y: r.y, w: r.width, h: r.height};
          })""")
        inner = [b for b in bars if b["h"] > b["w"] and b["x"] < 1000][0]
        x = inner["x"] + inner["w"] / 2
        drag(pg, x, y, -500)
        s2 = strip_state(pg)
        ck.report("drag-back-moves-boundary",
                  abs(s2["width"] - s1["width"]) <= 4
                  and abs(s2["signal"] - 600) <= 6,
                  f"width {s2['width']}, signal {s2['signal']}")
        # The outer (signal) splitter shrinks the total again and
        # the overflow returns.
        bars = pg.evaluate("""() => [...document.querySelectorAll(
          '.panel-splitter')].map(e => {
            const r = e.getBoundingClientRect();
            return {x: r.x, y: r.y, w: r.width, h: r.height};
          })""")
        outer = max([b for b in bars if b["h"] > b["w"]],
                    key=lambda b: b["x"])
        drag(pg, outer["x"] + outer["w"] / 2, outer["y"] + 150, -280)
        s3 = strip_state(pg)
        ck.report("outer-shrink-restores",
                  abs(s3["width"] - s0["width"]) <= 6
                  and len(s3["visible"]) == len(s0["visible"]),
                  f"width {s3['width']}, visible {len(s3['visible'])}")
        ctx.close()
        browser.close()
    ck.summary()


if __name__ == "__main__":
    main()
