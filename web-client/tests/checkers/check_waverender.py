#!/usr/bin/env python3
"""Waveform view stability (user report, 2026-12-08): a plain
click in the wave view should only move the cursor — sometimes
it also zooms/relocates; switching message tabs triggers a wave
redraw and relocation (sometimes a zoom change); activating the
wave tab is much slower than before.

On the PicoRV32 project (compile + simulate via the buttons,
clk added to the wave tab), measures after every interaction:
  - the scrollbar thumb (left/width % = viewport vs full range),
  - a screenshot hash of the waveform canvas (catches content
    moving even when the React-side viewport disagrees),
  - renderWaveform call counts from the console,
  - the wave tab's activation latency.
Interactions covered: drag-select zoom, ruler pan ending inside
the canvas, ruler pan ending OUTSIDE the canvas, a plain click
after each, message-tab switches, main-tab switch away/back.
"""
import os
import hashlib, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab
from check_resim_btn import show_msg_tab, msg_pane_text

from project_zip import project_zip
ZIP = project_zip("picorv32-hello")
RENDERS = []


def thumb(pg):
    return pg.evaluate("""() => {
      const t = document.querySelector('.waveform-scrollbar > div');
      if (!t) return null;
      return { left: t.style.left, width: t.style.width };
    }""")


def shot(pg):
    el = pg.locator('canvas.waveform-canvas').first
    return hashlib.md5(el.screenshot()).hexdigest()[:10]


def add_clk(pg, ck):
    cpu = pg.evaluate("""() => {
      const el = document.querySelector('span[title="work@soc_tb.cpu"]');
      if (!el) return null;
      el.scrollIntoView();
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""")
    if cpu:
        pg.mouse.click(cpu['x'], cpu['y'])
        pg.wait_for_timeout(1200)
    for _ in range(20):
        row = pg.evaluate("""() => {
          const rows = [...document.querySelectorAll(
            '.signal-panel [data-signal-global-id]')];
          const r = rows.find(x => (x.textContent || '').includes('clk'));
          if (!r) return null;
          const b = r.getBoundingClientRect();
          return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
        }""")
        if not row:
            # The panel populates asynchronously from the KDB;
            # poll for the row instead of giving up at once.
            pg.wait_for_timeout(1000)
            continue
        pg.mouse.dblclick(row['x'], row['y'])
        pg.wait_for_timeout(1500)
        # Adding a signal whose KDB path needs a prefix
        # adjustment pops a confirmation dialog (the FST top
        # scope lacks the KDB's work@ prefix); confirm it like
        # check_picodemo / check_reopen.add_signal.
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll(
            '.dialog button, .dialog-overlay button')]
            .find(x => ['Confirm', 'OK']
              .includes((x.innerText || '').trim()));
          if (b) b.click();
        }""")
        pg.wait_for_timeout(800)
        names = pg.evaluate("""() =>
          [...document.querySelectorAll('.waveform-signal-name')]
            .map(e => e.textContent)""")
        if any('clk' in (n or '') for n in names):
            return True
    return False


def click_msg_tab(pg, tab_id):
    btn = pg.locator(f'.message-tab-btn[data-tab="{tab_id}"]').first
    bb = btn.bounding_box()
    pg.mouse.click(bb['x'] + bb['width'] / 2,
                   bb['y'] + bb['height'] / 2)


def click_tab_real(pg, needle):
    pt = pg.evaluate("""(needle) => {
      const t = [...document.querySelectorAll('.tab-button')]
        .find(x => (x.textContent || '').includes(needle));
      if (!t) return null;
      const r = t.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""", needle)
    if not pt:
        return False
    pg.mouse.click(pt['x'], pt['y'])
    return True


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('waverender')
    pw, browser, pg = harness2.start_browser(ck)
    pg.on('console', lambda m: RENDERS.append(time.time())
          if 'renderWaveform called' in m.text else None)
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
        pg.wait_for_timeout(1500)

        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        ck.say(f'canvas box: {box}')
        ym = box['y'] + box['height'] * 0.5
        t0, s0 = thumb(pg), shot(pg)
        ck.say(f'full view: thumb={t0} shot={s0}')

        # 1) Drag-select zoom into the middle slice. (The drag
        # occasionally no-ops under load — seen on the pristine
        # build too — so retry once before judging.)
        t1 = None
        for _attempt in range(2):
            pg.mouse.move(box['x'] + box['width'] * 0.30, ym)
            pg.mouse.down()
            pg.mouse.move(box['x'] + box['width'] * 0.55, ym, steps=16)
            pg.wait_for_timeout(400)
            pg.mouse.up()
            pg.wait_for_timeout(1800)
            t1 = thumb(pg)
            if t1 and t0 and t1 != t0:
                break
        s1 = shot(pg)
        ck.report('drag-zooms', bool(t1 and t0 and t1 != t0),
                  f'before={t0} after={t1}')

        # 2) Plain click: cursor only.
        n0 = len(RENDERS)
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1500)
        t2, s2 = thumb(pg), shot(pg)
        ck.report('click-no-zoom', t2 == t1, f'before={t1} after={t2}')
        ck.say(f'click: renders={len(RENDERS) - n0} '
               f'shot {s1} -> {s2} (cursor line may move it)')

        # 3) Ruler pan ending INSIDE the canvas.
        yr = box['y'] + 10
        pg.mouse.move(box['x'] + box['width'] * 0.6, yr)
        pg.mouse.down()
        pg.mouse.move(box['x'] + box['width'] * 0.35, yr, steps=10)
        pg.wait_for_timeout(250)
        pg.mouse.up()
        pg.wait_for_timeout(1800)
        t3 = thumb(pg)
        ck.report('ruler-pan-moves', bool(t3 and t3['left'] != t1['left']),
                  f'before={t1} after={t3}')
        ck.say(f'thumb after inside pan: {t3}')

        # 4) Ruler pan ending OUTSIDE the canvas (release above it).
        pg.mouse.move(box['x'] + box['width'] * 0.5, yr)
        pg.mouse.down()
        pg.mouse.move(box['x'] + box['width'] * 0.3, yr - 40, steps=10)
        pg.wait_for_timeout(250)
        pg.mouse.up()
        pg.wait_for_timeout(1800)
        t4, s4 = thumb(pg), shot(pg)
        ck.say(f'thumb after outside-release pan: {t4} shot={s4}')

        # 5) Plain click after the outside-release pan.
        n0 = len(RENDERS)
        pg.mouse.click(box['x'] + box['width'] * 0.5, ym)
        pg.wait_for_timeout(1800)
        t5, s5 = thumb(pg), shot(pg)
        ck.report('click-after-outside-pan-no-zoom', t5 == t4,
                  f'before={t4} after={t5}')
        ck.say(f'click after outside pan: renders={len(RENDERS) - n0} '
               f'shot {s4} -> {s5}')

        # 5b) THE RACE: a click shorter than the async snap lookup.
        # Dispatch mousedown+mouseup in the same JS task so the
        # snap await cannot resolve between them (deterministic).
        # With the bug, the mousedown handler arms a selection
        # AFTER the mouse is already up; the phantom selection
        # then follows the mouse and the NEXT mouseup anywhere
        # (here: a message-tab click) zooms the wave view.
        pg.evaluate("""(pt) => {
          const c = document.querySelector('canvas.waveform-canvas');
          const opts = { bubbles: true, clientX: pt.x, clientY: pt.y,
                         button: 0 };
          c.dispatchEvent(new MouseEvent('mousedown', opts));
          c.dispatchEvent(new MouseEvent('mouseup', opts));
        }""", {'x': box['x'] + box['width'] * 0.30,
               'y': box['y'] + 42})
        pg.wait_for_timeout(1200)
        t5b, s5b = thumb(pg), shot(pg)
        ck.say(f'thumb right after the fast click: {t5b} shot={s5b}')
        pg.mouse.move(box['x'] + box['width'] * 0.75, ym, steps=6)
        pg.wait_for_timeout(600)
        click_msg_tab(pg, 'messages')
        pg.wait_for_timeout(1500)
        t5c, s5c = thumb(pg), shot(pg)
        ck.report('fast-click-no-phantom-zoom', t5c == t5,
                  f'before={t5} after-fast-click={t5b} '
                  f'after-msgtab={t5c}')
        t5, s5 = t5c, s5c

        # 6) Message tab switches (real mouse clicks on the
        # always-visible strip buttons).
        n0 = len(RENDERS)
        click_msg_tab(pg, 'bookmarks')
        pg.wait_for_timeout(900)
        click_msg_tab(pg, 'messages')
        pg.wait_for_timeout(1500)
        t6, s6 = thumb(pg), shot(pg)
        ck.report('msgtab-no-relocation', t6 == t5,
                  f'before={t5} after={t6}')
        ck.say(f'msgtab switches: renders={len(RENDERS) - n0} '
               f'shot {s5} -> {s6}')

        # 7) Main tab away and back: latency + viewport kept.
        # Open a source tab first (the flow so far has only the
        # wave tab), then switch with real mouse clicks.
        from check_explorer import show_files, reveal_row
        show_files(pg)
        reveal_row(pg, 'include/rtl/soc_tb.v')
        opened = False
        for _try in range(3):
            rowpt = pg.evaluate("""() => {
              const r = document.querySelector(
                '.project-file-row[data-path="include/rtl/soc_tb.v"]');
              if (!r) return null;
              r.scrollIntoView();
              const b = r.getBoundingClientRect();
              return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
            }""")
            if rowpt:
                pg.mouse.dblclick(rowpt['x'], rowpt['y'])
            pg.wait_for_timeout(1500)
            opened = pg.evaluate("""() =>
              [...document.querySelectorAll('.tab-button')]
                .some(x => (x.textContent || '').includes('soc_tb'))""")
            if opened:
                break
        away = opened
        gone = pg.evaluate(
            "() => !document.querySelector('canvas.waveform-canvas')")
        n0 = len(RENDERS)
        t_click = time.time()
        back = click_tab_real(pg, 'Waveform')
        last = 0.0
        deadline = time.time() + 4
        while time.time() < deadline:
            if len(RENDERS) > n0:
                last = RENDERS[-1]
                if time.time() - last > 0.6:
                    break
            pg.wait_for_timeout(120)
        pg.wait_for_timeout(800)
        t7 = thumb(pg)
        ck.say(f'tab switch: away={away} canvas-gone={gone} '
               f'back={back}')
        ck.report('tab-return-keeps-view', t7 == t6,
                  f'away={away} canvas-gone={gone} back={back} '
                  f'before={t6} after={t7}')
        ck.say(f'wave tab activation: renders={len(RENDERS) - n0}, '
               + (f'last render {(last - t_click) * 1000:.0f} ms '
                  f'after click' if last else 'no renders recorded'))
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
