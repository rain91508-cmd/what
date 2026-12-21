#!/usr/bin/env python3
"""Regression: Block Diagram at soc.dut.fabric (ditdah KDB) — extend
menus and wire landings must respect the real hierarchy.

User-found (2026-12-21): drawing cluster_0 inside fabric and extending
its link_* IO toward chi_rnf_0 also drew a wire to the fabric block's
AXI IO (gid pair 165:5410 — cluster_0.link_datIn_bits_exclusiveOk to
fabric.axi_aw_valid), and fabric pins' extend menus listed dm — a
module one hierarchy level ABOVE fabric (sibling under dut) — on the
inside and outside lists (e.g. localWake's whole menu was
inner={soc}, outer={dm}).

Root cause: kdbManager.getSignalConnections merged a "definition
counterpart" slice (defModule.signalInstsStartId + localIndex) into
every instance signal's connections without checking that the
counterpart record belongs to the def module. Verilator-produced
KDBs give def modules no signal instances (start id 0), so the
counterpart aliased onto unrelated instance signals (soc's, dut's,
...) and their drivers/loads polluted the diagram. The fix gates the
merge on srcRec.parentModuleId === defModuleId; interpreter-produced
KDBs (cva6: every def owns its inst range) are unaffected.

Ground truth (offline parse of the fixture KDB):
  soc(114) > dut(115) > { fabric(116), dm(650) };
  fabric children: platBridge(117), snf(119), hnf(120), icn(127),
  cluster_0(143), chi_rnf_0(648). cluster_0.link_* reaches chi_rnf_0
  through fabric nets (one transparent hop) and nothing else outside
  cluster_0/fabric. fabric.status_sleep is driven by
  cluster_0.status_sleep and loads dut.status_sleep. fabric.localWake
  is driven only by fabric-internal nets and loaded by nothing — it
  has NO extension targets. dm connects to no fabric signal at all.

Fixture: WHAT_DITDAH_KDB (default /Local/chenpeng/what-data/kdb/
ditdah.kdb), built from the ditdah-a1-hello project,
`make build/design.kdb`, 2026-12-21; sha256
aaa98c8425fa890f4a813ff2a8ed1a8296aa70b0ee9f04cf967eec42f096c39a.
Module ids below are that fixture's.
Second batch (2026-12-21, same day): the extend-drawn chi_rnf_0
block was too small for its IO and carried pins on its top edge —
the IO arrangement scaled pin positions to the pre-arrangement rect
and seeded pins onto the top/bottom edges — and an inner extend
that grew a block inside its container could leave the grown block
on top of the container's other children (fabric over dm inside
dut), because the overlap re-check never reached the grandparent.
The geometry assertions and scenario 2 below cover both.
"""
import os
import sys
import time
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import start_browser
import checker_env
from check_diagram import block_rect, dismiss_stray_dialogs, knob_for, titles

SOC, DUT, FABRIC, CLUSTER, RNF, DM, SLICE = 114, 115, 116, 143, 648, 650, 197
PORT = ""


def expand(pg, name):
    pg.evaluate("""(name) => {
      const s = document.querySelector(`span[title="${name}"]`);
      if (!s) return;
      const el = s.previousElementSibling;
      if (el && el.classList.contains('tree-node-expand')
          && el.textContent.includes('▶')) el.click();
    }""", name)
    time.sleep(1.2)


def menu_dump(pg):
    return pg.evaluate("""() => {
      const m = document.querySelector('.extend-menu');
      if (!m) return null;
      return [...m.querySelectorAll('.extend-menu-btn')].map(b => ({
        side: b.getAttribute('data-side'),
        module: b.getAttribute('data-module'),
        text: b.textContent.trim(),
      }));
    }""")


def menu_sets(pg):
    dump = menu_dump(pg) or []
    inner = {int(b["module"]) for b in dump
             if b["side"] == "inner" and b["module"] not in (None, "all")}
    outer = {int(b["module"]) for b in dump
             if b["side"] == "outer" and b["module"] not in (None, "all")}
    return inner, outer


def open_menu(pg, knob, timeout=8000):
    pg.mouse.click(knob["x"], knob["y"])
    try:
        pg.wait_for_selector(".extend-menu", timeout=timeout)
        pg.wait_for_timeout(400)
        return True
    except Exception:
        return False


def wires(pg):
    return pg.evaluate("""() => {
      const svg = [...document.querySelectorAll('svg')]
        .find(s => [...s.querySelectorAll('text')]
          .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return null;
      const hits = [...svg.querySelectorAll('.wire-hit')].map(p => ({
        from: p.getAttribute('data-from-block'),
        to: p.getAttribute('data-to-block'),
      }));
      const ids = [...new Set([...svg.querySelectorAll('path[data-wire-id]')]
        .map(p => p.getAttribute('data-wire-id')))];
      return { hits, ids };
    }""")


GEO_JS = """(title) => {
  const svgs = [...document.querySelectorAll('svg')];
  const svg = svgs.find(s => [...s.querySelectorAll('text')]
    .some(t => t.getAttribute('font-size') === '12.5'));
  if (!svg) return null;
  const t = [...svg.querySelectorAll('text')]
    .filter(x => x.getAttribute('font-size') === '12.5')
    .find(x => x.textContent === title);
  if (!t) return null;
  let g = t;
  while (g && !(g.tagName === 'g' && g.querySelector('circle'))) {
    g = g.parentElement;
  }
  if (!g) return null;
  const tr = t.getBoundingClientRect();
  const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
  let best = null;
  for (const r of svg.querySelectorAll('rect')) {
    const bb = r.getBoundingClientRect();
    if (cx >= bb.left && cx <= bb.right && cy >= bb.top && cy <= bb.bottom
        && bb.width > 100
        && (!best || bb.width * bb.height < best.width * best.height)) {
      best = bb;
    }
  }
  if (!best) return null;
  const knobs = [...g.querySelectorAll('circle')].map(c => {
    const bb = c.getBoundingClientRect();
    return { x: bb.left + bb.width / 2, y: bb.top + bb.height / 2,
             r: bb.width / 2 };
  });
  const labels = [...g.querySelectorAll('text')]
    .filter(x => x.getAttribute('font-size') === '10.5')
    .map(x => {
      const bb = x.getBoundingClientRect();
      return { text: x.textContent, left: bb.left, top: bb.top,
               right: bb.right, bottom: bb.bottom };
    });
  return {
    rect: { left: best.left, top: best.top, right: best.right,
            bottom: best.bottom, width: best.width, height: best.height },
    knobs, labels,
  };
}"""


def block_geometry(pg, title):
    return pg.evaluate(GEO_JS, title)


def panel_draw(pg, parent_title, child_name):
    r = block_rect(pg, parent_title)
    if not r:
        return False
    pg.mouse.click(r["left"] + 16, r["top"] + 21)
    pg.wait_for_timeout(700)
    btn = pg.locator(
        f'.subblock-undrawn-item[data-name="{child_name}"] button')
    if not btn.count():
        return False
    btn.first.click()
    pg.wait_for_timeout(1500)
    return True

def main():
    ditdah_kdb = checker_env.fixture_path(
        "WHAT_DITDAH_KDB", Path("/Local/chenpeng/what-data/kdb/ditdah.kdb"))
    global PORT
    harness2.URL, port, _server, _server_root = checker_env.start_what_server(
        kdbs={"ditdah.kdb": ditdah_kdb},
    )
    PORT = str(port)
    ck = harness2.Checker("diagram-fabric")
    pw, b, pg = start_browser(ck)
    try:
        harness2.connect(pg, port=PORT)
        loaded = harness2.load_kdb(pg, "ditdah")
        ck.report("kdb-load", bool(loaded))
        dismiss_stray_dialogs(pg)

        expand(pg, "soc")
        expand(pg, "soc.dut")
        pg.locator('span[title="soc.dut.fabric"]').first.click()
        pg.wait_for_timeout(600)
        pg.locator('button[title="Add Diagram Tab"]').first.click()
        pg.wait_for_timeout(3000)
        ck.report("seed-fabric", titles(pg) == ["fabric"],
                  f"titles={titles(pg)}")

        # --- fabric status_ bus: dm/soc must not leak into the lists.
        k = knob_for(pg, "status_", exact=False)
        ck.report("status-knob", k is not None, f"knob={k}")
        if k and open_menu(pg, k):
            inner, outer = menu_sets(pg)
            ck.report("status-menu-no-dm", DM not in inner and DM not in outer,
                      f"inner={sorted(inner)} outer={sorted(outer)}")
            ck.report("status-menu-no-soc", SOC not in inner and SOC not in outer,
                      f"inner={sorted(inner)} outer={sorted(outer)}")
            ck.report("status-menu-inner-cluster", CLUSTER in inner,
                      f"inner={sorted(inner)}")
            ck.report("status-menu-outer-dut", DUT in outer,
                      f"outer={sorted(outer)}")
            pg.keyboard.press("Escape")
            pg.wait_for_timeout(300)
        else:
            ck.report("status-menu-no-dm", False, "menu did not open")
            ck.report("status-menu-no-soc", False, "menu did not open")
            ck.report("status-menu-inner-cluster", False, "menu did not open")
            ck.report("status-menu-outer-dut", False, "menu did not open")

        # --- fabric localWake: driven by fabric-internal nets only,
        # loaded by nothing -> no extension targets, no menu at all.
        k = knob_for(pg, "localWake")
        ck.report("localwake-knob", k is not None, f"knob={k}")
        if k:
            pg.mouse.click(k["x"], k["y"])
            pg.wait_for_timeout(3000)
            ck.report("localwake-no-menu",
                      pg.locator(".extend-menu").count() == 0,
                      "localWake must have no extension targets")
            pg.keyboard.press("Escape")
            pg.wait_for_timeout(300)
        else:
            ck.report("localwake-no-menu", False, "knob not found")

        # --- draw cluster_0 inside fabric via the sub-block panel.
        fr = block_rect(pg, "fabric")
        if fr:
            pg.mouse.click(fr["left"] + 16, fr["top"] + 21)
            pg.wait_for_timeout(600)
        pg.locator('.subblock-undrawn-item[data-name="cluster_0"] button').click()
        pg.wait_for_timeout(1500)
        ck.report("draw-cluster", "cluster_0" in (titles(pg) or []),
                  f"titles={titles(pg)}")

        # --- cluster_0 link_ extend menu: only slice inside, only
        # fabric + chi_rnf_0 outside; no soc/dut/dm leakage.
        k = knob_for(pg, "link_", exact=False, block="cluster_0")
        ck.report("link-knob", k is not None, f"knob={k}")
        menu_ok = bool(k) and open_menu(pg, k)
        if menu_ok:
            inner, outer = menu_sets(pg)
            ck.report("link-menu-inner-slice", SLICE in inner,
                      f"inner={sorted(inner)}")
            ck.report("link-menu-no-leak",
                      DM not in inner and DM not in outer
                      and SOC not in inner and SOC not in outer
                      and DUT not in inner and DUT not in outer,
                      f"inner={sorted(inner)} outer={sorted(outer)}")
            ck.report("link-menu-outer-set", outer == {FABRIC, RNF},
                      f"outer={sorted(outer)}")
            btn = pg.locator(
                f'.extend-menu-btn[data-side="outer"][data-module="{RNF}"]')
            if btn.count():
                btn.first.click()
                for _ in range(30):
                    pg.wait_for_timeout(2000)
                    if "chi_rnf_0" in (titles(pg) or []):
                        break
            else:
                ck.say("no outer chi_rnf_0 menu button")
        else:
            ck.report("link-menu-inner-slice", False, "menu did not open")
            ck.report("link-menu-no-leak", False, "menu did not open")
            ck.report("link-menu-outer-set", False, "menu did not open")

        ck.report("draw-rnf", "chi_rnf_0" in (titles(pg) or []),
                  f"titles={titles(pg)}")
        w = wires(pg) or {"hits": [], "ids": []}
        pairs = {tuple(sorted((h["from"], h["to"]))) for h in w["hits"]}
        ck.report("wire-to-rnf",
                  (str(CLUSTER), str(RNF)) in pairs
                  or (str(RNF), str(CLUSTER)) in pairs,
                  f"pairs={pairs}")
        ck.report("no-wire-to-fabric-io",
                  (str(CLUSTER), str(FABRIC)) not in pairs
                  and (str(FABRIC), str(CLUSTER)) not in pairs,
                  f"pairs={pairs}")
        ck.report("no-phantom-axi-wire", "165:5410" not in w["ids"],
                  f"ids={w['ids']}")
        # --- chi_rnf_0 geometry (user ruling, 2026-12-21): default
        # IO lives on the left/right edges only, and the block must
        # be big enough to contain all of its pins. On the unfixed
        # build the extend path's IO arrangement scaled pin
        # positions to the pre-arrangement rect and seeded pins
        # onto the top edge: chi_rnf_0 came out 236x159 with 2
        # knobs on top and 2 knob anchors (reset_reset, diagParity)
        # below the bottom edge.
        geo = block_geometry(pg, "chi_rnf_0")
        ck.report("rnf-geometry", geo is not None)
        if geo:
            rect, knobs, labels = geo["rect"], geo["knobs"], geo["labels"]

            def knob_outside(k):
                tol = k["r"] + 2
                return (k["x"] < rect["left"] - tol
                        or k["x"] > rect["right"] + tol
                        or k["y"] < rect["top"] - tol
                        or k["y"] > rect["bottom"] + tol)

            def label_outside(l):
                return (l["left"] < rect["left"] - 2
                        or l["right"] > rect["right"] + 2
                        or l["top"] < rect["top"] - 2
                        or l["bottom"] > rect["bottom"] + 2)

            def on_vertical_edge(k):
                return (abs(k["x"] - rect["left"]) <= k["r"] + 2
                        or abs(k["x"] - rect["right"]) <= k["r"] + 2)

            ck.report("rnf-pins-contained",
                      not any(knob_outside(k) for k in knobs)
                      and not any(label_outside(l) for l in labels),
                      f"knobs={len(knobs)} labels={len(labels)} "
                      f"rect={rect['width']:.0f}x{rect['height']:.0f}")
            ck.report("rnf-pins-left-right",
                      all(on_vertical_edge(k) for k in knobs),
                      f"knobs={len(knobs)}")
        else:
            ck.report("rnf-pins-contained", False, "no geometry")
            ck.report("rnf-pins-left-right", False, "no geometry")

        # --- scenario 2 (overlap): seed dut on a fresh page, draw
        # fabric + dm inside it from the sub-block panel, then
        # inner-extend fabric -> cluster_0. The extend grows fabric
        # (191 -> 280 tall); dm, its sibling inside dut, must be
        # pushed clear, not covered. On the unfixed build the
        # extend's overlap re-check never reached dut, and fabric
        # covered dm's top 71 px.
        ctx2 = b.new_context(viewport={"width": 1600, "height": 950})
        pg2 = ctx2.new_page()
        harness2.connect(pg2, port=PORT)
        harness2.load_kdb(pg2, "ditdah")
        dismiss_stray_dialogs(pg2)
        expand(pg2, "soc")
        pg2.locator('span[title="soc.dut"]').first.click()
        pg2.wait_for_timeout(600)
        pg2.locator('button[title="Add Diagram Tab"]').first.click()
        pg2.wait_for_timeout(3000)
        ck.report("seed-dut", titles(pg2) == ["dut"],
                  f"titles={titles(pg2)}")
        d1 = panel_draw(pg2, "dut", "fabric")
        d2 = panel_draw(pg2, "dut", "dm")
        ck.report("draw-fabric-dm", bool(d1 and d2)
                  and "fabric" in (titles(pg2) or [])
                  and "dm" in (titles(pg2) or []),
                  f"titles={titles(pg2)}")
        k2 = knob_for(pg2, "status_", exact=False, block="fabric")
        if k2 and open_menu(pg2, k2):
            btn2 = pg2.locator(
                f'.extend-menu-btn[data-side="inner"]'
                f'[data-module="{CLUSTER}"]')
            if btn2.count():
                btn2.first.click()
                for _ in range(30):
                    pg2.wait_for_timeout(2000)
                    if "cluster_0" in (titles(pg2) or []):
                        break
            else:
                ck.say("no inner cluster_0 menu button (scenario 2)")
        ck.report("overlap-cluster-drawn",
                  "cluster_0" in (titles(pg2) or []),
                  f"titles={titles(pg2)}")
        fr2 = block_rect(pg2, "fabric")
        dmr = block_rect(pg2, "dm")
        if fr2 and dmr:
            ox = (min(fr2["right"], dmr["right"])
                  - max(fr2["left"], dmr["left"]))
            oy = (min(fr2["bottom"], dmr["bottom"])
                  - max(fr2["top"], dmr["top"]))
            ck.report("no-overlap-fabric-dm", ox <= 1 or oy <= 1,
                      f"overlap={ox:.0f}x{oy:.0f}")
        else:
            ck.report("no-overlap-fabric-dm", False, "rects missing")
        ck.summary()
    finally:
        try:
            b.close()
            pw.stop()
        except Exception:
            pass


if __name__ == "__main__":
    main()
