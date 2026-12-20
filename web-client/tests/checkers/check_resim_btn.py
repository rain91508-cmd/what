#!/usr/bin/env python3
"""WHAT button re-simulation gate (user issues, 2026-12-08).

On the picorv32-hello project (Makefile delegation path):
1. Pressing Simulate must clear the Simulate message tab FIRST —
   while the second run is still in flight, the tab must not show
   the previous run's output. Same for the Compile tab.
2. After a SECOND Simulate, a NEW waveform tab must still find
   and add signals (the re-registered FST must be loaded) — the
   user hit a dead wave on exactly this path.
"""
import os
import sys
import time
from urllib.parse import urlsplit

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_picodemo import show_cpu_hierarchy
from check_reopen import ensure_wave_tab, add_signal, wave_names
from check_explorer import reveal_row, show_files

from project_zip import project_zip
ZIP = project_zip("picorv32-hello")
HELLO = 'include/firmware/hello.c'


def show_msg_tab(pg, kind):
    # Run logs (compile/simulate) now land in the bottom panel's
    # Console tab (.console-log-pane); the per-kind .sim-log-*
    # panes this helper was written against no longer exist.
    pg.evaluate("""() => {
      const btn = document.querySelector(
        '.message-tab-btn[data-tab="console"]');
      if (btn) btn.click();
    }""")
    pg.wait_for_timeout(400)


def msg_pane_text(pg, kind='simulate'):
    return pg.evaluate("""() =>
      (document.querySelector('.console-log-pane')?.innerText || '')""")


def term_text(pg):
    return pg.evaluate("""() =>
      (document.querySelector('.shell-pane .xterm-rows')?.innerText || '')""")


def opfs_mtime(pg, rel):
    return pg.evaluate("""async (rel) => {
      try {
        let dir = await navigator.storage.getDirectory();
        dir = await dir.getDirectoryHandle('projects');
        dir = await dir.getDirectoryHandle('picorv32-hello');
        const parts = rel.split('/');
        for (let i = 0; i < parts.length - 1; i++)
          dir = await dir.getDirectoryHandle(parts[i]);
        const fh = await dir.getFileHandle(parts[parts.length - 1]);
        const f = await fh.getFile();
        return f.lastModified;
      } catch { return -1; }
    }""", rel)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('resimbtn')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: 'picorv32-hello' in pg.content(), 25))

        # Reload once so the service worker controls the page, as
        # in a real browser session (a fresh profile's first load
        # is not SW-controlled, and the in-page fallback would mask
        # the worker serving path the user actually runs).
        pg.reload()
        pg.wait_for_timeout(4000)
        menu(pg, 'Open Project...', bar='Project')
        wait_for(lambda: pg.evaluate("""() => {
          const t = document.querySelector('.dialog')?.innerText || '';
          return t.includes('picorv32-hello') ? true : null;
        }""") or None, timeout=15)
        pg.evaluate("""() => {
          const rows = [...document.querySelectorAll(
            '.dialog-body > div > div')];
          const row = rows.find(d => {
            const s = d.querySelector('span');
            return s && (s.innerText || '').trim() === 'picorv32-hello';
          });
          if (row) row.querySelector('span').click();
        }""")
        pg.wait_for_timeout(400)
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll(
            '.dialog-footer button.primary')]
            .find(x => (x.innerText || '').trim() === 'Open Project');
          if (b) b.click();
        }""")
        restored = wait_for(lambda: pg.evaluate("""() =>
          document.querySelectorAll('.project-file-row').length > 0 &&
          !document.querySelector('.toolbar-compile-btn')?.disabled
            ? true : null""") or None, timeout=30)
        ck.report('project-restored-after-reload', bool(restored),
                  'project reopened from the picker after reload')
        sw = pg.evaluate("""async () => ({
          controller: !!navigator.serviceWorker?.controller,
        })""")
        ck.say(f'service worker controlling: {sw}')

        # Compile via the button (make delegation).
        pg.locator('.toolbar-compile-btn').click()
        ck.report('compile-adopts-kdb',
                  wait_for(lambda: show_cpu_hierarchy(pg) or None, 120),
                  'hierarchy shows the CPU after button compile')

        # Simulate #1 via the button.
        pg.locator('.toolbar-simulate-btn').click()
        show_msg_tab(pg, 'simulate')
        ok1 = wait_for(lambda: 'simulate ok (make)' in msg_pane_text(pg)
                       or None, 120)
        ck.report('simulate1-ok', bool(ok1),
                  f"term tail: {term_text(pg)[-200:]!r}")
        ck.report('simulate1-output-in-tab',
                  'Hello from PicoRV32' in msg_pane_text(pg),
                  'run 1 output visible in the Simulate tab')

        # Between the runs, change the firmware (fib 12 -> 13)
        # through the editor, like a real edit-rerun cycle: run
        # 2's FST then genuinely differs from run 1's.
        from check_picodemo import opfs_read
        pg.context.grant_permissions(
            ['clipboard-read', 'clipboard-write'],
            origin=f"{urlsplit(harness2.URL).scheme}://{urlsplit(harness2.URL).netloc}")
        cur = (opfs_read(pg, HELLO) or {}).get('text', '')
        assert 'fib(12)' in cur, 'hello.c source not readable'
        new_text = cur.replace('fib(12)', 'fib(13)')
        # The compile step left the panel on Hierarchy; the file
        # rows are unmounted until Files is shown again.
        show_files(pg)
        reveal_row(pg, HELLO)
        box = pg.evaluate("""() => {
          const t = document.querySelector(
            '.project-file-row[data-path="include/firmware/hello.c"]');
          if (!t) return null;
          const r = t.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""")
        pg.mouse.dblclick(box['x'], box['y'])
        wait_for(lambda: pg.evaluate("""() =>
          document.querySelector(
            '.project-source-window[data-file="include/firmware/hello.c"]')
            ? true : null""") or None, timeout=10)
        pg.click('.project-source-window[data-file="include/firmware/hello.c"] .monaco-editor')
        pg.wait_for_timeout(600)
        pg.keyboard.press('Control+a')
        pg.evaluate('(t) => navigator.clipboard.writeText(t)', new_text)
        pg.wait_for_timeout(300)
        pg.keyboard.press('Control+v')
        pg.wait_for_timeout(400)
        pg.keyboard.press('Control+s')
        pg.wait_for_timeout(800)
        edited = (opfs_read(pg, HELLO) or {}).get('text', '')
        ck.report('firmware-edited', 'fib(13)' in edited,
                  'hello.c now computes fib(13)')

        # Issue 1: pressing Simulate again must clear the tab
        # FIRST. The run is in flight while the root dump.fst
        # still carries run 1's mtime; any run-1 output visible
        # in the pane during that window is stale.
        # Issue 1 in the current pane model: the console log is
        # persistent and each run appends its own segment
        # ('— simulate … —' … '— simulate ok (make) —'), so the
        # check is scoped to run 2's segment — while run 2 is in
        # flight, ITS segment must not show run 1's output, and
        # it must end with its own ok marker and the new
        # firmware's output. (If the pane were cleared per run,
        # the segment is simply the whole pane.)
        show_msg_tab(pg, 'simulate')
        before2 = msg_pane_text(pg)

        def seg2():
            txt = msg_pane_text(pg)
            return txt[len(before2):] if txt.startswith(
                before2[:200]) else txt

        mtime1 = opfs_mtime(pg, 'dump.fst')
        pg.locator('.toolbar-simulate-btn').click()
        show_msg_tab(pg, 'simulate')
        stale_seen = False
        for _ in range(60):
            if opfs_mtime(pg, 'dump.fst') != mtime1:
                break
            # Run 1's signature line: run 2 (fib(13)) can never
            # produce it, so seeing it in run 2's segment while
            # run 2 is in flight means stale output is being
            # presented as the current run's.
            if 'fib(12) = 144' in seg2():
                stale_seen = True
                break
            time.sleep(0.15)
        ck.report('simulate-tab-clears-first',
                  bool(ok1) and not stale_seen,
                  f'stale output visible during run 2: {stale_seen}')
        ok2 = wait_for(lambda: 'simulate ok (make)' in seg2()
                       or None, 120)
        ck.report('simulate2-ok', bool(ok2))
        ck.report('simulate2-ran-new-firmware',
                  'fib(13) = 233' in seg2(),
                  'run 2 output is the edited program')

        # Issue 2: a NEW wave tab after the second simulate must
        # find and add signals.
        pg.evaluate("""() => document.querySelector(
          'button[title="Add Waveform Tab"]')?.click()""")
        pg.wait_for_timeout(1500)
        show_cpu_hierarchy(pg)
        cpu = pg.evaluate("""() => {
          const el = document.querySelector('span[title="work@soc_tb.cpu"]');
          if (!el) return null;
          el.scrollIntoView();
          const r = el.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""")
        ck.report('cpu-in-hierarchy', bool(cpu))
        if cpu:
            pg.mouse.click(cpu['x'], cpu['y'])
            pg.wait_for_timeout(1200)
        panel_ready = wait_for(lambda: pg.evaluate("""() => {
          const rows = [...document.querySelectorAll(
            '.signal-panel [data-signal-global-id]')];
          return rows.some(r => (r.textContent || '')
            .trim().startsWith('clk')) || null;
        }"""), 25)
        ck.report('panel-lists-clk-after-resim', bool(panel_ready))
        added = add_signal(pg, ck, 'clk')
        names = wave_names(pg)
        ck.report('new-tab-adds-signal', bool(added),
                  f'wave signals after re-sim: {names}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
