"""Tab UI checks: (1) Drivers/Loads tab selectors carry how-to-trace
title tooltips; (2) an expanded Loads group shows NO filter input."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
src = open(os.path.dirname(os.path.abspath(__file__)) + "/dbg_loads.py").read()
head = src.split('row = pg.query_selector')[0].replace('ck = harness2.Checker("loads-trace")', 'ck = harness2.Checker("tabui-reg")')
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

# open a Loads group and check there is no filter input
row = pg.query_selector('[data-signal-global-id="13285"]')
ck.say("panel row 13285:", bool(row))
if row:
    row.scroll_into_view_if_needed(); time.sleep(0.5)
    rb = row.bounding_box()
    pg.keyboard.down("Alt")
    pg.mouse.dblclick(rb["x"] + rb["width"] / 2, rb["y"] + rb["height"] / 2)
    pg.keyboard.up("Alt")
    time.sleep(3)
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
  const rows = document.querySelectorAll('.load-signal-name').length;
  return {filterInputs: inp.length, loadRows: rows};
}""")
ck.say("loads tab content:", filt)
ck.report("no filter input in Loads tab", filt["filterInputs"] == 0, f"{filt}")
ck.report("load rows still render", filt["loadRows"] > 0, f"rows={filt['loadRows']}")
ck.summary()
