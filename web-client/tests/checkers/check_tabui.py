"""Tab UI checks: (1) Drivers/Loads tab selectors carry how-to-trace
title tooltips; (2) an expanded Loads group shows NO filter input."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
import checker_env
src = checker_env.fixture_path("WHAT_DBG_LOADS_SCRIPT", checker_env.CHECKER_DIR / "dbg_loads.py").read_text()
head = src.split("# --- trace signal ---")[0].replace('ck = harness2.Checker("loads-trace")', 'ck = harness2.Checker("tabui-reg")')
exec(head)

# fix-9 UI: the tab labels live in the selector menu — open it first
pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
time.sleep(0.6)
tabs = pg.evaluate("""() => {
  const out = {};
  for (const label of ['Drivers', 'Loads']) {
    const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
      && new RegExp('^' + label + ' \\\\(\\\\d+\\\\)$').test((e.innerText||'').trim()));
    if (els.length) {
      const host = els[0].closest('div[title]') || els[0].parentElement;
      out[label] = {selfTitle: els[0].getAttribute('title'), hostTitle: host ? host.getAttribute('title') : null};
    }
  }
  return out;
}""")
ck.say("tab titles:", tabs)
ck.report("Drivers tab tooltip", bool(tabs.get("Drivers", {}).get("selfTitle") or tabs.get("Drivers", {}).get("hostTitle")), f"{tabs.get('Drivers')}")
ck.report("Loads tab tooltip", bool(tabs.get("Loads", {}).get("selfTitle") or tabs.get("Loads", {}).get("hostTitle")), f"{tabs.get('Loads')}")

# Open a Loads group and check there is no filter input. The KDB global ID
# changes between fixture generations; resolve the current top-level clock by name.
row = harness2.signal_row(pg, "clk_i")
ck.say("panel clk_i row:", bool(row),
       "global ID:", row.get_attribute("data-signal-global-id") if row else None)
if not row:
    ck.say("SETUP FAILURE: clk_i was not found in the visible signal-panel results.")
target = harness2.signal_row_target(row)
if row and not target:
    ck.say("SETUP FAILURE: clk_i row has no interactive signal body.")
if target:
    row.scroll_into_view_if_needed(); time.sleep(0.5)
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
    ck.say("SETUP FAILURE: this KDB has no load edges for clk_i; Loads rows cannot render from this fixture.")
pg.evaluate("() => document.querySelector('.message-tab-menu-btn')?.click()")
time.sleep(0.6)
pg.evaluate("""() => {
  const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
    && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
  if (els.length) els[0].click();
}""")
time.sleep(1.5)
filt = pg.evaluate("""() => {
  const inp = [...document.querySelectorAll('input')].filter(i => (i.placeholder||'').includes('Filter loads'));
  const names = [...document.querySelectorAll('.load-signal-name')];
  const rows = names.map(nm => {
    const row = nm.parentElement;
    return {name: (nm.innerText||'').trim(),
      cells: row ? [...row.children].map(c => (c.innerText||'').trim()) : []};
  });
  return {filterInputs: inp.length, rows};
}""")
ck.say("loads tab content:", filt)
ck.report("no filter input in Loads tab", filt["filterInputs"] == 0, f"{filt}")
got = set()
for load in filt["rows"]:
    name = load["name"]
    if name.startswith("work@cva6."):
        name = name[len("work@cva6."):]
    if "[" in name:
        name = name[:name.index("[")]
    line = next((int(cell) for cell in load["cells"] if cell.isdigit()), None)
    if line is not None:
        got.add((name, line))
expected = {
    ("i_frontend.clk_i", 320), ("id_stage_i.clk_i", 320),
    ("issue_stage_i.clk_i", 320), ("ex_stage_i.clk_i", 320),
    ("commit_stage_i.clk_i", 320), ("csr_regfile_i.clk_i", 320),
    ("controller_i.clk_i", 320), ("instr_tracer_i.pck", 320),
}
ck.report("Loads rows match the eight archived clk_i loads", got == expected,
          f"got={sorted(got)} missing={sorted(expected-got)} extra={sorted(got-expected)}")
ck.summary()
