"""Waveform entry point: Alt+double-click clk_i's waveform name traces
its loads. Ground truth (raw KDB): loads(work@cva6.clk_i) = 10 port
loads @ line 320 (i_frontend, id_stage_i, issue_stage_i, ex_stage_i,
commit_stage_i, csr_regfile_i, controller_i, instr_tracer_i.pck,
perf_counters_i, i_cache_subsystem)."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
ck = harness2.Checker("loads-wave")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)
harness2.connect(pg, port="18080")
ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))
time.sleep(2)
pg.set_viewport_size({"width": 1600, "height": 950}); time.sleep(1)

# wave dialog: select the cva6 FST
ok = False
for _ in range(60):
    r = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return 'no-dialog';
      const item = [...ov.querySelectorAll('*')].find(e => e.children.length === 0 && (e.innerText||'').includes('cva6'));
      if (item) { item.click(); return 'clicked-item'; }
      return 'waiting';
    }""")
    if r == 'clicked-item': ok = True; break
    time.sleep(0.5)
ck.say("wave dialog item:", ok)
time.sleep(1)
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  if (!ov) return;
  const btn = [...ov.querySelectorAll('button')].filter(x => /^(OK|Confirm|Open|Load)$/.test((x.innerText||'').trim()))[0];
  if (btn) btn.click();
}""")
time.sleep(3)
harness2.click_button(pg, "⌇+"); time.sleep(1.5)

# select the top module (cva6) in the tree so the panel lists its signals
box = pg.evaluate("""() => {
  const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'work@cva6' && e.getBoundingClientRect().width > 0
    && e.getBoundingClientRect().left < 300 && e.getBoundingClientRect().top > 60);
  els.sort((a, b2) => a.getBoundingClientRect().top - b2.getBoundingClientRect().top);
  if (!els.length) return null;
  const r = els[0].getBoundingClientRect();
  return {x: r.left + 8, y: r.top + 5};
}""")
ck.say("tree cva6 box:", box)
if box: pg.mouse.click(box["x"], box["y"]); time.sleep(2)

# panel: search clk_i, double-click the top-level row to add to waveform
inp = pg.query_selector('input[placeholder="Search signals..."]')
inp.fill("clk_i"); time.sleep(2)
row = pg.query_selector('[data-signal-global-id="2901"]')
ck.say("panel clk row:", bool(row))
if row:
    row.scroll_into_view_if_needed(); time.sleep(0.5)
    rb = row.bounding_box()
    pg.mouse.dblclick(rb["x"] + 60, rb["y"] + rb["height"] / 2)
    # Confirm dialog for adding to waveform ("Signal Found with
    # Prefix Adjustment"): it can take a few seconds to appear, so
    # poll for its button instead of clicking blindly after 1 s —
    # a missed click leaves the dialog open and the signal unadded.
    for _ in range(15):
        clicked = pg.evaluate("""() => {
          const ov = document.querySelector('.dialog-overlay');
          if (!ov) return false;
          const btn = [...ov.querySelectorAll('button')].filter(x => /^(OK|Confirm|Add|Load)$/.test((x.innerText||'').trim()))[0];
          if (btn) { btn.click(); return true; }
          return false;
        }""")
        if clicked: break
        time.sleep(1)
    time.sleep(2)
name_el = None
for _ in range(20):
    name_el = pg.query_selector('.waveform-signal-name:text-is("clk_i")')
    if name_el: break
    time.sleep(0.5)
ck.say("waveform clk_i name:", bool(name_el))
nb = name_el.bounding_box()
pg.keyboard.down("Alt")
pg.mouse.dblclick(nb["x"] + 20, nb["y"] + nb["height"] / 2)
pg.keyboard.up("Alt")
time.sleep(3)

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
ls = {"rows": []}
for _ in range(40):
    ls = pg.evaluate("""() => {
      const names = [...document.querySelectorAll('.load-signal-name')];
      const rows = names.map(nm => {
        const row = nm.parentElement;
        const cells = [...row.children].map(c => (c.innerText||'').trim());
        return {name: nm.innerText.trim(), cells};
      });
      const m = document.body.innerText.match(/\\(\\d+ loads\\)/);
      return {rows, groupCount: m ? m[0] : null};
    }""")
    if any("i_frontend" in r["name"] for r in ls["rows"]): break
    time.sleep(0.75)
got = set()
for r in ls["rows"]:
    nm = r["name"]
    if "[" in nm: nm = nm[:nm.index("[")]
    if nm.startswith("work@cva6."): nm = nm[len("work@cva6."):]
    line = None
    for c in r["cells"]:
        if c.isdigit(): line = int(c)
    if line: got.add((nm, line))
expected = {("i_frontend.clk_i",320),("id_stage_i.clk_i",320),
            ("issue_stage_i.clk_i",320),("ex_stage_i.clk_i",320),
            ("commit_stage_i.clk_i",320),("csr_regfile_i.clk_i",320),
            ("controller_i.clk_i",320),("instr_tracer_i.pck",320),
            ("perf_counters_i.clk_i",320),("i_cache_subsystem.clk_i",320)}
ck.report("wave alt-dblclick group shows (10 loads)", ls["groupCount"] == "(10 loads)", f"{ls['groupCount']}")
ck.report("clk_i load rows match ground truth", got == expected,
          f"missing={sorted(expected-got)} extra={sorted(got-expected)}")
ck.summary()
