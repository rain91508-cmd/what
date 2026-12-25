#!/usr/bin/env python3
"""WHAT ditdah-a1-hello DM-debug gate (2026-12-17).

Extends check_ditdah.py's flow: import the DMI build of the demo,
make + make sim (both hart lines), then drive the Debug tab
against the project's own DMI debug harness
(harness/harness_debug_dmi.cpp driving the core's real RISC-V
Debug Module through the template's dmi_* ports):

  entry pause at the reset vector (0x80000000), registers read,
  register write x5 with readback, single step to 0x80000004,
  resume to finished, restart + entry pause again, mid-run halt.

The Debug tab presents hart 0 only (the WHAT host DM is
single-hart by design); hart 1's DMI path is covered by the
native harness test built with WHAT_PRESENT_HART=1, not here.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, term_text, type_line
from check_ditdah import opfs_read, opfs_wait, is_subseq

from project_zip import project_zip
ZIP = project_zip("ditdah-a1-hello")
PROJ = 'ditdah-a1-hello'
WIN = '[data-testid=debug-window]'


def dbg_status(pg):
    el = pg.locator(WIN)
    if el.count() == 0:
        return None
    return el.first.get_attribute('data-status')


def dbg_text(pg, testid):
    el = pg.locator(f'[data-testid={testid}]')
    if el.count() == 0:
        return ''
    return (el.first.text_content() or '').strip()


def wait_status(pg, want, timeout):
    if isinstance(want, str):
        want = (want,)
    return wait_for(lambda: dbg_status(pg) in want, timeout=timeout,
                    poll=2)


def loc_is(loc, addr, src_file, src_line):
    """The pause location renders as a raw address with a
    DWARF-less ELF, and as file:line once the firmware carries
    line info (the source-built clang ELF does; the old prebuilt
    gcc ELF did not). Both forms name the same PC -- the caller
    passes the DWARF-verified source line for the address."""
    if addr in loc:
        return True
    return src_file in loc and f':{src_line}' in loc


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('ditdah-debug')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2000)
        # First load in a fresh profile can self-navigate (SW
        # install); retry the mirror pin until it sticks when a
        # local mirror is configured.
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
            if int(time.time() - t0) % 240 < 4:
                ck.say(f'make running {int(time.time()-t0)}s; term tail:',
                       term_text(pg)[-200:].replace('\n', ' | '))
            time.sleep(3)
        ck.report('make-sim-wasm', bool(sim),
                  f'after {int(time.time()-t0)}s')
        if not sim:
            ck.say('term tail at make timeout:', term_text(pg)[-600:])
            ck.summary()
            return

        # sim.wasm appears before the firmware step of the same
        # make (first riscv-clang use downloads the tool and
        # compiles from source -- minutes). Typing 'make sim'
        # into a busy shell drops the line (the pane discards
        # keystrokes while a command runs), so wait for the make
        # to finish (firmware hex is its last artifact) and for
        # an idle prompt, like check_ditdah.py does.
        fw = opfs_wait(pg, 'build/firmware64.hex', timeout=600)
        ck.report('make-firmware-hex', bool(fw))
        from check_shell import wait_shell_idle
        wait_shell_idle(pg, timeout=300)

        type_line(pg, 'make sim')
        ok = wait_for(
            lambda: 'WHAT_DONE' in term_text(pg)
            or 'WHAT_TIMEOUT' in term_text(pg),
            timeout=1200, poll=2)
        txt = term_text(pg)
        both = (is_subseq(txt, 'hart 0 online')
                and is_subseq(txt, 'hart 1 online'))
        ck.report('sim-both-harts', bool(ok) and both,
                  f'done={"WHAT_DONE" in txt} '
                  f'timeout={"WHAT_TIMEOUT" in txt}')

        # ---- Debug session -------------------------------------
        pg.locator('button[title=Debug]').first.click()
        t0 = time.time()
        paused = wait_status(pg, 'paused', timeout=3600)
        ck.report('debug-entry-pause', bool(paused),
                  f'status={dbg_status(pg)} after '
                  f'{int(time.time()-t0)}s (first start runs make debug)')
        loc = dbg_text(pg, 'debug-location')
        ck.report('debug-entry-pc',
                  loc_is(loc, '0x80000000', 'start.S', 8), loc)
        ck.say('debug-state:', dbg_text(pg, 'debug-state'),
               '| detail:', dbg_text(pg, 'debug-detail'))
        if not paused:
            ck.summary()
            return

        # Registers pane (bottom tab) — read the presented hart.
        pane = pg.locator('[data-testid=debug-bottom-pane-registers]')
        if pane.count() == 0 or not pane.first.is_visible():
            tab = pg.get_by_role('button', name='Registers')
            if tab.count():
                tab.first.click()
                pg.wait_for_timeout(800)
        vals = {}
        for r in (0, 1, 2, 5, 31):
            el = pg.locator(f'[data-testid=debug-reg-value-x{r}]')
            vals[r] = (el.first.text_content() or '').strip() \
                if el.count() else '<missing>'
        ck.say('entry regs:', vals)
        ck.report('debug-regs-read',
                  vals.get(0, '').replace('0x', '').strip('0') == ''
                  and vals.get(1) != '<missing>',
                  str(vals))

        # Register write: x5 = 0x1122334455667788, readback must
        # come back exact (the harness verifies via the DM too).
        pg.locator('[data-testid=debug-reg-value-x5]').first.click()
        inp = pg.locator('[data-testid=debug-reg-input-x5]')
        inp.first.fill('1122334455667788')
        inp.first.press('Enter')
        res = pg.locator('[data-testid=debug-register-write-result]')
        okw = wait_for(
            lambda: res.count() > 0
            and res.first.get_attribute('data-ok') == 'true',
            timeout=120, poll=1)
        rb = res.first.get_attribute('data-readback') if res.count() else None
        rg = res.first.get_attribute('data-reg') if res.count() else None
        ck.report('debug-reg-write', bool(okw) and rg == 'x5'
                  and (rb or '').replace('0x', '').lstrip('0')
                  == '1122334455667788',
                  f'ok={okw} reg={rg} readback={rb}')

        # Single step: exactly one instruction (csrr t0, mhartid).
        t0 = time.time()
        pg.locator('[data-testid=debug-step]').first.click()
        okstep = wait_for(
            lambda: dbg_status(pg) == 'paused'
            and loc_is(dbg_text(pg, 'debug-location'),
                       '0x80000004', 'start.S', 9),
            timeout=300, poll=1)
        ck.report('debug-step', bool(okstep),
                  f'{dbg_text(pg, "debug-location")} '
                  f'after {time.time()-t0:.1f}s')
        # The stepped instruction writes x5 (mhartid): the value
        # poked above must be gone, replaced by hart 0's id.
        el5 = pg.locator('[data-testid=debug-reg-value-x5]')
        x5_after = (el5.first.text_content() or '').strip() \
            if el5.count() else '<missing>'
        ck.report('debug-step-x5', okstep
                  and x5_after.replace('0x', '').strip('0') == '',
                  f'x5={x5_after}')

        # Resume to completion (wait for the button to enable;
        # a desynced session leaves it disabled — report, don't
        # crash the remaining checks).
        rbtn = pg.locator('[data-testid=debug-resume]').first
        ready = wait_for(lambda: rbtn.count() > 0
                         and rbtn.is_enabled(), timeout=180, poll=1)
        if not ready:
            ck.report('debug-resume-finish', False,
                      f'resume never enabled; status={dbg_status(pg)}')
            ck.summary()
            return
        rbtn.click()
        term = wait_status(
            pg, ('finished', 'trapped', 'timeout', 'error', 'stopped'),
            timeout=900)
        ck.report('debug-resume-finish',
                  bool(term) and dbg_status(pg) == 'finished',
                  f'status={dbg_status(pg)} '
                  f'detail={dbg_text(pg, "debug-detail")}')

        # Restart: entry pause must land again at the reset vector.
        pg.locator('[data-testid=debug-restart]').first.click()
        paused2 = wait_status(pg, 'paused', timeout=900)
        loc2 = dbg_text(pg, 'debug-location')
        ck.report('debug-restart-entry',
                  bool(paused2)
                  and loc_is(loc2, '0x80000000', 'start.S', 8), loc2)

        # Mid-run halt: resume and hit Halt while running. The
        # harness's resume sequence (abstract-idle poll + resumereq
        # for both harts) leaves a real running window; retry once
        # via restart if the program finishes first.
        halted = False
        for attempt in range(2):
            if dbg_status(pg) != 'paused':
                pg.locator('[data-testid=debug-restart]').first.click()
                if not wait_status(pg, 'paused', timeout=900):
                    break
            pg.locator('[data-testid=debug-resume]').first.click()
            if not wait_status(pg, 'running', timeout=120):
                continue
            hb = pg.locator('[data-testid=debug-halt]')
            if hb.count() and hb.first.is_enabled():
                hb.first.click()
            if wait_status(pg, 'paused', timeout=600):
                halted = True
                break
            if dbg_status(pg) == 'finished':
                continue
        ck.report('debug-halt', halted,
                  f'status={dbg_status(pg)} '
                  f'loc={dbg_text(pg, "debug-location")}')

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
