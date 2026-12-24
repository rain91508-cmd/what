"""Shared flow helpers for the Verilator-backed demo checkers.

The cv32e40p-hello, ibex-hello and veer-eh2-hello demos share the
same browser flow: import a packed project tree, run the Makefile
from the Shell tab, inspect the KDB hierarchy and waveform, and
exercise the browser Debug session.  These helpers keep the
per-project checkers small and consistent with check_picodemo.py
and check_e203.py.
"""
import os
import sys
import time
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_reopen import ensure_wave_tab
from check_shell import show_shell_tab, term_text, type_line, wait_shell_idle
from check_bp_source import open_source, gutter_click, bp_marker, bp_row
from check_ditdah_debug import dbg_status, dbg_text, wait_status


def opfs_read(pg, proj, rel, tail=False):
    return pg.evaluate(
        """async ([rel, tail]) => {
          try {
            const root = await navigator.storage.getDirectory();
            let dir = await root.getDirectoryHandle('projects');
            dir = await dir.getDirectoryHandle('PROJNAME');
            const parts = rel.split('/');
            for (let i = 0; i < parts.length - 1; i++)
              dir = await dir.getDirectoryHandle(parts[i]);
            const fh = await dir.getFileHandle(parts[parts.length - 1]);
            const f = await fh.getFile();
            const from = tail ? Math.max(0, f.size - 800000) : 0;
            return { size: f.size,
                     text: await f.slice(from, from + 800000).text() };
          } catch { return null; }
        }""".replace('PROJNAME', proj),
        [rel, tail],
    )


def opfs_wait(pg, proj, rel, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        got = opfs_read(pg, proj, rel)
        if got:
            return got
        time.sleep(0.5)
    return None


def opfs_contains(pg, proj, rel, needle):
    return pg.evaluate(
        """async ([rel, needle]) => {
          try {
            const root = await navigator.storage.getDirectory();
            let dir = await root.getDirectoryHandle('projects');
            dir = await dir.getDirectoryHandle('PROJNAME');
            const parts = rel.split('/');
            for (let i = 0; i < parts.length - 1; i++)
              dir = await dir.getDirectoryHandle(parts[i]);
            const fh = await dir.getFileHandle(parts[parts.length - 1]);
            const f = await fh.getFile();
            const chunk = 1 << 20;
            for (let off = 0; off < f.size; off += chunk) {
              const text = await f.slice(off, off + chunk + needle.length).text();
              if (text.includes(needle)) return true;
            }
            return false;
          } catch { return false; }
        }""".replace('PROJNAME', proj),
        [rel, needle],
    )


def term_has(pg, needle, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        if needle in term_text(pg):
            return True
        time.sleep(0.4)
    return False


def import_project(pg, proj, zip_path):
    menu(pg, 'Import Project...', bar='Project')
    pg.wait_for_timeout(600)
    pg.locator("input[type=file][accept='.zip']").first.set_input_files(zip_path)
    return bool(wait_for(lambda: proj in pg.content(), 30))


def hierarchy_titles(pg):
    return pg.evaluate("""() => [...document.querySelectorAll(
        '.design-browser-panel span[title]')].map(e => e.getAttribute('title'))""")


def show_hierarchy(pg, candidates):
    """Click the Hierarchy tab and return the first matching title."""
    for _ in range(15):
        titles = hierarchy_titles(pg)
        for want in candidates:
            if want in titles:
                return want
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.design-browser-panel button')]
            .find(x => x.textContent.trim() === 'Hierarchy');
          if (b) b.click();
        }""")
        pg.wait_for_timeout(800)
    return None


def add_clk_wave(pg, node_title):
    """Open the wave tab, select node_title and add its clk signal."""
    ensure_wave_tab(pg)
    pg.wait_for_timeout(1500)
    node = pg.evaluate("""(title) => {
      const el = document.querySelector(`span[title="${title}"]`);
      if (!el) return null;
      el.scrollIntoView();
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""", node_title)
    if node:
        pg.mouse.click(node['x'], node['y'])
        pg.wait_for_timeout(1200)
    filt = pg.locator('.signal-panel input').first
    if filt.count():
        filt.fill('clk')
        pg.wait_for_timeout(800)
    added = False
    for _ in range(25):
        row = pg.locator('.signal-panel [data-signal-global-id]').filter(
            has_text='clk').first
        if row.count() == 0:
            pg.wait_for_timeout(1000)
            continue
        row.dblclick()
        pg.wait_for_timeout(1500)
        dlg = pg.evaluate("""() => {
          const d = document.querySelector('.dialog');
          return d ? (d.innerText || '') : '';
        }""")
        if 'No Waveform Loaded' in dlg:
            pg.evaluate("""() => {
              const b = [...document.querySelectorAll('.dialog button')]
                .find(x => (x.innerText || '').trim() === 'Cancel');
              if (b) b.click();
            }""")
            pg.wait_for_timeout(2000)
            continue
        if 'Select Server Signal' in dlg:
            pg.evaluate("""() => {
              const d = document.querySelector('.dialog');
              const rows = [...d.querySelectorAll('.dialog-body div')]
                .filter(x => x.style.cursor === 'pointer' && x.textContent.trim());
              if (rows.length) rows[0].click();
            }""")
            pg.wait_for_timeout(500)
        pg.evaluate("""() => {
          const d = document.querySelector('.dialog');
          if (!d) return;
          const b = [...d.querySelectorAll('button')]
            .find(x => ['Confirm', 'OK'].includes((x.innerText || '').trim()));
          if (b && !b.disabled) b.click();
        }""")
        pg.wait_for_timeout(1000)
        names = pg.evaluate("""() =>
          [...document.querySelectorAll('.waveform-signal-name')]
            .map(e => e.textContent)""")
        if any('clk' in (n or '') for n in names):
            added = True
            break
    val = None
    if added:
        box = pg.locator('canvas.waveform-canvas').first.bounding_box()
        if box:
            pg.mouse.click(box['x'] + box['width'] / 2,
                           box['y'] + box['height'] / 2)
            pg.wait_for_timeout(1500)
            val = pg.evaluate("""() => {
              const names = [...document.querySelectorAll('.waveform-signal-name')];
              const vals = [...document.querySelectorAll('.waveform-signal-value')];
              const i = names.findIndex(e => (e.textContent || '').includes('clk'));
              return i >= 0 && vals[i] ? vals[i].textContent : null;
            }""")
    return added, val


def export_has_makefile(pg):
    with pg.expect_download(timeout=20000) as dl:
        menu(pg, 'Export Project...', bar='Project')
    names = zipfile.ZipFile(dl.value.path()).namelist()
    return 'Makefile' in names, names


def run_demo_gate(ck, pg, proj, zip_path, expected_hello, done_marker,
                  hierarchy_candidates, makefile_marker,
                  build_timeout=900, sim_timeout=600,
                  firmware_path='build/firmware.hex', wave_node=None):
    ck.report('project-imported', import_project(pg, proj, zip_path))
    mk = opfs_wait(pg, proj, 'Makefile')
    ck.report('makefile-at-root',
              bool(mk) and makefile_marker in (mk['text'] or ''),
              'root Makefile restored by import')
    show_shell_tab(pg)
    type_line(pg, 'make')
    fw = opfs_wait(pg, proj, firmware_path, timeout=build_timeout)
    ck.report('make-builds', bool(fw), 'make ran the full chain')
    kdb = opfs_wait(pg, proj, 'build/design.kdb')
    wasm = opfs_wait(pg, proj, 'build/sim.wasm')
    ck.report('artifacts-exist', bool(fw and kdb and wasm),
              f"fw={bool(fw)} kdb={bool(kdb)} wasm={bool(wasm)}")
    wait_shell_idle(pg, timeout=300)

    type_line(pg, 'make sim')
    hello = term_has(pg, expected_hello, sim_timeout)
    done = term_has(pg, done_marker, 30)
    ck.report('hello-runs', hello and done,
              f'hello={hello} done={done}')

    title = show_hierarchy(pg, hierarchy_candidates)
    ck.report('kdb-hierarchy', bool(title),
              f'{title or hierarchy_candidates[0]} in the tree')

    added, val = add_clk_wave(pg, wave_node or title or hierarchy_candidates[0])
    ck.report('wave-clk-added', added, 'clk in the wave tab')
    ck.report('wave-has-data', val in ('0', '1', '0x0', '0x1'),
              f'clk at cursor: {val}')

    ok, names = export_has_makefile(pg)
    ck.report('export-carries-makefile', ok, ', '.join(names))


def bottom_tab(pg, name, pane_testid):
    pane = pg.locator(f'[data-testid={pane_testid}]')
    if pane.count() == 0 or not pane.first.is_visible():
        tab = pg.get_by_role('button', name=name)
        if tab.count():
            tab.first.click()
            pg.wait_for_timeout(800)


def wait_debug_paused(pg, timeout):
    return bool(wait_status(pg, 'paused', timeout=timeout))


def run_debug_gate(ck, pg, proj, zip_path, src_path, line, expected_addr,
                   entry_substr, hit_substr, expected_hello,
                   compile_timeout=900, debug_timeout=1800):
    ck.report('project-imported', import_project(pg, proj, zip_path))
    ck.report('source-tab-open', open_source(pg, src_path), src_path)
    clicked = gutter_click(pg, src_path, line)
    marked = wait_for(
        lambda: any('what-bp-enabled' in m for m in bp_marker(pg, src_path)),
        timeout=30)
    ck.report('bp-set', bool(clicked) and bool(marked),
              f'clicked={clicked} marker={marked}')

    compile_btn = pg.locator('button[title=Compile]').first
    ck.report('compile-enabled',
              bool(wait_for(lambda: compile_btn.count() > 0
                            and not compile_btn.is_disabled(),
                            timeout=60, poll=1)))
    compile_btn.click()
    debug_btn = pg.locator('button[title=Debug]').first
    ck.report('compile-finished',
              bool(wait_for(lambda: debug_btn.count() > 0
                            and not debug_btn.is_disabled(),
                            timeout=compile_timeout, poll=2)))
    debug_btn.click()
    t0 = time.time()
    paused = wait_debug_paused(pg, debug_timeout)
    ck.report('debug-entry-pause', paused,
              f'status={dbg_status(pg)} after {int(time.time()-t0)}s')
    loc = dbg_text(pg, 'debug-location')
    ck.report('debug-entry-location', entry_substr in loc, loc)
    ck.say('debug-state:', dbg_text(pg, 'debug-state'),
           '| detail:', dbg_text(pg, 'debug-detail'))
    if not paused:
        return

    bottom_tab(pg, 'Breakpoints', 'debug-bottom-pane-breakpoints')
    row = None
    for _ in range(30):
        row = bp_row(pg, f'{src_path}:{line}')
        if row:
            break
        pg.wait_for_timeout(1000)
    addr_ok = bool(row) and (row.get('text') or '').replace('0x', '').replace(' ', '')
    ck.report('bp-resolved',
              bool(row) and row['status'] == 'resolved'
              and expected_addr.lower() in (row.get('text') or '').lower(),
              str(row))

    bottom_tab(pg, 'Registers', 'debug-bottom-pane-registers')
    vals = {}
    for r in (0, 1, 2, 5, 31):
        el = pg.locator(f'[data-testid=debug-reg-value-x{r}]')
        vals[r] = (el.first.text_content() or '').strip() if el.count() else '<missing>'
    ck.say('entry regs:', vals)
    ck.report('debug-regs-read',
              vals.get(0, '').replace('0x', '').strip('0') == ''
              and vals.get(1) != '<missing>' and vals.get(2) != '<missing>',
              str(vals))

    # Single step from the entry pause: the PC must advance.
    pc0 = dbg_text(pg, 'debug-pc')
    pg.locator('[data-testid=debug-step]').first.click()
    okstep = wait_for(
        lambda: dbg_status(pg) == 'paused'
        and dbg_text(pg, 'debug-pc') not in ('', '—', pc0),
        timeout=300, poll=1)
    ck.report('debug-step', bool(okstep),
              f'pc {pc0} -> {dbg_text(pg, "debug-pc")} '
              f'loc={dbg_text(pg, "debug-location")}')

    def resume_and_wait(timeout=600):
        rbtn = pg.locator('[data-testid=debug-resume]').first
        if not wait_for(lambda: rbtn.count() > 0 and rbtn.is_enabled(),
                        timeout=180, poll=1):
            return None
        rbtn.click()
        wait_for(lambda: dbg_status(pg) != 'paused', timeout=120, poll=1)
        wait_status(pg, ('paused', 'finished', 'trapped', 'timeout',
                         'error', 'stopped'), timeout=timeout)
        return dbg_status(pg)

    st = resume_and_wait()
    bottom_tab(pg, 'Breakpoints', 'debug-bottom-pane-breakpoints')
    row = None
    for _ in range(30):
        row = bp_row(pg, f'{src_path}:{line}')
        if row:
            break
        pg.wait_for_timeout(1000)
    loc = dbg_text(pg, 'debug-location')
    ck.report('bp-hit', st == 'paused' and bool(row)
              and row['hit'] == 'true' and hit_substr in loc,
              f'status={st} row={row} loc={loc}')

    # Step off the breakpoint: the instruction at the hit PC executes
    # once and the pause moves to the next PC (no immediate re-hit).
    bottom_tab(pg, 'Registers', 'debug-bottom-pane-registers')
    pc_hit = dbg_text(pg, 'debug-pc')
    pg.locator('[data-testid=debug-step]').first.click()
    okstep2 = wait_for(
        lambda: dbg_status(pg) == 'paused'
        and dbg_text(pg, 'debug-pc') not in ('', '—', pc_hit),
        timeout=300, poll=1)
    ck.report('debug-step-off-bp', bool(okstep2),
              f'pc {pc_hit} -> {dbg_text(pg, "debug-pc")} '
              f'loc={dbg_text(pg, "debug-location")}')

    st = resume_and_wait()
    ck.report('debug-resume-finish', st == 'finished',
              f'status={st} detail={dbg_text(pg, "debug-detail")}')
    ck.report('debug-uart-output', expected_hello in pg.content(),
              expected_hello)

    pg.locator('[data-testid=debug-restart]').first.click()
    paused2 = wait_debug_paused(pg, 900)
    loc2 = dbg_text(pg, 'debug-location')
    ck.report('debug-restart-entry', paused2 and entry_substr in loc2,
              f'{loc2}')

    stop = pg.locator('[data-testid=debug-stop]')
    if stop.count() and stop.first.is_enabled():
        stop.first.click()
        pg.wait_for_timeout(1500)


def run_gate_gate(ck, pg, proj, zip_path, expected_hello, done_marker,
                  top_module, build_timeout=900, synth_timeout=2400,
                  gate_timeout=3600, firmware_path='build/firmware.hex'):
    ck.report('project-imported', import_project(pg, proj, zip_path))
    show_shell_tab(pg)
    type_line(pg, 'make')
    fw = opfs_wait(pg, proj, firmware_path, timeout=build_timeout)
    ck.report('make-builds', bool(fw), 'functional chain (firmware)')

    type_line(pg, 'make synth-gates')
    net = None
    t_end = time.time() + synth_timeout
    while time.time() < t_end:
        net = opfs_wait(pg, proj, 'build/synth-gates.v', timeout=5)
        if net:
            break
        if 'Failed to fetch dynamically imported module' in term_text(pg):
            break
        time.sleep(10)
    ck.report('synth-gates-netlist', bool(net),
              f"netlist size={(net or {}).get('size')}")
    ck.report('netlist-has-top',
              bool(net) and opfs_contains(pg, proj, 'build/synth-gates.v',
                                          f'module {top_module}'),
              'netlist carries the gate top')

    type_line(pg, 'make compile-gates')
    gv = opfs_wait(pg, proj, 'build/gates.vvp', timeout=1200)
    gk = opfs_wait(pg, proj, 'build/gates.kdb', timeout=60)
    ck.report('compile-gates-artifacts', bool(gv and gk),
              f"gates.vvp={bool(gv)} gates.kdb={bool(gk)}")

    type_line(pg, 'make sim-gates')
    hello = term_has(pg, expected_hello, gate_timeout)
    done = term_has(pg, done_marker, 30)
    ck.report('gates-hello-runs', hello and done,
              f'hello={hello} done={done}')
