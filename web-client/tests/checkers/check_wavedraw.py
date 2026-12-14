#!/usr/bin/env python3
"""Wave drawing correctness under repeated zoom (user report,
2026-12-09): with BOTH the memory cache and the OPFS cache on,
zooming in and out repeatedly sometimes draws a signal wrong.

Method: on the PicoRV32 demo (clk + mem_valid + mem_addr),
arrive at a mid-zoom viewport V and screenshot the canvas;
then run several zoom-in/zoom-out cycles around a fixed cursor
(with cursor clicks landing while renders are in flight, as in
real use), return to V (verified via the scrollbar thumb), and
screenshot again. The FST never changes, so the drawing at V
must be identical — any difference is path-dependent corruption
(cache/LoD state leaking into the render).
"""
import os
import hashlib, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab
from check_resim_btn import show_msg_tab, msg_pane_text
from check_waverender import thumb, add_clk

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def shot(pg, save_as=None):
    el = pg.locator('canvas.waveform-canvas').first
    data = el.screenshot()
    if save_as:
        with open(save_as, 'wb') as f:
            f.write(data)
    return hashlib.md5(data).hexdigest()[:10]


def add_signal_named(pg, name):
    row = pg.evaluate("""(name) => {
      const rows = [...document.querySelectorAll(
        '.signal-panel [data-signal-global-id]')];
      const r = rows.find(x => (x.textContent || '').includes(name));
      if (!r) return null;
      const b = r.getBoundingClientRect();
      return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
    }""", name)
    if not row:
        return False
    pg.mouse.dblclick(row['x'], row['y'])
    pg.wait_for_timeout(1500)
    names = pg.evaluate("""() =>
      [...document.querySelectorAll('.waveform-signal-name')]
        .map(e => e.textContent)""")
    return any(name in (n or '') for n in names)


def vdrag(pg, box, y_from, y_to):
    xc = box['x'] + box['width'] * 0.5
    pg.mouse.move(xc, box['y'] + box['height'] * y_from)
    pg.mouse.down()
    pg.mouse.move(xc, box['y'] + box['height'] * y_to, steps=8)
    pg.wait_for_timeout(150)
    pg.mouse.up()


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('wavedraw')
    pw, browser, pg = harness2.start_browser(ck)
    # Cache configuration under test (WAVEDRAW_CACHE env):
    #   both (default, the user's): OPFS on, memory on
    #   opfs-off: memory only        mem-off: OPFS only
    #   both-off: neither (ground truth)
    import os
    mode = os.environ.get('WAVEDRAW_CACHE', 'both')
    script = ""
    if mode in ('both', 'mem-off'):
        script += "localStorage.setItem('opfs_cache_enabled', 'true');"
    if mode in ('mem-off', 'both-off'):
        script += "localStorage.setItem('memory_cache_enabled', 'false');"
    if script:
        pg.context.add_init_script(script)
    ck.say(f'cache mode: {mode}')
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        caches = pg.evaluate("""() => ({
          opfs: localStorage.getItem('opfs_cache_enabled'),
          mem: localStorage.getItem('memory_cache_enabled'),
        })""")
        ck.say(f'cache prefs: {caches}')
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
        ck.report('mem-valid-added', add_signal_named(pg, 'mem_valid'),
                  'mem_valid on canvas')
        ck.report('mem-addr-added', add_signal_named(pg, 'mem_addr'),
                  'mem_addr on canvas')
        pg.wait_for_timeout(1500)

        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        ym = box['y'] + box['height'] * 0.5

        # Arrive at viewport V by drag-selecting the middle slice.
        for _attempt in range(2):
            pg.mouse.move(box['x'] + box['width'] * 0.30, ym)
            pg.mouse.down()
            pg.mouse.move(box['x'] + box['width'] * 0.55, ym, steps=16)
            pg.wait_for_timeout(400)
            pg.mouse.up()
            pg.wait_for_timeout(1800)
            tv = thumb(pg)
            if tv and tv['width'] != '100%':
                break
        ck.say(f'viewport V thumb: {tv}')
        import os
        mode = os.environ.get('WAVEDRAW_CACHE', 'both')
        # Park the cursor at the canvas center before every
        # screenshot: the cursor line is drawn on the canvas, so
        # an unparked cursor would confound the comparison.
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1500)
        a = shot(pg, fos.path.dirname(os.path.abspath(__file__)) + '/'
                     f'wavedraw-{mode}-A.png')
        ck.say(f'drawing at V (first arrival): {a}')

        # Zoom cycles around the center cursor, with a cursor
        # click fired while each zoom render is still in flight.
        xc = box['x'] + box['width'] * 0.5
        for cycle in range(3):
            vdrag(pg, box, 0.60, 0.30)          # zoom in
            pg.mouse.click(xc, ym)               # cursor query mid-flight
            pg.wait_for_timeout(500)
            vdrag(pg, box, 0.60, 0.30)          # zoom in again
            pg.mouse.click(xc, ym)
            pg.wait_for_timeout(500)
            vdrag(pg, box, 0.30, 0.60)          # zoom out
            pg.mouse.click(xc, ym)
            pg.wait_for_timeout(500)
            vdrag(pg, box, 0.30, 0.60)          # zoom out
            pg.wait_for_timeout(1200)
            pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
            pg.wait_for_timeout(1200)
            tc = thumb(pg)
            sc = shot(pg)
            ck.say(f'after cycle {cycle + 1}: thumb={tc} shot={sc} '
                   f'(V thumb={tv}, A={a})')

        tb = thumb(pg)
        b = shot(pg, fos.path.dirname(os.path.abspath(__file__)) + '/'
                     f'wavedraw-{mode}-B.png')
        ck.report('viewport-round-trips', tb == tv,
                  f'V={tv} final={tb}')
        ck.report('drawing-stable-at-V', b == a,
                  f'first={a} after-cycles={b}')

        # Deep-zoom phase: the user's screenshot sits at a
        # ~1.6M-unit span, several LoD levels below V. Zoom in
        # four more levels, screenshot, leave (out x2) and
        # return (in x2, thumb-verified), screenshot again.
        for _ in range(4):
            vdrag(pg, box, 0.60, 0.30)
            pg.wait_for_timeout(900)
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1200)
        td = thumb(pg)
        d1 = shot(pg, fos.path.dirname(os.path.abspath(__file__)) + '/'
                      f'wavedraw-{mode}-D1.png')
        ck.say(f'deep viewport: thumb={td} drawing={d1}')
        for _ in range(2):
            vdrag(pg, box, 0.30, 0.60)
            pg.wait_for_timeout(900)
        for _ in range(2):
            vdrag(pg, box, 0.60, 0.30)
            pg.wait_for_timeout(900)
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1200)
        td2 = thumb(pg)
        d2 = shot(pg, fos.path.dirname(os.path.abspath(__file__)) + '/'
                      f'wavedraw-{mode}-D2.png')
        ck.say(f'deep viewport after leave/return: thumb={td2} '
               f'drawing={d2}')
        ck.report('deep-viewport-round-trips', td2 == td,
                  f'deep={td} returned={td2}')
        ck.report('deep-drawing-stable', d2 == d1,
                  f'first={d1} returned={d2}')

        # Snap-interleave phase: every mousedown lands ON the
        # clk row, so each zoom/click also fires the provider's
        # transition lookup (the LoD-0 save/restore query) while
        # zoom renders are in flight — the interleaving a real
        # user produces zooming over a signal row.
        yrow = box['y'] + 42

        def vdrag_row(y_from, y_to):
            xc = box['x'] + box['width'] * 0.5
            pg.mouse.move(xc, yrow)
            pg.mouse.down()
            pg.mouse.move(xc, box['y'] + box['height'] * y_to,
                          steps=8)
            pg.wait_for_timeout(150)
            pg.mouse.up()

        for cycle in range(3):
            vdrag_row(0.1, 0.55)                 # zoom out (drag down)
            pg.mouse.click(box['x'] + box['width'] * 0.5, yrow)
            pg.wait_for_timeout(400)
            # Zoom back in: from the clk row drag UP to just
            # below the ruler (delta -21 px crosses the -20
            # zoom-in threshold without entering the ruler pan).
            xc = box['x'] + box['width'] * 0.5
            pg.mouse.move(xc, yrow)
            pg.mouse.down()
            pg.mouse.move(xc, box['y'] + 21, steps=6)
            pg.wait_for_timeout(150)
            pg.mouse.up()
            pg.mouse.click(box['x'] + box['width'] * 0.5, yrow)
            pg.wait_for_timeout(900)
            tc = thumb(pg)
            ck.say(f'snap cycle {cycle + 1}: thumb={tc}')
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1200)
        td3 = thumb(pg)
        d3 = shot(pg, fos.path.dirname(os.path.abspath(__file__)) + '/'
                      f'wavedraw-{mode}-D3.png')
        ck.report('snap-interleave-viewport-same', td3 == td,
                  f'deep={td} after={td3}')
        ck.report('snap-interleave-drawing-stable', d3 == d1,
                  f'first={d1} after={d3}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
