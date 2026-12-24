#!/usr/bin/env python3
"""WHAT cv32e40p-hello gate-level gate.

Imports the CV32E40P demo, builds the functional flow for the
firmware, then runs make synth-gates (Yosys -> build/synth-gates.v),
make compile-gates (build/gates.kdb + build/gates.vvp) and
make sim-gates, asserting the netlist prints the same UART greeting
and WHAT_DONE as the RTL simulation.
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from project_zip import project_zip
from verilator_demo import run_gate_gate

PROJ = 'cv32e40p-hello'
ZIP = project_zip(PROJ)


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('cv32e40p-gate')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        run_gate_gate(
            ck, pg, PROJ, ZIP,
            expected_hello='Hello from CV32E40P! fib(10) = 55',
            done_marker='DONE: program signalled completion',
            top_module='cv32e40p_gate_top',
            build_timeout=1200, synth_timeout=2400, gate_timeout=3600)
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
