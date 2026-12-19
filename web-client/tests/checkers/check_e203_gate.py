#!/usr/bin/env python3
"""WHAT e203-hello gate-level gate.

Imports the E203 demo, builds the functional flow (for the
firmware), then runs the picorv32-style gate-level flow in the
Shell tab: make synth-gates (Yosys -> build/synth-gates.v),
make compile-gates (build/gates.kdb + build/gates.vvp) and
make sim-gates, asserting the netlist prints the same UART
greeting and DONE as the RTL simulation. Timeouts are large:
the in-shell Yosys and the gate-level vvp run are both much
slower than their RTL counterparts.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, term_text, type_line

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "e203-hello.zip")
PROJ = 'e203-hello'
HELLO = 'Hello from E203 Hummingbird v2! fib(12) = 144'
DONE = 'DONE: program signalled completion'


def term_has(pg, needle, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        if needle in term_text(pg):
            return True
        time.sleep(0.4)
    return False


def opfs_read(pg, rel, tail=False):
    return pg.evaluate(
        """async ([rel, tail]) => {
          try {
            const root = await navigator.storage.getDirectory();
            let dir = await root.getDirectoryHandle('projects');
            dir = await dir.getDirectoryHandle('PROJNAME');
            const parts = rel.split('/');
            for (let i = 0; i < parts.length - 1; i++)
              dir = await dir.getDirectoryHandle(parts[i]);
            const fh = await dir.getFileHandle(parts[parts.length - 1]);
            const f = await fh.getFile();
            const from = tail ? Math.max(0, f.size - 800000) : 0;
            return { size: f.size,
                     text: await f.slice(from, from + 800000).text() };
          } catch { return null; }
        }""".replace('PROJNAME', PROJ),
        [rel, tail],
    )


def opfs_wait(pg, rel, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        got = opfs_read(pg, rel)
        if got:
            return got
        time.sleep(0.5)
    return None


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('e203-gate')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(5000)
        # This VM's browser cannot reach the jsdelivr CDN; point the
        # toolchain at the local mirror (documented what:toolchainBase
        # hook) so the yosys worker loads @yowasp/yosys from there.
        pg.evaluate("() => localStorage.setItem('what:toolchainBase', 'http://127.0.0.1:18097/')")
        pg.reload()
        pg.wait_for_timeout(3000)
        imported = False
        for attempt in range(2):
            try:
                menu(pg, 'Import Project...', bar='Project')
                pg.wait_for_timeout(600)
                pg.locator(
                    "input[type=file][accept='.zip']").first.set_input_files(ZIP)
                imported = wait_for(lambda: PROJ in pg.content(), 25)
                break
            except Exception:
                if attempt == 0:
                    # First-load navigation (service worker
                    # activation) can destroy the execution
                    # context mid-call; reload and redo once.
                    pg.reload()
                    pg.wait_for_timeout(5000)
        ck.report('project-imported', imported)

        show_shell_tab(pg)
        type_line(pg, 'make')
        fw = opfs_wait(pg, 'build/firmware.hex', timeout=900)
        ck.report('make-builds', bool(fw), 'functional chain (firmware)')

        type_line(pg, 'make synth-gates')
        # Poll the terminal too: if the yosys bundle cannot be
        # fetched, make returns at once and no netlist will ever
        # appear -- fail fast with the cause visible in the log.
        net = None
        t_end = time.time() + 2400
        while time.time() < t_end:
            net = opfs_wait(pg, 'build/synth-gates.v', timeout=5)
            if net:
                break
            if 'Failed to fetch dynamically imported module' in term_text(pg):
                break
            time.sleep(10)
        ck.report('synth-gates-netlist', bool(net),
                  f"netlist size={(net or {}).get('size')}")
        # Yosys emits the top module last in a multi-MB netlist;
        # check the tail, not the head.
        tail = opfs_read(pg, 'build/synth-gates.v', tail=True) if net else None
        ck.report('netlist-has-top',
                  bool(tail) and 'module e203_gate_top' in (tail['text'] or ''),
                  'netlist carries the gate top')

        type_line(pg, 'make compile-gates')
        gv = opfs_wait(pg, 'build/gates.vvp', timeout=1200)
        gk = opfs_wait(pg, 'build/gates.kdb', timeout=60)
        ck.report('compile-gates-artifacts', bool(gv and gk),
                  f"gates.vvp={bool(gv)} gates.kdb={bool(gk)}")

        type_line(pg, 'make sim-gates')
        hello = term_has(pg, HELLO, 3600)
        done = term_has(pg, DONE, 15)
        ck.report('gates-hello-runs', hello and done,
                  f'hello={hello} done={done}')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
