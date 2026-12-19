#!/usr/bin/env python3
"""WHAT e203-hello Icarus DM-debug gate (2026-12-19).

Proves the README's full Icarus debug-contract claim for the
e203_hbirdv2 demo (host DM in a worker + dbg_vpi side module,
the wrapper owning soc_tb.cpu.cpuregs):

  import -> shell make -> source breakpoint on hello.c:57 set
  in the project tab -> Debug start pauses at the ELF entry
  (0x0, _start) -> breakpoint resolved -> registers read (x0=0,
  x2=0x20000 the wrapper-initialised stack pointer) -> register
  write x5 with readback -> FST-snapshot-on-halt armed ->
  single step advances the PC (disassembly base moves) ->
  watchpoint armed on the UART register 0x10000000 -> resume
  hits the watchpoint (first greeting character, data 0x48) ->
  resume hits the source breakpoint -> a non-empty FST
  snapshot with no note exists -> resume finishes -> restart
  pauses at the entry again -> mid-run halt pauses.

  The watchpoint target is the UART, not the DONE register:
  the client refuses 0x20000000 by design (a write there ends
  the program and can never pause), and its watchpoint notes
  name the UART as the proven MMIO target.

The breakpoint is set BEFORE the session starts and no project
source tab is touched mid-session (switching source tabs
unmounts the Debug window; known WHAT quirk, see ditdah).
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, type_line, wait_shell_idle
from check_e203 import opfs_read, opfs_wait
from check_ditdah_debug import dbg_status, dbg_text, wait_status, loc_is
from check_bp_source import open_source, gutter_click, bp_marker, bp_row

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "e203-hello.zip")
PROJ = 'e203-hello'
C_PATH = 'include/firmware/hello.c'
C_LINE = 57
BP_ID = f'{C_PATH}:{C_LINE}'
WP_ADDR = '0x10000000'
WP_DATA = '48'


def bottom_tab(pg, name, pane_testid):
    pane = pg.locator(f'[data-testid={pane_testid}]')
    if pane.count() == 0 or not pane.first.is_visible():
        tab = pg.get_by_role('button', name=name)
        if tab.count():
            tab.first.click()
            pg.wait_for_timeout(800)


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('e203-debug')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first \
            .set_input_files(ZIP)
        ck.report('project-imported',
                  bool(wait_for(lambda: PROJ in pg.content(), 30)))

        show_shell_tab(pg)
        type_line(pg, 'make')
        fw = opfs_wait(pg, 'build/firmware.hex', timeout=900)
        vv = opfs_wait(pg, 'build/sim.vvp', timeout=60)
        ck.report('make-builds', bool(fw and vv),
                  f'fw={bool(fw)} vvp={bool(vv)}')
        if not (fw and vv):
            ck.summary()
            return
        wait_shell_idle(pg, timeout=300)

        # Source breakpoint before the session (project tab).
        # The marker class is the evidence: check_bp_source's
        # has_bp reads ditdah's what-state.json, not this
        # project's, so it cannot see e203 breakpoints.
        ck.report('c-tab-open', open_source(pg, C_PATH), C_PATH)
        clicked = gutter_click(pg, C_PATH, C_LINE)
        ok = wait_for(
            lambda: any('what-bp-enabled' in m
                        for m in bp_marker(pg, C_PATH)),
            timeout=30)
        ck.report('bp-set', bool(clicked) and bool(ok),
                  f'clicked={clicked} marker={ok}')

        # ---- Debug session -----------------------------------
        pg.locator('button[title=Debug]').first.click()
        t0 = time.time()
        paused = wait_status(pg, 'paused', timeout=1800)
        ck.report('debug-entry-pause', bool(paused),
                  f'status={dbg_status(pg)} after '
                  f'{int(time.time()-t0)}s')
        loc = dbg_text(pg, 'debug-location')
        # The session's entry mode is 'breakpoint': the first
        # pause is the ELF entry 0x1136c (_start). The DWARF
        # line the host assigns to _start's first instruction
        # is hello.c:52 (tcc attribution), so accept the address
        # or the symbol, not a specific line.
        ck.report('debug-entry-pc',
                  '1136c' in loc or '_start' in loc, loc)
        ck.say('debug-state:', dbg_text(pg, 'debug-state'),
               '| detail:', dbg_text(pg, 'debug-detail'))
        if not paused:
            ck.summary()
            return
        entry_loc = loc

        # Breakpoint resolution at the entry pause.
        bottom_tab(pg, 'Breakpoints', 'debug-bottom-pane-breakpoints')
        row = None
        for _ in range(30):
            row = bp_row(pg, BP_ID)
            if row:
                break
            pg.wait_for_timeout(1000)
        ck.report('bp-resolved', bool(row)
                  and row['status'] == 'resolved', str(row))

        # Registers: x0 hardwired 0, x2 is the wrapper's stack
        # init (top of RAM), the rest present.
        bottom_tab(pg, 'Registers', 'debug-bottom-pane-registers')
        vals = {}
        for r in (0, 1, 2, 5, 31):
            el = pg.locator(f'[data-testid=debug-reg-value-x{r}]')
            vals[r] = (el.first.text_content() or '').strip() \
                if el.count() else '<missing>'
        ck.say('entry regs:', vals)
        ck.report('debug-regs-read',
                  vals.get(0, '').replace('0x', '').strip('0') == ''
                  and vals.get(2, '').replace('0x', '').lstrip('0')
                  == '20000'
                  and vals.get(1) != '<missing>',
                  str(vals))

        # Register write x5 = 0x11223344 with exact readback.
        pg.locator('[data-testid=debug-reg-value-x5]').first.click()
        inp = pg.locator('[data-testid=debug-reg-input-x5]')
        inp.first.fill('11223344')
        inp.first.press('Enter')
        res = pg.locator('[data-testid=debug-register-write-result]')
        okw = wait_for(
            lambda: res.count() > 0
            and res.first.get_attribute('data-ok') == 'true',
            timeout=120, poll=1)
        rb = res.first.get_attribute('data-readback') \
            if res.count() else None
        rg = res.first.get_attribute('data-reg') if res.count() else None
        ck.report('debug-reg-write', bool(okw) and rg == 'x5'
                  and (rb or '').replace('0x', '').lstrip('0')
                  == '11223344',
                  f'ok={okw} reg={rg} readback={rb}')

        # Arm the FST snapshot on halt (header checkbox).
        snap_box = pg.locator('[data-testid=debug-fst-snapshot]')
        if snap_box.count() and not snap_box.first.is_checked():
            snap_box.first.click()
            pg.wait_for_timeout(400)
        ck.report('fst-snapshot-armed',
                  bool(snap_box.count())
                  and snap_box.first.is_checked())

        # Single step: the disassembly window follows the PC,
        # so its base address must move off the entry. (The
        # location text cannot show this: tcc attributes all of
        # _start's prologue to hello.c:52.)
        base0 = dbg_text(pg, 'debug-disasm-base')
        pg.locator('[data-testid=debug-step]').first.click()
        okstep = wait_for(
            lambda: dbg_status(pg) == 'paused'
            and dbg_text(pg, 'debug-disasm-base') not in ('', base0),
            timeout=300, poll=1)
        ck.report('debug-step', bool(okstep),
                  f'base {base0} -> {dbg_text(pg, "debug-disasm-base")} '
                  f'loc={dbg_text(pg, "debug-location")}')

        # Arm the UART write watchpoint.
        bottom_tab(pg, 'Watchpoint', 'debug-bottom-pane-watchpoint')
        wpi = pg.locator('[data-testid=debug-watchpoint-address]')
        wpi.first.fill(WP_ADDR)
        pg.locator('[data-testid=debug-watchpoint-set]').first.click()
        wp_state = wait_for(
            lambda: '10000000' in dbg_text(pg, 'debug-watchpoint-state'),
            timeout=60, poll=1)
        ck.report('watchpoint-armed', bool(wp_state),
                  dbg_text(pg, 'debug-watchpoint-state'))

        def resume_and_wait(timeout=900):
            rbtn = pg.locator('[data-testid=debug-resume]').first
            if not wait_for(
                    lambda: rbtn.count() > 0 and rbtn.is_enabled(),
                    timeout=180, poll=1):
                return None
            rbtn.click()
            wait_for(lambda: dbg_status(pg) != 'paused',
                     timeout=120, poll=1)
            wait_status(pg, ('paused', 'finished', 'trapped',
                             'timeout', 'error', 'stopped'),
                        timeout=timeout)
            return dbg_status(pg)

        # Resume: the UART watchpoint hits on the first
        # greeting character ('H' = 0x48), inside puts_ on
        # hello.c:56 -- before the line-57 breakpoint.
        st = resume_and_wait()
        hit = pg.locator('[data-testid=debug-watchpoint-hit]')
        haddr = hit.first.get_attribute('data-address') \
            if hit.count() else None
        hdata = hit.first.get_attribute('data-data') \
            if hit.count() else None
        ck.report('watchpoint-hit', st == 'paused' and bool(haddr)
                  and haddr.replace('0x', '').lstrip('0') == '10000000'
                  and (hdata or '').replace('0x', '').lstrip('0')
                  == WP_DATA,
                  f'status={st} addr={haddr} data={hdata}')

        # Clear the watchpoint: it fires on every UART
        # character, so it must go before the run can reach
        # the line-57 breakpoint.
        clr = pg.locator('[data-testid=debug-watchpoint-clear]')
        if clr.count():
            clr.first.click()
            pg.wait_for_timeout(600)
        ck.report('watchpoint-cleared',
                  '10000000' not in dbg_text(
                      pg, 'debug-watchpoint-state'),
                  dbg_text(pg, 'debug-watchpoint-state'))

        # Resume: the hello.c:57 breakpoint hits. (The row only
        # renders while the Breakpoints pane is mounted.)
        st = resume_and_wait()
        bottom_tab(pg, 'Breakpoints', 'debug-bottom-pane-breakpoints')
        row = None
        for _ in range(30):
            row = bp_row(pg, BP_ID)
            if row:
                break
            pg.wait_for_timeout(1000)
        loc = dbg_text(pg, 'debug-location')
        ck.report('bp-hit', st == 'paused' and bool(row)
                  and row['hit'] == 'true',
                  f'status={st} row={row} loc={loc}')

        # The halts produced an FST snapshot.
        info = pg.locator('[data-testid=debug-fst-snapshot-info]')
        size = info.first.get_attribute('data-size-bytes') \
            if info.count() else None
        note = info.first.get_attribute('data-note') \
            if info.count() else None
        ck.report('fst-snapshot-on-halt',
                  bool(size) and int(size) > 0 and note == '',
                  f'size={size} note={note!r}')

        # Resume to completion.
        st = resume_and_wait()
        ck.report('debug-resume-finish', st == 'finished',
                  f'status={st} '
                  f'detail={dbg_text(pg, "debug-detail")}')

        # Restart: entry pause again.
        pg.locator('[data-testid=debug-restart]').first.click()
        paused2 = wait_status(pg, 'paused', timeout=900)
        loc2 = dbg_text(pg, 'debug-location')
        ck.report('debug-restart-entry',
                  bool(paused2) and loc2 == entry_loc,
                  f'{loc2} (entry was {entry_loc})')

        # Mid-run halt (the hello run is short; retry once via
        # restart if it finishes first, like check_ditdah_debug).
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
