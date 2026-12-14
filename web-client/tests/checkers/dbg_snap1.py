"""Snap-to-transition comprehensive test on the archived CVA6 example pair.

Phases:
 1. calibrate viewport via ruler clicks (ruler never snaps)
 2. discover btb_update[128:0] vector edges via snap-assisted scan
 3. distance ladder around a sparse edge at default zoom -> empirical px threshold
 4. midpoint + group-row + ruler controls
 5. zoom-in ladder until range < 250 (floor regime) -> threshold growth
 6. clk grid at deep zoom, then LoD>=1 bucket probe at mid zoom
"""
import os
import time
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
from playwright.sync_api import sync_playwright

ck = harness2.Checker("snap1")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)
setup_errors = []
try:
    harness2.connect(pg, port="18080")
except Exception as exc:
    setup_errors.append(f"WHAT connection failed: {exc}")
try:
    kdb_ok = harness2.load_kdb(pg, "cva6")
except Exception as exc:
    kdb_ok = False
    setup_errors.append(f"cva6 KDB selection/load failed: {exc}")
ck.say("kdb load:", kdb_ok)
if not kdb_ok:
    setup_errors.append("cva6 KDB did not report parsed successfully")
time.sleep(1)
pg.set_viewport_size({"width": 1600, "height": 950})
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  const btn = ov && [...ov.querySelectorAll('button')].find(x => /Cancel|Close/.test((x.innerText||'').trim()));
  if (btn) btn.click();
}""")
time.sleep(0.4)
opened = harness2.click_toolbar_matching(pg, "open", "waveform")
ck.say("open waveform toolbar button:", opened)
if not opened:
    setup_errors.append("Open Waveform toolbar button was not found")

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
ck.say("wave dialog item:", wave_item)
if wave_item:
    time.sleep(0.5)
    ok_clicked = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      const btn = ov && [...ov.querySelectorAll('button')].find(x => (x.innerText||'').trim() === 'OK');
      if (btn) { btn.click(); return true; }
      return false;
    }""")
    if not ok_clicked:
        setup_errors.append("waveform picker had no OK button after selecting cva6")
else:
    setup_errors.append("cva6 FST was not listed by the configured WHAT server")
wave_ok = False
for _ in range(60):
    if 'Waveform "cva6" loaded' in pg.inner_text("body"):
        wave_ok = True
        break
    time.sleep(0.5)
ck.say("wave load:", wave_ok)
if not wave_ok:
    setup_errors.append("cva6 waveform did not report loaded; check the local KDB/FST pair")

wave_tab_title = harness2.click_toolbar_matching(pg, "add", "waveform") if wave_ok else None
ck.say("Add Waveform Tab:", wave_tab_title)
if not wave_tab_title:
    setup_errors.append("Add Waveform Tab control was unavailable")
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
    if not active_wave:
        setup_errors.append("Add Waveform Tab did not activate a waveform tab")
if not pg.query_selector('input[placeholder="Search signals..."]'):
    panel_open = harness2.click_button(pg, "⌇+")
    ck.say("signal panel opened:", panel_open)
    time.sleep(1)
module_ok = harness2.select_module(pg, "i_frontend")
ck.say("tree i_frontend selected:", module_ok)
if not module_ok:
    setup_errors.append("visible i_frontend hierarchy entry was not found")

def add_to_wave(name):
    inp = pg.query_selector("input[placeholder='Search signals...']")
    if not inp:
        setup_errors.append(f"signal search input missing while adding {name}")
        return False
    inp.fill("")
    time.sleep(0.4)
    inp.fill(name)
    time.sleep(1.2)
    row = harness2.signal_row(pg, name)
    if not row:
        setup_errors.append(f"{name} is absent from the visible i_frontend signal rows")
        return False
    target = harness2.signal_row_target(row)
    if not target:
        setup_errors.append(f"{name} row has no interactive signal body")
        return False
    title = target.get_attribute("title") or ""
    if "add" not in title.lower() or "waveform" not in title.lower():
        setup_errors.append(f"{name} row is not in waveform-add mode: {title!r}")
        return False
    before = pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length")
    target.dblclick()
    dialog = None
    for _ in range(30):
        dialog = pg.evaluate("""() => {
          const ov = document.querySelector('.dialog-overlay');
          return ov ? {text: (ov.innerText||'').trim(), buttons: [...ov.querySelectorAll('button')].map(b => (b.innerText||'').trim())} : null;
        }""")
        if dialog:
            button = pg.evaluate("""() => {
              const ov = document.querySelector('.dialog-overlay');
              const b = ov && [...ov.querySelectorAll('button')].find(x => /^(Confirm|OK|Add|Load)$/.test((x.innerText||'').trim()));
              if (b) { b.click(); return true; }
              return false;
            }""")
            if button:
                ck.say(f"{name} add confirmation:", dialog.get("text", ""))
        count = pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length")
        if count > before:
            return True
        time.sleep(0.5)
    detail = f"visible row did not add after double-click; dialog={dialog}"
    setup_errors.append(f"{name} signal add failed (possible KDB/FST incompatibility or UI interaction): {detail}")
    return False

ck.say("add clk_i:", add_to_wave("clk_i"))
ck.say("add btb_update:", add_to_wave("btb_update"))
time.sleep(1)
exp = pg.evaluate("""() => {
  const n = [...document.querySelectorAll('.waveform-signal-name')]
    .find(e => (e.innerText||'').includes('btb_update'));
  if (!n) return null;
  const r = n.getBoundingClientRect();
  return {x: r.left - 12, y: r.top + r.height / 2};
}""")
if exp:
    pg.mouse.click(exp["x"], exp["y"])
    time.sleep(2)
else:
    setup_errors.append("btb_update waveform row was not rendered for expansion")

GEO = pg.evaluate("""() => {
  const cs = [...document.querySelectorAll('canvas')];
  const c = cs.find(x => { const r = x.getBoundingClientRect(); return r.width > 400 && r.height > 200; });
  if (!c) return null;
  const r = c.getBoundingClientRect();
  return {left: r.left, top: r.top, width: r.width, height: r.height};
}""")
ck.say("canvas:", GEO)
if GEO:
    CL, CT, CW = GEO["left"], GEO["top"], GEO["width"]
else:
    CL, CT, CW = 0, 0, 0
    setup_errors.append("visible waveform canvas geometry was not found")

def row_cy(label):
    return pg.evaluate("""(lb) => {
      const n = [...document.querySelectorAll('.waveform-signal-name')].find(e => {
        const text = (e.innerText||'').trim();
        const full = e.getAttribute('title') || '';
        return text === lb || text.endsWith('.' + lb) || full.endsWith('.' + lb);
      });
      if (!n) return null;
      const r = n.getBoundingClientRect();
      return r.top + r.height / 2;
    }""", label)

def cursor_val():
    return pg.evaluate("""() => {
      const inp = [...document.querySelectorAll('input')]
        .filter(e => (e.title||'').startsWith('Cursor position'))[0];
      return inp ? parseFloat(inp.value) : null;
    }""")

def wait_cursor(stable=2):
    last, n = None, 0
    for _ in range(20):
        v = cursor_val()
        if v == last:
            n += 1
            if n >= stable: return v
        else:
            last, n = v, 0
        time.sleep(0.25)
    return last

def click_at(x_page, y_page):
    pg.mouse.click(x_page, y_page)
    time.sleep(0.4)
    return wait_cursor()

def calibrate():
    """Ruler clicks at x=left+1 and x=left+W-2 -> (timeStart, timePerPx, range)."""
    if not GEO or CW <= 3:
        return None
    y = CT + 10
    c1 = click_at(CL + 1, y)
    c2 = click_at(CL + CW - 2, y)
    if c1 is None or c2 is None or c1 == c2:
        return None
    tpp = (c2 - c1) / (CW - 3)
    tstart = c1 - 1 * tpp
    return tstart, tpp, tpp * CW

def raw_time(x_page, tstart, tpp):
    return tstart + (x_page - CL) * tpp

def x_of(t, tstart, tpp):
    return CL + (t - tstart) / tpp

# ---------- phase 1+2: calibrate, find btb_update vector edges ----------
if setup_errors or not GEO:
    ck.say("SETUP FAILURE: snap phases blocked:", "; ".join(setup_errors) or "waveform canvas unavailable")
    ck.summary()
vy = row_cy("btb_update[128:0]")
gy = pg.evaluate("""() => {
  const n = [...document.querySelectorAll('.waveform-signal-name')][0];
  if (!n) return null;
  const r = n.getBoundingClientRect();
  return r.top + r.height / 2;
}""")
ck.say("btb_update vector row cy:", vy, "first row cy:", gy)
if vy is None or gy is None:
    names = pg.evaluate("""() => [...document.querySelectorAll('.waveform-signal-name')]
      .map(e => (e.innerText||'').trim()).filter(Boolean)""")
    ck.say("SETUP FAILURE: required waveform signal rows were not rendered; visible labels:", names[:8], "total:", len(names))
    ck.summary()
calibration = calibrate()
if calibration is None:
    ck.say("SETUP FAILURE: cursor position control did not provide usable ruler calibration.")
    ck.summary()
ts, tpp, rng = calibration
ck.say(f"calibration: timeStart={ts:.1f} tpp={tpp:.3f} range={rng:.1f}")
ck.say(f"code prediction: threshold_time=max(0.04*{rng:.0f},10)={max(0.04*rng,10):.1f} -> {max(0.04*rng,10)/tpp:.1f}px")

edges = set()
x = CL + 8
while x < CL + CW - 4:
    cur = click_at(x, vy)
    raw = raw_time(x, ts, tpp)
    if cur is not None and abs(cur - raw) > 0.75 * tpp:
        edges.add(cur)
    x += 15
edges = sorted(edges)
ck.say("btb_update vector edges found:", edges)

# ---------- phase 3: ladder around a well-isolated edge ----------
if len(edges) >= 2:
    # pick the edge with the largest min distance to a neighbour
    best, bestgap = None, -1
    for i, e in enumerate(edges):
        gaps = [abs(e - edges[j]) for j in range(len(edges)) if j != i]
        if min(gaps) > bestgap:
            best, bestgap = e, min(gaps)
    E = best
    ck.say(f"ladder edge E={E} nearest-neighbour gap={bestgap}")
    for d in (2, 5, 10, 15, 20, 25, 28, 30, 35, 40, 50, 70, 100):
        for sgn in (-1, 1):
            xx = x_of(E, ts, tpp) + sgn * d
            if xx <= CL + 1 or xx >= CL + CW - 2: continue
            cur = click_at(xx, vy)
            raw = raw_time(xx, ts, tpp)
            verdict = "SNAP->E" if cur == E else ("no-snap" if abs(cur - raw) <= 1 else f"SNAP->{cur}")
            ck.say(f"  d={sgn*d:+4d}px raw={raw:8.1f} cursor={cur} {verdict}")
    # ---------- phase 4: midpoint + controls ----------
    e2 = min(edges, key=lambda v: abs(v - E) if v != E else 1e18)
    mid = (E + e2) / 2
    cur = click_at(x_of(mid, ts, tpp), vy)
    ck.say(f"midpoint {mid:.1f} between {E} and {e2}: cursor={cur}")
    cur = click_at(x_of(E, ts, tpp), gy)
    ck.say(f"first-row (group) click at E x: cursor={cur} (raw would be ~{raw_time(x_of(E, ts, tpp), ts, tpp):.1f})")
    cur = click_at(x_of(E, ts, tpp), CT + 10)
    ck.say(f"ruler click at E x: cursor={cur}")

# ---------- phase 5: zoom-in ladders ----------
def set_start(v):
    pg.evaluate("""(v) => {
      const inp = [...document.querySelectorAll('input')]
        .filter(e => (e.title||'').startsWith('Viewport start'))[0];
      inp.focus(); inp.select();
      document.execCommand('insertText', false, String(v));
      inp.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true}));
    }""", int(v))
    time.sleep(1.2)

if len(edges) >= 2:
    for zi in range(6):
        pg.click("button[title='Zoom In']"); time.sleep(1.2)
        ts2, tpp2, rng2 = calibrate()
        ck.say(f"zoom {zi+1}: range={rng2:.1f} tpp={tpp2:.3f} pred_thr_px={max(0.04*rng2,10)/tpp2:.1f}")
        if not (ts2 <= E <= ts2 + rng2):
            set_start(max(0, E - rng2 / 2))
            ts2, tpp2, rng2 = calibrate()
            ck.say(f"  recentered: start={ts2:.1f} range={rng2:.1f}")
        vy2 = row_cy("btb_update[128:0]")
        for d in (5, 15, 29, 45, 70, 110, 180):
            xx = x_of(E, ts2, tpp2) + d
            if xx <= CL + 1 or xx >= CL + CW - 2: continue
            cur = click_at(xx, vy2)
            raw = raw_time(xx, ts2, tpp2)
            verdict = "SNAP->E" if cur == E else ("no-snap" if abs(cur - raw) <= 1 else f"SNAP->{cur}")
            ck.say(f"  z{zi+1} d=+{d}px raw={raw:8.1f} cursor={cur} {verdict}")
        if rng2 < 60: break
ck.summary()
