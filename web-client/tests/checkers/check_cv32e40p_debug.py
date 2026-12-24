#!/usr/bin/env python3
"""WHAT cv32e40p-hello browser Debug gate.

Imports the CV32E40P demo, sets a source breakpoint on
include/firmware/hello.c:10 in the project tab, compiles through
the toolbar, starts Debug and verifies: entry pause at start.S:5,
breakpoint resolution to 0x7e, register read, single-step from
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

PROJ = 'cv32e40p-hello'
ZIP = project_zip(PROJ)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('cv32e40p-debug')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        run_debug_gate(
            ck, pg, PROJ, ZIP,
            src_path='include/firmware/hello.c', line=10,
            expected_addr='0x0000007e',
            entry_substr='start.S:5', hit_substr='hello.c:10',
            expected_hello='Hello from CV32E40P! fib(10) = 55',
            compile_timeout=1200, debug_timeout=1800)
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
