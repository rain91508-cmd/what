#!/usr/bin/env python3
"""WHAT cv32e40p-hello demo gate.

Imports the CV32E40P demo project zip, builds it from the Shell tab
with the browser Verilator flow (verilator -> what-kdb -> clang++),
runs make sim and checks the UART greeting, the KDB hierarchy and
the waveform, then exports the project and proves the Makefile is
in the exported zip.  Modeled on check_picodemo / check_e203.
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from project_zip import project_zip
from verilator_demo import run_demo_gate

PROJ = 'cv32e40p-hello'
ZIP = project_zip(PROJ)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('cv32e40p')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        run_demo_gate(
            ck, pg, PROJ, ZIP,
            expected_hello='Hello from CV32E40P! fib(10) = 55',
            done_marker='WHAT_DONE',
            hierarchy_candidates=['soc.cpu', 'soc'],
            makefile_marker='verilator',
            build_timeout=1200, sim_timeout=300)
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
