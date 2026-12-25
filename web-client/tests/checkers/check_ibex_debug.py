#!/usr/bin/env python3
"""WHAT ibex-hello browser Debug gate.

Imports the Ibex demo, sets a source breakpoint on
include/firmware/hello.S:20 in the project tab, compiles through
the toolbar, starts Debug and verifies: entry pause at hello.S:10,
breakpoint resolution to 0xa8, register read, single-step from
entry, resume hitting the breakpoint, stepping off the breakpoint
without an immediate re-hit, resume to UART completion, and
restart to the entry pause.
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from project_zip import project_zip
from verilator_demo import run_debug_gate

PROJ = 'ibex-hello'
ZIP = project_zip(PROJ)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('ibex-debug')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        run_debug_gate(
            ck, pg, PROJ, ZIP,
            src_path='include/firmware/hello.S', line=20,
            expected_addr='0x000000a8',
            entry_substr='hello.S:10', hit_substr='hello.S:20',
            expected_hello='Hello from Ibex!',
            compile_timeout=1200, debug_timeout=1800)
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
