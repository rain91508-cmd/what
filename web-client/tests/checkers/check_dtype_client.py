import time, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
src = open(os.path.dirname(os.path.abspath(__file__)) + "/check_client.py").read()
head = src.split("with sync_playwright()")[0]
g = {"__name__": "harness"}
exec(compile(head, "check_client_head", "exec"), g)
from playwright.sync_api import sync_playwright

select_module, add_signal = g["select_module"], g["add_signal"]
wave_rows, find_row_idx = g["wave_rows"], g["find_row_idx"]
expand_scopes = g["expand_scopes"]
set_cursor, parse_val = g["set_cursor"], g["parse_val"]
URL = g["URL"]

WIDTH = {"e_state":2,"e_sparse":3,"e_color":32,"e_nib":4,"e_inline":2,
         "l_bit":1,"l_vec":8,"l_asc":8,"b_bit":1,"b_vec":16,"r_scalar":1,
         "w_wire":1,"t_byte":8,"t_short":16,"t_int":32,"t_integer":32,
         "t_long":64,"t_word":32,"v_signed":8,"l_wide":64}
ENUMS = {"e_state","e_sparse","e_color","e_nib","e_inline"}
import os
SKIP = set(filter(None, os.environ.get("SKIP", "").split(",")))
SIGS = [s for s in sorted(WIDTH) if s not in SKIP]
LITERALS = {"IDLE","REQ","ACK","DONE","S_A","S_B","S_C","S_E","RED","GREEN",
            "BLUE","N0","N1","N2","P0","P1","P2","P3"}

gold = {}
for line in open(os.environ.get("WHAT_DTYPE_GOLDEN_LOG", os.path.join(os.path.dirname(os.path.abspath(__file__)), "dtype_golden.log"))):
    m = re.match(r"GOLD t=(\d+) sig=(\S+) parent=(-?[0-9a-f]+)(.*)$", line.strip())
    if not m: continue
    t, sig, raw, rest = int(m.group(1)), m.group(2), m.group(3), m.group(4)
    val = int(raw, 10) & ((1 << WIDTH[sig]) - 1) if sig in ENUMS else int(raw, 16)
    lit = (re.search(r"lit=(\S+)", rest) or [None, None])[1]
    dm = re.search(r"dec=(-?\d+)", rest)
    gold.setdefault(sig, {})[t] = (val, lit, int(dm.group(1)) if dm else None)

out = os.path.dirname(os.path.abspath(__file__))
LOG = open(f"{out}/dtype-console.log", "w", buffering=1)
results = []
def say(*a):
    s = " ".join(str(x) for x in a); print(s, flush=True)
def report(tag, ok, detail=""):
    results.append((tag, ok))
    say(f"[{'PASS' if ok else 'FAIL'}] {tag} {detail if not ok else ''}")

def load_dtype(pg):
    pg.goto(URL, wait_until="networkidle", timeout=60000)
    time.sleep(2)
    for el in pg.query_selector_all("button"):
        if (el.get_attribute("title") or "") == "Connect to Server":
            el.click(); break
    time.sleep(1.5)
    for el in pg.query_selector_all("input"):
        if el.is_visible() and el.get_attribute("value") == "8080":
            el.fill("18081")
    for el in pg.query_selector_all("button"):
        if (el.inner_text() or "").strip() == "Connect":
            el.click(); break
    time.sleep(4)
    pg.get_by_text("dtype_test", exact=True).first.click(); time.sleep(1)
    for el in pg.query_selector_all("button"):
        if (el.inner_text() or "").strip() == "Download & Load":
            el.click(); break
    for i in range(40):
        time.sleep(3)
        if "KDB parsed successfully" in pg.inner_text("body"): break
    w = pg.get_by_text("dtype_test", exact=True)
    if w.count():
        w.last.click(); time.sleep(1)
        for el in pg.query_selector_all("button"):
            if (el.inner_text() or "").strip() == "OK":
                el.click(); break
    for i in range(20):
        time.sleep(2)
        if 'Waveform "dtype_test" loaded' in pg.inner_text("body"): break

def add_signal2(pg, rowlabel):
    """Harness add_signal with the panel finder relaxed to children<=1:
    plain (non-typedef) rows have a childless name span, typedef rows have 1."""
    if pg.query_selector(".dialog-overlay"):
        for el in pg.query_selector_all("button"):
            if (el.inner_text() or "").strip() in ("Confirm", "OK"):
                el.click(); break
        time.sleep(1)
    si = pg.get_by_placeholder("Search signals...")
    si.first.click(); si.first.fill(rowlabel.split("[")[0]); time.sleep(1.2)
    tgt = None
    for attempt in range(2):
        tgt = pg.evaluate("""(lbl) => {
          const els = [...document.querySelectorAll('span')];
          const a = els.find(e => e.children.length <= 1 && (e.innerText||'').startsWith(lbl) &&
            e.getBoundingClientRect().left > 300 && e.getBoundingClientRect().left < 690);
          if (!a) return null;
          const r = a.getBoundingClientRect();
          return {x: r.left + 30, y: r.top + 8};
        }""", rowlabel)
        if tgt: break
        si.first.click(); si.first.fill(rowlabel.split("[")[0]); time.sleep(2)
    if not tgt:
        return False
    pg.mouse.dblclick(tgt["x"], tgt["y"])
    for _ in range(20):
        time.sleep(0.5)
        body = pg.inner_text("body")
        if "Signal Not Found" in body:
            for el in pg.query_selector_all("button"):
                if (el.inner_text() or "").strip() == "OK":
                    el.click(); break
            time.sleep(1.5)
            return "notfound"
        clicked = False
        for el in pg.query_selector_all("button"):
            if (el.inner_text() or "").strip() == "Confirm":
                el.click(); clicked = True; break
        if clicked: break
    time.sleep(3.5)
    return True

def expand_dtype_scopes(pg):
    for _ in range(3):
        rows = wave_rows(pg)
        target = None
        for r in rows:
            if r["expander"] == "closed" and ("dtype_test_top" in r["name"] or r["name"] == "Group_1"):
                target = r["name"]; break
        if target is None:
            return
        if not g["click_expander"](pg, target):
            return
        time.sleep(1)

def read_dtype_values(pg):
    """Pair name cells (x 640..745) with value cells (x>=745) by y proximity.
    The harness wave_rows grouping misassigns values here because every row
    carries a Scope cell 3px above its name cell."""
    els = pg.evaluate("""() => {
      const out = [];
      document.querySelectorAll('div,span').forEach(e => {
        const r = e.getBoundingClientRect();
        if (r.left >= 540 && r.top > 120 && r.top < 990 && e.children.length === 0) {
          const t = (e.innerText||'').trim();
          if (t) out.push({t, x: Math.round(r.left), y: Math.round(r.top),
                           cx: Math.round(r.left + r.width/2), cy: Math.round(r.top + r.height/2)});
        }
      });
      return out;
    }""")
    names = [e for e in els if 640 <= e["x"] < 745 and e["t"] not in ("Name", "Group_1")
             and not re.fullmatch(r"\(\d+\)", e["t"])]
    # value text is right-aligned in its cell; long (64-bit) values overflow
    # left of x=745, so classify by center x instead of left edge
    values = [e for e in els if e["cx"] >= 760 and e["t"] != "Value"]
    out = {}
    for s in SIGS:
        nm = next((e for e in names if e["t"].startswith(s)), None)
        if not nm:
            out[s] = (None, None, None); continue
        val = min((v for v in values if abs(v["y"] - nm["y"]) <= 7),
                  key=lambda v: abs(v["y"] - nm["y"]), default=None)
        out[s] = (val["t"] if val else None, nm, val)
    return out

phase = sys.argv[1] if len(sys.argv) > 1 else "all"
with sync_playwright() as p:
    b = p.chromium.launch(args=["--use-gl=swiftshader", "--enable-unsafe-swiftshader"])
    pg = b.new_page(viewport={"width": 1700, "height": 1050})
    pg.on("console", lambda m: LOG.write(f"{m.type}: {m.text}\n"))
    pg.on("pageerror", lambda e: LOG.write(f"pageerror: {str(e)[:300]}\n"))
    load_dtype(pg)
    time.sleep(2)
    pg.evaluate("""() => { const s=document.querySelector('.tool-bar-button[title="Add Waveform Tab"]'); if(s) s.click(); }""")
    time.sleep(2)
    select_module(pg, "work@dtype_test_top")
    time.sleep(1)

    # ---- panel dump: row labels + badges as the user sees them ----
    panel = pg.evaluate("""() => {
      const out = [];
      document.querySelectorAll('span,div').forEach(e => {
        const r = e.getBoundingClientRect();
        if (r.left > 250 && r.left < 560 && r.top > 100 && r.top < 1000 && e.children.length <= 1) {
          const t = (e.innerText||'').trim();
          if (t) out.push({t, x: Math.round(r.left), y: Math.round(r.top)});
        }
      });
      out.sort((a,b) => a.y - b.y || a.x - b.x);
      return out;
    }""")
    seen = set()
    for e in panel:
        key = (e["y"] // 6, e["t"])
        if key in seen: continue
        seen.add(key)
        say(f"PANEL y={e['y']} x={e['x']}: {e['t']!r}")

    # ---- add all signals (label = name span only, as in check_client ROWLABEL) ----
    labels = {"e_state":"e_state[1:0]","e_sparse":"e_sparse[2:0]",
              "e_color":"e_color[31:0]","e_nib":"e_nib[3:0]","e_inline":"e_inline[1:0]",
              "l_bit":"l_bit","l_vec":"l_vec[7:0]","l_asc":"l_asc[0:7]",
              "b_bit":"b_bit","b_vec":"b_vec","r_scalar":"r_scalar","w_wire":"w_wire",
              "t_byte":"t_byte","t_short":"t_short","t_int":"t_int",
              "t_integer":"t_integer","t_long":"t_long","t_word":"t_word[31:0]",
              "v_signed":"v_signed[7:0]","l_wide":"l_wide[63:0]"}
    for s in SIGS:
        lbl = labels.get(s, s)
        res = add_signal2(pg, lbl)
        say(f"ADD {s} label={lbl!r} -> {res!r}")
    time.sleep(2)
    expand_dtype_scopes(pg)
    rows = wave_rows(pg)
    say(f"WAVE ROWS: {[r['name'] for r in rows]}")

    if phase in ("all", "values"):
        for t_ns in (26, 28, 102):
            set_cursor(pg, t_ns * 1000, wait=2.5)
            got_map = read_dtype_values(pg)
            vals = {s: got_map[s][0] for s in SIGS}
            if any(v is None for v in vals.values()):
                time.sleep(2.5)
                got_map = read_dtype_values(pg)
                vals = {s: got_map[s][0] for s in SIGS}
            for s in SIGS:
                exp_val, exp_lit, _ = gold[s][t_ns]
                shown = (vals.get(s) or "").strip()
                if s in ENUMS:
                    if exp_lit == "?":
                        numeric = parse_val(shown, WIDTH[s]) == exp_val
                        report(f"{s}@{t_ns} undefined-value", numeric and shown not in LITERALS,
                               f"shown={shown!r} rawval={exp_val}")
                    else:
                        report(f"{s}@{t_ns} literal", shown == exp_lit,
                               f"shown={shown!r} exp_lit={exp_lit} rawval={exp_val}")
                else:
                    got = parse_val(shown, WIDTH[s])
                    report(f"{s}@{t_ns} value", got == exp_val,
                           f"shown={shown!r} got={got} exp={exp_val:#x}")

    if phase in ("all", "dec"):
        set_cursor(pg, 26000, wait=2.5)
        got_map = read_dtype_values(pg)
        for s in ("t_byte", "v_signed", "t_int"):
            _, _, val_el = got_map.get(s, (None, None, None))
            if not val_el:
                report(f"{s} dec-switch", False, "value cell missing"); continue
            pg.mouse.click(val_el["cx"], val_el["cy"])
            time.sleep(0.8)
            item = pg.get_by_text("DEC", exact=True)
            if item.count():
                item.last.click(); time.sleep(1)
                report(f"{s} dec-switch", True)
            else:
                report(f"{s} dec-switch", False, f"items={item.count()}")
        set_cursor(pg, 6000, wait=2.5)
        got_map = read_dtype_values(pg)
        for s in ("t_byte", "v_signed", "t_int"):
            shown = (got_map.get(s, (None,))[0] or "").strip()
            exp_val, _, exp_dec = gold[s][6]
            report(f"{s}@6 dec-display", shown == str(exp_dec),
                   f"shown={shown!r} exp_dec={exp_dec} raw={exp_val:#x}")
    pg.screenshot(path=f"{out}/dtype-final.png")
    say(f"SUMMARY dtype-client: {sum(1 for _, ok in results if ok)}/{len(results)} passed")
    LOG.close(); b.close()
print("done")
