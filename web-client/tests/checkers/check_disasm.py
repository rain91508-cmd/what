#!/usr/bin/env python3
"""WHAT Debug-tab disassembly gate (2026-12-18).

User-found issue: instructions in the Debug tab's disassembly
pane rendered as `.word 0x...` with an "illegal encoding" note
for ordinary firmware instructions (the ditdah-a1 startup's
`csrr`/`csrw` and the console lock's `amoswap`). Root cause: the
host_sym disassembler is the vendored rv-isa crate, whose
recorded coverage is RV32I + RV64I with M and C -- the A
extension, Zicsr, Zifencei and the privileged system
instructions were never in its table. Fix: host_sym's own
ext_disasm module (the vendored sources stay unmodified, per
VENDORED.md), consulted for words rv-isa rejects.

Flow (the depth-1 staging zip, like check_ditdah_debug.py):
import ditdah-a1-hello, make, open the Debug tab, and at the
entry pause assert the pane decodes the instructions the user
steps through:

  0x80000000  csrrs t0, mhartid, zero   (_start entry)
  0x80000034  csrrw zero, mtvec, t1
  0x8000008c  csrrs a0, mcause, zero    (__trap)
  0x80000144  amoswap.w.aq ...          (console lock acquire,
                                         console.c:60)
  amoswap.w.rl                          (console lock release;
                                         its exact address is
                                         compiler-layout dependent
                                         -- 0x80000190 in the gcc
                                         reference build, later in
                                         the WHAT clang build --
                                         so the checker scans
                                         forward from the acquire)

with no row in any shown window carrying an `illegal` error.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, term_text, type_line, \
    wait_shell_idle
from check_ditdah import opfs_read, opfs_wait
from check_ditdah_debug import dbg_status, wait_status

from project_zip import project_zip
ZIP = project_zip("ditdah-a1-hello")
PROJ = 'ditdah-a1-hello'
ROW = '[data-testid=debug-disasm-row]'


def disasm_rows(pg):
    """All rendered disassembly rows as {addr: row-dict}."""
    out = {}
    els = pg.locator(ROW)
    for i in range(els.count()):
        el = els.nth(i)
        addr = el.get_attribute('data-addr') or ''
        try:
            key = int(addr, 16)
        except ValueError:
            continue
        out[key] = {
            'mnemonic': el.get_attribute('data-mnemonic') or '',
            'text': el.get_attribute('data-text') or '',
            'error': el.get_attribute('data-error') or '',
        }
    return out


def goto_disasm(pg, addr_hex):
    pg.locator('[data-testid=debug-disasm-address]').first.fill(addr_hex)
    pg.locator('[data-testid=debug-disasm-go]').first.click()


def row_is(pg, addr, mnemonic, text_part=None):
    row = disasm_rows(pg).get(addr)
    if not row or row['mnemonic'] != mnemonic or row['error']:
        return False
    return text_part is None or text_part in row['text']


def no_illegal(pg):
    rows = disasm_rows(pg)
    if not rows:
        return False
    if any(r['error'] == 'illegal' for r in rows.values()):
        return False
    lst = pg.locator('[data-testid=debug-disasm-list]')
    return lst.count() == 0 or 'illegal' not in (
        lst.first.text_content() or '')


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('disasm')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2000)
        toolchain_base = os.environ.get('WHAT_TOOLCHAIN_BASE')
        if toolchain_base:
            for _ in range(10):
                try:
                    pg.evaluate("(base) => localStorage.setItem('what:toolchainBase', base)", toolchain_base)
                    break
                except Exception:
                    pg.wait_for_timeout(1500)
        pg.reload()
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  bool(wait_for(lambda: PROJ in pg.content(), 30)))

        show_shell_tab(pg)
        type_line(pg, 'verilator --version')
        warm = wait_for(lambda: 'Verilator' in term_text(pg),
                        timeout=600, poll=2)
        ck.report('toolchain-warm', bool(warm), term_text(pg)[-200:])
        type_line(pg, 'make')
        t0 = time.time()
        sim = None
        while time.time() - t0 < 9000:
            sim = opfs_read(pg, 'build/sim.wasm')
            if sim:
                break
            time.sleep(3)
        ck.report('make-sim-wasm', bool(sim),
                  f'after {int(time.time()-t0)}s')
        if not sim:
            ck.say('term tail at make timeout:', term_text(pg)[-600:])
            ck.summary()
            return
        fw = opfs_wait(pg, 'build/firmware64.hex', timeout=600)
        ck.report('make-firmware-hex', bool(fw))
        wait_shell_idle(pg, timeout=300)

        # ---- Debug session: entry pause -------------------------
        pg.locator('button[title=Debug]').first.click()
        t0 = time.time()
        paused = wait_status(pg, 'paused', timeout=3600)
        ck.report('debug-entry-pause', bool(paused),
                  f'status={dbg_status(pg)} after '
                  f'{int(time.time()-t0)}s (first start runs make debug)')
        if not paused:
            ck.summary()
            return

        # Entry window follows the PC at the reset vector: _start's
        # CSR instructions must decode, not render as .word.
        ok = wait_for(lambda: row_is(pg, 0x80000000, 'csrrs', 'mhartid'),
                      timeout=300, poll=1)
        rows = disasm_rows(pg)
        ck.report('disasm-entry-csrrs', bool(ok),
                  str(rows.get(0x80000000)))
        ck.report('disasm-entry-csrrw',
                  row_is(pg, 0x80000034, 'csrrw', 'mtvec'),
                  str(rows.get(0x80000034)))
        ck.report('disasm-entry-window-clean', no_illegal(pg),
                  f'{len(rows)} rows')

        # __trap's csrr mcause.
        goto_disasm(pg, '8000008c')
        ok = wait_for(lambda: row_is(pg, 0x8000008c, 'csrrs', 'mcause'),
                      timeout=120, poll=1)
        ck.report('disasm-trap-csrrs', bool(ok),
                  str(disasm_rows(pg).get(0x8000008c)))
        ck.report('disasm-trap-window-clean', no_illegal(pg))

        # The console lock: amoswap acquire (console.c:60) and
        # release must decode with their ordering suffixes.
        goto_disasm(pg, '80000144')
        ok = wait_for(lambda: row_is(pg, 0x80000144, 'amoswap.w.aq'),
                      timeout=120, poll=1)
        ck.report('disasm-lock-acquire', bool(ok),
                  str(disasm_rows(pg).get(0x80000144)))
        ck.report('disasm-lock-window-clean', no_illegal(pg))

        # The release amoswap follows the suffix print call; scan
        # disassembly windows forward from the acquire until it
        # appears (its address shifts with the compiler's layout).
        def find_release():
            for base in range(0x80000144, 0x80000244, 0x60):
                goto_disasm(pg, format(base, 'x'))
                pg.wait_for_timeout(1200)
                for addr, row in disasm_rows(pg).items():
                    if row['mnemonic'] == 'amoswap.w.rl':
                        return addr, row
            return None, None

        rel_addr, rel_row = None, None
        ok = wait_for(lambda: bool(find_release()[0]), timeout=300,
                      poll=1)
        if ok:
            rel_addr, rel_row = find_release()
        ck.report('disasm-lock-release', bool(ok)
                  and rel_row is not None and not rel_row['error'],
                  f'at {rel_addr:#x}: {rel_row}' if rel_addr
                  else 'amoswap.w.rl not found scanning forward '
                       'from the acquire')

        stop = pg.locator('[data-testid=debug-stop]')
        if stop.count() and stop.first.is_enabled():
            stop.first.click()
            pg.wait_for_timeout(1500)
        ck.summary()
    finally:
        try:
            browser.close()
            pw.stop()
        except Exception:
            pass


if __name__ == '__main__':
    main()
