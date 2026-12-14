"""Load tracing verification: Alt+double-click resolved_branch_i in the
signal panel (i_frontend) and check the Loads tab against the Python
ground truth from the raw KDB:
  loads(resolved_branch_i) = npc_d@388, is_mispredict@308,
  bht_update@332/334/335, btb_update@337/340/341, speculative_d@329 (9)
Then: row double-click jumps to frontend.sv:334; D-cross-trace on a
btb_update row opens a Drivers group for btb_update."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
from playwright.sync_api import sync_playwright

ck = harness2.Checker("loads-trace")
pw, b, pg = harness2.start_browser(ck)
console_msgs = []
pg.on("console", lambda m: console_msgs.append(m.text))
pg.set_default_timeout(15000)
harness2.connect(pg, port="18080")
ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))
time.sleep(2)
pg.set_viewport_size({"width": 1600, "height": 950})
time.sleep(1)
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  if (!ov) return;
  const btn = [...ov.querySelectorAll('button')].filter(x => /Cancel|Close/.test((x.innerText||'').trim()))[0];
  if (btn) btn.click();
}""")
time.sleep(1.5)

# select i_frontend in the tree (single click)
box = pg.evaluate("""() => {
  const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'i_frontend' && e.getBoundingClientRect().width > 0
    && e.getBoundingClientRect().left < 300 && e.getBoundingClientRect().top > 60);
  els.sort((a, b2) => a.getBoundingClientRect().top - b2.getBoundingClientRect().top);
  if (!els.length) return null;
  const r = els[0].getBoundingClientRect();
  return {x: r.left + 8, y: r.top + 5};
}""")
ck.say("tree i_frontend box:", box)
pg.mouse.click(box["x"], box["y"]); time.sleep(2)

# panel search for resolved_branch_i
inp = pg.query_selector('input[placeholder="Search signals..."]')
ck.say("panel search input:", bool(inp))
inp.fill("resolved_branch_i"); time.sleep(2)
row = pg.query_selector('[data-signal-global-id="13285"]')
ck.say("panel row 13285:", bool(row))
row.scroll_into_view_if_needed(); time.sleep(0.5)
rb = row.bounding_box()
pg.keyboard.down("Alt")
pg.mouse.dblclick(rb["x"] + 60, rb["y"] + rb["height"] / 2)
pg.keyboard.up("Alt")
time.sleep(3)

def source_state(tag, want=None):
    prev, st = None, {}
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
            ck.say(tag, st); return st
        if not want and st["lineNo"] and st["lineNo"] == prev:
            ck.say(tag, st); return st
        prev = st["lineNo"]; time.sleep(0.5)
    ck.say(tag, st); return st

st = source_state("after alt-dblclick:", want="388")
ck.report("alt-dblclick jumps to first load npc_d @ frontend.sv:388",
          st.get("lineNo") == "388" and any("frontend.sv" in t for t in st.get("tabs", [])),
          f"state={st}")

# open the Loads tab (fix-9 UI: views are picked from the selector menu)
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
        const cells = [...row.children].map(c => (c.innerText||'').trim());
        return {name: nm.innerText.trim(), cells};
      });
      const bodyText = document.body.innerText;
      const m = bodyText.match(/\\(\\d+ loads\\)/);
      return {rows, groupCount: m ? m[0] : null,
              hasSource: bodyText.includes('resolved_branch_i')};
    }""")

ls = loads_state()
for _ in range(40):
    if any("bht_update" in r["name"] for r in ls["rows"]):
        break
    time.sleep(0.75); ls = loads_state()
ck.say("loads state:", ls)
got = set()
for r in ls["rows"]:
    nm = r["name"].split(".")[-1]
    if "[" in nm: nm = nm[:nm.index("[")]
    line = None
    for c in r["cells"]:
        if c.isdigit(): line = int(c)
    if line: got.add((nm, line))
expected = {("npc_d",388),("is_mispredict",308),("bht_update",332),("bht_update",334),
            ("bht_update",335),("btb_update",337),("btb_update",340),("btb_update",341),
            ("speculative_d",329)}
ck.report("loads group shows (9 loads)", ls["groupCount"] == "(9 loads)", f"groupCount={ls['groupCount']}")
ck.report("load rows match ground truth", got == expected, f"got={sorted(got)} missing={sorted(expected-got)} extra={sorted(got-expected)}")

# double-click the bht_update @334 row -> source jumps to frontend.sv:334
clicked = pg.evaluate("""() => {
  const names = [...document.querySelectorAll('.load-signal-name')];
  for (const nm of names) {
    if (!nm.innerText.includes('bht_update')) continue;
    const row = nm.parentElement;
    const cells = [...row.children].map(c => (c.innerText||'').trim());
    if (cells.includes('334')) {
      const r = row.getBoundingClientRect();
      const ev = new MouseEvent('dblclick', {bubbles: true, cancelable: true, view: window});
      row.dispatchEvent(ev);
      return true;
    }
  }
  return false;
}""")
ck.say("row dblclick dispatched:", clicked)
time.sleep(2.5)
st = source_state("after row dblclick:", want="334")
ck.report("load row dblclick jumps to frontend.sv:334", st.get("lineNo") == "334", f"state={st}")

# cross-trace: D button on a btb_update row -> Drivers group for btb_update
clicked = pg.evaluate("""() => {
  const names = [...document.querySelectorAll('.load-signal-name')];
  for (const nm of names) {
    if (!nm.innerText.includes('btb_update')) continue;
    const row = nm.parentElement;
    const btn = [...row.querySelectorAll('button')].find(x => (x.innerText||'').includes('D'));
    if (btn) { btn.click(); return true; }
  }
  return false;
}""")
ck.say("D cross-trace clicked:", clicked)
time.sleep(3)
dt = pg.evaluate("""() => {
  const bodyText = document.body.innerText;
  const m = bodyText.match(/Drivers \\(\\d+\\)/);
  return {driversTab: m ? m[0] : null, hasBtbGroup: bodyText.includes('btb_update') && bodyText.includes('drivers)')};
}""")
ck.say("after cross-trace:", dt)
ck.report("cross-trace opens Drivers group for btb_update",
          bool(dt["driversTab"]) and dt["hasBtbGroup"], f"{dt}")

idx = [m for m in console_msgs if "load index" in m.lower() or "Built load" in m]
ck.say("load-index console:", idx[:3])
ck.summary()
