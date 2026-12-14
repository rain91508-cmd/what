"""Wave-snap regression against the archived CVA6 example pair.
The FST/KDB render btb_update as the vector btb_update[128:0]; its real
edges include 605/607 and 1001/1023/1025/1043/1053/1175."""
import os
import time
import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
import checker_env
src = checker_env.fixture_path("WHAT_DBG_SNAP_SCRIPT", checker_env.CHECKER_DIR / "dbg_snap1.py").read_text()
_pre = src.split("# ---------- phase 1+2")[0].replace('ck = harness2.Checker("snap1")', 'ck = harness2.Checker("snap-reg")')
exec(_pre)

# Fail every original assertion with a setup-specific reason rather than
# dereferencing absent rows/canvas geometry or attempting invalid clicks.
case_labels = [
    "vector next-side", "vector prev near", "vector prev mid", "vector prev range-edge",
    "vector out-of-range", "vector far", "vector edge on-edge", "vector prev nearer",
    "vector next nearer", "vector prev", "vector out-of-range far",
]
blockers = list(setup_errors)
visible_names = pg.evaluate("""() => [...document.querySelectorAll('.waveform-signal-name')]
  .map(e => (e.innerText||'').trim()).filter(Boolean)""")
ck.say("waveform labels for vector signal:", visible_names[:8], "total:", len(visible_names))
if not GEO:
    blockers.append("visible waveform canvas geometry is missing")
signal_name = "btb_update[128:0]"
if row_cy(signal_name) is None:
    blockers.append(f"waveform vector row {signal_name!r} is missing; rendered labels begin {visible_names[:8]}")
if not pg.locator('input[title^="Cursor position"]').count():
    blockers.append("cursor position control is missing")

if blockers:
    reason = "; ".join(dict.fromkeys(blockers))
    ck.say("SETUP FAILURE: snap assertions blocked:", reason)
    for label in case_labels:
        ck.report(f"{label} raw=unavailable", False, f"blocked by setup failure: {reason}")
    ck.summary()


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

calibration = calibrate()
if calibration is None:
    reason = "cursor position control did not provide usable ruler calibration"
    ck.say("SETUP FAILURE: snap assertions blocked:", reason)
    for label in case_labels:
        ck.report(f"{label} raw=unavailable", False, f"blocked by setup failure: {reason}")
    ck.summary()
ts, tpp, rng = calibration
vector_y = row_cy("btb_update[128:0]")
cases = [
    (vector_y, "vector next-side", 590, 605),
    (vector_y, "vector prev near", 610, 607),
    (vector_y, "vector prev mid", 614, 607),
    (vector_y, "vector prev range-edge", 632, 627),
    # No-snap targets are derived from measured tpp: the product's
    # snap window is fixed at 10 screen px = 10*tpp time units.
    (vector_y, "vector out-of-range", 607 + 10 * tpp + 20, None),
    (vector_y, "vector far", 607 + 10 * tpp + 60, None),
    (vector_y, "vector edge on-edge", 1023, 1023),
    (vector_y, "vector prev nearer", 1029, 1025),
    (vector_y, "vector next nearer", 1041, 1043),
    (vector_y, "vector prev", 1063, 1053),
    (vector_y, "vector out-of-range far", 1102, None),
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
