"""REGRESSION (user-found issue, 2026-11-29): wave snap on structs.
Guards 96568b2: member bit-extract widths, one-sided snap undefined
poisoning, and the doubled 10px snap range.
Member transitions: valid 605/607. Parent transitions near 1025:
1001, 1023, 1025, 1043, 1053, 1175 (provider-verified)."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = "http://127.0.0.1:18080/"
_pre = open(os.path.dirname(os.path.abspath(__file__)) + "/dbg_snap1.py").read().split("# ---------- phase 1+2")[0]
_pre = _pre.replace('ck = harness2.Checker("snap1")', 'ck = harness2.Checker("snap-reg")')
# The stock preamble clicks the wave-dialog item/OK on a fixed schedule;
# if OK lands before the list renders it dismisses the picker unselected
# and every retry fails. Swap in a poll-for-item version.
_head, _rest = _pre.split("wave_ok = False", 1)
_, _tail = _rest.split('ck.say("wave load:", wave_ok)', 1)
_robust = '''wave_ok = False
for _ in range(60):
    _r = pg.evaluate("""() => {
      const ov = document.querySelector('.dialog-overlay');
      if (!ov) return 'no-dialog';
      const item = [...ov.querySelectorAll('*')].filter(e => e.children.length === 0
        && (e.innerText||'').trim() === 'cva6')[0];
      if (item) { item.click(); return 'clicked'; }
      return 'waiting';
    }""")
    if _r == 'clicked': break
    time.sleep(0.5)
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
'''
exec(_head + _robust + 'ck.say("wave load:", wave_ok)' + _tail)

def click_settled(x_page, y_page):
    pg.mouse.click(x_page, y_page)
    last, stable = None, 0
    t0 = time.time()
    while time.time() - t0 < 15:
        v = cursor_val()
        if v == last:
            stable += 1
            if stable >= 7:
                return v
        else:
            last, stable = v, 0
        time.sleep(0.3)
    return last

ts, tpp, rng = calibrate()
vy = row_cy("valid")
py_ = row_cy("btb_update[128:0]")
cases = [
    (vy, "member next-side", 590, 605),
    (vy, "member prev near", 610, 607),
    (vy, "member prev mid", 614, 607),
    (vy, "member prev range-edge", 632, 607),
    # No-snap targets are derived from the measured tpp: the product's
    # snap window is a fixed 10 screen px = 10*tpp time units, so a
    # fixed time target flips outcome when the canvas width changes
    # (left-panel defaults 300+250 -> 380+320 shrank the canvas and
    # raised tpp from 3.59 to ~4.53; fixed 653 sat inside the window).
    (vy, "member out-of-range", 607 + 10 * tpp + 20, None),
    (vy, "member far", 607 + 10 * tpp + 60, None),
    (py_, "parent prev on-edge", 1023, 1023),
    (py_, "parent prev nearer", 1029, 1025),
    (py_, "parent next nearer", 1041, 1043),
    (py_, "parent prev", 1063, 1053),
    (py_, "parent out-of-range", 1102, None),
]
for ry, label, target, expect in cases:
    x = CL + round((target - ts) / tpp)
    raw = ts + (x - CL) * tpp
    cur = click_settled(x, ry)
    if expect is None:
        ok = cur is not None and abs(cur - raw) <= 0.75 * tpp
        want = f"raw~{raw:.1f}"
    else:
        ok = cur == expect
        want = str(expect)
    ck.report(f"{label} raw={raw:.1f}", ok, f"cursor={cur} want={want}")
ck.summary()
