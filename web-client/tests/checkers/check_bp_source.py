#!/usr/bin/env python3
"""WHAT source-tab breakpoint gate (2026-12-18).

User-found issue: breakpoints could not be set on an opened
ASSEMBLY source tab at all. Root cause: monacoLanguageFor had
no mapping for .s/.asm (fell back to 'plaintext') and
ProjectSourceWindow's gutter handler only toggled breakpoints
for languages 'c'/'cpp', so clicks on an assembly tab fell
through to the Verilog signal-expansion path and vanished.

This checker drives the ditdah-a1-hello project (which ships
both assembly runtime sources and the C test program):
  1. Open include/firmware/runtime/start.S (assembly): the tab
     reports data-language 'asm'; a gutter click on line 8
     (csrr t0, mhartid, a DWARF-mapped line) creates an enabled
     breakpoint: red glyph decoration + persisted in
     what-state.json.
  2. Same for include/firmware/tests/console.c line 60 (the
     spinlock acquire): language 'c', breakpoint created.
  3. Toggling start.S:8 again removes it; re-add it.
  4. Full make + Debug session: at the entry pause both
     breakpoint rows report data-status 'resolved' with the
     DWARF addresses (start.S:8 -> 0x80000000, console.c:60 ->
     0x80000144), and the source-tab markers are 'enabled',
     not 'unresolved'.
  5. Resume: the entry-vector breakpoint (start.S:8) must
     HIT -- the session pauses again with the asm row
     reporting data-hit 'true' and the pause location at
     0x80000000. (The design has no trigger hardware; the
     project harness implements software breakpoints: EBREAK
     patch + dcsr.ebreakm, patched through the hart's own
     store path so the fetch actually sees it.)
  6. Continue: the console.c:60 acquire breakpoint hits.
  7. During-session arming: while paused at the acquire hit,
     set a third breakpoint (console.c:64, the spinlock
     release) from the Debug tab's OWN source-pane gutter
     (the pane that shows the pause location; switching to a
     project source tab unmounts the Debug window and ends
     the session -- pre-existing tab behavior, so the
     in-tab pane is the during-session path). Its row must
     resolve to 0x80000168.
  8. Continue loop to finished: the acquire breakpoint
     re-hits while the waiting hart retries the spinlock
     (expected -- every arrival halts, as with a hardware
     breakpoint), the release breakpoint hits too, and the
     program still completes (status 'finished', which the
     template only asserts after both hart lines are
     captured whole and the FIFO drains) -- proving the
     restore / step-over / re-patch sequence does not
     corrupt execution.
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, term_text, type_line, wait_shell_idle
from check_ditdah import opfs_read, opfs_wait
from check_ditdah_debug import dbg_status, dbg_text, wait_status, loc_is

from project_zip import project_zip
ZIP = project_zip("ditdah-a1-hello")
PROJ = 'ditdah-a1-hello'
ASM_PATH = 'include/firmware/runtime/start.S'
ASM_LINE = 8
ASM_ADDR = '0x80000000'
C_PATH = 'include/firmware/tests/console.c'
C_LINE = 60
C_ADDR = '0x80000144'
C2_LINE = 64
C2_ADDR = '0x80000168'


def show_files(pg):
    pg.evaluate("""() => {
      const b = [...document.querySelectorAll('button, [role=tab], div, span')]
        .find(e => (e.innerText || '').trim() === 'Files');
      if (b) b.click();
    }""")
    pg.wait_for_timeout(600)


def row_box(pg, path):
    return pg.evaluate("""(path) => {
      const el = document.querySelector(
        `.project-file-row[data-path="${path}"]`);
      if (!el) return null;
      el.scrollIntoView();
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""", path)


def open_source(pg, path):
    show_files(pg)
    # Expand folders until the file row renders. A folder click
    # TOGGLES expansion and 'include' starts expanded, so only
    # click a folder whose child row is not yet visible.
    parts = path.split('/')
    for i in range(1, len(parts)):
        folder = '/'.join(parts[:i])
        child = '/'.join(parts[:i + 1])
        if row_box(pg, path) or row_box(pg, child):
            continue
        fb = row_box(pg, folder)
        if fb:
            pg.mouse.click(fb['x'], fb['y'])
            pg.wait_for_timeout(400)
    box = row_box(pg, path)
    if not box:
        return False
    pg.mouse.dblclick(box['x'], box['y'])
    return bool(wait_for(
        lambda: pg.query_selector(
            f'.project-source-window[data-file="{path}"] .monaco-editor'),
        timeout=45))


def tab_language(pg, path):
    el = pg.query_selector(f'.project-source-window[data-file="{path}"]')
    return el.get_attribute('data-language') if el else None


def gutter_click(pg, path, line):
    """Click the line-number gutter of `line` in the tab for
    `path`, scrolling the editor until the line renders."""
    win = pg.locator(f'.project-source-window[data-file="{path}"]')
    ed = win.locator('.monaco-editor').first
    box = ed.bounding_box()
    if not box:
        return False
    pg.mouse.click(box['x'] + box['width'] / 2, box['y'] + 60)
    for _ in range(30):
        pt = pg.evaluate("""([path, line]) => {
          const win = document.querySelector(
            `.project-source-window[data-file="${path}"]`);
          if (!win) return null;
          const nums = [...win.querySelectorAll('.line-numbers')];
          const el = nums.find(e => e.textContent.trim() === String(line));
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""", [path, line])
        if pt:
            pg.mouse.click(pt['x'], pt['y'])
            pg.wait_for_timeout(600)
            return True
        pg.mouse.wheel(0, 240)
        pg.wait_for_timeout(250)
    return False


def bp_marker(pg, path):
    """Glyph classes present in the tab's glyph margin."""
    return pg.evaluate("""(path) => {
      const win = document.querySelector(
        `.project-source-window[data-file="${path}"]`);
      if (!win) return [];
      return [...win.querySelectorAll(
        '.what-bp-enabled, .what-bp-disabled, .what-bp-unresolved')]
        .map(e => e.className);
    }""", path)


def state_breakpoints(pg):
    got = opfs_read(pg, 'what-state.json')
    if not got:
        return []
    try:
        doc = json.loads(got['text'])
    except Exception:
        return []
    out = []

    def walk(o):
        if isinstance(o, dict):
            if isinstance(o.get('file'), str) and isinstance(o.get('line'), int):
                out.append(o)
            for v in o.values():
                walk(v)
        elif isinstance(o, list):
            for v in o:
                walk(v)
    walk(doc)
    return out


def has_bp(pg, path, line):
    return any(b.get('file') == path and b.get('line') == line
               and b.get('enabled') is True
               for b in state_breakpoints(pg))


def bp_row(pg, bp_id):
    el = pg.locator(f'[data-testid=debug-breakpoint-row][data-bp-id="{bp_id}"]')
    if el.count() == 0:
        return None
    return {
        'status': el.first.get_attribute('data-status'),
        'hit': el.first.get_attribute('data-hit'),
        'text': (el.first.text_content() or '').strip(),
    }


def debug_gutter_click(pg, line):
    """Click the line-number gutter of `line` in the Debug
    tab's own source pane (the ProjectSourceWindow instance
    showing the pause location's file)."""
    for _ in range(30):
        pt = pg.evaluate("""(line) => {
          const view = document.querySelector(
            '[data-testid=debug-source-view]');
          if (!view) return null;
          const nums = [...view.querySelectorAll('.line-numbers')];
          const el = nums.find(
            e => e.textContent.trim() === String(line));
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""", line)
        if pt:
            pg.mouse.click(pt['x'], pt['y'])
            pg.wait_for_timeout(600)
            return True
        pg.mouse.wheel(0, 240)
        pg.wait_for_timeout(250)
    return False


def main():
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('bp-source')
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

        # 1. Assembly tab: language + gutter toggle.
        ck.report('asm-tab-open', open_source(pg, ASM_PATH), ASM_PATH)
        lang = tab_language(pg, ASM_PATH)
        ck.report('asm-language', lang == 'asm', f'data-language={lang}')
        clicked = gutter_click(pg, ASM_PATH, ASM_LINE)
        ok = wait_for(lambda: has_bp(pg, ASM_PATH, ASM_LINE), timeout=30)
        marks = bp_marker(pg, ASM_PATH)
        ck.report('asm-bp-set', bool(clicked) and bool(ok)
                  and any('what-bp-enabled' in m for m in marks),
                  f'clicked={clicked} state={ok} marks={marks}')

        # 2. C tab: same flow.
        ck.report('c-tab-open', open_source(pg, C_PATH), C_PATH)
        lang = tab_language(pg, C_PATH)
        ck.report('c-language', lang == 'c', f'data-language={lang}')
        clicked = gutter_click(pg, C_PATH, C_LINE)
        ok = wait_for(lambda: has_bp(pg, C_PATH, C_LINE), timeout=30)
        marks = bp_marker(pg, C_PATH)
        ck.report('c-bp-set', bool(clicked) and bool(ok)
                  and any('what-bp-enabled' in m for m in marks),
                  f'clicked={clicked} state={ok} marks={marks}')

        # 3. Toggle off and back on (assembly tab).
        open_source(pg, ASM_PATH)
        gutter_click(pg, ASM_PATH, ASM_LINE)
        off = wait_for(lambda: not has_bp(pg, ASM_PATH, ASM_LINE),
                       timeout=30)
        gutter_click(pg, ASM_PATH, ASM_LINE)
        on = wait_for(lambda: has_bp(pg, ASM_PATH, ASM_LINE), timeout=30)
        ck.report('asm-bp-toggle', bool(off) and bool(on),
                  f'off={off} on={on}')

        # 4. Build + debug session: resolution at entry pause.
        show_shell_tab(pg)
        type_line(pg, 'verilator --version')
        warm = wait_for(lambda: 'Verilator' in term_text(pg),
                        timeout=600, poll=2)
        ck.report('toolchain-warm', bool(warm))
        type_line(pg, 'make')
        t0 = time.time()
        sim = None
        while time.time() - t0 < 2400:
            sim = opfs_read(pg, 'build/sim.wasm')
            if sim and opfs_read(pg, 'build/firmware64.hex'):
                break
            time.sleep(3)
        idle = wait_shell_idle(pg, timeout=600)
        ck.report('make-complete', bool(sim) and bool(idle),
                  f'after {int(time.time()-t0)}s')

        pg.locator('button[title=Debug]').first.click()
        paused = wait_status(pg, 'paused', timeout=3600)
        ck.report('debug-entry-pause', bool(paused),
                  f'status={dbg_status(pg)}')
        if not paused:
            ck.summary()
            return
        tab = pg.get_by_role('button', name='Breakpoints')
        if tab.count():
            tab.first.click()
            pg.wait_for_timeout(800)
        asm_id = f'{ASM_PATH}:{ASM_LINE}'
        c_id = f'{C_PATH}:{C_LINE}'
        ra = bp_row(pg, asm_id)
        rc = bp_row(pg, c_id)
        ck.report('bp-resolved-asm',
                  bool(ra) and ra['status'] == 'resolved'
                  and ASM_ADDR in ra['text'],
                  str(ra))
        ck.report('bp-resolved-c',
                  bool(rc) and rc['status'] == 'resolved'
                  and C_ADDR in rc['text'],
                  str(rc))
        marks = bp_marker(pg, ASM_PATH)
        ck.report('bp-marker-resolved',
                  any('what-bp-enabled' in m for m in marks)
                  and not any('what-bp-unresolved' in m for m in marks),
                  str(marks))

        # 5. Resume: the entry-vector breakpoint must hit.
        def resume_and_wait():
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
                        timeout=900)
            return dbg_status(pg)

        st = resume_and_wait()
        ra = bp_row(pg, asm_id)
        loc = dbg_text(pg, 'debug-location')
        ck.report('bp-hit-entry-vector',
                  st == 'paused' and bool(ra)
                  and ra['hit'] == 'true'
                  and loc_is(loc, ASM_ADDR, 'start.S', ASM_LINE),
                  f'status={st} row={ra} loc={loc}')

        # 6. Continue: the acquire breakpoint hits next.
        def continue_until(pred, max_resumes=60):
            """Resume until pred() holds at a pause, or the
            session finishes. Returns the final status."""
            st = dbg_status(pg)
            for _ in range(max_resumes):
                if st == 'finished' or pred():
                    return st
                if st != 'paused':
                    return st
                st = resume_and_wait()
            return st

        st = continue_until(lambda: bool(bp_row(pg, c_id))
                            and bp_row(pg, c_id)['hit'] == 'true')
        rc = bp_row(pg, c_id)
        ck.report('bp-hit-acquire',
                  bool(rc) and rc['hit'] == 'true',
                  f'status={st} row={rc}')

        # 7. Arm the release breakpoint during the session,
        #    while paused at the acquire hit, via the Debug
        #    tab's own source pane (which shows console.c at
        #    the pause location).
        view = pg.locator('[data-testid=debug-source-view]')
        ck.report('bp-debug-view-on-console-c',
                  view.count() > 0
                  and C_PATH in (view.first.get_attribute('data-file')
                                 or ''),
                  f"data-file={view.first.get_attribute('data-file') if view.count() else None}")
        clicked = debug_gutter_click(pg, C2_LINE)
        ok = wait_for(lambda: has_bp(pg, C_PATH, C2_LINE), timeout=30)
        c2_id = f'{C_PATH}:{C2_LINE}'
        r2 = None
        for _ in range(30):
            r2 = bp_row(pg, c2_id)
            if r2:
                break
            pg.wait_for_timeout(1000)
        ck.report('bp-armed-during-session',
                  bool(clicked) and bool(ok) and bool(r2)
                  and r2['status'] == 'resolved'
                  and C2_ADDR in r2['text'],
                  f'clicked={clicked} state={ok} row={r2}')

        # 8. Continue loop: acquire re-hits on spin retries,
        #    release hits, program completes.
        st = continue_until(
            lambda: bool(bp_row(pg, c2_id))
            and bp_row(pg, c2_id)['hit'] == 'true')
        r2 = bp_row(pg, c2_id)
        ck.report('bp-hit-release',
                  bool(r2) and r2['hit'] == 'true', f'row={r2}')
        st = continue_until(lambda: False)
        ck.report('bp-run-to-finish', st == 'finished',
                  f'status={st}')
        ck.summary()
    finally:
        try:
            browser.close()
            pw.stop()
        except Exception:
            pass


if __name__ == '__main__':
    main()
