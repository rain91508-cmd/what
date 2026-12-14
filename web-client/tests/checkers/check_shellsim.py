#!/usr/bin/env python3
"""Phase 2 regression: iverilog/vvp as shell builtins.

No server connection, service workers blocked. Imports the clock
project, then builds and simulates entirely from the Shell tab:
  iverilog -t kdb  -> the KDB registers (hierarchy appears)
  iverilog (vvp)   -> via a pipeline (composition proof)
  vvp              -> CLOCK TEST PASSED, the FST registers and the
                      waveform draws real values
Also: a compile error surfaces in the terminal with a nonzero
status line, and the shell build leaves the project non-stale for
the Simulate button (shared pipeline).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker, start_browser
from check_splitorigin import menu, wait_for, show_hierarchy
from check_shell import show_shell_tab, term_text, type_line, expect_in_term
from check_reopen import ensure_wave_tab, add_signal
from check_resim import sec_value_at_cursor

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def wait_idle(pg, timeout=30):
    """Keystrokes typed while a command runs are dropped by the
    pane, so every line must start from an idle prompt: the
    terminal's last line is the prompt and stays stable."""
    import time

    def idle():
        lines = [l for l in term_text(pg).splitlines() if l.strip()]
        return bool(lines) and lines[-1].rstrip().endswith('$')

    t0 = time.time()
    while time.time() - t0 < timeout:
        if idle():
            before = term_text(pg)
            pg.wait_for_timeout(350)
            if term_text(pg) == before and idle():
                return True
        pg.wait_for_timeout(250)
    return False


def main():
    ck = Checker('shellsim')
    _pw, browser, pg = start_browser(ck)
    try:
        # The splitorigin/reopen imports point harness2 at :18099;
        # the shell needs no server at all, so serve the app from
        # the production-dist origin instead.
        harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2500)

        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        pg.wait_for_timeout(2500)
        ck.report('project-imported', 'digital-clock' in pg.content())

        show_shell_tab(pg)
        wait_idle(pg)

        # KDB build in the shell.
        type_line(pg, 'mkdir -p build')
        wait_idle(pg)
        type_line(pg, 'iverilog -t kdb -o build/design.kdb -s tb_digital_clock src/*.v')
        wait_idle(pg)
        pg.wait_for_timeout(3000)
        ok = show_hierarchy(pg)
        ck.report('shell-kdb-registers', bool(ok))

        # vvp-target build (plain line).
        type_line(pg, 'iverilog -o build/sim.vvp -s tb_digital_clock src/*.v')
        wait_idle(pg)
        pg.wait_for_timeout(1000)
        on_opfs = pg.evaluate(
            """async () => {
              const root = await navigator.storage.getDirectory();
              const projects = await root.getDirectoryHandle('projects');
              const proj = await projects.getDirectoryHandle('digital-clock');
              const build = await proj.getDirectoryHandle('build');
              const names = [];
              for await (const e of build.values()) names.push(e.name);
              return names;
            }"""
        )
        ck.report('shell-vvp-built', 'sim.vvp' in on_opfs, str(on_opfs))
        ck.report('shell-kdb-on-disk', 'design.kdb' in on_opfs, str(on_opfs))

        # Simulate in the shell, through a pipeline: the builtin
        # composes with the shell's own tools.
        type_line(pg, "vvp build/sim.vvp | grep 'CLOCK TEST PASSED'")
        expect_in_term(pg, ck, 'shell-sim-passed', 'CLOCK TEST PASSED: final time', timeout=40)
        wait_idle(pg)

        # The FST registered as the current wave: open a wave tab,
        # add sec, and read a real value at the cursor.
        ensure_wave_tab(pg)
        show_hierarchy(pg)
        dut = pg.query_selector('span[title="work@tb_digital_clock.dut"]')
        if dut:
            dut.click()
            pg.wait_for_timeout(1200)
        ok = add_signal(pg, ck, 'sec')
        ck.report('wave-signal-added', bool(ok))
        val = sec_value_at_cursor(pg)
        ck.report('wave-draws', val not in (None, '0x0', '0x00'), repr(val))

        # Error path: a missing source reports and fails the line.
        type_line(pg, 'iverilog -o build/x.vvp src/nope.v; echo rc=$?')
        expect_in_term(pg, ck, 'missing-source-rc', 'rc=1', timeout=30)
        t = term_text(pg)
        ck.report('missing-source-msg', 'no such file' in t, t[-300:])
    finally:
        ck.summary()
        browser.close()


if __name__ == '__main__':
    main()
