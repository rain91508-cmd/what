#!/usr/bin/env python3
"""Wave drawing after a long mixed zoom/pan session (user
report, 2026-12-09: zooming in/out sometimes draws a signal
wrong, both caches on).

Reaches a deep reference view in the fib-loop region, records
the full canvas (cursor parked at a fixed spot), then runs 25
random operations — vertical-drag zooms at random x, ruler
pans, clicks on signal rows (snap lookups) — returns to the
same reference view by the deterministic navigation, parks
the cursor identically, and compares the full canvas pixel
by pixel. Any difference beyond the cursor columns is a
path-dependent drawing corruption.
"""
import os
import hashlib, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab
from check_resim_btn import show_msg_tab, msg_pane_text
from check_waverender import thumb, add_clk
from check_wavedraw import add_signal_named

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def goto_reference(pg, box):
    ym = box['y'] + box['height'] * 0.5
    # Zoom fully out first.
    for _ in range(12):
        t = thumb(pg)
        if not t or t['width'] == '100%':
            break
        pg.mouse.move(box['x'] + box['width'] * 0.5,
                      box['y'] + box['height'] * 0.30)
        pg.mouse.down()
        pg.mouse.move(box['x'] + box['width'] * 0.5,
                      box['y'] + box['height'] * 0.60, steps=8)
        pg.wait_for_timeout(150)
        pg.mouse.up()
        pg.wait_for_timeout(700)

    def select_slice(f0, f1):
        pg.mouse.move(box['x'] + box['width'] * f0, ym)
        pg.mouse.down()
        pg.mouse.move(box['x'] + box['width'] * f1, ym, steps=12)
        pg.wait_for_timeout(400)
        pg.mouse.up()
        pg.wait_for_timeout(1800)

    select_slice(0.60, 0.85)
    select_slice(0.70, 0.76)
    select_slice(0.30, 0.70)
    return thumb(pg)


def park(pg, box):
    # Park the cursor at a fixed spot below the rows.
    pg.mouse.click(box['x'] + box['width'] * 0.25,
                   box['y'] + box['height'] * 0.55)
    pg.wait_for_timeout(1300)


def canvas_hash(pg):
    el = pg.locator('canvas.waveform-canvas').first
    return hashlib.md5(el.screenshot()).hexdigest()[:10]


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('wavefuzz')
    pw, browser, pg = harness2.start_browser(ck)
    pg.context.add_init_script(
        "localStorage.setItem('opfs_cache_enabled', 'true');"
        "localStorage.setItem('prefetch_enabled', 'true')")
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first \
            .set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: 'picorv32-hello' in pg.content(), 25))
        pg.locator('.toolbar-compile-btn').click()
        ck.report('compile-ok',
                  wait_for(lambda: show_cpu_hierarchy(pg) or None, 120),
                  'hierarchy after compile')
        pg.locator('.toolbar-simulate-btn').click()
        show_msg_tab(pg, 'simulate')
        ck.report('simulate-ok',
                  bool(wait_for(
                      lambda: 'simulate ok (make)' in msg_pane_text(pg)
                      or None, 120)), 'button simulate finished')

        ensure_wave_tab(pg)
        pg.wait_for_timeout(1500)
        show_cpu_hierarchy(pg)
        ck.report('clk-added', add_clk(pg, ck), 'clk on canvas')
        add_signal_named(pg, 'mem_valid')
        add_signal_named(pg, 'mem_addr')
        pg.wait_for_timeout(1500)

        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        t1 = goto_reference(pg, box)
        park(pg, box)
        h1 = canvas_hash(pg)
        ck.say(f'reference view: thumb={t1} canvas={h1}')

        rng = random.Random(20261209)
        W, H = box['width'], box['height']
        for i in range(25):
            op = rng.choice(['zin', 'zout', 'panl', 'panr', 'click'])
            fx = 0.2 + rng.random() * 0.6
            if op == 'zin':
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.6)
                pg.mouse.down()
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.3,
                              steps=8)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            elif op == 'zout':
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.3)
                pg.mouse.down()
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.6,
                              steps=8)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            elif op in ('panl', 'panr'):
                y = box['y'] + 10  # ruler
                x0 = box['x'] + W * (0.3 if op == 'panl' else 0.7)
                x1 = box['x'] + W * (0.7 if op == 'panl' else 0.3)
                pg.mouse.move(x0, y)
                pg.mouse.down()
                pg.mouse.move(x1, y, steps=10)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            else:
                pg.mouse.click(box['x'] + W * fx, box['y'] + 47)
            pg.wait_for_timeout(650)
            ck.say(f'op {i + 1}: {op} thumb={thumb(pg)}')

        t2 = goto_reference(pg, box)
        park(pg, box)
        h2 = canvas_hash(pg)
        ck.say(f'returned view: thumb={t2} canvas={h2}')
        ck.report('viewport-round-trips', t2 == t1,
                  f'ref={t1} back={t2}')
        ck.report('drawing-stable-after-fuzz', h2 == h1,
                  f'first={h1} after={h2}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
