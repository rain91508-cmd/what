#!/usr/bin/env python3
"""Regression: the 1-bit flat-line drawing bug (user report
2026-12-09). Root cause: tiles were appended to the provider's
bucket_data in fetch-arrival order, not time order; segment
generation's trailing-gap fill then cloned an early tile's last
value across the whole remaining viewport, painting one flat
segment over the later tiles' correct data. Reproduces on the
reload/reopen + zoom-out path at wide LoD-18 views: the clk /
mem_valid rows turn into one unbroken gray 'toggling' box for
~90% of the width.

This checker drives that exact flow (both caches on, reload,
reopen, per-region zoom-out steps), screenshots every stage,
and asserts no stage's clk or mem_valid band contains an
unbroken gray-box run longer than 40% of the canvas width.
"""
import os
import sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from PIL import Image
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab, wave_names
from check_resim_btn import show_msg_tab, msg_pane_text
from check_waverender import thumb, add_clk
from check_wavedraw import add_signal_named, vdrag

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")


def gray_run_max(png_path):
    """Longest unbroken gray-box run in the clk and mem_valid
    bands of a canvas element screenshot.
    Returns (run_px, width, content_px). content_px counts wave
    pixels in the band area; a stage with no wave content was
    not really captured and must not pass vacuously."""
    im = Image.open(png_path).convert('RGB')
    W, H = im.size
    px = im.load()
    x0 = 0
    dense = []
    for y in range(25, min(H, 170)):
        n = 0
        for x in range(x0, W, 3):
            r, g, b = px[x, y]
            if (r, g, b) != (255, 255, 255):
                n += 1
        if n > (W - x0) // 3 * 0.25:
            dense.append(y)
    content = 0
    for y in range(25, min(H, 170)):
        for x in range(0, W, 2):
            r, g, b = px[x, y]
            if (r, g, b) in ((102, 102, 102), (0, 0, 0), (0, 170, 0)):
                content += 1
    if not dense:
        return 0, W - x0, content
    # Cluster dense rows into bands.
    bands = []
    start = dense[0]
    prev = dense[0]
    for y in dense[1:]:
        if y - prev > 6:
            bands.append((start, prev))
            start = y
        prev = y
    bands.append((start, prev))
    bands = [b for b in bands if b[1] - b[0] >= 6][:2]
    worst = 0
    for (y0, y1) in bands:
        ym = (y0 + y1) // 2
        run = 0
        for x in range(x0, W):
            gray = 0
            for y in range(ym - 2, ym + 3):
                r, g, b = px[x, y]
                if abs(r - 102) < 25 and abs(g - 102) < 25 \
                        and abs(b - 102) < 25:
                    gray += 1
                elif abs(r - 68) < 25 and abs(g - 68) < 25 \
                        and abs(b - 68) < 25:
                    gray += 1
            if gray >= 4:
                run += 1
                worst = max(worst, run)
            else:
                run = 0
    return worst, W - x0, content


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('wavegap')
    pw, browser, pg = harness2.start_browser(ck)
    pg.context.add_init_script(
        "localStorage.setItem('opfs_cache_enabled', 'true')")
    shots = []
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
        pg.wait_for_timeout(2500)

        # Reload + reopen: the path whose fetch history leaves
        # the tile list out of order.
        pg.reload()
        pg.wait_for_timeout(4000)
        menu(pg, 'Open Project...', bar='Project')
        wait_for(lambda: pg.evaluate("""() => {
          const t = document.querySelector('.dialog')?.innerText || '';
          return t.includes('picorv32-hello') ? true : null;
        }""") or None, timeout=15)
        pg.evaluate("""() => {
          const rows = [...document.querySelectorAll('.dialog-body span')];
          const s = rows.find(
            x => (x.innerText || '').trim() === 'picorv32-hello');
          if (s) s.click();
        }""")
        time.sleep(0.6)
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.dialog button')]
            .find(x => (x.innerText || '').trim() === 'Open Project');
          if (b) b.click();
        }""")
        chip = wait_for(
            lambda: pg.query_selector('.menu-bar-project-chip'),
            timeout=20)
        ck.report('reopen-project', bool(chip), 'chip back')
        pg.wait_for_timeout(3000)
        ensure_wave_tab(pg)
        pg.wait_for_timeout(2000)
        names = wave_names(pg)
        if len(names) < 3:
            show_cpu_hierarchy(pg)
            if not any('clk' in (n or '') for n in names):
                add_clk(pg, ck)
            add_signal_named(pg, 'mem_valid')
            add_signal_named(pg, 'mem_addr')
            pg.wait_for_timeout(2000)

        # The reopen restore is racy: occasionally the wave tab
        # comes back with no FST registered and draws no rows.
        # Verify rows are actually drawn; recover by re-simming
        # (which re-registers the FST) if they are not.
        def rows_drawn():
            cnt = pg.locator('canvas.waveform-canvas').count()
            best = 0
            for ci in range(cnt):
                p = os.path.dirname(os.path.abspath(__file__)) + '/' \
                    'wavegap-probe.png'
                try:
                    pg.locator('canvas.waveform-canvas').nth(ci) \
                        .screenshot(path=p)
                except Exception:
                    continue
                _, _, content = gray_run_max(p)
                best = max(best, content)
            return best

        ok_rows = rows_drawn() >= 500
        if not ok_rows:
            # One recovery attempt: re-sim re-registers the FST.
            ck.say('rows not drawn after reopen; recovering '
                   'via re-sim')
            try:
                pg.locator('.toolbar-simulate-btn').click()
                show_msg_tab(pg, 'simulate')
                wait_for(
                    lambda: 'simulate ok (make)' in msg_pane_text(pg)
                    or None, 120)
                pg.wait_for_timeout(2000)
                ensure_wave_tab(pg)
                pg.wait_for_timeout(1500)
                names = wave_names(pg)
                if len(names) < 3:
                    show_cpu_hierarchy(pg)
                    if not any('clk' in (n or '') for n in names):
                        add_clk(pg, ck)
                    add_signal_named(pg, 'mem_valid')
                    add_signal_named(pg, 'mem_addr')
                    pg.wait_for_timeout(2000)
                ok_rows = rows_drawn() >= 500
            except Exception as e:
                ck.say(f'recovery failed: {e}')
        ck.report('rows-drawn-after-reopen', ok_rows,
                  'wave rows visible before the zoom stages')

        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        ym = box['y'] + box['height'] * 0.5
        n = [0]

        def shot(tag):
            # Several wave tabs can exist (a stale one from before
            # the reload plus the restored active one); only the
            # active tab's canvas carries the rows. Screenshot
            # every waveform canvas; the analysis keeps the one
            # with actual wave content.
            n[0] += 1
            cnt = pg.locator('canvas.waveform-canvas').count()
            for ci in range(cnt):
                p = (os.path.dirname(os.path.abspath(__file__)) + '/'
                     f'wavegap-{n[0]:02d}-{tag}-c{ci}.png')
                try:
                    pg.locator('canvas.waveform-canvas').nth(ci) \
                        .screenshot(path=p)
                except Exception:
                    continue
                shots.append((f'{tag}-c{ci}', p))

        def select_slice(f0, f1, settle=2800):
            pg.mouse.move(box['x'] + box['width'] * f0, ym)
            pg.mouse.down()
            pg.mouse.move(box['x'] + box['width'] * f1, ym, steps=12)
            pg.wait_for_timeout(400)
            pg.mouse.up()
            pg.wait_for_timeout(settle)

        def zoom_out_full():
            # Timing matches the flow that reproduced the bug:
            # no screenshots inside the zoom sequence — they
            # change render coalescing and hence the fetch
            # history that forms the out-of-order tile list.
            for i in range(12):
                t = thumb(pg)
                if not t or t['width'] == '100%':
                    break
                vdrag(pg, box, 0.30, 0.60)
                pg.wait_for_timeout(1000)

        shot('restored')
        for region in (0.28, 0.76, 0.90):
            zoom_out_full()
            select_slice(region, region + 0.25)
            select_slice(0.35, 0.60)
            # One zoom-out from the deep view lands on the wide
            # LoD-18 viewport family where the flat band was
            # captured; stop there and inspect the canvas.
            vdrag(pg, box, 0.30, 0.60)
            pg.wait_for_timeout(2500)
            shot(f'r{region}-out')
            vdrag(pg, box, 0.60, 0.30)
            pg.wait_for_timeout(3000)

        # Per stage, keep the canvas with the most wave content
        # (the active tab's canvas; stale tabs draw no rows).
        per_stage = {}
        for tag, p in shots:
            run, width, content = gray_run_max(p)
            base = tag.rsplit('-c', 1)[0]
            if base not in per_stage or content > per_stage[base][2]:
                per_stage[base] = (run, width, content)
            ck.say(f'{tag}: gray run {run}px of {width}, '
                   f'content {content}px')
        worst = []
        empty = []
        for base, (run, width, content) in per_stage.items():
            worst.append((run / max(1, width), base, run, width))
            if content < 500:
                empty.append(base)
            ck.say(f'STAGE {base}: gray run {run}px of {width} '
                   f'({100.0 * run / max(1, width):.0f}%), '
                   f'content {content}px')
        bad = [w for w in worst if w[0] > 0.40]
        ck.report('no-flat-band', not bad and not empty,
                  f'stages over 40% gray run: '
                  f'{[(w[1], round(w[0], 2)) for w in bad]}; '
                  f'stages without wave content: {empty}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
