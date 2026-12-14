#!/usr/bin/env python3
"""Probe run for the 1-bit flat-line bug (user, 2026-12-09):
a temporary [PROBE] summary in the waveform worker logs every
render's 1-bit segments (count, value types, widest span).
This driver just exercises a long random zoom/pan walk over
the whole waveform so the probe log captures many renders at
many LoDs and regions; the analysis happens on the log.
"""
import os
import random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab
from check_resim_btn import show_msg_tab, msg_pane_text
from check_waverender import thumb, add_clk
from check_wavedraw import add_signal_named

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('waveprobe')
    pw, browser, pg = harness2.start_browser(ck)
    pg.context.add_init_script(
        "localStorage.setItem('opfs_cache_enabled', 'true')")
    try:
        pg.set_viewport_size({'width': 2000, 'height': 950})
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
        W, H = box['width'], box['height']
        ym = box['y'] + H * 0.5
        rng = random.Random(4242)
        for i in range(70):
            op = rng.choice(['select', 'zin', 'zout', 'pan', 'click',
                             'zin', 'zout', 'select'])
            fx = 0.08 + rng.random() * 0.84
            if op == 'select':
                f1 = min(0.97, fx + 0.03 + rng.random() * 0.3)
                pg.mouse.move(box['x'] + W * fx, ym)
                pg.mouse.down()
                pg.mouse.move(box['x'] + W * f1, ym, steps=10)
                pg.wait_for_timeout(250)
                pg.mouse.up()
            elif op == 'zin':
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.6)
                pg.mouse.down()
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.3,
                              steps=7)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            elif op == 'zout':
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.3)
                pg.mouse.down()
                pg.mouse.move(box['x'] + W * fx, box['y'] + H * 0.6,
                              steps=7)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            elif op == 'pan':
                d = rng.choice([-0.35, -0.2, 0.2, 0.35])
                x0 = box['x'] + W * 0.5
                pg.mouse.move(x0, box['y'] + 10)
                pg.mouse.down()
                pg.mouse.move(x0 + W * d, box['y'] + 10, steps=9)
                pg.wait_for_timeout(120)
                pg.mouse.up()
            else:
                pg.mouse.click(box['x'] + W * fx, box['y'] + 47)
            pg.wait_for_timeout(800)
            ck.say(f'op {i + 1} {op} thumb={thumb(pg)}')
        ck.report('walk-done', True, '70 random ops executed')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
