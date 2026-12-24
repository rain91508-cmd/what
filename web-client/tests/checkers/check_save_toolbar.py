#!/usr/bin/env python3
"""WHAT toolbar Save gate (source-tab Save moved to the toolbar).

On picorv32-hello:
1. A project source tab no longer carries its own Save button.
2. The main toolbar has ONE Save button, disabled/clean while the
   active source file is unmodified.
3. Editing the file (Monaco clipboard paste) makes the toolbar
   Save active + dirty-marked, targeted at that file.
4. Clicking it persists through projectService (OPFS read-back)
   and the button returns to clean.
5. Ctrl+S in the editor still saves the active tab.
6. A second source tab retargets the button both ways; the first
   tab's saved state stays clean, the second's unsaved edit and
   dirty state survive the switch.
7. With a non-source tab (waveform) active, the toolbar Save is
   disabled and targetless.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_explorer import show_files, click_row, row
from check_picodemo import opfs_read
from check_reopen import ensure_wave_tab

from project_zip import project_zip
ZIP = project_zip("picorv32-hello")
HELLO = 'include/firmware/hello.c'
SOC = 'include/rtl/soc_tb.v'

_revealed = set()


def reveal_row(pg, path):
    # Rows render only under expanded folders ('include' starts
    # expanded, deeper folders collapsed). Click an ancestor folder
    # only when its child row is not yet rendered — a folder click
    # toggles, and each folder is clicked at most once per run.
    parts = path.split('/')
    for i in range(1, len(parts)):
        folder = '/'.join(parts[:i])
        child = '/'.join(parts[:i + 1])
        if folder in _revealed or row(pg, path) or row(pg, child):
            continue
        _revealed.add(folder)
        click_row(pg, folder)
    return row(pg, path)


def save_state(pg):
    return pg.evaluate("""() => {
      const b = document.querySelector('.toolbar-save-btn');
      if (!b) return null;
      return {
        disabled: b.disabled,
        dirty: b.getAttribute('data-dirty'),
        file: b.getAttribute('data-active-file'),
        dot: !!document.querySelector('.toolbar-save-dirty-dot'),
        title: b.getAttribute('title'),
      };
    }""")


def wait_save(pg, pred, timeout=20):
    return wait_for(lambda: (lambda s: s if s and pred(s) else None)(
        save_state(pg)), timeout=timeout)


def source_window_file(pg):
    return pg.evaluate("""() => {
      const w = document.querySelector('.project-source-window');
      return w ? w.getAttribute('data-file') : null;
    }""")


def paste_replace(pg, data_file, new_text):
    pg.click(f'.project-source-window[data-file="{data_file}"] .monaco-editor')
    pg.wait_for_timeout(600)
    pg.keyboard.press('Control+a')
    pg.evaluate('(t) => navigator.clipboard.writeText(t)', new_text)
    pg.wait_for_timeout(300)
    pg.keyboard.press('Control+v')
    pg.wait_for_timeout(500)


def click_tab(pg, label):
    return pg.evaluate("""(label) => {
      const b = [...document.querySelectorAll('.tab-button')]
        .find(x => (x.querySelector('.tab-label')?.innerText
                     || x.innerText || '').trim() === label);
      if (!b) return false;
      b.click();
      return true;
    }""", label)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('save-toolbar')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        try:
            pg.goto(harness2.URL)
        except Exception:
            pg.goto(harness2.URL)  # one retry on a transient load failure
        pg.wait_for_timeout(3000)
        pg.context.grant_permissions(
            ['clipboard-read', 'clipboard-write'],
            origin=harness2.URL.rstrip('/'))

        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  bool(wait_for(lambda: 'picorv32-hello' in pg.content(), 25)))

        show_files(pg)
        ck.report('hello-row-visible',
                  bool(wait_for(lambda: reveal_row(pg, HELLO) or None,
                                timeout=15)))

        # --- Step 1+2: open hello.c; no Save in the tab, toolbar clean.
        click_row(pg, HELLO, dbl=True)
        ck.report('hello-source-open',
                  bool(wait_for(lambda: source_window_file(pg) == HELLO
                                or None, timeout=15)),
                  f"window file: {source_window_file(pg)}")
        per_tab_save = pg.evaluate("""() => {
          const old = document.querySelectorAll('.project-editor-save');
          const inTab = [...document.querySelectorAll(
            '.project-source-window button')]
            .filter(b => (b.innerText || '').trim() === 'Save');
          return { oldClass: old.length, inTab: inTab.length };
        }""")
        ck.report('source-tab-has-no-save-button',
                  per_tab_save == {'oldClass': 0, 'inTab': 0},
                  f'{per_tab_save}')
        st = wait_save(pg, lambda s: s['file'] == HELLO)
        ck.report('toolbar-save-clean-on-open',
                  bool(st) and st['disabled'] and st['dirty'] == 'false'
                  and not st['dot'],
                  f'{st}')

        # --- Step 3: edit hello.c -> toolbar Save active + dirty.
        cur = (opfs_read(pg, HELLO) or {}).get('text', '')
        assert 'fib(12)' in cur, 'hello.c source not readable'
        paste_replace(pg, HELLO, cur.replace('fib(12)', 'fib(13)'))
        st = wait_save(pg, lambda s: s['dirty'] == 'true' and not s['disabled'])
        ck.report('toolbar-save-dirty-after-edit',
                  bool(st) and st['file'] == HELLO and st['dot'],
                  f'{st}')

        # --- Step 4: click toolbar Save -> OPFS persisted, clean.
        pg.locator('.toolbar-save-btn').click()
        persisted = wait_for(lambda: 'fib(13)' in (
            (opfs_read(pg, HELLO) or {}).get('text', '')) or None,
            timeout=15)
        ck.report('toolbar-save-persists-to-opfs', bool(persisted),
                  f'{HELLO} on disk now computes fib(13)')
        st = wait_save(pg, lambda s: s['dirty'] == 'false' and s['disabled'])
        ck.report('toolbar-save-clean-after-save',
                  bool(st) and not st['dot'], f'{st}')

        # --- Step 5: Ctrl+S still saves the active tab.
        cur = (opfs_read(pg, HELLO) or {}).get('text', '')
        paste_replace(pg, HELLO, cur.replace('fib(13)', 'fib(14)'))
        st = wait_save(pg, lambda s: s['dirty'] == 'true')
        ck.report('ctrl-s-edit-dirty', bool(st), f'{st}')
        pg.click(f'.project-source-window[data-file="{HELLO}"] .monaco-editor')
        pg.keyboard.press('Control+s')
        persisted = wait_for(lambda: 'fib(14)' in (
            (opfs_read(pg, HELLO) or {}).get('text', '')) or None,
            timeout=15)
        st = wait_save(pg, lambda s: s['dirty'] == 'false' and s['disabled'])
        ck.report('ctrl-s-saves-active-tab', bool(persisted) and bool(st),
                  f'persisted={bool(persisted)} state={st}')

        # --- Step 6: second source tab retargets the button.
        reveal_row(pg, SOC)
        click_row(pg, SOC, dbl=True)
        ck.report('soc-source-open',
                  bool(wait_for(lambda: source_window_file(pg) == SOC
                                or None, timeout=15)),
                  f"window file: {source_window_file(pg)}")
        st = wait_save(pg, lambda s: s['file'] == SOC)
        ck.report('toolbar-retargets-to-second-tab',
                  bool(st) and st['dirty'] == 'false' and st['disabled'],
                  f'{st}')
        cur = (opfs_read(pg, SOC) or {}).get('text', '')
        assert cur, 'soc_tb.v source not readable'
        paste_replace(pg, SOC,
                      cur + '\n// save-toolbar-check marker\n')
        st = wait_save(pg, lambda s: s['dirty'] == 'true' and not s['disabled'])
        ck.report('toolbar-dirty-for-second-tab',
                  bool(st) and st['file'] == SOC and st['dot'],
                  f'{st}')
        ck.report('switch-back-clicked', click_tab(pg, 'hello.c'))
        st = wait_save(pg, lambda s: s['file'] == HELLO)
        ck.report('toolbar-clean-on-first-tab',
                  bool(st) and st['dirty'] == 'false' and st['disabled'],
                  f'{st}')
        ck.report('switch-forward-clicked', click_tab(pg, 'soc_tb.v'))
        st = wait_save(pg, lambda s: s['file'] == SOC)
        ck.report('toolbar-dirty-survives-switch-back',
                  bool(st) and st['dirty'] == 'true' and not st['disabled'],
                  f'{st}')
        pg.locator('.toolbar-save-btn').click()
        persisted = wait_for(lambda: 'save-toolbar-check marker' in (
            (opfs_read(pg, SOC) or {}).get('text', '')) or None,
            timeout=15)
        st = wait_save(pg, lambda s: s['dirty'] == 'false' and s['disabled'])
        ck.report('toolbar-save-persists-second-tab',
                  bool(persisted) and bool(st),
                  f'persisted={bool(persisted)} state={st}')

        # --- Step 7: non-source tab active -> Save disabled/inert.
        ck.report('wave-tab-open', ensure_wave_tab(pg))
        st = wait_save(pg, lambda s: s['file'] == '')
        ck.report('toolbar-save-inert-on-wave-tab',
                  bool(st) and st['disabled'] and st['dirty'] == 'false'
                  and not st['dot'],
                  f'{st}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
