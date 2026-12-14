#!/usr/bin/env python3
"""Regression: Trace TAB (MessageWindow) - path tracing between signals.

Shares the :18090 instance + kind-stamped cva6 KDB with
check_driverkind.py (same /tmp/wtest-kind dirs).

Ground truth (from the KDB graph, see gt_trace.py / gt_allpaths.py):
  - comb path work@alu.fu_data_i -> operand_a -> operand_a_bitmanip ->
    work@alu.adder_in_a; ALL-paths count = 3
  - flop pair work@csr_regfile.CVA6Cfg -> work@csr_regfile.mcause_q:
    blocked at 1 stage (boundary hit mcause_q), found at 2 stages
  - loop pair work@axi_adapter.outstanding_aw_cnt_d -> ..._cnt_q at
    2 stages: path found AND the cnt_d combinational self-loop reported
"""
import os
import re
import subprocess
import sys
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import start_browser

PORT = "18090"
KIND_KDB_SRC = "/Local/chenpeng/rebuild/out/cva6_kind.kdb"


def http_ok(url):
    try:
        with urllib.request.urlopen(url, timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


def ssh(cmd, timeout=120):
    return subprocess.run(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "whss5", cmd],
                          capture_output=True, text=True, timeout=timeout)


def ensure_setup():
    if http_ok(f"http://127.0.0.1:{PORT}/health"):
        return
    r = ssh("ls /Local/chenpeng/what-data/bin/what-server 2>/dev/null; "
            "ls /Local/chenpeng/what/server/target/release/what-server 2>/dev/null; "
            "which what-server 2>/dev/null; ls /tmp/wtest-kind/kdb/ 2>/dev/null")
    print("server binary probe:", r.stdout.strip().replace("\n", " | "))
    ssh("mkdir -p /tmp/wtest-kind/kdb /tmp/wtest-kind/waves && "
        f"cp {KIND_KDB_SRC} /tmp/wtest-kind/kdb/cva6.kdb && "
        "cp /Local/chenpeng/what-data/waves/cva6.fst /tmp/wtest-kind/waves/ 2>/dev/null; true")
    ssh("fuser -k 18090/tcp 2>/dev/null; sleep 1; "
        "setsid nohup /Local/chenpeng/what/server/target/release/what-server "
        "--host 127.0.0.1 --port 18090 --kdb-dir /tmp/wtest-kind/kdb "
        "--wave-dir /tmp/wtest-kind/waves --web-dir /Local/chenpeng/what/web-client/dist "
        "> /tmp/what-18090.log 2>&1 < /dev/null & sleep 2; curl -s http://127.0.0.1:18090/health || true")
    subprocess.Popen(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "-N",
                      "-L", f"{PORT}:127.0.0.1:{PORT}", "whss5"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(15):
        if http_ok(f"http://127.0.0.1:{PORT}/health"):
            return
        time.sleep(1)
    raise RuntimeError("kind/trace server :18090 did not come up")


def dismiss_stray_dialogs(pg):
    for _ in range(3):
        if pg.locator('.dialog-overlay').count() == 0:
            return
        cancel = pg.locator('.dialog').get_by_role('button', name='Cancel', exact=True)
        if cancel.count() > 0:
            cancel.first.click()
        else:
            pg.keyboard.press('Escape')
        pg.wait_for_timeout(400)


def open_trace_tab(pg):
    tab = pg.get_by_text(re.compile(r'^Trace \(\d+\)$'))
    tab.first.click()
    pg.wait_for_selector('input[placeholder="work@top.module.signal_a"]', timeout=5000)


def set_selects(pg, stages=None, mode=None):
    """The stages select is the <select> right before the mode select."""
    if mode is not None:
        pg.locator('select:has(option[value="all"])').select_option(mode)
    if stages is not None:
        idx = pg.evaluate("""() => {
          const sels = [...document.querySelectorAll('select')];
          const mi = sels.findIndex(s => [...s.options].some(o => o.value === 'all'));
          return mi - 1;
        }""")
        pg.locator('select').nth(idx).select_option(str(stages))


def run_trace(pg, frm, to, stages=None, mode=None):
    open_trace_tab(pg)
    pg.locator('input[placeholder="work@top.module.signal_a"]').fill(frm)
    pg.locator('input[placeholder="work@top.module.signal_b"]').fill(to)
    set_selects(pg, stages=stages, mode=mode)
    pg.get_by_role('button', name='Trace', exact=True).click()
    pg.wait_for_timeout(1200)


def delete_group(pg, frm_part, to_part):
    x = pg.locator('xpath=//span[contains(.,"%s") and contains(.,"%s")]/following-sibling::span[text()="×"]'
                   % (frm_part, to_part))
    x.first.click()
    pg.wait_for_timeout(400)


def main():
    ensure_setup()
    harness2.URL = f"http://127.0.0.1:{PORT}/"
    ck = harness2.Checker("tracepath")
    pw, b, pg = start_browser(ck)
    try:
        harness2.connect(pg, port=PORT)
        harness2.load_kdb(pg, "cva6")
        dismiss_stray_dialogs(pg)

        # 1. the File menu no longer offers a trace dialog
        pg.get_by_text('File', exact=True).first.click()
        pg.wait_for_selector('.menu-dropdown', timeout=5000)
        ck.report("no-menu-item", pg.get_by_text('Trace Path...', exact=True).count() == 0,
                  "File menu must not contain 'Trace Path...'")
        pg.keyboard.press('Escape')
        pg.wait_for_timeout(300)

        # 2. Trace tab opens with the form
        open_trace_tab(pg)
        ck.report("tab-form",
                  pg.locator('input[placeholder="work@top.module.signal_b"]').count() == 1
                  and pg.get_by_role('button', name='Trace', exact=True).count() >= 1,
                  "From/To fields + Trace button present")

        # 2b. all seven MessageWindow tabs fit the left column's width
        # (regression: adding the Trace tab overflowed the default
        # 300+250 panel widths; defaults are now 380+320)
        cont = pg.locator('.left-side-container').bounding_box()
        worst = 0.0
        for label in ['Messages', 'Bookmarks', 'Wavemarks', 'Search',
                      'Drivers', 'Loads', 'Trace']:
            el = pg.get_by_text(re.compile(r'^%s \(\d+\)$' % label))
            if el.count() == 0:
                worst = 1e9
                break
            bb = el.first.bounding_box()
            worst = max(worst, bb['x'] + bb['width'] - (cont['x'] + cont['width']))
        # flex compression would clip label text instead of overflowing;
        # catch that too via scrollWidth vs clientWidth on each tab
        clipped = pg.evaluate("""() => {
          const tabs = [...document.querySelectorAll('div')]
            .filter(d => /^(Messages|Bookmarks|Wavemarks|Search|Drivers|Loads|Trace) \\(\\d+\\)$/.test(d.textContent.trim()));
          return tabs.some(d => d.scrollWidth > d.clientWidth + 1);
        }""")
        ck.report("tabs-fit", worst <= 1.0 and not clipped,
                  f"worst tab overflow: {worst:.0f}px, label clipped: {clipped}")

        # 3. shortest comb path as a tree
        run_trace(pg, 'work@alu.fu_data_i', 'work@alu.adder_in_a', stages=1, mode='shortest')
        body = pg.locator('body').inner_text()
        ck.report("shortest-tree",
                  'Path found' in body and 'operand_a_bitmanip' in body and 'adder_in_a' in body,
                  "chain fu_data_i -> ... -> adder_in_a rendered")
        delete_group(pg, 'fu_data_i', 'adder_in_a')

        # 4. all-paths: exactly 3 paths through the ALU cone
        run_trace(pg, 'work@alu.fu_data_i', 'work@alu.adder_in_a', stages=1, mode='all')
        body = pg.locator('body').inner_text()
        ck.report("all-paths-3", '3 paths' in body and '×3' in body,
                  "summary '3 paths' + trie badge x3")
        delete_group(pg, 'fu_data_i', 'adder_in_a')

        # 5. flop-blocked at 1 stage
        run_trace(pg, 'work@csr_regfile.CVA6Cfg', 'work@csr_regfile.mcause_q', stages=1, mode='shortest')
        body = pg.locator('body').inner_text()
        ck.report("flop-blocked",
                  'No path within the stage limit' in body and 'Blocked at these flops' in body
                  and 'mcause_q' in body,
                  "not found + boundary hit mcause_q")
        delete_group(pg, 'CVA6Cfg', 'mcause_q')

        # 6. flop pair at 2 stages: found with a crossing (kept for case 8)
        run_trace(pg, 'work@csr_regfile.CVA6Cfg', 'work@csr_regfile.mcause_q', stages=2, mode='shortest')
        body = pg.locator('body').inner_text()
        ck.report("flop-crossed", 'Path found' in body and 'flop crossings' in body,
                  "found at 2 stages, 1 flop crossing")

        # 7. loop pair (all-paths): path + loop section
        run_trace(pg, 'work@axi_adapter.outstanding_aw_cnt_d',
                  'work@axi_adapter.outstanding_aw_cnt_q', stages=2, mode='all')
        body = pg.locator('body').inner_text()
        ck.report("loop-reported",
                  'Combinational loops in the explored cone' in body
                  and 'outstanding_aw_cnt_d' in body,
                  "self-loop listed on the tree")
        delete_group(pg, 'outstanding_aw_cnt_d', 'outstanding_aw_cnt_q')

        # 8. right-click a signal in the source editor -> Add to Trace To
        # Double-click the mcause_q trie node: source jumps to :2778.
        row = pg.locator('div[title="Double-click to jump to the assignment"]') \
            .filter(has_text='mcause_q')
        row.first.dblclick()
        for _ in range(20):
            n = pg.evaluate("""() => [...document.querySelectorAll('.view-line')]
                .filter(e => e.textContent.includes('mcause_q')).length""")
            if n > 0:
                break
            pg.wait_for_timeout(500)
        # Monaco renders the (untokenized) line as one span; compute the
        # word's click point from monospace geometry.
        pt = pg.evaluate("""() => {
          const l = [...document.querySelectorAll('.view-line')]
            .find(e => e.textContent.includes('mcause_q'));
          const span = l.querySelector('span');
          const r = span.getBoundingClientRect();
          const charW = r.width / span.textContent.length;
          return {x: r.x + (span.textContent.indexOf('mcause_q') + 4) * charW,
                  y: r.y + r.height / 2};
        }""")
        pg.mouse.click(pt['x'], pt['y'], button='right')
        item = pg.locator('.monaco-menu .action-item').filter(has_text='Add to Trace To')
        for _ in range(10):
            if item.count() >= 1:
                break
            pg.wait_for_timeout(500)
        ck.report("ctx-menu-item", item.count() >= 1, "Monaco menu offers 'Add to Trace To'")
        if item.count() >= 1:
            item.first.click()
            pg.wait_for_timeout(800)
            to_val = pg.locator('input[placeholder="work@top.module.signal_b"]').input_value()
            ck.report("ctx-fills-to", 'mcause_q' in to_val,
                      f"To field = {to_val!r}")
        else:
            ck.report("ctx-fills-to", False, "menu item missing")

        # 9. delete the remaining tree
        delete_group(pg, 'CVA6Cfg', 'mcause_q')
        tab_text = pg.get_by_text(re.compile(r'^Trace \(\d+\)$')).first.inner_text()
        ck.report("tree-deleted", tab_text.strip() == 'Trace (0)',
                  f"tab label back to {tab_text.strip()!r}")
    finally:
        ck.summary()
        b.close()
        pw.stop()


if __name__ == "__main__":
    main()
