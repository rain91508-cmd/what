"""Waveform entry point: Alt+double-click clk_i's waveform name traces
its loads. Archived KDB ground truth: eight loads @ cva6.sv:320
(i_frontend, id_stage_i, issue_stage_i, ex_stage_i, commit_stage_i,
csr_regfile_i, controller_i, and instr_tracer_i.pck)."""
import os
import time
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
ck = harness2.Checker("loads-wave")
pw, b, pg = harness2.start_browser(ck)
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
    ck.say("SETUP FAILURE: cva6 KDB was not parsed; waveform checks will report the blocked state.")
time.sleep(2)
pg.set_viewport_size({"width": 1600, "height": 950})
time.sleep(1)

# Close the KDB picker if it remains open, then open the waveform picker.
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  const btn = ov && [...ov.querySelectorAll('button')].find(x => /Cancel|Close/.test((x.innerText||'').trim()));
  if (btn) btn.click();
}""")
time.sleep(0.4)
open_wave = harness2.click_toolbar_matching(pg, "open", "waveform")
ck.say("open waveform toolbar button:", open_wave)
if not open_wave:
    ck.say("SETUP FAILURE: Open Waveform toolbar button was not found.")

# Select the local cva6 FST and wait for the explicit loaded message.
wave_item = False
for _ in range(60):
    wave_item = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return false;
      const item = [...ov.querySelectorAll('*')].find(e => e.children.length === 0
        && (e.innerText||'').trim() === 'cva6');
      if (item) { item.click(); return true; }
      return false;
    }""")
    if wave_item:
        break
    time.sleep(0.5)
ck.say("wave dialog item:", bool(wave_item))
if not wave_item:
    ck.say("SETUP FAILURE: cva6 waveform is not listed; provide a local cva6 FST in the configured WHAT server wave directory.")
else:
    time.sleep(0.5)
    ok_clicked = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      const btn = ov && [...ov.querySelectorAll('button')].find(x => (x.innerText||'').trim() === 'OK');
      if (btn) { btn.click(); return true; }
      return false;
    }""")
    ck.say("wave dialog OK clicked:", ok_clicked)
    if not ok_clicked:
        ck.say("SETUP FAILURE: waveform picker had no OK button after selecting cva6.")
wave_ok = False
for _ in range(60):
    if 'Waveform "cva6" loaded' in pg.inner_text("body"):
        wave_ok = True
        break
    time.sleep(0.5)
ck.say("wave load:", wave_ok)
if not wave_ok:
    ck.say("SETUP FAILURE: cva6 waveform did not report loaded; check the local KDB/FST pairing and server fixture list.")

# Loading an FST is not enough: the SignalPanel adds signals only when an
# actual waveform tab is active. Create that tab before interacting with rows.
wave_tab_title = harness2.click_toolbar_matching(pg, "add", "waveform") if wave_ok else None
ck.say("Add Waveform Tab:", wave_tab_title)
if not wave_tab_title:
    ck.say("SETUP FAILURE: Add Waveform Tab toolbar control was unavailable.")
else:
    active_wave = False
    for _ in range(30):
        active_wave = pg.evaluate("""() => {
          const tab = document.querySelector('.tab-button.active');
          return !!tab && (tab.innerText||'').includes('Waveform');
        }""")
        if active_wave:
            break
        time.sleep(0.25)
    ck.say("waveform tab active:", active_wave)
    if not active_wave:
        ck.say("SETUP FAILURE: Add Waveform Tab did not activate a waveform tab.")

if not pg.query_selector('input[placeholder="Search signals..."]'):
    panel_open = harness2.click_button(pg, "⌇+")
    ck.say("signal panel opened:", panel_open)
    time.sleep(1)
module_ok = harness2.select_module(pg, "work@cva6")
ck.say("tree cva6 selected:", module_ok)
if not module_ok:
    ck.say("SETUP FAILURE: visible work@cva6 hierarchy entry was not found.")

inp = pg.query_selector('input[placeholder="Search signals..."]')
ck.say("panel search input:", bool(inp))
if inp:
    inp.fill("clk_i")
    time.sleep(2)
else:
    ck.say("SETUP FAILURE: signal search input was not found.")

row = harness2.signal_row(pg, "clk_i")
ck.say("panel clk_i row:", bool(row),
       "global ID:", row.get_attribute("data-signal-global-id") if row else None)
if not row:
    ck.say("SETUP FAILURE: clk_i was not found in the selected module's visible signal rows; check the KDB fixture or module selection.")
target = harness2.signal_row_target(row)
if row and not target:
    ck.say("SETUP FAILURE: clk_i row has no interactive signal body.")
before = pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length")
target_title = target.get_attribute("title") if target else None
ck.say("clk_i row interaction:", target_title)
if target and "add" in (target_title or "").lower() and "waveform" in (target_title or "").lower():
    target.dblclick()
    confirmed = False
    for _ in range(30):
        dialog = pg.evaluate("""() => {
          const ov = document.querySelector('.dialog-overlay');
          if (!ov) return null;
          return {text: (ov.innerText||'').trim(), buttons: [...ov.querySelectorAll('button')].map(b => (b.innerText||'').trim())};
        }""")
        if dialog:
            button = pg.evaluate("""() => {
              const ov = document.querySelector('.dialog-overlay');
              const b = ov && [...ov.querySelectorAll('button')].find(x => /^(Confirm|OK|Add|Load)$/.test((x.innerText||'').trim()));
              if (b) { const label = b.innerText.trim(); b.click(); return label; }
              return null;
            }""")
            if button:
                confirmed = True
                ck.say("signal-add confirmation:", button, dialog.get("text", ""))
        count = pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length")
        if count > before:
            break
        time.sleep(0.5)
    name_added = pg.evaluate("""() => [...document.querySelectorAll('.waveform-signal-name')]
      .some(e => (e.innerText||'').trim() === 'clk_i')""")
    if not name_added:
        note = "FST/KDB mismatch or signal-add interaction failed after a visible clk_i row"
        if dialog and not confirmed:
            note += f"; unresolved dialog: {dialog.get('text', '')}"
        ck.say("SETUP FAILURE:", note)
else:
    name_added = False
    if target:
        ck.say("SETUP FAILURE: panel is not in waveform-add mode; create/activate a waveform tab before double-clicking.")

# --- name-column trace entry (the wrapper takes over here) ---
name_el = None
for _ in range(20):
    name_el = pg.query_selector('.waveform-signal-name:text-is("clk_i")')
    if name_el:
        break
    time.sleep(0.5)
ck.say("waveform clk_i name:", bool(name_el))
if name_el:
    nb = name_el.bounding_box()
    if nb:
        pg.keyboard.down("Alt")
        pg.mouse.dblclick(nb["x"] + 20, nb["y"] + nb["height"] / 2)
        pg.keyboard.up("Alt")
        time.sleep(3)
    else:
        ck.say("SETUP FAILURE: waveform clk_i name has no visible geometry.")
else:
    ck.say("SETUP FAILURE: waveform clk_i row was not added; waveform NAME trace cannot run.")


def loads_tab_label():
    return pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
        && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
      return els.length ? els[0].innerText.trim() : null;
    }""")

ck.say("loads tab label:", loads_tab_label())
pg.evaluate("""() => {
  const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
    && /^Loads \\(\\d+\\)$/.test((e.innerText||'').trim()));
  if (els.length) els[0].click();
}""")
time.sleep(1)
ls = {"rows": [], "groupCount": None}
for _ in range(40):
    ls = pg.evaluate("""() => {
      const names = [...document.querySelectorAll('.load-signal-name')];
      const rows = names.map(nm => {
        const row = nm.parentElement;
        const cells = row ? [...row.children].map(c => (c.innerText||'').trim()) : [];
        return {name: (nm.innerText||'').trim(), cells};
      });
      const m = document.body.innerText.match(/\\(\\d+ loads\\)/g);
      return {rows, groupCount: m ? m[m.length - 1] : null};
    }""")
    if any("i_frontend" in r["name"] for r in ls["rows"]):
        break
    time.sleep(0.75)
got = set()
for r in ls["rows"]:
    nm = r["name"]
    if "[" in nm:
        nm = nm[:nm.index("[")]
    if nm.startswith("work@cva6."):
        nm = nm[len("work@cva6."):]
    line = None
    for c in r["cells"]:
        if c.isdigit():
            line = int(c)
    if line:
        got.add((nm, line))
expected = {("i_frontend.clk_i",320),("id_stage_i.clk_i",320),
            ("issue_stage_i.clk_i",320),("ex_stage_i.clk_i",320),
            ("commit_stage_i.clk_i",320),("csr_regfile_i.clk_i",320),
            ("controller_i.clk_i",320),("instr_tracer_i.pck",320)}
ck.report("wave alt-dblclick group shows (10 loads)", ls["groupCount"] == "(10 loads)", f"{ls['groupCount']}")
ck.report("clk_i load rows match ground truth", got == expected,
          f"missing={sorted(expected-got)} extra={sorted(got-expected)}")
ck.summary()
