#!/usr/bin/env python3
"""Wave drawing vs ground truth, in-app (user report, 2026-12-09:
at deep zoom, sometimes a signal is drawn wrong).

At a deep viewport in the same region as the user's screenshot
(~176-178M LoD0 units), compare for mem_addr:
  - the DRAWN value-cell dividers (green vertical lines in the
    bus band of the canvas screenshot), against
  - the TRUE value-change positions, found by scanning the
    cursor across the view and reading the value column (the
    provider's exact LoD0 value at the cursor).
Every true change must have a divider within a few px, and
every divider must match a true change. Both caches on.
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
from check_wavedraw import add_signal_named

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def addr_value(pg):
    return pg.evaluate("""() => {
      const names = [...document.querySelectorAll(
        '.waveform-signal-name')];
      const vals = [...document.querySelectorAll(
        '.waveform-signal-value')];
      const i = names.findIndex(
        e => (e.textContent || '').includes('mem_addr'));
      return i >= 0 && vals[i] ? vals[i].textContent : null;
    }""")


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('wavetrue')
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
        ym = box['y'] + box['height'] * 0.5

        def select_slice(f0, f1):
            pg.mouse.move(box['x'] + box['width'] * f0, ym)
            pg.mouse.down()
            pg.mouse.move(box['x'] + box['width'] * f1, ym, steps=12)
            pg.wait_for_timeout(400)
            pg.mouse.up()
            pg.wait_for_timeout(1800)

        # Deep view in the user's region (~78% of the range)
        # via successive drag-selects (each >= 10 px wide):
        # full -> [60%,85%] -> [70%,76%] of that -> middle 40%.
        select_slice(0.60, 0.85)
        select_slice(0.70, 0.76)
        select_slice(0.30, 0.70)
        t = thumb(pg)
        ck.say(f'deep view thumb: {t}')

        el = pg.locator('canvas.waveform-canvas').first
        png = el.screenshot(path=os.path.join(os.path.dirname(os.path.abspath(__file__)), 'wavetrue.png'))
        from PIL import Image
        import io
        im = Image.open(io.BytesIO(png)).convert('RGB')
        W, H = im.size
        ck.say(f'canvas image: {W}x{H}')

        def is_green(px):
            r, g, b = px
            return g > 110 and r < 110 and b < 110

        # Auto-locate the mem_addr band: the y (in the top
        # 200 px) whose row has the most bus-green pixels.
        best_y, best_n = None, -1
        for y in range(20, 220):
            n = sum(1 for x in range(W) if is_green(im.getpixel((x, y))))
            if n > best_n:
                best_y, best_n = y, n
        ymid = best_y
        ck.say(f'mem_addr band middle y={ymid} (green px {best_n})')
        dividers = []
        for x in range(W):
            if is_green(im.getpixel((x, ymid))):
                if not dividers or x - dividers[-1] > 2:
                    dividers.append(x)
        # Drop the cursor line: it stays green far below the
        # band, a divider does not. Also drop the view's left
        # edge line (x < 4).
        dividers = [d for d in dividers
                    if d >= 4
                    and not is_green(im.getpixel((d, ymid + 200)))]
        ck.say(f'drawn dividers ({len(dividers)}): {dividers}')

        # Truth scan: click BELOW the rows (no signal there,
        # so no cursor snap interferes) and record where the
        # mem_addr value in the value column changes.
        changes = []
        prev = None
        xs = list(range(6, W - 4, 3))
        for x in xs:
            pg.mouse.click(box['x'] + x, box['y'] + ymid + 150)
            pg.wait_for_timeout(200)
            v = addr_value(pg)
            if prev is not None and v != prev:
                changes.append({'x': x, 'from': prev, 'to': v})
            prev = v
        ck.say(f'true value changes ({len(changes)}): '
               f'{[c["x"] for c in changes]}')
        for c in changes:
            ck.say(f'  change at x={c["x"]}: {c["from"]} -> {c["to"]}')

        # Every true change needs a divider within 4 px.
        unmatched = []
        for c in changes:
            if not any(abs(d - c['x']) <= 4 for d in dividers):
                unmatched.append(c['x'])
        extra = []
        for d in dividers:
            if not any(abs(d - c['x']) <= 4 for c in changes):
                extra.append(d)
        ck.report('dividers-match-truth', not unmatched and not extra,
                  f'changes without divider: {unmatched}; '
                  f'dividers without change: {extra}')

        # Phase 2: zoom out twice and back in twice (cursor
        # clicks on the clk row interleaved), return to the
        # same deep view, and compare the mem_addr band and
        # its divider list against the first arrival.
        import hashlib
        # Re-shoot with the cursor parked at a fixed spot so
        # the band comparison is not confounded by the cursor
        # line (the scan left it at the last click).
        pg.mouse.click(box['x'] + int(W * 0.25), box['y'] + ymid + 150)
        pg.wait_for_timeout(1300)
        png1b = el.screenshot(path=os.path.join(os.path.dirname(os.path.abspath(__file__)), 'wavetrue.png'))
        im = Image.open(io.BytesIO(png1b)).convert('RGB')
        band1 = im.crop((0, ymid - 12, W, ymid + 12))
        h1 = hashlib.md5(band1.tobytes()).hexdigest()[:10]
        from check_wavedraw import vdrag
        yrow = box['y'] + ymid - 24  # clk row, one above
        for _ in range(2):
            vdrag(pg, box, 0.30, 0.60)
            pg.mouse.click(box['x'] + box['width'] * 0.5, yrow)
            pg.wait_for_timeout(500)
        for _ in range(2):
            vdrag(pg, box, 0.60, 0.30)
            pg.mouse.click(box['x'] + box['width'] * 0.5, yrow)
            pg.wait_for_timeout(500)
        # Park the cursor at the same fixed spot as phase 1.
        pg.mouse.click(box['x'] + int(W * 0.25), box['y'] + ymid + 150)
        pg.wait_for_timeout(1500)
        t2 = thumb(pg)
        ck.say(f'after cycles thumb: {t2} (was {t})')
        png2 = el.screenshot(path=os.path.join(os.path.dirname(os.path.abspath(__file__)), 'wavetrue2.png'))
        im2 = Image.open(io.BytesIO(png2)).convert('RGB')
        band2 = im2.crop((0, ymid - 12, W, ymid + 12))
        h2 = hashlib.md5(band2.tobytes()).hexdigest()[:10]
        dividers2 = []
        for x in range(W):
            if is_green(im2.getpixel((x, ymid))):
                if not dividers2 or x - dividers2[-1] > 2:
                    dividers2.append(x)
        dividers2 = [d for d in dividers2
                     if d >= 4
                     and not is_green(im2.getpixel((d, ymid + 200)))]
        ck.say(f'band hash first={h1} after-cycles={h2}')
        ck.say(f'dividers after cycles ({len(dividers2)}): '
               f'{dividers2}')
        only1 = [d for d in dividers
                 if not any(abs(d - e) <= 1 for e in dividers2)]
        only2 = [d for d in dividers2
                 if not any(abs(d - e) <= 1 for e in dividers)]
        ck.report('band-stable-after-zoom-cycles', h2 == h1,
                  f'first={h1} after={h2}')
        ck.report('dividers-stable-after-zoom-cycles',
                  not only1 and not only2,
                  f'lost: {only1}; gained: {only2}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
