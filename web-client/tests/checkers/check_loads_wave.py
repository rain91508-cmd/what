"""REGRESSION (user-found issue, 2026-11-30): Alt+double-click load
tracing must work on the waveform NAME column AND on the waveform
CANVAS. Guards f953b1b (name entry) and 4c74d95 (canvas entry).
Ground truth: loads(work@cva6.clk_i) = 10 port loads @ cva6.sv:320."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
src = open(os.path.dirname(os.path.abspath(__file__)) + "/dbg_loads3.py").read()
head = src.split('name_el = None')[0].replace('ck = harness2.Checker("loads-wave")', 'ck = harness2.Checker("loads-wave-reg")')
exec(head)

name_el = None
for _ in range(20):
    name_el = pg.query_selector('.waveform-signal-name:text-is("clk_i")')
    if name_el: break
    time.sleep(0.5)
ck.say("waveform clk_i name:", bool(name_el))
nb = name_el.bounding_box()

# Capture canvas geometry NOW (dbg_loads5's proven order): after the
# first load trace the waveform canvases report ~0 width, so a late
# query finds nothing to click.
cv_early = None
for _ in range(30):
    cv_early = pg.evaluate("""() => {
      const cs = [...document.querySelectorAll('canvas')];
      const big = cs.map(c => ({c, r: c.getBoundingClientRect()})).filter(o => o.r.width > 400 && o.r.height > 200);
      if (!big.length) return null;
      const r = big[0].r;
      return {left: r.left, top: r.top, width: r.width, height: r.height};
    }""")
    if cv_early: break
    time.sleep(0.5)
ck.say("canvas (early):", cv_early)

def loads_tab_label():
    return pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
        && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
      return els.length ? els[0].innerText.trim() : null;
    }""")

def open_loads_tab_and_rows():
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
          const m = document.body.innerText.match(/\\(\\d+ loads\\)/g);
          return {rows, groups: m ? m.length : 0};
        }""")
        if any("i_frontend" in r["name"] for r in ls["rows"]): break
        time.sleep(0.75)
    return ls

expected = {("i_frontend.clk_i",320),("id_stage_i.clk_i",320),
            ("issue_stage_i.clk_i",320),("ex_stage_i.clk_i",320),
            ("commit_stage_i.clk_i",320),("csr_regfile_i.clk_i",320),
            ("controller_i.clk_i",320),("instr_tracer_i.pck",320),
            ("perf_counters_i.clk_i",320),("i_cache_subsystem.clk_i",320)}

def rows_match(ls):
    got = set()
    for r in ls["rows"]:
        nm = r["name"]
        if "[" in nm: nm = nm[:nm.index("[")]
        if nm.startswith("work@cva6."): nm = nm[len("work@cva6."):]
        line = None
        for c in r["cells"]:
            if c.isdigit(): line = int(c)
        if line: got.add((nm, line))
    return got

# --- entry 1: name column ---
pg.keyboard.down("Alt")
pg.mouse.dblclick(nb["x"] + 20, nb["y"] + nb["height"] / 2)
pg.keyboard.up("Alt")
time.sleep(3)
ck.say("loads tab after name alt-dblclick:", loads_tab_label())
ls = open_loads_tab_and_rows()
got = rows_match(ls)
ck.report("wave NAME alt-dblclick: clk_i rows match ground truth", got == expected,
          f"missing={sorted(expected-got)} extra={sorted(got-expected)}")

# --- entry 2: canvas ---
# The name trace auto-jumps the source view to the first load (same as
# driver tracing), which activates a Source tab and unmounts the wave
# canvas. Switch back to the Waveform tab and wait for the canvas.
pg.evaluate("""() => {
  const t = [...document.querySelectorAll('.tab-button')]
    .find(e => (e.innerText||'').includes('Waveform'));
  if (t) t.click();
}""")
cv = None
for _ in range(30):
    cv = pg.evaluate("""() => {
      const cs = [...document.querySelectorAll('canvas')];
      const big = cs.map(c => ({c, r: c.getBoundingClientRect()})).filter(o => o.r.width > 400 && o.r.height > 200);
      if (!big.length) return null;
      const r = big[0].r;
      return {left: r.left, top: r.top, width: r.width, height: r.height};
    }""")
    if cv: break
    time.sleep(0.5)
ck.say("canvas (after tab switch back):", cv)
if not cv:
    ck.report("wave CANVAS alt-dblclick adds second Loads group", False, "no canvas found")
    ck.summary()
    raise SystemExit(1)
name_el = pg.query_selector('.waveform-signal-name:text-is("clk_i")')
if name_el:
    nb = name_el.bounding_box()
cy = nb["y"] + nb["height"] / 2
pg.keyboard.down("Alt")
pg.mouse.dblclick(cv["left"] + 120, cy)
pg.keyboard.up("Alt")
time.sleep(3)
lab = None
for _ in range(20):
    lab = loads_tab_label()
    if lab == "Loads (2)": break
    time.sleep(0.5)
ck.report("wave CANVAS alt-dblclick adds second Loads group", lab == "Loads (2)", f"label={lab}")
ck.summary()
