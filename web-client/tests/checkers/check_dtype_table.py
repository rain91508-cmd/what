"""Regression pack: dtype table view — enum ENUM radix + literal cells.
Post-fix expectations (verified interactively 2026-11-28): the t=0 row
of a direct table tab reads IDLE | RED | S_A | 0xFFB3B4C0."""
import os
import time, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
src = open(os.path.dirname(os.path.abspath(__file__)) + "/check_dtype_client.py").read()
head = src.split("phase = sys.argv")[0] if "phase = sys.argv" in src else src.split("with sync_playwright()")[0]
ns = {"__name__": "tbl", "__file__": os.path.dirname(os.path.abspath(__file__)) + "/check_dtype_client.py"}
exec(compile(head, "dtype_head", "exec"), ns)
from playwright.sync_api import sync_playwright
load_dtype, add_signal2, select_module = ns["load_dtype"], ns["add_signal2"], ns["select_module"]

results = []
def report(tag, ok, detail=""):
    results.append(ok)
    print(f"[{'PASS' if ok else 'FAIL'}] {tag} {detail if not ok else ''}", flush=True)

with sync_playwright() as p:
    b = p.chromium.launch(headless=True, args=["--headless=new", "--use-gl=swiftshader", "--enable-unsafe-swiftshader"])
    pg = b.new_page(viewport={"width": 1700, "height": 1050})
    pg.on("pageerror", lambda e: print("PAGEERROR:", str(e)[:200], flush=True))
    load_dtype(pg)
    time.sleep(2)
    clicked = pg.evaluate("""() => { const s=[...document.querySelectorAll('span')].find(e=>(e.innerText||'').trim()==='📊+'); if(s){ s.click(); return true;} return false; }""")
    report("T1 table tab opens", bool(clicked))
    time.sleep(2)
    select_module(pg, "work@dtype_test_top")
    time.sleep(1)
    for lbl in ("e_state[1:0]", "e_color[31:0]", "e_sparse[2:0]", "t_int"):
        r = add_signal2(pg, lbl)
        report(f"T2 add column {lbl}", r is True, f"add returned {r}")
        time.sleep(1)
    time.sleep(2)
    btn = pg.get_by_text("Refresh Data", exact=True)
    if btn.count():
        btn.first.click()
    time.sleep(6)
    total = pg.evaluate("""() => { const m = document.body.innerText.match(/Total: [^\\n]*/); return m ? m[0] : ''; }""")
    print("Total line:", total, flush=True)
    # radix menu of the first column (e_state)
    dd = pg.evaluate("""() => {
      const els = [...document.querySelectorAll('span,div,button')].filter(e => (e.innerText||'').trim() === '▼' && e.getBoundingClientRect().top > 100 && e.getBoundingClientRect().top < 300);
      if (!els.length) return null;
      const r = els[0].getBoundingClientRect();
      return {x: r.left + r.width/2, y: r.top + r.height/2};
    }""")
    menu = []
    if isinstance(dd, dict):
        pg.mouse.click(dd["x"], dd["y"])
        time.sleep(1.2)
        menu = pg.evaluate("""() => {
          const items = [...document.querySelectorAll('div,span,li,button')].filter(e => e.children.length === 0 && /^(HEX|BIN|OCT|DEC|ENUM)$/i.test((e.innerText||'').trim()) && e.getBoundingClientRect().top > 120);
          return items.map(e => (e.innerText||'').trim().toUpperCase());
        }""")
        pg.keyboard.press("Escape")
    report("T3 enum column radix menu offers ENUM", "ENUM" in menu, f"menu={menu}")
    table_text = pg.evaluate("""() => {
      const out = [];
      document.querySelectorAll('table, [class*=table], [class*=Table]').forEach(e => {
        const t = (e.innerText||'').trim();
        if (t) out.push(t);
      });
      return out.join('\\n');
    }""")
    print("TABLE TEXT:", table_text[:600].replace("\n", " | "), flush=True)
    report("T4 t=0 row shows IDLE", "IDLE" in table_text)
    report("T5 t=0 row shows RED (e_color -1 literal)", "RED" in table_text)
    report("T6 t=0 row shows S_A", "S_A" in table_text)
    report("T7 t_int cell shows 0xFFB3B4C0", "0xffb3b4c0" in table_text.lower())
    b.close()

print(f"SUMMARY dtype-table: {sum(results)}/{len(results)} passed", flush=True)
print("done")
raise SystemExit(1 if not results or not all(results) else 0)
