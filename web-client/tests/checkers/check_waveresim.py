#!/usr/bin/env python3
"""Wave drawing across a re-simulation (user report, 2026-12-09:
zooming in/out sometimes draws a signal wrong; the session had
re-simulated, and both caches are on).

The re-sim uses the IDENTICAL program, so run 2's FST carries
the same transitions as run 1. Any drawing change at the same
deep viewport after the re-sim therefore comes from the data
path (stale or mis-keyed cache tiles surviving the wave
re-registration), not from the data. Both caches on (user's
configuration).
"""
import os
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab
from check_resim_btn import show_msg_tab, msg_pane_text
from check_waverender import thumb, add_clk
from check_wavedraw import shot, add_signal_named, vdrag

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def goto_deep(pg, box):
    """Full view -> drag-select V -> 4 vertical zoom-ins.
    Returns the deep thumb, or the current thumb if already
    deep (after a re-sim the tab may keep its viewport)."""
    ym = box['y'] + box['height'] * 0.5
    t = thumb(pg)
    if t and t['width'] == '1.5625%':
        return t
    # Back to full view first if we are somewhere else: zoom
    # out until the thumb width is 100%.
    for _ in range(10):
        t = thumb(pg)
        if not t or t['width'] == '100%':
            break
        vdrag(pg, box, 0.30, 0.60)
        pg.wait_for_timeout(800)
    for _attempt in range(2):
        pg.mouse.move(box['x'] + box['width'] * 0.30, ym)
        pg.mouse.down()
        pg.mouse.move(box['x'] + box['width'] * 0.55, ym, steps=16)
        pg.wait_for_timeout(400)
        pg.mouse.up()
        pg.wait_for_timeout(1800)
        if (thumb(pg) or {}).get('width') == '25%':
            break
    for _ in range(4):
        vdrag(pg, box, 0.60, 0.30)
        pg.wait_for_timeout(900)
    return thumb(pg)


def park_and_shot(pg, box, save_as):
    ym = box['y'] + box['height'] * 0.5
    pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
    pg.wait_for_timeout(1500)
    return shot(pg, save_as)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('waveresim')
    pw, browser, pg = harness2.start_browser(ck)
    pg.context.add_init_script(
        "localStorage.setItem('opfs_cache_enabled', 'true')")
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
        ck.report('simulate1-ok',
                  bool(wait_for(
                      lambda: 'simulate ok (make)' in msg_pane_text(pg)
                      or None, 120)), 'run 1 finished')

        ensure_wave_tab(pg)
        pg.wait_for_timeout(1500)
        show_cpu_hierarchy(pg)
        ck.report('clk-added', add_clk(pg, ck), 'clk on canvas')
        add_signal_named(pg, 'mem_valid')
        add_signal_named(pg, 'mem_addr')
        pg.wait_for_timeout(1500)

        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        td = goto_deep(pg, box)
        r1 = park_and_shot(pg, box,
                           os.path.dirname(os.path.abspath(__file__)) + '/'
                           'waveresim-R1.png')
        ck.say(f'run 1 deep: thumb={td} drawing={r1}')

        # Re-simulate the identical program.
        pg.locator('.toolbar-simulate-btn').click()
        show_msg_tab(pg, 'simulate')
        ck.report('simulate2-ok',
                  bool(wait_for(
                      lambda: 'simulate ok (make)' in msg_pane_text(pg)
                      or None, 120)), 'run 2 finished')
        pg.wait_for_timeout(2500)
        names = pg.evaluate("""() =>
          [...document.querySelectorAll('.waveform-signal-name')]
            .map(e => e.textContent)""")
        ck.say(f'signals after re-sim: {names}')
        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        td2 = goto_deep(pg, box)
        r2 = park_and_shot(pg, box,
                           os.path.dirname(os.path.abspath(__file__)) + '/'
                           'waveresim-R2.png')
        ck.say(f'run 2 deep: thumb={td2} drawing={r2}')
        ck.report('deep-viewport-same', td2 == td,
                  f'run1={td} run2={td2}')
        ck.report('drawing-same-after-resim', r2 == r1,
                  f'run1={r1} run2={r2}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
