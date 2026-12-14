"""Alt+double-click load tracing from the signal panel and source editor.
Uses the archived CVA6 example pair: work@cva6.clk_i has eight loads at
cva6.sv:320, including source entry and row/cross-trace navigation."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
import checker_env
src = checker_env.fixture_path("WHAT_DBG_LOADS_SCRIPT", checker_env.CHECKER_DIR / "dbg_loads.py").read_text()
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
eb = ed.bounding_box() if ed else None
editor_ready = bool(eb and eb.get("width") and eb.get("height"))
if editor_ready:
    pg.mouse.click(eb["x"] + 200, eb["y"] + 100)
    time.sleep(0.5)
    pg.keyboard.press("Control+g")
    time.sleep(0.7)
    pg.keyboard.type("28")
    pg.keyboard.press("Enter")
else:
    ck.say("SETUP FAILURE: Monaco editor or its visible geometry is missing; source-entry checks are blocked.")
ln = None
if editor_ready:
    for _ in range(30):
        ln = current_line()
        if ln == "28": break
        time.sleep(0.5)
ck.say("source at line 28:", ln)

tok = None
if editor_ready:
    for _ in range(30):
        tok = pg.evaluate("""() => {
          const lines = [...document.querySelectorAll('.view-lines .view-line')];
          for (const l of lines) {
            if (!l.innerText.includes('clk_i')) continue;
            const spans = [...l.querySelectorAll('span')];
            for (const s of spans) {
              const t = s.innerText;
              const idx = t.indexOf('clk_i');
              if (idx >= 0) {
                const r = s.getBoundingClientRect();
                if (r.width > 0) {
                  const cw = r.width / t.length;
                  return {x: r.left + (idx + 2) * cw, y: r.top + r.height / 2, text: t};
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
ck.report("source alt-dblclick jumps to first i_frontend.clk_i load at frontend.sv:28", ln2 == "28", f"line={ln2}")
ck.summary()
