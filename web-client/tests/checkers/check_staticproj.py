#!/usr/bin/env python3
"""WHAT static-server project download gate (feature, 2026-12-08):
a static server whose what-index.json lists `projects` — after
connecting, the first dialog gains Designs/Projects tabs; picking
a project downloads the zip and imports it, and NO waveform
selection follows. The checker creates a temporary CORS static host
and serves its own project manifest; WHAT_URL may point at any built
WHAT client host.
"""
import os
import sys
import time
from urllib.parse import urlsplit

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
import checker_env
from check_splitorigin import wait_for


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    static_root = checker_env.create_static_fixture(projects={
        'picorv32-hello.zip': checker_env.REPO_ROOT / 'examples' / 'projects' / 'picorv32-hello.zip'
    })
    static_url, _static_server = checker_env.start_static_server(static_root, cors=True)
    static_port = str(urlsplit(static_url).port)
    ck = harness2.Checker('staticproj')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        harness2.connect(pg, port=static_port)
        # The first dialog after connecting: the KDB selection,
        # now with tabs because the index lists a project.
        tab = wait_for(lambda: pg.evaluate("""() => {
          const b = document.querySelector(
            '.dialog [data-tab="project"]');
          return b ? true : null;
        }""") or None, timeout=20)
        ck.report('project-tab-offered', bool(tab),
                  'the connect dialog has a Projects tab')
        pg.evaluate("""() =>
          document.querySelector('.dialog [data-tab="project"]')?.click()""")
        pg.wait_for_timeout(600)
        item = wait_for(lambda: pg.evaluate("""() => {
          const items = [...document.querySelectorAll('.dialog .kdb-item')];
          return items.some(i => (i.innerText || '')
            .includes('picorv32-hello')) ? true : null;
        }""") or None, timeout=10)
        ck.report('project-listed', bool(item))
        pg.evaluate("""() => {
          const it = [...document.querySelectorAll('.dialog .kdb-item')]
            .find(i => (i.innerText || '').includes('picorv32-hello'));
          if (it) it.click();
        }""")
        pg.wait_for_timeout(300)
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.dialog-footer button')]
            .find(x => (x.innerText || '').includes('Import'));
          if (b) b.click();
        }""")
        opened = wait_for(lambda: pg.evaluate("""() =>
          document.querySelectorAll('.project-file-row').length > 0 &&
          !document.querySelector('.toolbar-compile-btn')?.disabled
            ? true : null""") or None, timeout=30)
        ck.report('project-downloaded-and-imported', bool(opened),
                  'the project opened straight from the dialog')
        pg.wait_for_timeout(1000)
        wave_dialog = pg.evaluate("""() => {
          const d = document.querySelector('.dialog');
          return d ? (d.innerText || '').slice(0, 80) : '';
        }""")
        ck.report('no-wave-selection-afterwards',
                  'Waveform' not in wave_dialog
                  and 'waveform' not in wave_dialog.lower().replace('waveform 1', ''),
                  f'leftover dialog: {wave_dialog!r}')
        ck.report('project-name-present',
                  'picorv32-hello' in pg.content())
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
