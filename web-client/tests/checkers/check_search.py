"""REGRESSION (user-found issue, 2026-11-30): the toolbar hierarchy
search found NOTHING for plain signal/instance names — wildcardMatch
is fully anchored and was only tested against the full hierarchical
path, so "btb_update" never matched "cva6.i_frontend.btb_update".
Guards the leaf-name matching fix in searchService.ts.
Cases (from the top module): plain signal name, wildcard signal name,
plain instance name, wildcard instance name, nonsense name -> 0."""
import os
import time, sys, re
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
harness2.URL = harness2.configured_url("http://127.0.0.1:18080/")
ck = harness2.Checker("search-reg")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)
harness2.connect(pg, port="18080")
ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))
time.sleep(2)
pg.set_viewport_size({"width": 1600, "height": 950}); time.sleep(1)
pg.evaluate("""() => {
  const ov = document.querySelector('.dialog-overlay');
  if (!ov) return;
  const btn = [...ov.querySelectorAll('button')].filter(x => /Cancel|Close/.test((x.innerText||'').trim()))[0];
  if (btn) btn.click();
}""")
time.sleep(1.5)

box = pg.evaluate("""() => {
  const els = [...document.querySelectorAll('span,div')].filter(e => e.children.length === 0
    && (e.innerText||'').trim() === 'work@cva6' && e.getBoundingClientRect().width > 0
    && e.getBoundingClientRect().left < 300 && e.getBoundingClientRect().top > 60);
  els.sort((a, b2) => a.getBoundingClientRect().top - b2.getBoundingClientRect().top);
  if (!els.length) return null;
  const r = els[0].getBoundingClientRect();
  return {x: r.left + 8, y: r.top + 5};
}""")
ck.say("tree top box:", box)
pg.mouse.click(box["x"], box["y"]); time.sleep(1.5)

def set_signals_mode(want):
    cur = pg.evaluate("""() => {
      const lab = [...document.querySelectorAll('label')].find(l => (l.innerText||'').trim() === 'Signals');
      if (!lab) return null;
      const cb = lab.querySelector('input[type=checkbox]');
      return cb ? cb.checked : null;
    }""")
    if cur is not None and cur != want:
        pg.evaluate("""() => {
          const lab = [...document.querySelectorAll('label')].find(l => (l.innerText||'').trim() === 'Signals');
          lab.querySelector('input[type=checkbox]').click();
        }""")
        time.sleep(0.5)

def open_search_tab():
    pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
        && /^Search \\(\\d+\\)$/.test((e.innerText||'').trim()));
      if (els.length) els[0].click();
    }""")
    time.sleep(1)

def group_count(pattern, mode_suffix):
    # Search-tab group headers render "{pattern} ({n} results) - Signals|Instances".
    # Returns the result count of the LAST matching group, or None.
    return pg.evaluate("""([pat, suffix]) => {
      const heads = [...document.querySelectorAll('div')].map(e => (e.innerText||'').trim())
        .filter(t => t.startsWith(pat + ' (') && t.includes(' results)') && t.includes(suffix));
      if (!heads.length) return null;
      const m = heads[heads.length - 1].match(/\\((\\d+) results\\)/);
      return m ? parseInt(m[1]) : null;
    }""", [pattern, mode_suffix])

def run_search(pattern, signals):
    mode = "Signals" if signals else "Instances"
    before = pg.evaluate("""() => {
      const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
        && /^Search \\((\\d+)\\)$/.test((e.innerText||'').trim()));
      const m = els.length ? els[0].innerText.trim().match(/\\((\\d+)\\)/) : null;
      return m ? parseInt(m[1]) : 0;
    }""")
    inp = pg.query_selector('input[placeholder="Search"]')
    inp.click()
    inp.fill(pattern)
    time.sleep(0.3)
    pg.keyboard.press("Enter")
    # wait for a new search group to appear, then read its header count
    n = None
    for _ in range(80):
        groups = pg.evaluate("""() => {
          const els = [...document.querySelectorAll('div')].filter(e => e.children.length === 0
            && /^Search \\((\\d+)\\)$/.test((e.innerText||'').trim()));
          const m = els.length ? els[0].innerText.trim().match(/\\((\\d+)\\)/) : null;
          return m ? parseInt(m[1]) : 0;
        }""")
        if groups > before:
            n = group_count(pattern, mode)
            if n is not None: break
        time.sleep(0.5)
    ck.say(f"search {pattern!r} ({mode}): n={n}")
    return n if n is not None else -1

open_search_tab()
set_signals_mode(True)
n1 = run_search("btb_update", True)
ck.report("plain signal name finds results", n1 >= 1, f"n={n1}")
has_path = pg.evaluate("""() => document.body.innerText.includes('i_frontend.btb_update')""")
ck.report("results include i_frontend.btb_update", bool(has_path), "")
n2 = run_search("*btb_update*", True)
ck.report("wildcard signal name still works", n2 >= 1, f"n={n2}")
set_signals_mode(False)
n3 = run_search("i_frontend", False)
ck.report("plain instance name finds results", n3 >= 1, f"n={n3}")
n4 = run_search("*i_frontend*", False)
ck.report("wildcard instance name still works", n4 >= 1, f"n={n4}")
n5 = run_search("no_such_signal_xyz", False)
ck.report("nonsense name finds 0", n5 == 0, f"n={n5}")
ck.summary()
