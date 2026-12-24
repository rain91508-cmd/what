#!/usr/bin/env python3
"""WHAT big-file source scrolling regression.

User-found issue (2026-12-19): opening the gate-level e203 netlist
(build/synth-gates.v, ~3.4 MB / ~216k lines) in the KDB source view
(Source tab, reached by double-clicking the cpu instance in the
gates hierarchy) left the page basically stuck — mouse wheel,
PageDown and Down-arrow made no progress.

Root cause: the source view's large-file (windowed) mode loads only
~2,100 lines around the target; the visible range + 1000-line buffer
barely fits that window, so scrolling ~20 lines already triggers a
window swap, and the swap re-applied the module highlight with
reveal (editor.setValue scroll reset + applyHighlight in the
content-change paths), snapping scroll and cursor back to the
module line on every swap.

This checker drives the real flow: import e203, `make synth-gates`,
`make compile-gates`, register build/gates.kdb, double-click the
cpu instance in the hierarchy, then assert wheel / PageDown /
ArrowDown all advance the visible region materially in the Source
tab, and that the editor still answers input promptly. A final
guard section checks the plain project editor tab for the same
file still scrolls (it was never broken; the fix must not regress
it). Fails on the unfixed build (0 lines of progress), passes on
the fixed one.

Second regression (2026-12-20, same view): switching away from the
Source tab and back showed the wrong line range. The unmount save
stored the top/cursor lines window-relative (Monaco model lines in
windowed mode), and the remount applied them to a fresh window
loaded around the navigation target \u2014 landing at
freshWindowStart + savedRelative - 1 (probe: left at first line
184203, returned at 181901; a second round trip degraded to the
window top, 179951). The tab sections below scroll deep (so the
live window has swapped away from the navigation window), then
assert two tab round trips restore the first visible line and the
cursor within 2 lines.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, type_line
from check_e203_gate import opfs_wait
from check_bp_source import show_files, row_box, open_source

from project_zip import project_zip
ZIP = project_zip("e203-hello")
PROJ = 'e203-hello'


def opfs_stable(pg, rel, tmo=1800):
    t0 = time.time()
    last = -1
    while time.time() - t0 < tmo:
        got = opfs_wait(pg, rel, timeout=5)
        if got and got['size'] == last and got['size'] > 100000:
            return got
        if got:
            last = got['size']
        time.sleep(5)
    return None


def src_view(pg):
    """Visible absolute line range of the KDB source editor."""
    return pg.evaluate("""() => {
      const ed = document.querySelector('.monaco-editor');
      if (!ed) return null;
      const nums = [...ed.querySelectorAll('.margin .line-numbers')];
      const vis = nums.map(e => parseInt(e.textContent)).filter(n => !isNaN(n));
      if (!vis.length) return null;
      let current = null;
      const cl = ed.querySelector('.current-line');
      if (cl) {
        const topPx = cl.getBoundingClientRect().top;
        const n = [...ed.querySelectorAll('.margin-view-overlays .line-numbers')]
          .find(e => Math.abs(e.getBoundingClientRect().top - topPx) < 2);
        if (n) current = parseInt(n.textContent);
      }
      return { first: Math.min(...vis), last: Math.max(...vis), current };
    }""")


def proj_first_line(pg, win):
    return pg.evaluate("""(win) => {
      const root = document.querySelector(win);
      if (!root) return null;
      const nums = [...root.querySelectorAll('.monaco-editor .margin .line-numbers')];
      const vis = nums.map(e => parseInt(e.textContent)).filter(n => !isNaN(n));
      return vis.length ? Math.min(...vis) : null;
    }""", win)


def roundtrip_ms(pg):
    t0 = time.time()
    pg.evaluate("() => 1 + 1")
    return (time.time() - t0) * 1000


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('bigfile-scroll')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(5000)
        toolchain_base = os.environ.get('WHAT_TOOLCHAIN_BASE')
        if toolchain_base:
            pg.evaluate("(base) => localStorage.setItem('what:toolchainBase', base)", toolchain_base)
            pg.reload()
            pg.wait_for_timeout(3000)
        imported = False
        for attempt in range(2):
            try:
                menu(pg, 'Import Project...', bar='Project')
                pg.wait_for_timeout(600)
                pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
                imported = wait_for(lambda: PROJ in pg.content(), 25)
                break
            except Exception:
                if attempt == 0:
                    pg.reload()
                    pg.wait_for_timeout(5000)
        ck.report('project-imported', imported)

        show_shell_tab(pg)
        type_line(pg, 'make synth-gates')
        net = opfs_stable(pg, 'build/synth-gates.v')
        ck.report('synth-gates-netlist', bool(net),
                  'netlist in OPFS (in-shell yosys)')
        type_line(pg, 'make compile-gates')
        kdb = opfs_stable(pg, 'build/gates.kdb')
        ck.report('compile-gates-kdb', bool(kdb), 'gates.kdb in OPFS')

        show_files(pg)
        box = row_box(pg, 'build/gates.kdb')
        if box:
            pg.mouse.dblclick(box['x'], box['y'])
        loaded = wait_for(
            lambda: pg.query_selector('.design-browser-panel span[title]'), 180)
        ck.report('gates-kdb-registered', bool(loaded))

        # Open the cpu instance's definition: the exact sequence the
        # hierarchy probes use (panel text read settles the ~42k
        # module tree, then a locator double-click on the node).
        target = 'work@tb_e203_gates.cpu'
        ck.say('hierarchy node:', target)
        opened = None
        for _attempt in range(3):
            try:
                pg.locator('.design-browser-panel').inner_text(timeout=15000)
            except Exception:
                pass
            pg.evaluate("""() => {
              const b = [...document.querySelectorAll('.design-browser-panel button')]
                .find(x => (x.innerText || '').trim() === 'Hierarchy');
              if (b) b.click();
            }""")
            pg.wait_for_timeout(3000)
            try:
                pg.locator(
                    f'.design-browser-panel span[title="{target}"]'
                ).first.dblclick(timeout=30000)
            except Exception as e:
                ck.say('dblclick failed, trying force:', type(e).__name__)
                try:
                    pg.locator(
                        f'.design-browser-panel span[title="{target}"]'
                    ).first.dblclick(timeout=15000, force=True)
                except Exception as e2:
                    ck.say('force dblclick failed:', type(e2).__name__)
                    continue
            opened = wait_for(lambda: src_view(pg), 90)
            if opened:
                break
        ck.report('source-tab-at-netlist', bool(opened),
                  'Source tab shows the netlist (large-file mode)')
        if not opened:
            return
        pg.wait_for_timeout(2500)
        v0 = src_view(pg)
        ck.say('initial view:', v0)

        # --- wheel scrolling must advance ---
        box = pg.locator('.monaco-editor').first.bounding_box()
        cx, cy = box['x'] + box['width'] / 2, box['y'] + box['height'] / 2
        pg.mouse.move(cx, cy)
        for i in range(30):
            pg.mouse.wheel(0, 120)
            pg.wait_for_timeout(90)
            if (i + 1) % 10 == 0:
                ck.say(f'after {i + 1} wheel notches:', src_view(pg))
        pg.wait_for_timeout(2500)
        v1 = src_view(pg)
        ck.say('after 30 wheel notches:', v1)
        ck.report('wheel-advances', bool(v1) and v1['first'] >= v0['first'] + 40,
                  f"first line {v0['first']} -> {v1 and v1['first']}")

        # --- PageDown must advance ---
        pg.locator('.monaco-editor').first.click()
        pg.wait_for_timeout(400)
        for _ in range(6):
            pg.keyboard.press('PageDown')
            pg.wait_for_timeout(600)
        pg.wait_for_timeout(1500)
        v2 = src_view(pg)
        ck.say('after 6 PageDown:', v2)
        ck.report('pagedown-advances', bool(v2) and v2['first'] >= v1['first'] + 150,
                  f"first line {v1['first']} -> {v2 and v2['first']}")

        # --- ArrowDown must move the cursor (and the view follow) ---
        for _ in range(45):
            pg.keyboard.press('ArrowDown')
            pg.wait_for_timeout(45)
        pg.wait_for_timeout(1500)
        v3 = src_view(pg)
        ck.say('after 45 ArrowDown:', v3)
        ck.report('arrowdown-advances',
                  bool(v3) and v3['current'] is not None
                  and v2['current'] is not None
                  and v3['current'] >= v2['current'] + 30,
                  f"cursor {v2['current']} -> {v3 and v3['current']}")

        # --- tab switch away and back must restore the place ---
        # Scroll deep enough that the loaded window has swapped well
        # away from the navigation window (~3,000 more lines). Inside
        # the initial window a return can look right by accident: the
        # fresh window loaded on remount starts where the first did,
        # so the window-relative save lands correctly there.
        for _ in range(65):
            pg.keyboard.press('PageDown')
            pg.wait_for_timeout(220)
        pg.wait_for_timeout(2500)
        vdeep = src_view(pg)
        ck.say('deep place before switch:', vdeep)
        ck.report('deep-scroll-reached',
                  bool(vdeep) and bool(v3) and vdeep['first'] >= v3['first'] + 2000,
                  f"first line {v3 and v3['first']} -> {vdeep and vdeep['first']}")

        def tab_index(text_part):
            tabs = pg.evaluate("""() => [...document.querySelectorAll('.tab-button')]
              .map((b, i) => ({ i, text: (b.innerText || '').trim() }))""")
            for tb in tabs:
                if text_part in tb['text']:
                    return tb['i']
            return None

        def back_to_source():
            idx = tab_index('Source')
            if idx is None:
                return None
            pg.locator('.tab-button').nth(idx).click()
            pg.wait_for_timeout(1000)
            wait_for(lambda: src_view(pg), 60)
            pg.wait_for_timeout(2500)
            return src_view(pg)

        def range_matches(v, label):
            ok = bool(v) and bool(vdeep) \
                and abs(v['first'] - vdeep['first']) <= 2 \
                and v['current'] is not None and vdeep['current'] is not None \
                and abs(v['current'] - vdeep['current']) <= 2
            ck.report(label, ok,
                      f"first {vdeep and vdeep['first']} -> {v and v['first']}, "
                      f"cursor {vdeep and vdeep['current']} -> {v and v['current']}")

        # Round trip 1: via a different tab (the Makefile project tab).
        show_files(pg)
        mbox = row_box(pg, 'Makefile')
        if mbox:
            pg.mouse.dblclick(mbox['x'], mbox['y'])
        pg.wait_for_timeout(2500)
        range_matches(back_to_source(), 'tab-return-other-tab')

        # Round trip 2: via the project editor tab for the same file
        # (it stays open; the guard section below reuses it).
        opened2 = open_source(pg, 'build/synth-gates.v')
        ck.report('project-editor-opens', bool(opened2))
        range_matches(back_to_source(), 'tab-return-second-trip')

        rt = roundtrip_ms(pg)
        ck.report('editor-responsive', rt < 1000, f'roundtrip {rt:.0f} ms')

        # --- guard: the plain project editor tab still scrolls ---
        win = '.project-source-window[data-file="build/synth-gates.v"]'
        pidx = tab_index('synth-gates')
        if pidx is not None:
            pg.locator('.tab-button').nth(pidx).click()
            pg.wait_for_timeout(1500)
        if opened2:
            pg.wait_for_timeout(2000)
            b = proj_first_line(pg, win)
            pg.locator(win + ' .monaco-editor').first.click()
            for _ in range(3):
                pg.keyboard.press('PageDown')
                pg.wait_for_timeout(500)
            a = proj_first_line(pg, win)
            ck.say('project editor PageDown:', b, '->', a)
            ck.report('project-editor-pagedown',
                      bool(a) and bool(b) and a >= b + 60,
                      f'first line {b} -> {a}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
