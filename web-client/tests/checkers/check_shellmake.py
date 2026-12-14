#!/usr/bin/env python3
"""Phase 3 gate: the make builtin in the Shell tab (planner
builtin + shell-function driver), mtime staleness, pattern-less
explicit rules with automatic variables, phony targets, error
propagation, and Compile-button delegation to the Makefile.

Flow: import the clock project, write a Makefile into the project
root via OPFS, build with make, check the up-to-date verdict,
touch a source and rebuild, run the sim target, then click the
Compile button and verify it delegated to make.
"""
import os
import sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_reopen import ensure_wave_tab, add_signal, sec_value_at_cursor
from check_shell import show_shell_tab as open_shell, type_line, expect_in_term, wait_shell_idle, term_text
from check_splitorigin import show_hierarchy


def term_has(pg, needle, timeout=30):
    return bool(wait_for(lambda: needle in term_text(pg), timeout))


def opfs_list(pg):
    return pg.evaluate("""async () => {
      const out = [];
      try {
        const root = await navigator.storage.getDirectory();
        const projects = await root.getDirectoryHandle('projects');
        const proj = await projects.getDirectoryHandle('digital-clock');
        const build = await proj.getDirectoryHandle('build');
        for await (const e of build.values()) out.push(e.name);
      } catch (err) { return ''; }
      return out.join(',');
    }""")

MAKEFILE = """TOP = tb_digital_clock
SRC = src/digital_clock.v src/tb_digital_clock.v

all: build/design.kdb build/sim.vvp

build/design.kdb: $(SRC)
\tmkdir -p build
\tiverilog -t kdb -o $@ -s $(TOP) $(SRC)

build/sim.vvp: $(SRC)
\tmkdir -p build
\tiverilog -o $@ -s $(TOP) $^

compile: build/design.kdb build/sim.vvp

sim: build/sim.vvp
\tvvp $<

.PHONY: all sim compile
"""


def write_makefile(pg):
    return pg.evaluate("""async (text) => {
      const root = await navigator.storage.getDirectory();
      const projects = await root.getDirectoryHandle('projects');
      const proj = await projects.getDirectoryHandle('digital-clock');
      const fh = await proj.getFileHandle('Makefile', { create: true });
      const w = await fh.createWritable();
      await w.write(text);
      await w.close();
      return true;
    }""", MAKEFILE)


def show_compile_log(pg):
    btn = pg.locator('.message-tab-btn.sim-tab-compile').first
    if btn.count():
        btn.click()
    else:
        pg.locator('.message-tab-menu-btn').first.click()
        pg.wait_for_timeout(400)
        item = pg.locator('.message-tab-menu-item.sim-tab-compile').first
        if item.count():
            item.click()
    pg.wait_for_timeout(600)
    el = pg.locator('.sim-log-compile').first
    return el.inner_text() if el.count() else ''


def main():
    ck = harness2.Checker('shellmake')
    pw, browser, pg = harness2.start_browser(ck)
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    pg.goto(harness2.URL)
    pg.wait_for_timeout(3500)
    menu(pg, 'Import Project...', bar='Project')
    pg.wait_for_timeout(600)
    pg.locator("input[type=file][accept='.zip']").first.set_input_files(
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip"))
    ck.report('project-imported',
              wait_for(lambda: 'digital-clock' in pg.content(), 20))
    ck.report('makefile-written', bool(write_makefile(pg)))
    open_shell(pg)
    wait_shell_idle(pg)

    type_line(pg, 'make')
    ck.report('make-builds',
              term_has(pg, 'iverilog -t kdb -o build/design.kdb', 60)
              and bool(wait_for(lambda: 'design.kdb' in str(opfs_list(pg)), 20)))
    names = str(wait_for(
        lambda: (lambda n: n if 'sim.vvp' in n and 'design.kdb' in n else None)(
            str(opfs_list(pg))), 30) or '')
    ck.report('make-artifacts', 'sim.vvp' in names and 'design.kdb' in names, names)
    node = None
    for _ in range(3):
        node = show_hierarchy(pg)
        if node:
            break
        pg.wait_for_timeout(5000)
    ck.report('make-kdb-registers', bool(node))

    type_line(pg, 'make build/sim.vvp')
    ck.report('make-up-to-date',
              term_has(pg, "'build/sim.vvp' is up to date", 40))

    type_line(pg, 'touch src/digital_clock.v')
    pg.wait_for_timeout(1100)  # mtimes are millisecond-resolution
    type_line(pg, 'make build/sim.vvp')
    ck.report('make-rebuilds-on-touch',
              term_has(pg, 'iverilog -o build/sim.vvp', 60))

    type_line(pg, 'make sim | grep PASSED')
    ck.report('make-sim-runs', term_has(pg, 'CLOCK TEST PASSED', 60))
    ensure_wave_tab(pg)
    dut = show_hierarchy(pg)
    if dut:
        dut.click()
        pg.wait_for_timeout(1200)
    add_signal(pg, ck, 'sec')
    val = None
    for _ in range(12):
        val = sec_value_at_cursor(pg)
        if val not in (None, '0x0'):
            break
        pg.wait_for_timeout(1500)
    ck.report('make-wave-draws', val not in (None, '0x0'), f'sec={val}')

    # The Compile button delegates to the Makefile.
    pg.locator('.toolbar-compile-btn').first.click()
    log = ''
    for _ in range(30):
        log = show_compile_log(pg)
        if 'compile ok (make)' in log:
            break
        pg.wait_for_timeout(1000)
    ck.report('button-delegates-to-make', 'compile ok (make)' in log,
              log[-160:] if log else 'no compile log')

    # The delegated compile raised the Compile tab; go back to the
    # shell before typing again.
    open_shell(pg)
    wait_shell_idle(pg)
    type_line(pg, 'make nosuchtarget; echo rc=$?')
    ck.report('make-error-rc',
              term_has(pg, 'No rule to make target', 30)
              and term_has(pg, 'rc=2', 10))

    clog = open(os.path.dirname(os.path.abspath(__file__)) + '/shellmake-console.log').read()
    ck.report('no-page-errors', 'pageerror' not in clog.lower())
    ck.summary()
    browser.close()
    pw.stop()


if __name__ == '__main__':
    main()
