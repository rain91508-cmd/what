#!/usr/bin/env python3
"""Regression: Block Diagram movement rules (user rulings Q1-Q8,
2026-12-21), exercised on the ditdah KDB fixture at soc.dut.fabric
and soc.dut.

Rule 1 (Q1/Q2) — a block MOVE never overlaps, live: the dragged
block stops at contact with a sibling and slides along it; wherever
it is released is valid. (Before: a block could be dragged on top
of a sibling and stayed overlapped.)

Rule 2 (Q3-Q5) — an outward edge movement, manual resize or
automatic growth (placement, a child growing its container,
cascading up ancestors), pushes EVERYTHING beyond that edge's
whole line in the same scope by exactly the growth delta;
shrinking moves nothing. (Before: resize never moved neighbours
at all, and growth shoved only the blocks it overlapped —
resolveChildOverlaps moved them to grown_bottom + 18 regardless
of the previous gap.)

Rule 3 (Q6-Q8) — a wire CREATED by an extension first runs a stub
perpendicular out of each pin to a clearance point one pin pitch
past the outermost pin/wire on that side, then routes normally;
no segment of the new wire runs along a block edge. (Before:
fresh wires rendered the plain auto route, whose channel for
same-column pins runs exactly along the blocks' shared edge line.)

Fixture: WHAT_DITDAH_KDB (default /Local/chenpeng/what-data/kdb/
ditdah.kdb), as in check_diagram_fabric.py. Module ids:
soc(114) > dut(115) > { fabric(116), dm(650) }; fabric children
include platBridge(117), cluster_0(143), chi_rnf_0(648).

Every rule assertion below is compound (setup preconditions folded
in) and discriminates: each FAILS on the pre-fix build and PASSES
on the fixed build. The shrink half of the Rule-2 cycle is
asserted as one grow+shrink compound, because "shrink moves
nothing" alone cannot fail on a build where resize never moves
anything. The Q8 small-gap shrink-to-fit case is not asserted:
the link pins sit on the blocks' left edges in this fixture, so
no facing-pin pair with a sub-stub gap can be constructed here.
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


def open_menu(pg, knob, timeout=8000):
    pg.mouse.click(knob["x"], knob["y"])
    try:
        pg.wait_for_selector(".extend-menu", timeout=timeout)
        pg.wait_for_timeout(400)
        return True
    except Exception:
        return False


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

FABRIC, CLUSTER, RNF, DM = 116, 143, 648, 650
PIN_PITCH = 19  # PIN_ROW_H in diagramModel.ts

CANVAS_RECT_JS = """(title) => {
  const svgs = [...document.querySelectorAll('svg')];
  const svg = svgs.find(s => [...s.querySelectorAll('text')]
    .some(t => t.getAttribute('font-size') === '12.5'));
  if (!svg) return null;
  const t = [...svg.querySelectorAll('text')]
    .filter(x => x.getAttribute('font-size') === '12.5')
    .find(x => x.textContent === title);
  if (!t) return null;
  const tr = t.getBoundingClientRect();
  const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
  let best = null, bestEl = null;
  for (const r of svg.querySelectorAll('rect')) {
    const bb = r.getBoundingClientRect();
    if (cx >= bb.left && cx <= bb.right && cy >= bb.top && cy <= bb.bottom
        && bb.width > 100
        && (!best || bb.width * bb.height < best.width * best.height)) {
      best = bb; bestEl = r;
    }
  }
  if (!bestEl) return null;
  return { x: +bestEl.getAttribute('x'), y: +bestEl.getAttribute('y'),
           w: +bestEl.getAttribute('width'), h: +bestEl.getAttribute('height') };
}"""


def crect(pg, title):
    """Block rect in canvas coordinates (SVG user units)."""
    return pg.evaluate(CANVAS_RECT_JS, title)


def overlap(a, b):
    ox = min(a["right"], b["right"]) - max(a["left"], b["left"])
    oy = min(a["bottom"], b["bottom"]) - max(a["top"], b["top"])
    return ox, oy


def select_for_resize(pg, title, handle="s"):
    """Select a block and verify the resize handle that appeared
    belongs to it (a stray sub-block panel can swallow the first
    click and leave the parent selected)."""
    pg.keyboard.press("Escape")
    pg.wait_for_timeout(300)
    r = block_rect(pg, title)
    if not r:
        return False
    for fx in (0.5, 0.78):
        pg.mouse.click(r["left"] + r["width"] * fx, r["top"] + 21)
        pg.wait_for_timeout(700)
        h = pg.locator(f'.resize-handle[data-handle="{handle}"]')
        if not h.count():
            continue
        bb = h.first.bounding_box()
        if not bb:
            continue
        cx = bb["x"] + bb["width"] / 2
        cy = bb["y"] + bb["height"] / 2
        if handle == "s":
            if (abs(cx - (r["left"] + r["right"]) / 2) <= 8
                    and abs(cy - r["bottom"]) <= 8):
                return True
        else:
            return True
    return False


def resize_drag(pg, title, handle, dx, dy):
    if not select_for_resize(pg, title, handle):
        return False
    h = pg.locator(f'.resize-handle[data-handle="{handle}"]')
    bb = h.first.bounding_box()
    cx, cy = bb["x"] + bb["width"] / 2, bb["y"] + bb["height"] / 2
    pg.mouse.move(cx, cy)
    pg.mouse.down()
    pg.mouse.move(cx + dx, cy + dy, steps=10)
    pg.mouse.up()
    pg.wait_for_timeout(800)
    return True


def drag_block(pg, title, dx, dy, steps=8, sample_titles=()):
    """Drag a block by its header centre; optionally sample the
    named blocks' screen rects after every step."""
    r = block_rect(pg, title)
    if not r:
        return None
    gx, gy = r["left"] + r["width"] / 2, r["top"] + 21
    pg.mouse.move(gx, gy)
    pg.mouse.down()
    samples = []
    for i in range(1, steps + 1):
        pg.mouse.move(gx + dx * i / steps, gy + dy * i / steps)
        pg.wait_for_timeout(120)
        if sample_titles:
            samples.append({t: block_rect(pg, t) for t in sample_titles})
    pg.mouse.up()
    pg.wait_for_timeout(600)
    return samples


def wire_path(pg, a, b):
    return pg.evaluate("""([a, b]) => {
      const svg = [...document.querySelectorAll('svg')]
        .find(s => [...s.querySelectorAll('text')]
          .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return null;
      const hit = [...svg.querySelectorAll('.wire-hit')].find(h =>
        (h.getAttribute('data-from-block') === a
         && h.getAttribute('data-to-block') === b)
        || (h.getAttribute('data-from-block') === b
            && h.getAttribute('data-to-block') === a));
      if (!hit) return null;
      const nums = (hit.getAttribute('d')
        .match(/-?\\d+(\\.\\d+)?/g) || []).map(Number);
      const pts = [];
      for (let i = 0; i + 1 < nums.length; i += 2) {
        pts.push([nums[i], nums[i + 1]]);
      }
      return { id: hit.getAttribute('data-wire-id'),
               from: hit.getAttribute('data-from-block'), pts };
    }""", [str(a), str(b)])


def edge_of(p, r):
    if abs(p[0] - r["x"]) <= 1:
        return "left"
    if abs(p[0] - (r["x"] + r["w"])) <= 1:
        return "right"
    if abs(p[1] - r["y"]) <= 1:
        return "top"
    if abs(p[1] - (r["y"] + r["h"])) <= 1:
        return "bottom"
    return None


def stub_end_ok(p0, p1, r):
    """End-segment law: from pin p0 the segment to p1 runs
    perpendicular out of the edge p0 sits on, away from the block,
    for at least (one pin pitch - rounding)."""
    e = edge_of(p0, r)
    if e is None:
        return False, "endpoint not on a block edge"
    if e == "left":
        ok = abs(p1[1] - p0[1]) <= 0.6 and p0[0] - p1[0] >= PIN_PITCH - 2
    elif e == "right":
        ok = abs(p1[1] - p0[1]) <= 0.6 and p1[0] - p0[0] >= PIN_PITCH - 2
    elif e == "top":
        ok = abs(p1[0] - p0[0]) <= 0.6 and p0[1] - p1[1] >= PIN_PITCH - 2
    else:
        ok = abs(p1[0] - p0[0]) <= 0.6 and p1[1] - p0[1] >= PIN_PITCH - 2
    return ok, f"edge={e} seg=({p0[0]},{p0[1]})->({p1[0]},{p1[1]})"


def hugs_edge(pts, r):
    """Any segment lying along one of rect r's edge lines, spanning
    the block's range on the cross axis (the pin point itself, a
    zero-length touch, does not count)."""
    for i in range(len(pts) - 1):
        p, q = pts[i], pts[i + 1]
        if abs(p[0] - q[0]) <= 0.6 and abs(p[1] - q[1]) > 1:
            lo, hi = min(p[1], q[1]), max(p[1], q[1])
            span = min(hi, r["y"] + r["h"]) - max(lo, r["y"])
            if span > 1 and (abs(p[0] - r["x"]) <= 1
                             or abs(p[0] - (r["x"] + r["w"])) <= 1):
                return True
        if abs(p[1] - q[1]) <= 0.6 and abs(p[0] - q[0]) > 1:
            lo, hi = min(p[0], q[0]), max(p[0], q[0])
            span = min(hi, r["x"] + r["w"]) - max(lo, r["x"])
            if span > 1 and (abs(p[1] - r["y"]) <= 1
                             or abs(p[1] - (r["y"] + r["h"])) <= 1):
                return True
    return False


def seed_diagram(pg, tree_names, seed_title, expect_title):
    for name in tree_names:
        expand(pg, name)
    pg.locator(f'span[title="{seed_title}"]').first.click()
    pg.wait_for_timeout(600)
    pg.locator('button[title="Add Diagram Tab"]').first.click()
    pg.wait_for_timeout(3000)
    return titles(pg) == [expect_title]


def main():
    ditdah_kdb = checker_env.fixture_path(
        "WHAT_DITDAH_KDB", Path("/Local/chenpeng/what-data/kdb/ditdah.kdb"))
    global PORT
    harness2.URL, port, _server, _server_root = checker_env.start_what_server(
        kdbs={"ditdah.kdb": ditdah_kdb},
    )
    PORT = str(port)
    ck = harness2.Checker("diagram-rules")
    pw, b, pg = start_browser(ck)
    try:
        harness2.connect(pg, port=PORT)
        loaded = harness2.load_kdb(pg, "ditdah")
        dismiss_stray_dialogs(pg)
        seeded = bool(loaded) and seed_diagram(
            pg, ["soc", "soc.dut"], "soc.dut.fabric", "fabric")

        # ---------- Scenario 1: inside fabric ----------
        drew = seeded
        for child in ("platBridge", "cluster_0", "chi_rnf_0"):
            drew = panel_draw(pg, "fabric", child) and drew
        tt = titles(pg) or []
        drew = drew and all(t in tt for t in
                            ("platBridge", "cluster_0", "chi_rnf_0"))

        # --- Rule 2 via manual resize: grow cluster_0 south ~50.
        # chi_rnf_0 (below it, beyond the bottom edge's line) must
        # translate by exactly the growth delta; platBridge (above
        # the line) must not move at all.
        names = ("platBridge", "cluster_0", "chi_rnf_0")
        pre = {t: block_rect(pg, t) for t in names}
        rz = drew and all(pre.values()) and resize_drag(
            pg, "cluster_0", "s", 0, 50)
        post = {t: block_rect(pg, t) for t in names}
        if rz and all(post.values()):
            dh = post["cluster_0"]["height"] - pre["cluster_0"]["height"]
            below_dy = post["chi_rnf_0"]["top"] - pre["chi_rnf_0"]["top"]
            below_dx = post["chi_rnf_0"]["left"] - pre["chi_rnf_0"]["left"]
            above_dy = post["platBridge"]["top"] - pre["platBridge"]["top"]
            ok = (30 <= dh <= 70 and abs(below_dy - dh) <= 3
                  and abs(below_dx) <= 2 and abs(above_dy) <= 2)
            detail = (f"dh={dh:.0f} below_dy={below_dy:.0f} "
                      f"below_dx={below_dx:.0f} above_dy={above_dy:.0f}")
        else:
            ok, detail = False, f"setup rz={rz}"
        ck.report("push-resize-half-plane", ok, detail)

        # --- Rule 1: drag cluster_0 down into chi_rnf_0, well past
        # the gap. No sampled position may overlap; the block must
        # end at contact (gap ~ 0), not at the pointer's target and
        # not bounced back to its start.
        c0 = block_rect(pg, "cluster_0")
        r0 = block_rect(pg, "chi_rnf_0")
        if c0 and r0:
            gap0 = r0["top"] - c0["bottom"]
            samples = drag_block(pg, "cluster_0", 0, gap0 + 120, steps=8,
                                 sample_titles=("cluster_0", "chi_rnf_0"))
            c1 = block_rect(pg, "cluster_0")
            r1 = block_rect(pg, "chi_rnf_0")
            clean = bool(samples) and all(
                (lambda o: o[0] <= 1 or o[1] <= 1)(
                    overlap(s["cluster_0"], s["chi_rnf_0"]))
                for s in samples if s["cluster_0"] and s["chi_rnf_0"])
            if c1 and r1:
                gap1 = r1["top"] - c1["bottom"]
                dy = c1["top"] - c0["top"]
                ok = (clean and -1.5 <= gap1 <= 4
                      and 10 <= dy <= gap0 + 40)
                detail = (f"gap0={gap0:.0f} dy={dy:.0f} gap1={gap1:.0f} "
                          f"samples_clean={clean}")
            else:
                ok, detail = False, "rects lost after drag"
        else:
            ok, detail = False, "rects missing before drag"
        ck.report("move-live-no-overlap", ok, detail)

        # --- Rule 3: create the cluster_0 <-> chi_rnf_0 wire by
        # extension. Both ends must leave their pins on a
        # perpendicular stub of at least one pin pitch, and no
        # segment may run along either block's edge.
        k = knob_for(pg, "link_", exact=False, block="cluster_0")
        created = False
        if k and open_menu(pg, k):
            btn = pg.locator(
                f'.extend-menu-btn[data-side="outer"][data-module="{RNF}"]')
            if btn.count():
                btn.first.click()
                pg.wait_for_timeout(2500)
                created = True
        wp = wire_path(pg, CLUSTER, RNF) if created else None
        cr_cluster = crect(pg, "cluster_0")
        cr_rnf = crect(pg, "chi_rnf_0")
        if wp and len(wp["pts"]) >= 2 and cr_cluster and cr_rnf:
            pts = wp["pts"]
            start_rect = cr_cluster if wp["from"] == str(CLUSTER) else cr_rnf
            end_rect = cr_rnf if wp["from"] == str(CLUSTER) else cr_cluster
            ok_a, d_a = stub_end_ok(pts[0], pts[1], start_rect)
            ok_b, d_b = stub_end_ok(pts[-1], pts[-2], end_rect)
            hug = hugs_edge(pts, cr_cluster) or hugs_edge(pts, cr_rnf)
            ok = ok_a and ok_b and not hug
            detail = f"from-end[{d_a}] to-end[{d_b}] hug={hug} pts={pts}"
        else:
            ok, detail = False, f"wire not created wp={wp}"
        ck.report("stub-creation", ok, detail)
        pg.screenshot(
            path="/home/hatch/workspace/what-browse/diagram-rules-s1.png")

        # ---------- Scenario 2: inside dut ----------
        ctx2 = b.new_context(viewport={"width": 1600, "height": 950})
        pg2 = ctx2.new_page()
        harness2.connect(pg2, port=PORT)
        harness2.load_kdb(pg2, "ditdah")
        dismiss_stray_dialogs(pg2)
        seeded2 = seed_diagram(pg2, ["soc"], "soc.dut", "dut")
        drew2 = seeded2
        for child in ("fabric", "dm"):
            drew2 = panel_draw(pg2, "dut", child) and drew2
        tt2 = titles(pg2) or []
        drew2 = drew2 and "fabric" in tt2 and "dm" in tt2

        # --- Rule 2 grow+shrink cycle: resize fabric south +60 —
        # dm (beyond the bottom line) translates by exactly the
        # delta; shrink back -60 — dm does NOT follow (gap stays).
        f0 = block_rect(pg2, "fabric")
        d0 = block_rect(pg2, "dm")
        rz1 = drew2 and f0 and d0 and resize_drag(pg2, "fabric", "s", 0, 60)
        f1 = block_rect(pg2, "fabric")
        d1 = block_rect(pg2, "dm")
        rz2 = rz1 and resize_drag(pg2, "fabric", "s", 0, -60)
        f2 = block_rect(pg2, "fabric")
        d2 = block_rect(pg2, "dm")
        if rz2 and f1 and d1 and f2 and d2:
            dh = f1["height"] - f0["height"]
            dm_grow = d1["top"] - d0["top"]
            dm_dx = d1["left"] - d0["left"]
            back = f2["height"] - f0["height"]
            dm_stay = d2["top"] - d1["top"]
            ok = (45 <= dh <= 75 and abs(dm_grow - dh) <= 3
                  and abs(dm_dx) <= 2 and abs(back) <= 4
                  and abs(dm_stay) <= 2)
            detail = (f"dh={dh:.0f} dm_grow={dm_grow:.0f} dm_dx={dm_dx:.0f} "
                      f"shrink_back={back:.0f} dm_stay={dm_stay:.0f}")
        else:
            ok, detail = False, f"setup rz1={rz1} rz2={rz2}"
        ck.report("push-resize-and-shrink", ok, detail)

        # --- Rule 2 via automatic growth: disturb the fabric/dm
        # gap first (drag dm down 30, so the old shove-to-(bottom
        # +18) behaviour would give a different delta), then
        # inner-extend fabric -> cluster_0. fabric grows by dh;
        # dm must translate by exactly dh (its gap preserved).
        d_cyc = block_rect(pg2, "dm")
        drag_block(pg2, "dm", 0, 30, steps=4)
        d_pre = block_rect(pg2, "dm")
        f_pre = block_rect(pg2, "fabric")
        disturbed = bool(d_pre and d_cyc
                         and 24 <= d_pre["top"] - d_cyc["top"] <= 36)
        k2 = knob_for(pg2, "status_", exact=False, block="fabric")
        extended = False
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
                extended = "cluster_0" in (titles(pg2) or [])
        f_post = block_rect(pg2, "fabric")
        d_post = block_rect(pg2, "dm")
        if extended and disturbed and f_pre and f_post and d_pre and d_post:
            dh = f_post["height"] - f_pre["height"]
            dm_dy = d_post["top"] - d_pre["top"]
            ok = dh > 30 and abs(dm_dy - dh) <= 3
            detail = f"dh={dh:.0f} dm_dy={dm_dy:.0f} disturbed={disturbed}"
        else:
            ok = False
            detail = f"extended={extended} disturbed={disturbed}"
        ck.report("push-autogrowth-exact-delta", ok, detail)
        pg2.screenshot(
            path="/home/hatch/workspace/what-browse/diagram-rules-s2.png")
        ck.summary()
    finally:
        try:
            b.close()
            pw.stop()
        except Exception:
            pass


if __name__ == "__main__":
    main()
