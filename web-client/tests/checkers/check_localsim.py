#!/usr/bin/env python3
"""Regression: WHAT local Verilog simulation (phase2-spec §7).

Drives the full project flow in the real client against a scratch
server on whss5 :18099 serving the current dist:

  1. create project -> add smoke design -> Compile -> KDB loads,
     hierarchy renders, drivers.bin holds driver records;
  2. Simulate -> waveform registers (endTime 123), sim log shows the
     testbench's "final q=10";
  3. edit the design -> stale dot + changed-line highlight appear;
     a driver jump to the EDITED line falls back to the snapshot tab
     with the edited-location note, a jump to an untouched line lands
     in the live tab; re-simulate -> "final q=20", highlights clear;
  4. export -> close -> import restores the project intact; delete
     removes it;
  5. picorv32 single-file project compiles in-browser, hierarchy and
     driver records present.
"""
import json, os, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker, start_browser

PORT = "18099"
harness2.URL = f"http://127.0.0.1:{PORT}/"
ck = Checker("check_localsim")

COUNTER = """module counter(input wire clk, input wire rst, output reg [7:0] q);
  always @(posedge clk) begin
    if (rst) q <= 8'd0;
    else q <= q + 8'd1;
  end
endmodule
"""
COUNTER2 = COUNTER.replace("8'd1", "8'd2")
TB = """module tb;
  reg clk = 0, rst = 1;
  wire [7:0] q;
  counter dut(.clk(clk), .rst(rst), .q(q));
  always #5 clk = ~clk;
  initial begin
    $dumpfile("smoke.fst");
    $dumpvars(0, tb);
    #23 rst = 0;
    #100 $display("final q=%0d", q);
    $finish;
  end
endmodule
"""


def ssh(cmd):
    return subprocess.run(["ssh", "-F", os.path.expanduser("~/.ssh/config"), "whss5", cmd],
                          capture_output=True, text=True, timeout=120).stdout


def http_ok(url):
    import urllib.request
    try:
        with urllib.request.urlopen(url, timeout=5) as r:
            return r.status == 200
    except Exception:
        return False


def ensure_setup():
    if not http_ok(f"http://127.0.0.1:{PORT}/health"):
        ssh(f"mkdir -p /tmp/localsim/kdb /tmp/localsim/waves && "
            f"(setsid nohup /Local/chenpeng/what/server/target/release/what-server "
            f"--host 127.0.0.1 --port {PORT} --kdb-dir /tmp/localsim/kdb "
            f"--wave-dir /tmp/localsim/waves "
            f"--web-dir /Local/chenpeng/what/web-client/dist "
            f"> /tmp/localsim_server.log 2>&1 < /dev/null &); sleep 2")
        subprocess.run(["bash", "-c",
                        f"(setsid nohup ssh -F ~/.ssh/config -N -L {PORT}:127.0.0.1:{PORT} "
                        f"whss5 < /dev/null > /tmp/tunnel{PORT}.log 2>&1 &); sleep 3"],
                       capture_output=True)
    for _ in range(30):
        if http_ok(f"http://127.0.0.1:{PORT}/health"):
            return
        time.sleep(1)
    raise AssertionError("scratch server not up")


def click_text(pg, text, exact=True, timeout=10, scope=None):
    """Click the first visible element whose trimmed text matches.
    Scoped to .dialog by default for dialog buttons; menus use menu()."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        ok = pg.evaluate("""([text, exact, scope]) => {
          const root = scope ? document.querySelector(scope) : document;
          if (!root) return false;
          const els = [...root.querySelectorAll('button, div, span')];
          for (const el of els) {
            const t = (el.innerText || '').trim();
            if ((exact ? t === text : t.includes(text)) && el.offsetParent !== null
                && el.children.length <= 3) {
              el.click();
              return true;
            }
          }
          return false;
        }""", [text, exact, scope or ".dialog"])
        if ok:
            return True
        time.sleep(0.4)
    return False


def wait_for(fn, timeout=60, poll=0.5):
    deadline = time.time() + timeout
    while time.time() < deadline:
        v = fn()
        if v:
            return v
        time.sleep(poll)
    return None


def menu(pg, item, bar="File"):
    pg.evaluate("""(bar) => {
      const el = [...document.querySelectorAll('.menu-bar-item')]
        .find(e => (e.innerText || '').trim() === bar);
      if (el) el.click();
    }""", bar)
    time.sleep(0.5)
    deadline = time.time() + 8
    while time.time() < deadline:
        ok = pg.evaluate("""(item) => {
          const d = document.querySelector('.menu-dropdown');
          if (!d) return false;
          const el = [...d.querySelectorAll('.menu-dropdown-item')]
            .find(c => (c.innerText || '').trim() === item);
          if (!el) return false;
          el.click();
          return true;
        }""", item)
        if ok:
            return True
        time.sleep(0.4)
    return False


def show_message_tab(pg, kind):
    """Batch 2 #5 UI: the message views are real tabs again — click
    the strip tab when it is visible, else pick it from the overflow
    menu (which also brings it to the front)."""
    if kind in ("compile", "simulate"):
        btn_sel = f".message-tab-btn.sim-tab-{kind}"
        item_sel = f".message-tab-menu-item.sim-tab-{kind}"
    else:
        btn_sel = f".message-tab-btn[data-tab=\"{kind}\"]"
        item_sel = f".message-tab-menu-item[data-tab=\"{kind}\"]"
    clicked = pg.evaluate(
        f"() => {{ const b = document.querySelector('{btn_sel}'); "
        "if (b) { b.click(); return true; } return false; }")
    if not clicked:
        pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
        time.sleep(0.3)
        pg.evaluate(f"() => document.querySelector('{item_sel}')?.click()")
    time.sleep(0.3)


def sim_log_text(pg, kind):
    show_message_tab(pg, kind)
    return pg.evaluate(f"() => document.querySelector('.sim-log-{kind}')?.innerText || ''")


def drivers_bin_records(pg):
    return pg.evaluate("""async () => {
      const root = await navigator.storage.getDirectory();
      async function* walk(dir, depth) {
        for await (const [name, handle] of dir.entries()) {
          if (handle.kind === 'file') yield handle;
          else if (depth < 6) yield* walk(handle, depth + 1);
        }
      }
      let best = 0;
      for await (const h of walk(root, 0)) {
        if (h.name === 'drivers.bin') {
          const buf = await (await h.getFile()).arrayBuffer();
          best = Math.max(best, buf.byteLength / 14);
        }
      }
      return best;
    }""")


ensure_setup()
tmp = tempfile.mkdtemp(prefix="localsim-")
counter_p = os.path.join(tmp, "counter.v")
tb_p = os.path.join(tmp, "tb.v")
open(counter_p, "w").write(COUNTER)
open(tb_p, "w").write(TB)
pico_src = ssh("cat /Local/chenpeng/rebuild/picorv32/src/picorv32.v")
pico_p = os.path.join(tmp, "picorv32.v")
open(pico_p, "w").write(pico_src)
ck.say("picorv32.v bytes:", len(pico_src))

def paste_all(pg, text):
    """Replace the editor content with a real clipboard paste.

    Playwright's insert_text goes through CDP Input.insertText, which
    Monaco treats as typing: its auto-indent progressively re-indents
    every line (a staircase), corrupting the file text. A clipboard
    paste is inserted verbatim, like a user pasting code."""
    pg.keyboard.press("Control+a")
    how = pg.evaluate("""async (text) => {
      try { await navigator.clipboard.writeText(text); return 'clip'; }
      catch (e) { return 'err'; }
    }""", text)
    if how == "clip":
        pg.keyboard.press("Control+v")
    else:
        pg.keyboard.insert_text(text)
    time.sleep(0.5)
    return how


pw, b, pg = start_browser(ck)
try:
    harness2.connect(pg, port=PORT)
    try:
        pg.context.grant_permissions(["clipboard-read", "clipboard-write"],
                                     origin=f"http://127.0.0.1:{PORT}")
    except Exception as e:
        ck.say("clipboard grant:", e)
    # connect() leaves the KDB selection dialog open; dismiss it.
    pg.evaluate("""() => {
      const x = document.querySelector('.dialog .dialog-close');
      if (x) x.click();
    }""")
    time.sleep(0.6)

    # ---------- 1. create + compile ----------
    assert menu(pg, "New Project...", bar="Project"), "Project menu New Project"
    time.sleep(0.6)
    pg.locator(".dialog input").first.fill("simsmoke")
    click_text(pg, "Create")
    chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"), timeout=15)
    ck.report("project-mode-chip", bool(chip), "chip after create")
    # Fix 2: in project mode the external KDB toolbar button is greyed
    # out, and the Project menu hosts Compile/Close.
    greyed = pg.evaluate("""() => {
      const b = [...document.querySelectorAll('.tool-bar-button')]
        .find(x => (x.title || '').includes('KDB'));
      return b ? b.disabled : null;
    }""")
    ck.report("toolbar-greyed-in-project-mode", greyed is True,
              f"Open KDB toolbar button disabled={greyed}")
    stop_btn = pg.evaluate("""() => {
      const b = document.querySelector('.toolbar-stop-btn');
      return b ? {present: true, disabled: b.disabled} : {present: false};
    }""")
    ck.report("stop-btn-idle-disabled",
              bool(stop_btn and stop_btn.get("present") and stop_btn.get("disabled")),
              f"stop button present and disabled while idle: {stop_btn}")
    grouping = pg.evaluate("""() => {
      const btns = [...document.querySelectorAll('.tool-bar-button')];
      const idx = (cls) => btns.findIndex(b => b.classList.contains(cls));
      return {open: idx('toolbar-open-project-btn'), close: idx('toolbar-close-project-btn'),
              compile: idx('toolbar-compile-btn')};
    }""")
    ck.report("close-grouped-with-open",
              grouping["open"] >= 0 and grouping["close"] == grouping["open"] + 1
              and grouping["compile"] > grouping["close"],
              f"Close Project sits in the Open group, before Compile: {grouping}")
    pg.evaluate("""() => {
      const bar = [...document.querySelectorAll('.menu-bar-item')].find(e => (e.innerText || '').trim() === 'Project');
      if (bar) bar.click();
    }""")
    time.sleep(0.5)
    proj_items = pg.evaluate("""() => [...document.querySelectorAll('.menu-dropdown .menu-dropdown-item')].map(i => (i.innerText || '').trim())""")
    pg.evaluate("""() => {
      const bar = [...document.querySelectorAll('.menu-bar-item')].find(e => (e.innerText || '').trim() === 'Project');
      if (bar) bar.click();
    }""")
    time.sleep(0.3)
    ck.report("project-menu-items",
              any(i.startswith("Close Project") for i in proj_items) and "Compile" in proj_items,
              f"Project menu items={proj_items}")
    panel = wait_for(lambda: pg.query_selector(".project-file-list"), timeout=10)
    ck.report("project-panel", bool(panel), "Files tab in project mode")

    add_input = pg.locator(".project-file-list") and pg.locator("input[type=file][accept='.v,.sv,.vh,.svh']")
    add_input.first.set_input_files([counter_p, tb_p])
    rows = wait_for(lambda: pg.evaluate("""() =>
      [...document.querySelectorAll('.project-file-row')]
        .map(e => e.getAttribute('data-file'))
        .filter(n => n === 'counter.v' || n === 'tb.v')"""), timeout=10)
    ck.report("files-added", len(rows or []) == 2, f"rows={len(rows or [])}")

    menu(pg, "Settings", bar="Project")
    time.sleep(0.6)
    pg.locator(".dialog input").first.fill("tb")
    click_text(pg, "Save")
    time.sleep(0.4)

    pg.locator(".toolbar-compile-btn").click()
    oklog = wait_for(lambda: "compile ok" in sim_log_text(pg, "compile"), timeout=90)
    ck.report("compile-ok", bool(oklog), "compile tab shows compile ok")
    nrec = wait_for(lambda: drivers_bin_records(pg) or None, timeout=40)
    ck.report("kdb-drivers", (nrec or 0) >= 5, f"drivers.bin records={nrec}")

    # Fix 4: the compiled KDB is listed in the unified Files tree, and
    # the old Project/KDB sub-tabs are gone (fix 3).
    art = wait_for(lambda: pg.query_selector(".project-artifact-row[data-artifact='design.kdb']"), timeout=10)
    ck.report("kdb-artifact-listed", bool(art), "design.kdb row in the Files tree after compile")
    ck.report("no-file-subtabs", pg.query_selector(".files-subtab-project") is None
              and pg.query_selector(".project-compile-btn") is None,
              "no sub-tabs / panel compile button in the unified tree")

    # hierarchy renders tb + counter
    pg.evaluate("""() => {
      const tabs = document.querySelectorAll('.design-browser-panel > div:first-child > div');
      if (tabs[0]) tabs[0].click();
    }""")
    time.sleep(1.0)
    hier = pg.evaluate("() => document.querySelector('.design-browser-panel')?.innerText || ''")
    ck.report("hierarchy-renders", "counter" in hier and "tb" in hier,
              f"hierarchy has tb/counter: {'counter' in hier}")

    # ---------- 2. simulate ----------
    pg.locator(".toolbar-simulate-btn").click()
    simok = wait_for(lambda: "final q=10" in sim_log_text(pg, "simulate"), timeout=90)
    ck.report("sim-final-q10", bool(simok), "simulate log shows final q=10")
    def wave_info():
        r = pg.evaluate("""async () => {
          const r = await fetch('/api/wave/smoke/info');
          if (r.status !== 200) return {status: r.status};
          const j = await r.json();
          return {status: 200, endTime: j.data?.wave_info?.end_time};
        }""")
        return r if r.get("status") == 200 else None
    info = wait_for(wave_info, timeout=40) or {"status": 0}
    ck.report("wave-registered", info.get("status") == 200 and info.get("endTime") == 123,
              f"info={info}")
    artf = wait_for(lambda: pg.query_selector(".project-artifact-row[data-artifact='dump.fst']"), timeout=10)
    ck.report("fst-artifact-listed", bool(artf), "dump.fst row in the Files tree after simulate")

    # ---------- 3. edit loop ----------
    pg.evaluate("""() => {
      const tabs = document.querySelectorAll('.design-browser-panel > div:first-child > div');
      if (tabs[1]) tabs[1].click();
    }""")
    time.sleep(0.5)
    pg.locator(".project-file-row[data-file='counter.v']").dblclick()
    win = wait_for(lambda: pg.query_selector(".project-source-window[data-file='counter.v']"), timeout=10)
    ck.report("live-tab-opens", bool(win), "project editor tab for counter.v")
    time.sleep(1.5)
    nchanged = pg.evaluate("() => document.querySelectorAll('.project-source-window .what-changed-line').length")
    ck.report("no-highlight-before-edit", nchanged == 0, f"changed-lines={nchanged}")

    ed = wait_for(lambda: pg.query_selector(".project-source-window .monaco-editor"), timeout=20)
    assert ed, "project monaco editor mounted"
    eb = ed.bounding_box()
    pg.mouse.click(eb["x"] + 150, eb["y"] + 60)
    how = paste_all(pg, COUNTER2)
    ck.say("edit via:", how)
    stale = wait_for(lambda: pg.query_selector(".toolbar-stale-dot"), timeout=10)
    ck.report("stale-dot", bool(stale), "stale dot after edit")
    nchanged = wait_for(
        lambda: pg.evaluate("() => document.querySelectorAll('.project-source-window .what-changed-line').length") or None,
        timeout=10)
    ck.report("highlight-after-edit", bool(nchanged), f"changed-lines={nchanged}")
    # Fix 6: a one-line substitution is a change, not a deletion — no
    # deleted-line glyph may appear for it.
    ndel = pg.evaluate("() => document.querySelectorAll('.project-source-window .what-deleted-glyph').length")
    ck.report("edit-not-marked-deleted", ndel == 0, f"deleted-glyphs={ndel} after a substitution edit")

    # Fix 4: double-clicking the design.kdb artifact row reloads the
    # KDB from the build output (the artifact is a working tree entry,
    # not just a label).
    pg.locator(".project-artifact-row[data-artifact='design.kdb']").dblclick()
    show_message_tab(pg, "messages")
    reloaded = wait_for(lambda: pg.evaluate("""() => {
      const items = [...document.querySelectorAll('.message-window .message-item')];
      return items.some(i => (i.innerText || '').includes('Reloaded design.kdb')) ? true : null;
    }""") or None, timeout=10)
    ck.report("artifact-open-reloads-kdb", bool(reloaded), "design.kdb artifact dblclick reloads the KDB")

    # a compile-error click on an unmappable line falls back to the
    # snapshot tab (§8.1): append a garbage line, compile, click the error
    ed = wait_for(lambda: pg.query_selector(".project-source-window .monaco-editor"), timeout=15)
    eb = ed.bounding_box()
    pg.mouse.click(eb["x"] + 150, eb["y"] + 60)
    pg.keyboard.press("Control+End")
    pg.keyboard.insert_text("\ngarbage;\n")
    time.sleep(0.6)
    pg.locator(".toolbar-compile-btn").click()
    errline = wait_for(lambda: pg.evaluate("""() => {
      const lines = [...document.querySelectorAll('.sim-log-compile .sim-log-line')];
      const el = lines.find(l => (l.innerText || '').includes('/src/counter.v:8'));
      return el ? true : null;
    }""") or None, timeout=90)
    ck.report("compile-error-listed", bool(errline), "error line for the garbage line appears")
    if errline:
        pg.evaluate("""() => {
          const lines = [...document.querySelectorAll('.sim-log-compile .sim-log-line')];
          const el = lines.find(l => (l.innerText || '').includes('/src/counter.v:8'));
          if (el) el.click();
        }""")
    show_message_tab(pg, "messages")
    notes = pg.evaluate("""() => {
      const items = [...document.querySelectorAll('.message-window .message-item')];
      return items.filter(i => (i.innerText || '').includes('edited since compile')).length;
    }""")
    ck.report("error-click-posts-note", (notes or 0) >= 1,
              f"Messages carries the edited-location note (count={notes})")
    bar = wait_for(lambda: pg.query_selector(".snapshot-live-bar"), timeout=10)
    ck.report("snapshot-tab-opens", bool(bar), "snapshot tab with Open-live-file bar after error click")
    # Fix 7: clicking the same compile error again focuses the already
    # open snapshot tab instead of opening another one.
    tabs_before = pg.evaluate("() => document.querySelectorAll('.tab-button').length")
    show_message_tab(pg, "compile")
    pg.evaluate("""() => {
      const lines = [...document.querySelectorAll('.sim-log-compile .sim-log-line')];
      const el = lines.find(l => (l.innerText || '').includes('/src/counter.v:8'));
      if (el) el.click();
    }""")
    time.sleep(1.2)
    tabs_after = pg.evaluate("() => document.querySelectorAll('.tab-button').length")
    ck.report("jump-reuses-existing-tab", tabs_after == tabs_before,
              f"tabs before={tabs_before} after={tabs_after} on a repeated error click")
    def find_token(snippet, word):
        return pg.evaluate("""([snippet, word]) => {
          const norm = (s) => (s || '').replace(/\\u00a0/g, ' ');
          const lines = [...document.querySelectorAll('.monaco-editor .view-lines .view-line')];
          for (const l of lines) {
            if (!norm(l.innerText).includes(snippet)) continue;
            const spans = [...l.querySelectorAll('span')];
            for (const s of spans) {
              const t = norm(s.innerText);
              const idx = t.indexOf(word);
              if (idx >= 0) {
                const r = s.getBoundingClientRect();
                if (r.width > 0) {
                  const cw = r.width / t.length;
                  return {x: r.left + (idx + word.length / 2) * cw, y: r.top + r.height / 2};
                }
              }
            }
          }
          return null;
        }""", [snippet, word])

    # token jumps run while the SNAPSHOT tab is active: only the active
    # tab's editor is mounted, so find_token sees the snapshot's lines
    tok = wait_for(lambda: find_token("q + 8'd1", "q"), timeout=10)
    ck.report("snapshot-token-found", bool(tok), "q token in snapshot line 4")
    if tok:
        pg.mouse.dblclick(tok["x"], tok["y"])
        landed = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='counter.v']")
            and pg.query_selector(".snapshot-live-bar") is None, timeout=10)
        ck.report("live-jump-q-lands-live", bool(landed),
                  "q driver jump recalibrated into the live counter.v tab")

    # jump to an UNTOUCHED line lands in the live tab (rst -> tb.v port
    # line); switch back to the snapshot tab first — only the active
    # tab's editor is mounted, and live tabs carry no KDB click context
    pg.evaluate("""() => {
      const t = [...document.querySelectorAll('.tab-button')]
        .find(b => (b.innerText || '').startsWith('Source'));
      if (t) t.click();
    }""")
    time.sleep(0.8)
    tok2 = wait_for(lambda: find_token("if (rst)", "rst"), timeout=10)
    if tok2:
        pg.mouse.dblclick(tok2["x"], tok2["y"])
        live_tb = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='tb.v']"), timeout=10)
        ck.report("untouched-jump-lands-live", bool(live_tb), "live tb.v tab after rst jump")

    # back in the live editor: Ctrl+Z must remove the garbage line even
    # after the tab round-trip to the snapshot (the Monaco model is kept
    # across tab switches). insert_text with newlines creates several
    # undo stops, so undo in a loop until the line is gone; then
    # normalize the content deterministically
    pg.locator(".project-file-row[data-file='counter.v']").dblclick()
    time.sleep(0.8)
    ed = wait_for(lambda: pg.query_selector(".project-source-window .monaco-editor"), timeout=15)
    if ed:
        eb = ed.bounding_box()
        pg.mouse.click(eb["x"] + 150, eb["y"] + 60)
        pg.keyboard.press("Control+End")
        time.sleep(0.4)

        def live_text():
            return pg.evaluate("""() => {
              const norm = (s) => (s || '').replace(/\\u00a0/g, ' ');
              return [...document.querySelectorAll('.project-source-window .view-lines .view-line')]
                .map(l => norm(l.innerText)).join('\\n');
            }""")

        gone = False
        for _ in range(6):
            if "garbage" not in live_text():
                gone = True
                break
            pg.keyboard.press("Control+z")
            time.sleep(0.5)
        if not gone:
            gone = "garbage" not in live_text()
        ck.report("undo-removes-garbage", gone,
                  "Ctrl+Z loop removed the garbage line after the tab round-trip")
        paste_all(pg, COUNTER2)

    # re-simulate: q increments by 2 now
    pg.locator(".toolbar-simulate-btn").click()
    simok2 = wait_for(lambda: "final q=20" in sim_log_text(pg, "simulate"), timeout=90)
    if not simok2:
        ck.say("RESIM DEBUG compile log:", sim_log_text(pg, "compile")[-400:])
        ck.say("RESIM DEBUG simulate log:", sim_log_text(pg, "simulate")[-400:])
    ck.report("resim-final-q20", bool(simok2), "simulate log shows final q=20 after edit")
    pg.locator(".project-file-row[data-file='counter.v']").dblclick()
    time.sleep(1.2)
    nchanged = pg.evaluate("() => document.querySelectorAll('.project-source-window .what-changed-line').length")
    ck.report("highlight-clears-after-recompile", nchanged == 0, f"changed-lines={nchanged}")

    # ---------- 3b. hierarchy + signal jumps (fixes 8, 5) ----------
    pg.locator(".design-browser-panel button", has_text="Hierarchy").first.click()
    time.sleep(1.0)
    dut = wait_for(lambda: pg.query_selector('span[title$=".dut"]'), timeout=10)
    if not dut:
        ck.say("3B DEBUG titles:", pg.evaluate(
            "() => [...document.querySelectorAll('.design-browser-panel span[title]')].map(s => s.getAttribute('title'))"))
        ck.say("3B DEBUG panel:", pg.evaluate(
            "() => (document.querySelector('.design-browser-panel')?.innerText || '').slice(0, 200)"))
    ck.report("hierarchy-dut-node", bool(dut), "dut instance node in the hierarchy")
    if dut:
        pg.locator('span[title$=".dut"]').first.dblclick()
        def_tab = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='counter.v']"), timeout=10)
        ck.report("hierarchy-dut-opens-def", bool(def_tab),
                  "dut dblclick opens the counter definition file, not the parent tb file")
    # signal jump: select tb, double-click its q signal -> live tb.v tab
    # scrolled to the declaration with the current line highlighted.
    tb_node = pg.query_selector('span[title="work@tb"]') or pg.query_selector('.design-browser-panel .tree-node span[title]')
    if tb_node:
        tb_node.click()
        time.sleep(1.2)
    else:
        ck.say("3B DEBUG: no tb node to select")
    qrow = pg.evaluate("""() => {
      const root = document.querySelector('.signal-panel');
      if (!root) return null;
      const els = [...root.querySelectorAll('*')].filter(e =>
        e.children.length <= 2 && (e.innerText || '').trim().startsWith('q'));
      if (!els.length) return null;
      const el = els[els.length - 1];
      const r = el.getBoundingClientRect();
      return {x: r.x + 10, y: r.y + r.height / 2};
    }""")
    ck.report("signal-row-found", bool(qrow), "q row in the signal panel for tb")
    if qrow:
        pg.mouse.dblclick(qrow["x"], qrow["y"])
        sig_tab = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='tb.v']"), timeout=10)
        ck.report("signal-jump-lands-live", bool(sig_tab),
                  "signal dblclick lands in the live tb.v tab")
        jump_line = wait_for(lambda: pg.evaluate(
            "() => document.querySelectorAll('.project-source-window .what-jump-line').length") or None,
            timeout=10)
        ck.report("signal-jump-shows-line", bool(jump_line),
                  "the declaration line is highlighted after the signal jump")

    # ---------- 3c. renames (fix 4) + message tab strip (fix 5) ----
    # Fix 4a: renaming a project tab's TITLE renames the file.
    pg.locator(".tab-button", has_text="counter.v").first.dblclick()
    rename_input = wait_for(lambda: pg.query_selector(".tab-rename-input"), timeout=8)
    ck.report("tab-rename-input-opens", bool(rename_input),
              "double-clicking the tab title opens its editor")
    if rename_input:
        rename_input.fill("counterx.v")
        rename_input.press("Enter")
        pg.locator(".design-browser-panel button", has_text="Files").first.click()
        time.sleep(0.5)
        renamed_row = wait_for(lambda: pg.query_selector(
            ".project-file-row[data-file='counterx.v']"), timeout=8)
        tab_label = pg.evaluate("""() => [...document.querySelectorAll('.tab-button')]
          .some(b => (b.innerText || '').includes('counterx.v'))""")
        ck.report("tab-rename-renames-file", bool(renamed_row) and bool(tab_label),
                  "tab title rename renamed the project file and the tab")
        # Fix 4b: rename back IN PLACE in the Files panel — the
        # Rename button's editor opens inside the file row itself
        # (Files view already front; a name double-click still opens
        # the file, it does not rename).
        pg.locator(".project-file-row[data-file='counterx.v']").first.click()
        time.sleep(0.3)
        pg.locator(".design-browser-panel button", has_text="Rename").first.click()
        in_row = wait_for(lambda: pg.query_selector(
            ".project-file-row[data-file='counterx.v'] input"), timeout=8)
        ck.report("panel-rename-in-row", bool(in_row),
                  "double-clicking the file name edits it inside its row")
        if in_row:
            in_row.fill("counter.v")
            in_row.press("Enter")
            back = wait_for(lambda: pg.query_selector(
                ".project-file-row[data-file='counter.v']"), timeout=8)
            ck.report("panel-rename-applies", bool(back),
                      "the in-row rename renamed the file back")

    # Fix 5: the message views are a real tab strip; picking a view
    # from the menu brings it to the first position; tabs drag.
    strip_tabs = pg.evaluate("""() => [...document.querySelectorAll('.message-tab-btn')]
      .map(b => b.getAttribute('data-tab'))""")
    ck.report("message-strip-tabs",
              "messages" in strip_tabs and "drivers" in strip_tabs,
              f"message views render as strip tabs: {strip_tabs}")
    pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
    time.sleep(0.3)
    pg.evaluate("() => document.querySelector('.message-tab-menu-item[data-tab=\"trace\"]')?.click()")
    time.sleep(0.4)
    first_tab = pg.evaluate(
        "() => document.querySelector('.message-tab-btn')?.getAttribute('data-tab')")
    ck.report("message-menu-to-front", first_tab == "trace",
              f"menu-picked view moved to the first strip position: {first_tab}")
    drag = pg.evaluate("""() => {
      const tabs = [...document.querySelectorAll('.message-tab-btn')];
      if (tabs.length < 2) return null;
      const dt = new DataTransfer();
      const a = tabs[1], b = tabs[0];
      a.dispatchEvent(new DragEvent('dragstart', {bubbles: true, dataTransfer: dt}));
      b.dispatchEvent(new DragEvent('dragover', {bubbles: true, dataTransfer: dt}));
      a.dispatchEvent(new DragEvent('dragend', {bubbles: true, dataTransfer: dt}));
      return [...document.querySelectorAll('.message-tab-btn')].map(x => x.getAttribute('data-tab'));
    }""")
    time.sleep(0.4)
    order_after = pg.evaluate("""() => [...document.querySelectorAll('.message-tab-btn')]
      .map(b => b.getAttribute('data-tab'))""")
    ck.report("message-drag-reorder",
              bool(order_after) and order_after[0] != "trace" and "trace" in order_after[1:2],
              f"dragging the second tab over the first reordered the strip: {order_after}")

    # ---------- 4. export / close / import / delete ----------
    dl = None
    try:
        with pg.expect_download(timeout=15000) as dl_info:
            menu(pg, "Export Project...", bar="Project")
        dl = dl_info.value
    except Exception as e:
        ck.say("download event:", e)
    zip_path = os.path.join(tmp, "simsmoke.zip")
    if dl:
        dl.save_as(zip_path)
    ck.report("export-downloads", bool(dl) and os.path.getsize(zip_path) > 200,
              f"zip={os.path.getsize(zip_path) if dl else 0}B")

    menu(pg, "Close Project (simsmoke)", bar="Project")
    gone = wait_for(lambda: pg.query_selector(".menu-bar-project-chip") is None, timeout=10)
    ck.report("close-project-exits-mode", bool(gone), "chip gone after close")
    panel_leftovers = pg.evaluate("""() => ({
      fileRows: document.querySelectorAll('.project-file-row').length,
      treeNodes: document.querySelectorAll('.design-browser-panel .tree-node').length,
      snapshotRows: document.querySelectorAll('.project-snapshot-row').length,
    })""")
    ck.report("close-clears-panels",
              panel_leftovers == {"fileRows": 0, "treeNodes": 0, "snapshotRows": 0},
              f"hierarchy/Files empty after close: {panel_leftovers}")

    imported_name = None
    if dl:
        zip_input = pg.locator("input[type=file][accept='.zip']")
        menu(pg, "Import Project...", bar="Project")
        zip_input.first.set_input_files(zip_path)
        chip = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"), timeout=15)
        if chip:
            imported_name = (chip.inner_text() or "").replace("Project mode —", "").strip()
        rows = wait_for(lambda: pg.evaluate("""() =>
          [...document.querySelectorAll('.project-file-row')]
            .map(e => e.getAttribute('data-file'))
            .filter(n => n === 'counter.v' || n === 'tb.v')""")
          or None, timeout=15) or []
        ck.report("import-restores", bool(chip) and len(rows) == 2,
                  f"chip={bool(chip)} rows={len(rows)} name={imported_name}")
        # Fix 1: an unsaved edit blocks the close behind a prompt;
        # Cancel keeps the project open, Save All closes it AND every
        # open tab.
        if imported_name:
            pg.locator(".design-browser-panel button", has_text="Files").first.click()
            time.sleep(0.5)
            pg.locator(".project-file-row[data-file='counter.v']").dblclick()
            ed = wait_for(lambda: pg.query_selector(".project-source-window .monaco-editor"), timeout=15)
            ck.say("FIX1 DEBUG editor mounted:", bool(ed))
            if ed:
                eb = ed.bounding_box()
                # The paste only lands if Monaco's textarea holds the
                # keyboard focus; a click during mount can miss it, so
                # retry the click+paste until the file reads dirty.
                for _try in range(3):
                    pg.mouse.click(eb["x"] + 150, eb["y"] + 60)
                    paste_all(pg, COUNTER2.replace("8'd2", "8'd3"))
                    time.sleep(0.6)
                    if pg.evaluate(
                            "() => { const b = document.querySelector('.project-editor-save'); return b ? !b.disabled : null; }"):
                        break
            ck.say("FIX1 DEBUG save enabled (dirty):", pg.evaluate(
                "() => { const b = document.querySelector('.project-editor-save'); return b ? !b.disabled : null; }"))
            ok_menu = menu(pg, f"Close Project ({imported_name})", bar="Project")
            ck.say("FIX1 DEBUG close menu clicked:", ok_menu)
            dlg = wait_for(lambda: pg.query_selector(".unsaved-changes-dialog"), timeout=10)
            ck.report("close-unsaved-prompts", bool(dlg), "unsaved edit prompts on project close")
            if dlg:
                click_text(pg, "Cancel")
                time.sleep(0.6)
                still = pg.query_selector(".menu-bar-project-chip")
                ck.report("close-unsaved-cancel-keeps", bool(still),
                          "Cancel keeps the project open")
                menu(pg, f"Close Project ({imported_name})", bar="Project")
                dlg = wait_for(lambda: pg.query_selector(".unsaved-changes-dialog"), timeout=10)
                if dlg:
                    pg.locator(".unsaved-save-btn").click()
                    gone2 = wait_for(lambda: pg.query_selector(".menu-bar-project-chip") is None, timeout=10)
                    ntabs = pg.evaluate("() => document.querySelectorAll('.tab-button').length")
                    ck.report("close-closes-all-tabs", bool(gone2) and ntabs == 0,
                              f"after Save All close: chip gone={bool(gone2)} tabs left={ntabs}")
        time.sleep(0.8)

    menu(pg, "Open Project...", bar="Project")
    # the picker fills asynchronously from OPFS; wait for its rows
    wait_for(lambda: pg.evaluate("""() => {
      const t = document.querySelector('.dialog')?.innerText || '';
      return t.includes('simsmoke') ? true : null;
    }""") or None, timeout=15)
    # delete every simsmoke* project (the import created a suffixed
    # copy): click the row's own trash button, then its Delete? confirm
    for _ in range(4):
        acted = pg.evaluate("""() => {
          const rows = [...document.querySelectorAll('.dialog-body > div > div')];
          const row = rows.find(d => {
            const s = d.querySelector('span');
            return s && (s.innerText || '').trim().startsWith('simsmoke')
              && [...d.querySelectorAll('button')].some(b => (b.innerText || '').includes('\\u{1F5D1}'));
          });
          if (!row) return false;
          [...row.querySelectorAll('button')]
            .find(b => (b.innerText || '').includes('\\u{1F5D1}')).click();
          return true;
        }""")
        if not acted:
            break
        time.sleep(0.5)
        confirm = pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.dialog button')]
            .find(x => (x.innerText || '').trim() === 'Delete?');
          if (b) { b.click(); return true; }
          return false;
        }""")
        if not confirm:
            ck.say("DELETE DEBUG: no Delete? confirm appeared")
            break
        time.sleep(0.8)
    left = pg.evaluate("() => document.querySelector('.dialog')?.innerText || ''")
    if "simsmoke" in left:
        ck.say("DELETE DEBUG picker:", left[:300])
    ck.report("delete-removes", "simsmoke" not in left, "project gone from picker")
    click_text(pg, "Cancel")

    # ---------- 5. picorv32 in-browser compile ----------
    assert menu(pg, "New Project...", bar="Project"), "Project menu New Project (pico)"
    time.sleep(0.6)
    pg.locator(".dialog input").first.fill("pico")
    click_text(pg, "Create")
    wait_for(lambda: pg.query_selector(".project-file-list"), timeout=10)
    wait_for(lambda: "pico" in (pg.query_selector(".menu-bar-project-chip").inner_text() or "")
             if pg.query_selector(".menu-bar-project-chip") else None, timeout=10)
    time.sleep(0.5)
    pg.locator("input[type=file][accept='.v,.sv,.vh,.svh']").first.set_input_files(pico_p)
    rows = wait_for(lambda: pg.evaluate("""() =>
      [...document.querySelectorAll('.project-file-row')]
        .map(e => e.getAttribute('data-file'))
        .filter(n => n === 'picorv32.v')"""), timeout=10)
    ck.report("pico-file-added", len(rows or []) == 1, f"rows={len(rows or [])}")
    menu(pg, "Settings", bar="Project")
    time.sleep(0.6)
    pg.locator(".dialog input").first.fill("picorv32")
    click_text(pg, "Save")
    time.sleep(0.4)
    pg.locator(".toolbar-compile-btn").click()
    oklog = wait_for(lambda: "compile ok" in sim_log_text(pg, "compile"), timeout=180)
    ck.report("pico-compile-ok", bool(oklog), "picorv32 compiles in browser")
    nrec = wait_for(lambda: drivers_bin_records(pg) if drivers_bin_records(pg) > 500 else None, timeout=60)
    ck.report("pico-drivers", (nrec or 0) > 500, f"drivers.bin records={nrec}")
    menu(pg, "Close Project (pico)", bar="Project")
    time.sleep(0.5)
finally:
    ck.summary()
    try: b.close()
    except Exception: pass
    try: pw.stop()
    except Exception: pass
