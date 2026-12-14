#!/usr/bin/env python3
"""Single-bit signal drawn as a single line (user clarification,
2026-12-09 02:29): a 1-bit signal sometimes renders as one
flat line through the screen after zooming in/out, while its
data (value column) is correct. Both caches on, prefetch off,
no session restore.

Reproduces the user's geometry (wide canvas ~976 px, span
~1.8M LoD0 units in the fib-loop region) and, at several
arrivals at that view (selects only; out-and-back; past-and-
back), measures the 1-bit rows: a healthy clk shows hundreds
of vertical-edge columns at mid-height; a healthy mem_valid
shows both rails in use. A flat line shows ~0 edges.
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
from check_wavedraw import add_signal_named, vdrag

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def band_edges(pg, save_as):
    """Screenshot the canvas; locate the clk and mem_valid
    bands; return per-band stats."""
    el = pg.locator('canvas.waveform-canvas').first
    png = el.screenshot(path=save_as)
    from PIL import Image
    import io
    im = Image.open(io.BytesIO(png)).convert('RGB')
    W, H = im.size

    def dark(px):
        r, g, b = px
        return r < 110 and g < 110 and b < 110

    # Find signal bands: scan y for rows with many dark pixels,
    # group into bands (rows are ~24 px tall starting ~y=30).
    band_rows = []
    y = 25
    while y < 200:
        n = sum(1 for x in range(W) if dark(im.getpixel((x, y))))
        if n > W * 0.15:
            band_rows.append(y)
        y += 2
    bands = []
    for y in band_rows:
        if bands and y - bands[-1][-1] <= 6:
            bands[-1].append(y)
        else:
            bands.append([y])
    stats = []
    for b in bands[:2]:  # clk, mem_valid
        ymid = (b[0] + b[-1]) // 2
        edges = sum(1 for x in range(W)
                    if dark(im.getpixel((x, ymid))))
        stats.append({'ymid': ymid, 'edges': edges, 'width': W})
    return stats


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('waveflat')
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
        ck.say(f'canvas box: {box}')
        ym = box['y'] + box['height'] * 0.5

        def select_slice(f0, f1):
            pg.mouse.move(box['x'] + box['width'] * f0, ym)
            pg.mouse.down()
            pg.mouse.move(box['x'] + box['width'] * f1, ym, steps=12)
            pg.wait_for_timeout(400)
            pg.mouse.up()
            pg.wait_for_timeout(1800)

        # User-scale view: fib region, span ~1.8M.
        select_slice(0.60, 0.85)
        select_slice(0.70, 0.76)
        select_slice(0.30, 0.70)
        vdrag(pg, box, 0.60, 0.30)
        pg.wait_for_timeout(1500)
        t_ref = thumb(pg)
        s = band_edges(pg, os.path.dirname(os.path.abspath(__file__)) + '/'
                           'waveflat-A.png')
        ck.say(f'arrival A (selects): thumb={t_ref} bands={s}')
        ck.report('A-clk-has-edges', len(s) > 0 and s[0]['edges'] > 40,
                  f'{s}')
        ck.report('A-memvalid-has-edges',
                  len(s) > 1 and s[1]['edges'] > 10, f'{s}')

        # Out and back.
        vdrag(pg, box, 0.30, 0.60)
        pg.wait_for_timeout(1200)
        vdrag(pg, box, 0.60, 0.30)
        pg.wait_for_timeout(1500)
        s = band_edges(pg, os.path.dirname(os.path.abspath(__file__)) + '/'
                           'waveflat-B.png')
        ck.say(f'arrival B (out+back): thumb={thumb(pg)} bands={s}')
        ck.report('B-viewport-same', thumb(pg) == t_ref,
                  f'{thumb(pg)} vs {t_ref}')
        ck.report('B-clk-has-edges', len(s) > 0 and s[0]['edges'] > 40,
                  f'{s}')
        ck.report('B-memvalid-has-edges',
                  len(s) > 1 and s[1]['edges'] > 10, f'{s}')

        # In past it, then back out.
        vdrag(pg, box, 0.60, 0.30)
        pg.wait_for_timeout(1000)
        vdrag(pg, box, 0.60, 0.30)
        pg.wait_for_timeout(1000)
        vdrag(pg, box, 0.30, 0.60)
        pg.wait_for_timeout(1000)
        vdrag(pg, box, 0.30, 0.60)
        pg.wait_for_timeout(1500)
        s = band_edges(pg, os.path.dirname(os.path.abspath(__file__)) + '/'
                           'waveflat-C.png')
        ck.say(f'arrival C (past+back): thumb={thumb(pg)} bands={s}')
        ck.report('C-viewport-same', thumb(pg) == t_ref,
                  f'{thumb(pg)} vs {t_ref}')
        ck.report('C-clk-has-edges', len(s) > 0 and s[0]['edges'] > 40,
                  f'{s}')
        ck.report('C-memvalid-has-edges',
                  len(s) > 1 and s[1]['edges'] > 10, f'{s}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
