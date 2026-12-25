import os
import time, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
# Reuse the harness helpers + golden data from check_client.py by exec'ing its
# top part (everything before the main `with sync_playwright()` block).
src = open(os.path.dirname(os.path.abspath(__file__)) + "/check_client.py").read()
head = src.split("with sync_playwright()")[0]
g = {"__name__": "harness", "__file__": os.path.dirname(os.path.abspath(__file__)) + "/check_client.py"}
exec(compile(head, "check_client_head", "exec"), g)
from playwright.sync_api import sync_playwright

load_all, select_module, add_signal = g["load_all"], g["select_module"], g["add_signal"]
wave_rows, find_row_idx = g["wave_rows"], g["find_row_idx"]
click_expander, expand_scopes = g["click_expander"], g["expand_scopes"]
set_cursor, parse_val, gold = g["set_cursor"], g["parse_val"], g["gold"]
MW = g["MEMBER_WIDTH"]

out = os.path.dirname(os.path.abspath(__file__))
LOG = open(f"{out}/struct-console-smem.log", "w", buffering=1)
RES = open(f"{out}/struct-client-smem.txt", "w")
results = []
def say(*a):
    s = " ".join(str(x) for x in a); print(s); RES.write(s + "\n"); RES.flush()
def report(tag, ok, detail=""):
    results.append((tag, ok))
    say(f"[{'PASS' if ok else 'FAIL'}] {tag} {detail if not ok else ''}")

with sync_playwright() as p:
    b = p.chromium.launch(headless=True, args=["--headless=new", "--use-gl=swiftshader", "--enable-unsafe-swiftshader"])
    pg = b.new_page(viewport={"width": 1700, "height": 1050})
    pg.on("console", lambda m: LOG.write(f"{m.type}: {m.text}\n"))
    pg.on("pageerror", lambda e: LOG.write(f"pageerror: {str(e)[:300]}\n"))
    load_all(pg)
    time.sleep(2)
    pg.evaluate("""() => { const s=document.querySelector('.tool-bar-button[title="Add Waveform Tab"]'); if(s) s.click(); }""")
    time.sleep(2)
    select_module(pg, "work@struct_test_top")

    # 1) Add s_mem: must NOT dead-end in 'Signal Not Found'.
    add_res = add_signal(pg, "s_mem[44:0]")
    report("add s_mem (no Signal-Not-Found dead end)", add_res is True, f"add_res={add_res!r}")
    time.sleep(3)  # let the not-found probe + adoption settle
    body = pg.inner_text("body")
    report("no Signal Not Found dialog after settle", "Signal Not Found" not in body, "")
    expand_scopes(pg)
    rows = wave_rows(pg)
    pidx = find_row_idx(rows, "s_mem")
    report("s_mem row persists in wave list", pidx >= 0, f"rows={[r['name'] for r in rows]}")
    if pidx >= 0:
        report("s_mem row has closed expander", rows[pidx]["expander"] == "closed",
               f"state={rows[pidx]['expander']}")

        # 2) Expand: element rows [0..3] appear.
        if click_expander(pg, "s_mem"):
            time.sleep(1.5)
            rows = wave_rows(pg)
            pidx = find_row_idx(rows, "s_mem")
            kids = [k["name"] for k in rows[pidx + 1:]] if pidx >= 0 else []
            missing = [f for f in ("[0]", "[1]", "[2]", "[3]") if not any(f in kn for kn in kids)]
            report("expand s_mem -> elements [0..3]", not missing, f"kids={kids} missing={missing}")
        else:
            report("expand s_mem -> elements [0..3]", False, "expander click failed")

        # 3) Expand element [1]: pkt members appear.
        if click_expander(pg, "[1]"):
            time.sleep(1.5)
            rows = wave_rows(pg)
            eidx = find_row_idx(rows, "[1]")
            kids = [k["name"] for k in rows[eidx + 1:eidx + 5]] if eidx >= 0 else []
            missing = [f for f in ("valid", "addr", "data", "be") if not any(f in kn for kn in kids)]
            report("expand s_mem[1] -> members", not missing, f"kids={kids} missing={missing}")
        else:
            report("expand s_mem[1] -> members", False, "expander click failed")

        # 4) Values at golden times: element [1] parent value + member values.
        for t_ns in (26, 102):
            set_cursor(pg, t_ns * 1000, wait=2.5)
            rows = wave_rows(pg)
            eidx = find_row_idx(rows, "[1]")
            exp_parent, exp_mem = gold["s_mem[1]"][t_ns]
            got_parent = parse_val(rows[eidx]["value"], 45) if eidx >= 0 else None
            if got_parent is None and eidx >= 0:
                time.sleep(1.5)
                rows = wave_rows(pg)
                eidx = find_row_idx(rows, "[1]")
                got_parent = parse_val(rows[eidx]["value"], 45) if eidx >= 0 else None
            report(f"value s_mem[1]@{t_ns}ns", got_parent == exp_parent,
                   f"got={rows[eidx]['value']!r}({got_parent}) exp={exp_parent:#x}")
            kids = {k["name"]: k["value"] for k in rows[eidx + 1:eidx + 5]} if eidx >= 0 else {}
            for gkey in ("valid", "addr", "data", "be"):
                got_txt = next((kv for kn, kv in kids.items() if gkey in kn), None)
                got = parse_val(got_txt, MW[gkey])
                report(f"value s_mem[1].{gkey}@{t_ns}ns", got == exp_mem[gkey],
                       f"got={got_txt!r}({got}) exp={exp_mem[gkey]:#x}")
    pg.screenshot(path=f"{out}/struct-smem-final.png")
    say(f"SUMMARY smem: {sum(1 for _, ok in results if ok)}/{len(results)} passed")
    LOG.close(); RES.close(); b.close()
status = 1 if not results or any(not ok for _, ok in results) else 0
print("done")
raise SystemExit(status)
