#!/usr/bin/env python3
"""WHAT static host default-tab gate (user request, 2026-12-09):
when a host offers BOTH designs (KDBs) and projects, the connect
dialog must land on the Projects tab by default — a project is the
one-click path. The checker generates an isolated CORS-enabled static
fixture containing a KDB and the PicoRV32 project. With the pre-change
code the dialog defaulted to Designs whenever any valid KDB
existed, so 'project-tab-default' fails there. The fixture is served
from an isolated temporary CORS-enabled host; point WHAT_URL at any
running built client host.
"""
import os
import sys
from urllib.parse import urlsplit

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
import checker_env
from check_splitorigin import wait_for


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    sample_kdb = checker_env.fixture_path(
        'WHAT_STATIC_KDB', checker_env.REPO_ROOT / 'examples' / 'cva6_test.kdb')
    static_root = checker_env.create_static_fixture(
        kdbs={'demo.kdb': sample_kdb},
        projects={'picorv32-hello.zip': checker_env.REPO_ROOT / 'examples' / 'projects' / 'picorv32-hello.zip'})
    static_url, _static_server = checker_env.start_static_server(static_root, cors=True)
    static_port = str(urlsplit(static_url).port)
    ck = harness2.Checker('staticproj_default')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        harness2.connect(pg, port=static_port)
        tabs = wait_for(lambda: pg.evaluate("""() => {
          const d = document.querySelector('.dialog');
          return d && d.querySelector('[data-tab="project"]')
            && d.querySelector('[data-tab="kdb"]') ? true : null;
        }""") or None, timeout=20)
        ck.report('both-tabs-offered', bool(tabs),
                  'the connect dialog has Designs and Projects tabs')
        # No clicking: the Projects tab must already be the active
        # one and its list already showing.
        state = wait_for(lambda: pg.evaluate("""() => {
          const b = document.querySelector('.dialog [data-tab="project"]');
          if (!b) return null;
          const bold = getComputedStyle(b).fontWeight;
          const items = [...document.querySelectorAll('.dialog .kdb-item')]
            .map(i => i.innerText || '');
          return (bold === '700' || bold === 'bold')
            && items.some(t => t.includes('picorv32-hello'))
            ? true : null;
        }""") or None, timeout=10)
        ck.report('project-tab-default', bool(state),
                  'Projects tab is active by default, project listed')
        # Designs is still one click away and lists the KDB.
        pg.evaluate("""() =>
          document.querySelector('.dialog [data-tab="kdb"]')?.click()""")
        pg.wait_for_timeout(500)
        kdb_item = pg.evaluate("""() => {
          const items = [...document.querySelectorAll('.dialog .kdb-item')];
          return items.some(i => (i.innerText || '').includes('demo'))
            ? true : false;
        }""")
        ck.report('designs-tab-still-works', bool(kdb_item),
                  'Designs tab lists the hosted KDB')
        # Back to Projects and import, as in check_staticproj.
        pg.evaluate("""() =>
          document.querySelector('.dialog [data-tab="project"]')?.click()""")
        pg.wait_for_timeout(500)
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
        opened = wait_for(lambda: pg.evaluate("""
          document.querySelectorAll('.project-file-row').length > 0 &&
          !document.querySelector('.toolbar-compile-btn')?.disabled
            ? true : null""") or None, timeout=30)
        ck.report('project-imported', bool(opened),
                  'the project opened straight from the dialog')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
