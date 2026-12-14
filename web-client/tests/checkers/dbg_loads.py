"""Load tracing verification against the archived CVA6 example pair.
Alt+double-click work@cva6.clk_i in the signal panel and verify its eight
loads at cva6.sv:320. Then verify load-row navigation and D cross-tracing.
"""
import os
import time
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
from playwright.sync_api import sync_playwright

ck = harness2.Checker("loads-trace")
pw, b, pg = harness2.start_browser(ck)
console_msgs = []
pg.on("console", lambda m: console_msgs.append(m.text))
pg.set_default_timeout(15000)
try:
    harness2.connect(pg, port="18080")
except Exception as exc:
    ck.say("SETUP FAILURE: could not connect to the configured WHAT page/server:", exc)
try:
    kdb_ok = harness2.load_kdb(pg, "cva6")
except Exception as exc:
    kdb_ok = False
    ck.say("SETUP FAILURE: could not select/load cva6 KDB:", exc)
ck.say("kdb load:", kdb_ok)
if not kdb_ok:
    ck.say("SETUP FAILURE: cva6 KDB was not parsed; downstream checks will fail with their observed state.")
time.sleep(2)
pg.set_viewport_size({"width": 1600, "height": 950})
time.sleep(1)
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  const btn = ov && [...ov.querySelectorAll('button')].find(x => /Cancel|Close/.test((x.innerText||'').trim()));
  if (btn) btn.click();
}""")
time.sleep(1.5)

# Select the top-level CVA6 module; no signal global ID is stable across KDB builds.
module_ok = harness2.select_module(pg, "work@cva6")
ck.say("tree work@cva6 selected:", module_ok)
if not module_ok:
    ck.say("SETUP FAILURE: visible work@cva6 hierarchy entry was not found.")

inp = pg.query_selector('input[placeholder="Search signals..."]')
ck.say("panel search input:", bool(inp))
if inp:
    inp.fill("clk_i")
    time.sleep(2)
else:
    ck.say("SETUP FAILURE: signal search input was not found.")

# --- trace signal ---
row = harness2.signal_row(pg, "clk_i")
row_id = row.get_attribute("data-signal-global-id") if row else None
ck.say("panel clk_i row:", bool(row), "global ID:", row_id)
if not row:
    ck.say("SETUP FAILURE: clk_i is absent from the selected top-level signal-panel results.")
target = harness2.signal_row_target(row)
if row and not target:
    ck.say("SETUP FAILURE: clk_i row has no interactive signal body.")
if target:
    pg.keyboard.down("Alt")
    target.dblclick()
    pg.keyboard.up("Alt")
    time.sleep(3)
    trace_feedback = pg.evaluate("""() => {
      const lines = document.body.innerText.split('\\n').map(s => s.trim()).filter(Boolean);
      return lines.reverse().find(line => /No loads found for signal:|Added \\d+ load\\(s\\) for signal:/.test(line)) || null;
    }""")
    ck.say("load trace feedback:", trace_feedback)
    if trace_feedback and "No loads found for signal:" in trace_feedback:
        ck.say("SETUP FAILURE: the selected top-level clk_i has no load edges in this KDB.")


def source_state(tag, want=None):
    prev, st = None, {"lineNo": None, "text": None, "tabs": []}
    for _ in range(40):
        st = pg.evaluate("""() => {
          const out = {lineNo: null, text: null, tabs: []};
          const cl = document.querySelector('.monaco-editor .current-line');
          if (cl) {
            const top = cl.getBoundingClientRect().top;
            const vl = [...document.querySelectorAll('.monaco-editor .view-lines .view-line')]
              .find(e => Math.abs(e.getBoundingClientRect().top - top) < 2);
            if (vl) out.text = vl.innerText;
            const n = [...document.querySelectorAll('.monaco-editor .margin-view-overlays .line-numbers')]
              .find(e => Math.abs(e.getBoundingClientRect().top - top) < 2);
            if (n) out.lineNo = n.innerText;
          }
          out.tabs = [...document.querySelectorAll('[title]')]
            .map(e => e.getAttribute('title')).filter(t => t && t.includes('.sv')).slice(0, 6);
          return out;
        }""")
        if want and st["lineNo"] == want:
            ck.say(tag, st)
            return st
        if not want and st["lineNo"] and st["lineNo"] == prev:
            ck.say(tag, st)
            return st
        prev = st["lineNo"]
        time.sleep(0.5)
    ck.say(tag, st)
    return st

st = source_state("after alt-dblclick:", want="320")
ck.report("alt-dblclick jumps to first clk_i load at frontend.sv:320",
          st.get("lineNo") == "320" and any("frontend.sv" in t for t in st.get("tabs", [])),
          f"state={st}")

# Open the Loads tab (fix-9 UI: views are picked from the selector menu).
pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
time.sleep(0.6)
tab = pg.evaluate("""() => {
  const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
    && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
  return els.length ? els[0].innerText.trim() : null;
}""")
ck.say("loads tab label:", tab)
pg.evaluate("""() => {
  const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
    && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
  if (els.length) els[0].click();
}""")
time.sleep(1)


def loads_state():
    return pg.evaluate("""() => {
      const names = [...document.querySelectorAll('.load-signal-name')];
      const rows = names.map(nm => {
        const row = nm.parentElement;
        const cells = row ? [...row.children].map(c => (c.innerText||'').trim()) : [];
        return {name: (nm.innerText||'').trim(), cells};
      });
      const bodyText = document.body.innerText;
      const m = bodyText.match(/\\(\\d+ loads\\)/);
      return {rows, groupCount: m ? m[0] : null,
              hasSource: bodyText.includes('clk_i')};
    }""")

ls = loads_state()
for _ in range(40):
    if any("i_frontend" in r["name"] for r in ls["rows"]):
        break
    time.sleep(0.75)
    ls = loads_state()
ck.say("loads state:", ls)
got = set()
for r in ls["rows"]:
    nm = r["name"]
    if nm.startswith("work@cva6."):
        nm = nm[len("work@cva6."):]
    if "[" in nm:
        nm = nm[:nm.index("[")]
    line = None
    for c in r["cells"]:
        if c.isdigit():
            line = int(c)
    if line:
        got.add((nm, line))
expected = {
    ("i_frontend.clk_i", 320), ("id_stage_i.clk_i", 320),
    ("issue_stage_i.clk_i", 320), ("ex_stage_i.clk_i", 320),
    ("commit_stage_i.clk_i", 320), ("csr_regfile_i.clk_i", 320),
    ("controller_i.clk_i", 320), ("instr_tracer_i.pck", 320),
}
ck.report("loads group shows (8 loads)", ls["groupCount"] == "(8 loads)", f"groupCount={ls['groupCount']}")
ck.report("clk_i load rows match archived KDB ground truth", got == expected,
          f"got={sorted(got)} missing={sorted(expected-got)} extra={sorted(got-expected)}")

# Double-click the i_frontend.clk_i load row -> source jumps to frontend.sv:28.
clicked = pg.evaluate("""() => {
  const names = [...document.querySelectorAll('.load-signal-name')];
  for (const nm of names) {
    if (!(nm.innerText||'').includes('i_frontend.clk_i')) continue;
    const row = nm.parentElement;
    const cells = row ? [...row.children].map(c => (c.innerText||'').trim()) : [];
    if (cells.includes('320')) {
      nm.dispatchEvent(new MouseEvent('dblclick', {bubbles: true, cancelable: true, view: window}));
      return true;
    }
  }
  return false;
}""")
ck.say("row dblclick dispatched:", clicked)
time.sleep(2.5)
st = source_state("after row dblclick:", want="28")
ck.report("load row dblclick jumps to frontend.sv:28",
          st.get("lineNo") == "28" and any("frontend.sv" in t for t in st.get("tabs", [])), f"state={st}")

# Cross-trace the i_frontend.clk_i load to its top-level clk_i driver.
clicked = pg.evaluate("""() => {
  const names = [...document.querySelectorAll('.load-signal-name')];
  for (const nm of names) {
    if (!(nm.innerText||'').includes('i_frontend.clk_i')) continue;
    const row = nm.parentElement;
    const btn = row && [...row.querySelectorAll('button')].find(x => (x.innerText||'').includes('D'));
    if (btn) { btn.click(); return true; }
  }
  return false;
}""")
ck.say("D cross-trace clicked:", clicked)
time.sleep(3)
dt = pg.evaluate("""() => {
  const bodyText = document.body.innerText;
  const m = bodyText.match(/Drivers \\(\\d+\\)/);
  return {driversTab: m ? m[0] : null,
          hasClkDriver: bodyText.includes('clk_i') && bodyText.includes('drivers)')};
}""")
ck.say("after cross-trace:", dt)
ck.report("cross-trace opens Drivers group for clk_i",
          bool(dt["driversTab"]) and dt["hasClkDriver"], f"{dt}")

idx = [m for m in console_msgs if "load index" in m.lower() or "Built load" in m]
ck.say("load-index console:", idx[:3])
ck.summary()
