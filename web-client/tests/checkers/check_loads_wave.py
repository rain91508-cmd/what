"""Alt+double-click load tracing from waveform name and canvas.
Archived fixture ground truth: work@cva6.clk_i has 8 loads @ cva6.sv:320."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
import checker_env
src = checker_env.fixture_path("WHAT_DBG_LOADS_WAVE_SCRIPT", checker_env.CHECKER_DIR / "dbg_loads3.py").read_text()
head = src.split('name_el = None')[0].replace('ck = harness2.Checker("loads-wave")', 'ck = harness2.Checker("loads-wave-reg")')
exec(head)

name_el = None
for _ in range(20):
    name_el = pg.query_selector('.waveform-signal-name:text-is("clk_i")')
    if name_el: break
    time.sleep(0.5)
ck.say("waveform clk_i name:", bool(name_el))
nb = name_el.bounding_box() if name_el else None
if not nb:
    ck.say("SETUP FAILURE: waveform clk_i name element or visible geometry is missing; NAME and CANVAS trace checks are blocked.")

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
            ("controller_i.clk_i",320),("instr_tracer_i.pck",320)}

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
if nb:
    pg.mouse.dblclick(nb["x"] + 20, nb["y"] + nb["height"] / 2)
    pg.keyboard.up("Alt")
    time.sleep(3)
else:
    pg.keyboard.up("Alt")
trace_feedback = pg.evaluate("""() => {
  const lines = document.body.innerText.split('\\n').map(s => s.trim()).filter(Boolean);
  return lines.reverse().find(line => /No loads found for signal:|Added \\d+ load\\(s\\) for signal:/.test(line)) || null;
}""")
ck.say("clk_i load trace feedback:", trace_feedback)
if trace_feedback and "No loads found for signal:" in trace_feedback:
    ck.say("SETUP FAILURE: the selected KDB contains no clk_i load edges.")
elif trace_feedback:
    import re
    match = re.search(r"Added (\d+) load\(s\) for signal: clk_i", trace_feedback)
    if match and int(match.group(1)) != len(expected):
        ck.say(f"SETUP FAILURE: selected KDB reports {match.group(1)} clk_i loads, while the retained ground truth requires {len(expected)}.")
ck.say("loads tab after name alt-dblclick:", loads_tab_label())
ls = open_loads_tab_and_rows()
got = rows_match(ls)
ck.report("wave NAME alt-dblclick: eight clk_i rows match archived ground truth", got == expected,
          (f"got={sorted(got)} missing={sorted(expected-got)} extra={sorted(got-expected)}" if nb
           else "blocked: waveform clk_i name was not available after setup"))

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
nb = name_el.bounding_box() if name_el else None
if not nb:
    ck.report("wave CANVAS alt-dblclick adds second Loads group", False,
              "blocked: waveform clk_i name row has no visible geometry")
    ck.summary()
    raise SystemExit(1)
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
