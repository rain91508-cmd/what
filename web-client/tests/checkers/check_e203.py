#!/usr/bin/env python3
"""WHAT e203-hello demo gate.

Imports the E203 Hummingbird v2 demo project zip, builds it
from the Shell tab with make (tcc32 -> elf2hex -> iverilog,
KDB + vvp), runs make sim and checks the UART greeting, the
registered KDB hierarchy and the waveform, then exports the
project and proves the Makefile is in the exported zip.
Modeled on check_picodemo; timeouts are larger because the
core is ~50 RTL files and the program runs ~90k cycles.
"""
import os
import sys
import time
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_reopen import ensure_wave_tab
from check_shell import show_shell_tab, term_text, type_line

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "e203-hello.zip")
PROJ = 'e203-hello'


def term_has(pg, needle, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        if needle in term_text(pg):
            return True
        time.sleep(0.4)
    return False


def opfs_read(pg, rel):
    return pg.evaluate(
        """async (rel) => {
          try {
            const root = await navigator.storage.getDirectory();
            let dir = await root.getDirectoryHandle('projects');
            dir = await dir.getDirectoryHandle('PROJNAME');
            const parts = rel.split('/');
            for (let i = 0; i < parts.length - 1; i++)
              dir = await dir.getDirectoryHandle(parts[i]);
            const fh = await dir.getFileHandle(parts[parts.length - 1]);
            const f = await fh.getFile();
            return { size: f.size,
                     text: await f.slice(0, 200000).text() };
          } catch { return null; }
        }""".replace('PROJNAME', PROJ),
        rel,
    )


def opfs_wait(pg, rel, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        got = opfs_read(pg, rel)
        if got:
            return got
        time.sleep(0.5)
    return None


def show_cpu_hierarchy(pg):
    for _ in range(10):
        node = pg.evaluate("""() => {
          const el = document.querySelector('span[title="work@soc_tb.cpu"]');
          return el ? true : false;
        }""")
        if node:
            return True
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.design-browser-panel button')]
            .find(x => x.textContent.trim() === 'Hierarchy');
          if (b) b.click();
        }""")
        pg.wait_for_timeout(800)
    return False


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('e203')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: PROJ in pg.content(), 25))

        mk = opfs_wait(pg, 'Makefile')
        ck.report('makefile-at-root',
                  bool(mk) and 'tcc32' in (mk['text'] or ''),
                  'root Makefile restored by import')

        show_shell_tab(pg)
        type_line(pg, 'make')
        fw = opfs_wait(pg, 'build/firmware.hex', timeout=600)
        ck.report('make-builds', bool(fw), 'make ran the full chain')
        vv = opfs_wait(pg, 'build/sim.vvp')
        kdb = opfs_wait(pg, 'build/design.kdb')
        ck.report('artifacts-exist', bool(fw and vv and kdb),
                  f"fw={bool(fw)} vvp={bool(vv)} kdb={bool(kdb)}")
        head = (fw or {}).get('text', '')[:40]
        ck.report('firmware-has-trampoline-note',
                  'elf2hex' in head, head.replace('\n', ' ')[:40])

        type_line(pg, 'make sim')
        hello = term_has(pg, 'Hello from E203 Hummingbird v2! fib(12) = 144', 600)
        done = term_has(pg, 'DONE: program signalled completion', 10)
        ck.report('hello-runs', hello and done,
                  f'hello={hello} done={done}')

        ck.report('kdb-hierarchy', show_cpu_hierarchy(pg),
                  'work@soc_tb.cpu in the tree')

        # Waveform: the TB dumps dump.fst; it registers as the
        # current wave and the CPU clock can be added.
        ensure_wave_tab(pg)
        pg.wait_for_timeout(1500)
        cpu = pg.evaluate("""() => {
          const el = document.querySelector('span[title="work@soc_tb.cpu"]');
          if (!el) return false;
          el.scrollIntoView();
          const r = el.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""")
        if cpu:
            pg.mouse.click(cpu['x'], cpu['y'])
            pg.wait_for_timeout(1200)
        added = False
        for _ in range(20):
            row = pg.evaluate("""() => {
              const rows = [...document.querySelectorAll('.signal-panel [data-signal-global-id]')];
              const r = rows.find(x => (x.textContent || '').includes('clk'));
              if (!r) return null;
              const b = r.getBoundingClientRect();
              return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
            }""")
            if not row:
                # The panel populates asynchronously from the KDB;
                # the E203 hierarchy is large, so poll for the row.
                pg.wait_for_timeout(1000)
                continue
            pg.mouse.dblclick(row['x'], row['y'])
            pg.wait_for_timeout(1500)
            # Adding a signal whose KDB path needs a prefix
            # adjustment pops a confirmation dialog (the e203
            # paths do); confirm it like check_reopen.add_signal.
            pg.evaluate("""() => {
              const b = [...document.querySelectorAll(
                '.dialog button, .dialog-overlay button')]
                .find(x => ['Confirm', 'OK']
                  .includes((x.innerText || '').trim()));
              if (b) b.click();
            }""")
            pg.wait_for_timeout(1000)
            names = pg.evaluate("""() =>
              [...document.querySelectorAll('.waveform-signal-name')]
                .map(e => e.textContent)""")
            if any('clk' in (n or '') for n in names):
                added = True
                break
        ck.report('wave-clk-added', added, 'cpu clk in the wave tab')
        val = null if False else None
        if added:
            box = pg.locator('canvas.waveform-canvas').first.bounding_box()
            if box:
                pg.mouse.click(box['x'] + box['width'] / 2,
                               box['y'] + box['height'] / 2)
                pg.wait_for_timeout(1500)
                val = pg.evaluate("""() => {
                  const names = [...document.querySelectorAll('.waveform-signal-name')];
                  const vals = [...document.querySelectorAll('.waveform-signal-value')];
                  const i = names.findIndex(e => (e.textContent || '').includes('clk'));
                  return i >= 0 && vals[i] ? vals[i].textContent : null;
                }""")
        ck.report('wave-has-data', val in ('0', '1', '0x0', '0x1'),
                  f'clk at cursor: {val}')

        # Export round-trip: the Makefile must be in the zip.
        with pg.expect_download(timeout=20000) as dl:
            menu(pg, 'Export Project...', bar='Project')
        path = dl.value.path()
        names = zipfile.ZipFile(path).namelist()
        ck.report('export-carries-makefile', 'Makefile' in names,
                  ', '.join(names))
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
