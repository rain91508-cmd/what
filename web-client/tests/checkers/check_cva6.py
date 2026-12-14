"""cva6 regression checker (pack member): covers the user-found issues the
struct/dtype pack does not exercise - snap-to-transition family, B3 member
transitions, Finding 2 member-row hole at zoom, Finding 5 scroll render,
B1 declaration jumps, B2 member-select drivers, Finding 3 const-driver
trace chain.

Runs against the MAIN server (18080) with the cva6 KDB + FST.
Member-waveform assertions use a screenshot pixel-edge oracle (per-row
band ink/edge counts; the waveform canvas is an OffscreenCanvas, so
in-page pixel reads are impossible).
Output: cva6-reg.txt + "SUMMARY cva6-reg: N/N passed".

Phase order matters: the snap probes run first, in the clean
clk+btb_update-only configuration they were proven in; the phases that
add signals, resize the viewport or scroll run afterwards.
"""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
from playwright.sync_api import sync_playwright

ck = harness2.Checker("cva6-reg")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)
harness2.connect(pg, port="18080")
ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))

def try_wave_dialog(wait_item_s=30):
    # Wait until the dialog AND its cva6 item have actually rendered
    # before clicking: under server load the list renders late, and an
    # early OK closes the dialog with nothing selected, after which no
    # retry can find it again.
    t0 = time.time()
    while time.time() - t0 < wait_item_s:
        if 'Waveform "cva6" loaded' in pg.inner_text("body"):
            return True
        has = pg.evaluate("""() => {
          const ov = document.querySelector('.dialog-overlay');
          if (!ov) return false;
          return [...ov.querySelectorAll('*')].some(e => e.children.length === 0
            && (e.innerText||'').trim() === 'cva6');
        }""")
        if has: break
        time.sleep(1)
    else:
        return False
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
    for _ in range(15):
        time.sleep(2)
        if 'Waveform "cva6" loaded' in pg.inner_text("body"):
            return True
    return False

wave_ok = try_wave_dialog()
if not wave_ok:
    # the dialog is gone and nothing loaded: reset the app and redo it
    harness2.connect(pg, port="18080")
    ck.say("kdb load (retry):", harness2.load_kdb(pg, "cva6"))
    wave_ok = try_wave_dialog()
ck.say("wave load:", wave_ok)
if not wave_ok:
    ck.report("setup: cva6 wave loaded", False, "wave dialog flow failed")
    ck.summary(); b.close(); pw.stop(); sys.exit(0)
harness2.click_toolbar(pg, "Add Waveform Tab"); time.sleep(1.5)

def tree_box(name):
    return pg.evaluate("""(nm) => {
      const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0
        && (e.innerText||'').trim() === nm && e.getBoundingClientRect().width > 0
        && e.getBoundingClientRect().left < 300 && e.getBoundingClientRect().top > 60);
      if (!els.length) return null;
      els.sort((a, b2) => a.getBoundingClientRect().top - b2.getBoundingClientRect().top);
      const r = els[0].getBoundingClientRect();
      return {x: r.left + 8, y: r.top + 5};
    }""", name)

box = tree_box("i_frontend")
pg.mouse.click(box["x"], box["y"]); time.sleep(2)

def panel_row(name):
    """The signal panel's row element for `name` (carries
    data-signal-global-id; the waveform name column does not)."""
    return pg.evaluate("""(nm) => {
      const els = [...document.querySelectorAll('[data-signal-global-id]')];
      for (const e of els) {
        const t = (e.innerText||'').split(String.fromCharCode(10)).join(' ').trim();
        if (t.startsWith(nm) || t.includes(nm + '[')) {
          const r = e.getBoundingClientRect();
          if (r.width > 0) return {x: r.left + 42, y: r.top + r.height / 2, text: t.slice(0, 60)};
        }
      }
      return null;
    }""", name)

def add_to_wave(name):
    inp = pg.query_selector("input[placeholder='Search signals...']")
    inp.fill(""); time.sleep(0.5)
    inp.fill(name); time.sleep(1.2)
    row = panel_row(name)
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

setup_ok = add_to_wave("clk_i") and add_to_wave("btb_update")
ck.say("add signals:", setup_ok)
time.sleep(1)

def expand_wave_row(substr):
    exp = pg.evaluate("""(s) => {
      const n = [...document.querySelectorAll('.waveform-signal-name')]
        .filter(e => (e.innerText||'').includes(s))[0];
      if (!n) return null;
      const r = n.getBoundingClientRect();
      return {x: r.left - 12, y: r.top + r.height / 2};
    }""", substr)
    if exp: pg.mouse.click(exp["x"], exp["y"]); time.sleep(2)
    return bool(exp)

expand_wave_row("btb_update")

GEO = pg.evaluate("""() => {
  const c = document.querySelector('canvas');
  const r = c.getBoundingClientRect();
  return {left: r.left, top: r.top, width: r.width, height: r.height};
}""")
CL, CT, CW = GEO["left"], GEO["top"], GEO["width"]
ck.say("canvas:", GEO)

def row_cy(label):
    return pg.evaluate("""(lb) => {
      const n = [...document.querySelectorAll('.waveform-signal-name')]
        .filter(e => (e.innerText||'').trim() === lb)[0];
      if (!n) return null;
      const r = n.getBoundingClientRect();
      return r.top + r.height / 2;
    }""", label)

def wave_names():
    return pg.evaluate("""() => [...document.querySelectorAll('.waveform-signal-name')]
      .map(e => (e.innerText||'').trim())""")

def band_stats(labels):
    """Screenshot pixel oracle: per requested row label, the ink-column
    profile of its canvas band -> {edges, inkCols, profile}.
    (The waveform canvas is an OffscreenCanvas, so main-thread
    getImageData is impossible; the page screenshot is the oracle.)"""
    rects = pg.evaluate("""(labels) => {
      const c = document.querySelector('canvas');
      const cr = c.getBoundingClientRect();
      const out = {canvas: {left: cr.left, top: cr.top, width: cr.width}};
      const names = [...document.querySelectorAll('.waveform-signal-name')];
      for (const lb of labels) {
        const n = names.filter(e => (e.innerText||'').trim() === lb)[0];
        if (!n) { out[lb] = null; continue; }
        const r = n.getBoundingClientRect();
        out[lb] = {top: r.top, height: r.height};
      }
      return out;
    }""", labels)
    from PIL import Image
    import io
    img = Image.open(io.BytesIO(pg.screenshot())).convert("RGB")
    scale = img.width / 1600.0
    cav = rects["canvas"]
    x0 = int(cav["left"] * scale)
    x1 = int((cav["left"] + cav["width"]) * scale)
    out = {}
    for lb in labels:
        rc = rects.get(lb)
        if not rc:
            out[lb] = None; continue
        y0 = int(rc["top"] * scale)
        y1 = int((rc["top"] + rc["height"]) * scale)
        strip = img.crop((x0, y0, x1, y1))
        w, h = strip.size
        px = strip.load()
        from collections import Counter
        freq = Counter()
        for yy in range(0, h, 2):
            for xx in range(0, w, 4):
                freq[px[xx, yy]] += 1
        bg = freq.most_common(1)[0][0]
        ink_cols, edges, prev = 0, 0, False
        prof = []
        for xx in range(w):
            ink = False
            for yy in range(2, h - 2):
                p = px[xx, yy]
                if abs(p[0] - bg[0]) + abs(p[1] - bg[1]) + abs(p[2] - bg[2]) > 60:
                    ink = True; break
            if ink: ink_cols += 1
            if ink != prev: edges += 1; prev = ink
            prof.append("1" if ink else "0")
        out[lb] = {"edges": edges, "inkCols": ink_cols, "profile": "".join(prof)}
    return out

def cursor_val():
    return pg.evaluate("""() => {
      const inp = [...document.querySelectorAll('input')]
        .filter(e => (e.title||'').startsWith('Cursor position'))[0];
      return inp ? parseFloat(inp.value) : null;
    }""")

def click_settled(x_page, y_page, min_wait=2.5, tag=None):
    pg.mouse.click(x_page, y_page)
    last, stable = None, 0
    traj = []
    t0 = time.time()
    while time.time() - t0 < 30:
        v = cursor_val()
        if not traj or traj[-1] != v:
            traj.append(v)
        if v == last:
            stable += 1
            # the exact snap lookup is async; the cursor sits at the raw
            # position while it is in flight, so require a minimum
            # elapsed time before stability counts as settled
            if stable >= 8 and time.time() - t0 >= min_wait:
                if tag: ck.say(f"settled {tag}: traj={traj} t={time.time()-t0:.1f}s")
                return v
        else:
            last, stable = v, 0
        time.sleep(0.3)
    if tag: ck.say(f"settled {tag}: TIMEOUT traj={traj}")
    return last

def calibrate():
    y = CT + 10
    c1 = click_settled(CL + 1, y)
    c2 = click_settled(CL + CW - 2, y)
    tpp = (c2 - c1) / (CW - 3)
    return c1 - tpp, tpp, tpp * CW

def x_of(t, ts, tpp): return CL + (t - ts) / tpp
def raw_of(x, ts, tpp): return ts + (x - CL) * tpp

# ---------------- Snap family (clean configuration first) ----------------
ts, tpp, rng = calibrate()
ck.say(f"cal: start={ts:.2f} tpp={tpp:.3f} range={rng:.1f}")
py = row_cy("btb_update[128:0]")
vy = row_cy("valid")
cur = click_settled(x_of(595, ts, tpp), py)
ck.report("snap near edge snaps (595->605)", cur == 605, f"cursor={cur}")
far_t = 605 - (10 * tpp + 20)  # outside the fixed 10px snap window at
# any canvas width (a fixed 565 flipped when the wider left panels
# raised tpp from 3.59 to ~4.53 and the window grew past 40 units)
cur = click_settled(x_of(far_t, ts, tpp), py)
ck.report("snap far click does not reach edge",
          cur is not None and cur != 605 and abs(cur - far_t) <= 19, f"cursor={cur}")
# Member-row snap: sweep the valid row. Do NOT assert one specific
# edge coordinate - valid's edges sit ~3.6-14 ns apart and the pixel
# grid (3.59 ns/px) makes individual landings coincide with the raw
# click position. The regression signatures are: clicks move onto an
# edge within the 5px window (never a far bucket representative),
# and most clicks in a dense region snap at all (pre-fix: none did).
landings = []
for t in range(560, 681, 15):
    x = x_of(t, ts, tpp)
    raw = raw_of(x, ts, tpp)
    cur = click_settled(x, vy, min_wait=3.5, tag=f"valid sweep {t}")
    landings.append((raw, cur))
ck.say("member sweep landings:", landings)
snapped = [(r, c) for r, c in landings if c is not None and abs(c - r) >= 0.6]
ck.report("snap member row engages (sweep)",
          len(snapped) >= 5, f"snapped={len(snapped)}/{len(landings)} {landings}")
ck.report("snap member landings within 10px window",
          all(abs(c - r) <= 10.5 * tpp for r, c in landings if c is not None),
          f"{landings}")
for _ in range(4):
    pg.click("button[title='Zoom In']"); time.sleep(0.8)
ts2, tpp2, rng2 = calibrate()
ck.say(f"cal deep: start={ts2:.2f} tpp={tpp2:.4f} range={rng2:.1f}")
vy2 = row_cy("valid")
x = CL + round(CW * 0.45)
raw = raw_of(x, ts2, tpp2)
if abs(raw - round(raw)) < 0.35:
    x += 2; raw = raw_of(x, ts2, tpp2)
cur = click_settled(x, vy2)
ck.report("snap deep-zoom click not integer-quantized",
          cur is not None and abs(cur - raw) <= 0.3,
          f"raw={raw:.2f} cursor={cur}")
pg.click("button[title='Zoom Full']"); time.sleep(1.5)

def band_stats_safe(labels):
    try:
        return band_stats(labels)
    except Exception as e:
        ck.say(f"band_stats {labels} raised:", repr(e)[:200])
        return {}

# ---------------- B3: member rows carry their OWN transitions ----------------
st = band_stats_safe(["pc", "target_address"])
ck.say("band stats:", {k: (None if v is None else {kk: v[kk] for kk in ("edges", "inkCols")})
                        for k, v in st.items()} if isinstance(st, dict) else st)
pc_st = st.get("pc") if isinstance(st, dict) else None
tg_st = st.get("target_address") if isinstance(st, dict) else None
ck.report("B3 pc has own transitions",
          bool(pc_st) and pc_st["edges"] >= 15,
          f"pc={pc_st and pc_st['edges']}")
ck.report("B3 target_address has own transitions",
          bool(tg_st) and tg_st["edges"] >= 15,
          f"target={tg_st and tg_st['edges']}")
if pc_st and tg_st:
    same = sum(1 for a2, b2 in zip(pc_st["profile"], tg_st["profile"]) if a2 == b2)
    sim = same / max(1, len(pc_st["profile"]))
    ck.report("B3 members do not mirror each other", sim < 0.99, f"profile similarity={sim:.3f}")
else:
    ck.report("B3 members do not mirror each other", False, "band stats missing")

# ---------------- Finding 2: member rows survive zoom ----------------
for _ in range(2):
    pg.click("button[title='Zoom In']"); time.sleep(1.2)
names_z = wave_names()
stz = band_stats_safe(["pc", "target_address"])
ck.say("band stats at zoom:", {k: (None if v is None else {kk: v[kk] for kk in ("edges", "inkCols")})
                                for k, v in stz.items()} if isinstance(stz, dict) else stz)
ck.report("F2 member rows present at zoom-in",
          all(any(m in n for n in names_z) for m in ("valid", "pc", "target_address")),
          f"names={names_z}")
ck.report("F2 member waveforms render at zoom-in",
          isinstance(stz, dict) and all(stz.get(m) and stz[m]["edges"] >= 5
                                         for m in ("pc", "target_address")),
          f"stats={stz}")
pg.click("button[title='Zoom Full']"); time.sleep(1.5)

# ---------------- Finding 5: burst scroll keeps rows rendered ----------------
add_to_wave("bht_q")
add_to_wave("bht_update")
add_to_wave("rst_ni")
add_to_wave("ras_predict")
time.sleep(1)
expand_wave_row("bht_update")
names_all = wave_names()
ck.say("rows before scroll:", len(names_all), names_all)
pg.set_viewport_size({"width": 1600, "height": 450})
time.sleep(1.5)
first_cy = row_cy(names_all[0]) if names_all else CT + 60
pg.mouse.move(CL - 100, first_cy or CT + 60)
for _ in range(6):
    pg.mouse.wheel(0, 2400)
    time.sleep(0.15)
time.sleep(2)
names_after = wave_names()
tail = names_after[-2:] if len(names_after) >= 2 else names_after
stt = band_stats_safe(tail) if tail else {}
ink_tail = {k: (v or {}).get("inkCols") for k, v in stt.items()} if isinstance(stt, dict) else {}
ck.report("F5 rows still rendered after burst scroll",
          len(names_after) >= 10 and all(v for v in ink_tail.values()),
          f"names={len(names_after)} tail ink={ink_tail}")
for _ in range(6):
    pg.mouse.wheel(0, -2400)
    time.sleep(0.15)
time.sleep(1)
pg.set_viewport_size({"width": 1600, "height": 950})
time.sleep(1.5)

# ---------------- Source phase: B1 jumps ----------------
box = tree_box("i_frontend")
pg.mouse.dblclick(box["x"], box["y"]); time.sleep(3)

def source_state(tag):
    prev, st = None, {}
    for _ in range(24):
        st = pg.evaluate("""() => {
          const out = {lineNo: null, text: null, tabs: [], async: false};
          const cl = document.querySelector('.monaco-editor .current-line');
          if (cl) {
            const top = cl.getBoundingClientRect().top;
            const vl = [...document.querySelectorAll('.monaco-editor .view-lines .view-line')]
              .find(e => Math.abs(e.getBoundingClientRect().top - top) < 2);
            if (vl) out.text = vl.innerText;
            const n = [...document.querySelectorAll('.monaco-editor .margin-view-overlays .line-numbers')]
              .find(e => Math.abs(e.getBoundingClientRect().top - top) < 2);
            if (n) out.lineNo = n.innerText;
          }
          out.tabs = [...document.querySelectorAll('[title]')]
            .map(e => e.getAttribute('title')).filter(t => t && t.includes('.sv')).slice(0, 6);
          out.async = document.body.innerText.includes('AsyncDpRam');
          return out;
        }""")
        if st["lineNo"] and st["lineNo"] == prev:
            ck.say(tag, st); return st
        prev = st["lineNo"]
        time.sleep(0.6)
    ck.say(tag, "NO CURRENT LINE", st); return st

def find_panel_row(name):
    # restore the panel's module context first (a jump into another
    # file can move it), then poll the panel rows (data-signal-global-id)
    # until a row for THIS name renders
    box = tree_box("i_frontend")
    if box: pg.mouse.click(box["x"], box["y"]); time.sleep(1.5)
    inp = pg.query_selector("input[placeholder='Search signals...']")
    inp.fill(""); time.sleep(0.5)
    inp.fill(name)
    for _ in range(16):
        time.sleep(0.5)
        row = panel_row(name)
        if row:
            ck.say(f"panel row {name}:", row)
            return row
    return None

for name, expfile, expline in (("CVA6Cfg", "frontend.sv", "21"),
                               ("FETCH_FIFO_DEPTH", "ariane_pkg.sv", "169"),
                               ("bht_q", "frontend.sv", "105")):
    row = find_panel_row(name)
    if not row:
        ck.report(f"B1 jump {name}", False, "panel row not found"); continue
    pg.mouse.dblclick(row["x"], row["y"]); time.sleep(2.5)
    st = source_state(f"panel dblclick {name}:")
    ck.report(f"B1 jump {name} -> {expfile}:{expline}",
              st.get("lineNo") == expline and any(expfile in t for t in st.get("tabs", [])),
              f"state={st}")

# ---------------- B2: bht_update member-select drivers ----------------
def goto_line(n):
    pg.click(".monaco-editor"); time.sleep(0.4)
    pg.keyboard.press("Control+g"); time.sleep(0.6)
    pg.keyboard.type(str(n)); pg.keyboard.press("Enter"); time.sleep(1.2)

def dblclick_word(word, must_include=None):
    tok = None
    for _ in range(30):
        tok = pg.evaluate("""([word, inc]) => {
          const lines = [...document.querySelectorAll('.monaco-editor .view-lines .view-line')];
          for (const vl of lines) {
            if (inc && !vl.innerText.includes(inc)) continue;
            const spans = [...vl.querySelectorAll('span')].filter(s2 => (s2.innerText||'').includes(word));
            if (spans.length) {
              const sp = spans[0];
              const r = sp.getBoundingClientRect();
              const idx = (sp.innerText||'').indexOf(word);
              const frac = (idx + word.length / 2) / (sp.innerText||'x').length;
              return {x: r.left + r.width * frac, y: r.top + r.height / 2, lineText: vl.innerText.slice(0, 60)};
            }
          }
          return null;
        }""", [word, must_include])
        if tok: break
        time.sleep(0.5)
    if tok:
        pg.mouse.dblclick(tok["x"], tok["y"])
    return tok

# B2 needs the editor on frontend.sv; if the B1 chain ended elsewhere,
# recover with the f18 navigation (tree dblclick -> instantiation token)
cur_tabs = pg.evaluate("""() => [...document.querySelectorAll('[title]')]
  .map(e => e.getAttribute('title')).filter(t => t && t.includes('.sv'))""")
if not any("frontend.sv" in t for t in cur_tabs):
    ck.say("B2 recovery: navigating to frontend.sv, tabs were:", cur_tabs)
    box = tree_box("i_frontend")
    if box: pg.mouse.dblclick(box["x"], box["y"]); time.sleep(3)
    dblclick_word("i_frontend", "i_frontend")
    time.sleep(3)

goto_line(332)
dblclick_word("bht_update", "bht_update.valid")
time.sleep(5)

def open_drivers_tab():
    tab = pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div,span,button')].filter(e =>
        (e.innerText||'').trim().startsWith('Drivers') && e.getBoundingClientRect().top > 400
        && e.getBoundingClientRect().width > 0);
      if (!els.length) return null;
      const r = els[0].getBoundingClientRect();
      return {x: r.left + 10, y: r.top + 5};
    }""")
    if tab: pg.mouse.click(tab["x"], tab["y"]); time.sleep(2)
    return bool(tab)

open_drivers_tab()
drv = pg.evaluate("""() => {
  const rows = [...document.querySelectorAll('.driver-signal-name')].map(e => {
    const row = e.parentElement;
    return {name: e.innerText, rowText: row ? row.innerText.split(String.fromCharCode(10)).join(' | ') : ''};
  });
  return rows;
}""")
ck.say("bht_update driver rows:", drv)
drv_text = " ".join(r["rowText"] for r in drv)
ck.report("B2 bht_update drivers = resolved_branch_i @332/334/335",
          all(s in drv_text for s in ("resolved_branch_i", "332", "334", "335")),
          f"rows={drv}")

# ---------------- Finding 3: const-driver trace chain ----------------
# The gesture that sets the MessageWindow's driver list is a trace:
# double-clicking the signal's name in the source (this is also how
# B2's bht_update set got displayed). Trace bht_q from its 465
# assignment; the editor jumps to the first driver (434) and the
# Drivers tab then holds bht_q's set.
goto_line(465)
dblclick_word("bht_q", "bht_prediction")
st = source_state("F3 source trace:")
ck.report("F3 source trace works (->434)",
          st.get("lineNo") == "434", f"state={st}")
open_drivers_tab()

def read_driver_rows():
    return pg.evaluate("""() => {
      const names = [...document.querySelectorAll('.driver-signal-name')];
      return names.map(n => {
        const row = n.parentElement;
        return {name: n.innerText, rowText: row ? row.innerText.split(String.fromCharCode(10)).join(' | ') : ''};
      });
    }""")

panel = read_driver_rows()
for _ in range(20):
    joined = " ".join(r["rowText"] for r in panel)
    if "434" in joined or "constant" in joined.lower():
        break
    time.sleep(0.5)
    panel = read_driver_rows()
ck.say("bht_q driver rows:", panel)
# Driver groups ACCUMULATE in the panel (B2's bht_update group is
# still there, rows 0-2); read_driver_rows flattens all groups, so
# the F3 rows must be located by content, not by global position.
# The bht_q group is the last one: its const row (@434) is the last
# row mentioning 434, and the @465 row follows it.
const_idx = None
for i, r in enumerate(panel):
    if "434" in r["rowText"]:
        const_idx = i
ck.report("F3 const driver row labelled as constant",
          const_idx is not None and "constant" in panel[const_idx]["rowText"].lower(),
          f"rows={panel}")

def dblclick_driver_row(idx):
    # Click the row's NAME span, not the row's right edge: the right
    # edge is where the L-traces button sits, and pressing it fires a
    # load trace that switches the MessageWindow to the Loads tab -
    # unmounting every driver row for the next click. (The row jump
    # still fired on those clicks, via event bubbling, which masked
    # this for a long time.) The row may also sit below the panel's
    # fold (groups accumulate), so scroll it into view first.
    box = pg.evaluate("""(idx) => {
      const n = document.querySelectorAll('.driver-signal-name')[idx];
      if (!n) return null;
      (n.parentElement || n).scrollIntoView({block: 'center'});
      const r = n.getBoundingClientRect();
      return {x: r.left + 12, y: r.top + r.height / 2};
    }""", idx)
    time.sleep(0.6)
    if box: pg.mouse.dblclick(box["x"], box["y"]); time.sleep(2.5)
    return bool(box)

if const_idx is not None and const_idx + 1 < len(panel) and "465" in panel[const_idx + 1]["rowText"]:
    dblclick_driver_row(const_idx)
    st = source_state("F3 const jump:")
    ck.report("F3 const driver jumps to frontend.sv:434",
              st.get("lineNo") == "434" and not st.get("async"), f"state={st}")
    dblclick_driver_row(const_idx + 1)
    st = source_state("F3 second driver jump:")
    ck.report("F3 second driver jumps to frontend.sv:465",
              st.get("lineNo") == "465", f"state={st}")
    # Defect 4: repeating the same jump after scrolling away must
    # re-centre the target line in the viewport (jumpSeq discriminator)
    goto_line(700)
    open_drivers_tab()
    dblclick_driver_row(const_idx)
    st = source_state("F3 repeat const jump:")
    vis = pg.evaluate("""() => {
      const ed = document.querySelector('.monaco-editor');
      const cl = document.querySelector('.monaco-editor .current-line');
      if (!ed || !cl) return false;
      const er = ed.getBoundingClientRect(), cr = cl.getBoundingClientRect();
      return cr.top >= er.top && cr.bottom <= er.bottom;
    }""")
    ck.report("F3 repeat jump re-centres line 434",
              st.get("lineNo") == "434" and vis, f"state={st} visible={vis}")
else:
    for tag in ("F3 const driver jumps to frontend.sv:434",
                "F3 second driver jumps to frontend.sv:465",
                "F3 repeat jump re-centres line 434"):
        ck.report(tag, False, "driver panel rows missing")


ck.summary()
b.close(); pw.stop()
