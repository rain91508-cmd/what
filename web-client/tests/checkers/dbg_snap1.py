"""Snap-to-transition comprehensive test on cva6 (main server).

Phases:
 1. calibrate viewport via ruler clicks (ruler never snaps)
 2. discover btb_update.valid edges via snap-assisted scan
 3. distance ladder around a sparse edge at default zoom -> empirical px threshold
 4. midpoint + group-row + ruler controls
 5. zoom-in ladder until range < 250 (floor regime) -> threshold growth
 6. clk grid at deep zoom, then LoD>=1 bucket probe at mid zoom
"""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
from playwright.sync_api import sync_playwright

ck = harness2.Checker("snap1")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)
harness2.connect(pg, port="18080")
ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))
wave_ok = False
for attempt in range(3):
    pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return;
      const item = [...ov.querySelectorAll('*')].filter(e => e.children.length === 0
        && (e.innerText||'').trim() === 'cva6')[0];
      if (item) item.click();
    }""")
    time.sleep(1)
    pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return;
      const btn = [...ov.querySelectorAll('button')].filter(x => (x.innerText||'').trim() === 'OK')[0];
      if (btn) btn.click();
    }""")
    for _ in range(30):
        time.sleep(2)
        if 'Waveform "cva6" loaded' in pg.inner_text("body"):
            wave_ok = True; break
    if wave_ok: break
ck.say("wave load:", wave_ok)
harness2.click_button(pg, "⌇+"); time.sleep(1.5)
box = pg.evaluate("""() => {
  const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'i_frontend' && e.getBoundingClientRect().width > 0
    && e.getBoundingClientRect().left < 300 && e.getBoundingClientRect().top > 60);
  els.sort((a, b2) => a.getBoundingClientRect().top - b2.getBoundingClientRect().top);
  const r = els[0].getBoundingClientRect();
  return {x: r.left + 8, y: r.top + 5};
}""")
pg.mouse.click(box["x"], box["y"]); time.sleep(2)

def add_to_wave(name):
    inp = pg.query_selector("input[placeholder='Search signals...']")
    inp.fill(""); time.sleep(0.5)
    inp.fill(name); time.sleep(1.2)
    row = pg.evaluate("""(nm) => {
      const els = [...document.querySelectorAll('[data-signal-global-id]')];
      for (const e of els) {
        const t = (e.innerText||'').split(String.fromCharCode(10)).join(' ').trim();
        if (t.startsWith(nm) || t.includes(nm + '[')) {
          const r = e.getBoundingClientRect();
          if (r.width > 0) return {x: r.left + 42, y: r.top + r.height / 2};
        }
      }
      return null;
    }""", name)
    if not row: return False
    before = pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length")
    pg.mouse.dblclick(row["x"], row["y"]); time.sleep(2)
    for _ in range(12):
        for el in pg.query_selector_all("button"):
            try:
                if (el.inner_text() or "").strip() in ("Confirm", "OK") and el.is_visible():
                    el.click()
            except Exception:
                pass
        if pg.evaluate("() => document.querySelectorAll('.waveform-signal-name').length") > before:
            return True
        time.sleep(1.2)
    return False

ck.say("add clk_i:", add_to_wave("clk_i"))
ck.say("add btb_update:", add_to_wave("btb_update"))
time.sleep(1)
# expand btb_update
exp = pg.evaluate("""() => {
  const n = [...document.querySelectorAll('.waveform-signal-name')]
    .filter(e => (e.innerText||'').includes('btb_update'))[0];
  if (!n) return null;
  const r = n.getBoundingClientRect();
  return {x: r.left - 12, y: r.top + r.height / 2};
}""")
pg.mouse.click(exp["x"], exp["y"]); time.sleep(2)

GEO = pg.evaluate("""() => {
  const c = document.querySelector('canvas');
  const r = c.getBoundingClientRect();
  return {left: r.left, top: r.top, width: r.width, height: r.height};
}""")
ck.say("canvas:", GEO)
CL, CT, CW = GEO["left"], GEO["top"], GEO["width"]

def row_cy(label):
    return pg.evaluate("""(lb) => {
      const n = [...document.querySelectorAll('.waveform-signal-name')]
        .filter(e => (e.innerText||'').trim() === lb)[0];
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
    y = CT + 10
    c1 = click_at(CL + 1, y)
    c2 = click_at(CL + CW - 2, y)
    tpp = (c2 - c1) / (CW - 3)
    tstart = c1 - 1 * tpp
    return tstart, tpp, tpp * CW

def raw_time(x_page, tstart, tpp):
    return tstart + (x_page - CL) * tpp

def x_of(t, tstart, tpp):
    return CL + (t - tstart) / tpp

# ---------- phase 1+2: calibrate, find valid edges ----------
vy = row_cy("valid")
gy = pg.evaluate("""() => {
  const n = [...document.querySelectorAll('.waveform-signal-name')][0];
  const r = n.getBoundingClientRect();
  return r.top + r.height / 2;
}""")
ck.say("valid row cy:", vy, "first row cy:", gy)
ts, tpp, rng = calibrate()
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
ck.say("valid edges found:", edges)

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
        vy2 = row_cy("valid")
        for d in (5, 15, 29, 45, 70, 110, 180):
            xx = x_of(E, ts2, tpp2) + d
            if xx <= CL + 1 or xx >= CL + CW - 2: continue
            cur = click_at(xx, vy2)
            raw = raw_time(xx, ts2, tpp2)
            verdict = "SNAP->E" if cur == E else ("no-snap" if abs(cur - raw) <= 1 else f"SNAP->{cur}")
            ck.say(f"  z{zi+1} d=+{d}px raw={raw:8.1f} cursor={cur} {verdict}")
        if rng2 < 60: break
ck.summary()
