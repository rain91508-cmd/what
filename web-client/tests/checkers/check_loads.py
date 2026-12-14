"""REGRESSION (user-found issue, 2026-11-30): Alt+double-click load
tracing must work from the signal panel AND the source editor.
Guards f953b1b (panel entry) and 4c74d95 (source entry).
Panel phase = dbg_loads.py flow (9-load ground truth for
resolved_branch_i, row jump, cross-trace); source phase = dbg_loads6.py
(Alt+double-click the word at frontend.sv:334 adds a second group and
jumps to the first load @388)."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
src = open(os.path.dirname(os.path.abspath(__file__)) + "/dbg_loads.py").read()
body = src.replace('ck = harness2.Checker("loads-trace")', 'ck = harness2.Checker("loads-reg")')
body = body.split("ck.summary()")[0]
exec(body)

# ---------- source-editor entry ----------
def current_line():
    return pg.evaluate("""() => {
      const cl = document.querySelector('.current-line');
      if (!cl) return null;
      const ln = [...document.querySelectorAll('.line-numbers')].find(e =>
        Math.abs(e.getBoundingClientRect().top - cl.getBoundingClientRect().top) < 4);
      return ln ? ln.innerText.trim() : null;
    }""")

def loads_tab_label():
    # fix-9 UI: labels live in the selector menu (or the front indicator
    # when the Loads view is already front) — open the menu to read them
    pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
    time.sleep(0.4)
    lab = pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
        && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
      return els.length ? els[0].innerText.trim() : null;
    }""")
    pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
    return lab

ed = None
for _ in range(40):
    ed = pg.query_selector(".monaco-editor")
    if ed: break
    time.sleep(0.5)
ck.say("monaco editor mounted:", bool(ed))
eb = ed.bounding_box()
pg.mouse.click(eb["x"] + 200, eb["y"] + 100)
time.sleep(0.5)
pg.keyboard.press("Control+g")
time.sleep(0.7)
pg.keyboard.type("334")
pg.keyboard.press("Enter")
ln = None
for _ in range(30):
    ln = current_line()
    if ln == "334": break
    time.sleep(0.5)
ck.say("source at line 334:", ln)

tok = None
for _ in range(30):
    tok = pg.evaluate("""() => {
      const lines = [...document.querySelectorAll('.view-lines .view-line')];
      for (const l of lines) {
        if (!l.innerText.includes('bht_update.pc')) continue;
        const spans = [...l.querySelectorAll('span')];
        for (const s of spans) {
          const t = s.innerText;
          const idx = t.indexOf('resolved_branch_i');
          if (idx >= 0) {
            const r = s.getBoundingClientRect();
            if (r.width > 0) {
              const cw = r.width / t.length;
              return {x: r.left + (idx + 6) * cw, y: r.top + r.height / 2, text: t};
            }
          }
        }
      }
      return null;
    }""")
    if tok: break
    time.sleep(0.5)
ck.say("token found:", bool(tok))
if tok:
    pg.keyboard.down("Alt")
    pg.mouse.dblclick(tok["x"], tok["y"])
    pg.keyboard.up("Alt")
    time.sleep(3)

lab = None
for _ in range(20):
    lab = loads_tab_label()
    if lab == "Loads (2)": break
    time.sleep(0.5)
ck.report("source alt-dblclick adds second Loads group", lab == "Loads (2)", f"label={lab}")
ln2 = None
for _ in range(30):
    ln2 = current_line()
    if ln2 == "388": break
    time.sleep(0.5)
ck.report("source alt-dblclick jumps to first load npc_d @388", ln2 == "388", f"line={ln2}")
ck.summary()
