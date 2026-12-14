import os
import time, re, sys
from playwright.sync_api import sync_playwright

MODE = sys.argv[1] if len(sys.argv) > 1 else "expand"
URL = "http://127.0.0.1:18081/"
out = os.path.dirname(os.path.abspath(__file__))
LOG = open(f"{out}/struct-console-{MODE}.log", "w", buffering=1)
RES = open(f"{out}/struct-client-{MODE}.txt", "w")
def say(*a):
    s = " ".join(str(x) for x in a); print(s); RES.write(s + "\n"); RES.flush()

gold = {}
for line in open(os.environ.get("WHAT_GOLDEN_LOG", os.path.join(os.path.dirname(os.path.abspath(__file__)), "golden.log"))):
    m = re.match(r"GOLD t=(\d+) sig=(\S+) parent=([0-9a-f]+)(.*)$", line.strip())
    if not m: continue
    t, sig, parent, rest = int(m.group(1)), m.group(2), int(m.group(3), 16), m.group(4)
    mem = {kv.group(1): int(kv.group(2), 16) for kv in re.finditer(r"m\.(\S+?)=([0-9a-f]+)", rest)}
    gold.setdefault(sig, {})[t] = (parent, mem)

ROWLABEL = {
    "s_pkt": "s_pkt[44:0]", "s_flags": "s_flags[34:0]", "s_wide": "s_wide[133:0]",
    "s_outer": "s_outer[16:0]", "s_union": "s_union[15:0]", "s_lanes": "s_lanes[39:0]",
    "s_pktvec": "s_pktvec[179:0]", "s_mem": "s_mem[44:0]", "s_ctrl": "s_ctrl[7:0]",
    "s_num": "s_num[31:0]", "s_cfg": "s_cfg[15:0]", "s_bit1": "s_bit1",
    "s_vw": "s_vw[107:0]", "s_pipe_out": "s_pipe_out[44:0]",
}
EXPAND = {
    "s_pkt":   ["valid", "addr", "data", "be"],
    "s_flags": ["a", "x", "b", "y", "c"],
    "s_wide":  ["valid", "pc", "target", "is_mispredict", "is_rvc", "cf"],
    "s_outer": ["inner", "tail", "flag"],
    "s_union": ["word", "bytes"],
    "s_lanes": ["lanes", "tag"],
    "s_pktvec": ["[3]", "[2]", "[1]", "[0]"],
    "s_mem":   ["[0]", "[1]", "[2]", "[3]"],
    "s_ctrl":  ["state", "count"],
    "s_num":   ["sval", "uval"],
    "s_cfg":   ["dyn", "cfg"],
    "s_bit1":  ["v"],
    "s_vw":    ["payload", "hdr"],
    "s_pipe_out": ["valid", "addr", "data", "be"],
}
NESTED = {
    ("s_outer", "inner"): ["hi", "lo"],
    ("s_union", "bytes"): ["hi", "lo"],
    ("s_lanes", "lanes"): ["[3]", "[2]", "[1]", "[0]"],
    ("s_pktvec", "[2]"): ["valid", "addr", "data", "be"],
    ("s_mem", "[1]"): ["valid", "addr", "data", "be"],
}
VALUE_CHECKS = {
    "s_pkt":   ("s_pkt", [("valid", "valid"), ("addr", "addr"), ("data", "data"), ("be", "be")], [26, 102, 198]),
    "s_flags": ("s_flags", [("a", "a"), ("b", "b"), ("c", "c"), ("x", "x")], [26, 102, 198]),
    "s_wide":  ("s_wide", [("valid", "valid"), ("is_mispredict", "is_mispredict"), ("is_rvc", "is_rvc"), ("cf", "cf")], [26, 34, 102, 198]),
    "s_outer": ("s_outer", [("tail", "tail"), ("flag", "flag")], [26, 102]),
    "s_ctrl":  ("s_ctrl", [("state", "state"), ("count", "count")], [26, 102, 198]),
    "s_cfg":   ("s_cfg", [("dyn", "dyn"), ("cfg", "cfg")], [26, 102, 198]),
    "s_bit1":  ("s_bit1", [("v", "v")], [26, 102]),
    "s_vw":    ("s_vw", [("hdr", "hdr")], [26, 102]),
}
MEMBER_WIDTH = {"valid": 1, "addr": 8, "data": 32, "be": 4, "a": 1, "b": 1, "c": 1, "x": 16,
                "is_mispredict": 1, "is_rvc": 1, "cf": 3, "tail": 8, "flag": 1, "state": 2,
                "count": 6, "dyn": 8, "cfg": 8, "v": 1, "hdr": 8}

results = []
def report(tag, ok, detail=""):
    results.append((tag, ok))
    say(f"[{'PASS' if ok else 'FAIL'}] {tag} {detail if not ok else ''}")

def load_all(pg):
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
    pg.get_by_text("struct_test", exact=True).first.click(); time.sleep(1)
    for el in pg.query_selector_all("button"):
        if (el.inner_text() or "").strip() == "Download & Load":
            el.click(); break
    for i in range(40):
        time.sleep(3)
        if "KDB parsed successfully" in pg.inner_text("body"): break
    w = pg.get_by_text("struct_test", exact=True)
    if w.count():
        w.last.click(); time.sleep(1)
        for el in pg.query_selector_all("button"):
            if (el.inner_text() or "").strip() == "OK":
                el.click(); break
    for i in range(20):
        time.sleep(2)
        if 'Waveform "struct_test" loaded' in pg.inner_text("body"): break

def select_module(pg, text):
    box = pg.evaluate("""(tx) => {
      const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0 && (e.innerText||'').trim() === tx && e.getBoundingClientRect().left < 300);
      if (!els.length) return null;
      const r = els[0].getBoundingClientRect();
      return {x: r.left + 8, y: r.top + 5};
    }""", text)
    if box:
        pg.mouse.click(box["x"], box["y"]); time.sleep(2.5)
    return bool(box)

def add_signal(pg, rowlabel):
    # dismiss any leftover dialog from a previous add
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
          const a = els.find(e => e.children.length === 1 && (e.innerText||'').startsWith(lbl) &&
            e.getBoundingClientRect().left > 300 && e.getBoundingClientRect().left < 690);
          if (!a) return null;
          const r = a.getBoundingClientRect();
          return {x: r.left + 30, y: r.top + 8};
        }""", rowlabel)
        if tgt:
            break
        si.first.click(); si.first.fill(rowlabel.split("[")[0]); time.sleep(2)
    if not tgt:
        return False
    pg.mouse.dblclick(tgt["x"], tgt["y"])
    # poll for dialogs up to 10 s: prefix-adjustment (Confirm) or signal-not-found (OK)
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

def wave_rows(pg):
    """Clustered rows: [{name, value, y, expander: None|'open'|'closed'}]"""
    return pg.evaluate("""() => {
      const els = [];
      document.querySelectorAll('div,span').forEach(e => {
        const r = e.getBoundingClientRect();
        if (r.left >= 560 && r.top > 120 && r.top < 990 && e.children.length === 0) {
          const t = (e.innerText||'').trim();
          if (t) els.push({t, x: Math.round(r.left), y: Math.round(r.top)});
        }
      });
      els.sort((a,b) => a.y - b.y || a.x - b.x);
      // Row pitch is ~24px but a scope label sits 3px above its row's grid line,
      // so plain y-clustering merges the scope label with the first signal row.
      // Rule: an expander glyph or a name-column element (x<745) starts a new row
      // when the current group already has a name; value elements (x>=745) join in.
      const groups = [];
      for (const e of els) {
        const isGlyph = (e.t === '▶' || e.t === '▼');
        const isName = !isGlyph && e.x < 745;
        let g = groups[groups.length - 1];
        if (!g || Math.abs(e.y - g.y0) > 9 || ((isGlyph || isName) && g.hasName)) {
          g = {y0: e.y, parts: [], hasName: false};
          groups.push(g);
        }
        g.parts.push(e);
        if (isName) g.hasName = true;
      }
      return groups.map(g => {
        const parts = g.parts.sort((a,b)=>a.x-b.x);
        let expander = null, nameParts = [];
        for (const q of parts) {
          if (q.t === '▶') expander = 'closed';
          else if (q.t === '▼') expander = 'open';
          else nameParts.push(q);
        }
        if (!nameParts.length) return null;
        const name = nameParts[0].t;
        const value = nameParts.length > 1 ? nameParts[nameParts.length-1].t : null;
        return {name, value, y: g.y0, expander};
      }).filter(Boolean);
    }""")

def find_row_idx(rows, name_frag, start=0):
    for i in range(start, len(rows)):
        if name_frag in rows[i]["name"]:
            return i
    return -1

def click_glyph(pg, name_frag, glyph, start_after_y=0):
    box = pg.evaluate("""(args) => {
      const [nm, ay, gl] = args;
      const els = [...document.querySelectorAll('span,div')];
      const names = els.filter(e => e.children.length === 0 && (e.innerText||'').includes(nm) &&
        e.getBoundingClientRect().left > 540 && e.getBoundingClientRect().left < 900 &&
        e.getBoundingClientRect().top > 120 && e.getBoundingClientRect().top > ay);
      for (const nm of names) {
        const ny = nm.getBoundingClientRect().top;
        const exp = els.find(e => (e.innerText||'').trim() === gl &&
          Math.abs(e.getBoundingClientRect().top - ny) < 7 && e.getBoundingClientRect().left > 530);
        if (exp) {
          const r = exp.getBoundingClientRect();
          return {x: r.left + r.width/2, y: r.top + r.height/2};
        }
      }
      return null;
    }""", [name_frag, start_after_y, glyph])
    if box:
        pg.mouse.click(box["x"], box["y"]); time.sleep(1.5)
        return True
    return False

def click_expander(pg, name_frag, start_after_y=0):
    return click_glyph(pg, name_frag, "▶", start_after_y)

def click_collapser(pg, name_frag, start_after_y=0):
    return click_glyph(pg, name_frag, "▼", start_after_y)

def expand_scopes(pg):
    """The scope/group rows in the wave list can start collapsed, hiding added signals."""
    for _ in range(3):
        rows = wave_rows(pg)
        target = None
        for r in rows:
            if r["expander"] == "closed" and (r["name"] == "Group_1" or "struct_test_top" in r["name"]):
                target = r["name"]
                break
        if target is None:
            return
        if not click_expander(pg, target):
            return
        time.sleep(1)

def set_cursor(pg, raw_ps, wait=2.5):
    inp = pg.locator("input[title*='Cursor position']")
    inp.first.click(); inp.first.fill(str(raw_ps)); inp.first.press("Enter")
    time.sleep(wait)

def parse_val(txt, width):
    if txt is None: return None
    t = txt.strip()
    try:
        if t.lower().startswith("0x"): return int(t, 16)
        if set(t) <= set("01") and len(t) == width: return int(t, 2)
        if set(t) & set("xXzZ"): return None
        return int(t)
    except Exception:
        return None

with sync_playwright() as p:
    b = p.chromium.launch(args=["--use-gl=swiftshader", "--enable-unsafe-swiftshader"])
    pg = b.new_page(viewport={"width": 1700, "height": 1050})
    pg.on("console", lambda m: LOG.write(f"{m.type}: {m.text}\n"))
    pg.on("pageerror", lambda e: LOG.write(f"pageerror: {str(e)[:300]}\n"))
    load_all(pg)
    time.sleep(2)
    pg.evaluate("""() => { const s=document.querySelector('.tool-bar-button[title="Add Waveform Tab"]'); if(s) s.click(); }""")
    time.sleep(2)
    select_module(pg, "work@struct_test_top")

    if MODE == "expand":
        sigs = list(EXPAND.keys())
    else:
        sigs = list(VALUE_CHECKS.keys())
    for sig in sigs:
      try:
        add_res = add_signal(pg, ROWLABEL[sig])
        if not add_res:
            report(f"{'expand' if MODE=='expand' else 'values'} {sig}", False, "add failed")
            continue
        if add_res == "notfound":
            report(f"add {sig}", False, "client reports 'Signal Not Found' (no server signal for this KDB entry)")
            continue
        expand_scopes(pg)
        rows = wave_rows(pg)
        pidx = find_row_idx(rows, ROWLABEL[sig].split("[")[0])
        if pidx < 0:
            report(f"expand {sig}", False, "parent row not in wave list")
            continue
        if MODE == "expand":
            if rows[pidx]["expander"] != "closed":
                report(f"expand {sig}", False, f"no closed expander (state={rows[pidx]['expander']})")
                continue
            if not click_expander(pg, ROWLABEL[sig].split("[")[0]):
                report(f"expand {sig}", False, "expander click failed")
                continue
            time.sleep(1)
            rows = wave_rows(pg)
            pidx = find_row_idx(rows, ROWLABEL[sig].split("[")[0])
            kids = rows[pidx + 1:]
            kid_names = [k["name"] for k in kids]
            missing = [f for f in EXPAND[sig] if not any(f in kn for kn in kid_names)]
            report(f"expand {sig}", not missing, f"kids={kid_names} missing={missing}")
            for (psig, cfrag), grand in NESTED.items():
                if psig != sig: continue
                if click_expander(pg, cfrag):
                    time.sleep(1)
                    rows2 = wave_rows(pg)
                    cidx = find_row_idx(rows2, cfrag)
                    gkids = rows2[cidx + 1:] if cidx >= 0 else []
                    gnames = [g["name"] for g in gkids]
                    miss = [f for f in grand if not any(f in gn for gn in gnames)]
                    report(f"expand-nested {sig}.{cfrag}", not miss, f"kids={gnames} missing={miss}")
                else:
                    report(f"expand-nested {sig}.{cfrag}", False, "no expander")
            click_collapser(pg, ROWLABEL[sig].split("[")[0])
        else:
            # values mode: expand parent, then check member values at golden times
            if rows[pidx]["expander"] == "closed":
                click_expander(pg, ROWLABEL[sig].split("[")[0])
                time.sleep(1)
            gsig, members, times = VALUE_CHECKS[sig]
            for t_ns in times:
                set_cursor(pg, t_ns * 1000, wait=2.5)
                rows = wave_rows(pg)
                pidx = find_row_idx(rows, ROWLABEL[sig].split("[")[0])
                kids = {k["name"]: k["value"] for k in rows[pidx + 1:]} if pidx >= 0 else {}
                for (frag, gkey) in members:
                    exp = gold[gsig][t_ns][1][gkey]
                    got_txt = None
                    for kn, kv in kids.items():
                        if frag in kn:
                            got_txt = kv; break
                    got = parse_val(got_txt, MEMBER_WIDTH[gkey])
                    if got is None:
                        time.sleep(1.5)
                        rows = wave_rows(pg)
                        pidx = find_row_idx(rows, ROWLABEL[sig].split("[")[0])
                        kids = {k["name"]: k["value"] for k in rows[pidx + 1:]} if pidx >= 0 else {}
                        for kn, kv in kids.items():
                            if frag in kn:
                                got_txt = kv; break
                        got = parse_val(got_txt, MEMBER_WIDTH[gkey])
                    report(f"value {sig}.{gkey}@{t_ns}ns", got == exp,
                           f"got={got_txt!r}({got}) exp={exp:#x}")
            click_collapser(pg, ROWLABEL[sig].split("[")[0])
      except Exception as e:
        report(f"{MODE} {sig} exception", False, repr(e)[:200])
    pg.screenshot(path=f"{out}/struct-{MODE}-final.png")
    say(f"SUMMARY {MODE}: {sum(1 for _, ok in results if ok)}/{len(results)} passed")
    LOG.close(); RES.close(); b.close()
print("done")
