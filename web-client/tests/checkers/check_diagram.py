#!/usr/bin/env python3
"""Regression: Block Diagram tab (Grills 1-13 + the five issue fixes:
dwell merge, true nesting, free resize, half/half IO spread with rigid
bus knobs, hide/restore IOs and wires, wire rename).

Shares the :18090 instance + kind-stamped cva6 KDB with
check_driverkind.py / check_tracepath.py.

Ground truth (offline, gt_diagram.py over the cva6 KDB):
  seed module id_stage_i (216): 43 ports -> buses 'issue_entry_' x2
  {issue_entry_o, issue_entry_o_prev} and 'compressed_' x4 after the
  join {compressed_resp_i, compressed_valid_o, compressed_req_o,
  + compressed_ready_i}; 37 singles.
  clk_i: inner -> {218 i_cvxif_compressed_if_driver_i}, outer -> {45
  work@cva6}. issue_entry_o is driven by local logic: inner extension
  must report "No module inside connects to issue_entry_".
"""
import os
import re
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import start_browser
import checker_env
PORT = ""


def dismiss_stray_dialogs(pg):
    for _ in range(3):
        if pg.locator('.dialog-overlay').count() == 0:
            return
        cancel = pg.locator('.dialog').get_by_role('button', name='Cancel', exact=True)
        if cancel.count() > 0:
            cancel.first.click()
        else:
            pg.keyboard.press('Escape')
        pg.wait_for_timeout(400)


DIAG_JS = """() => {
  const svgs = [...document.querySelectorAll('svg')];
  return svgs.findIndex(s => [...s.querySelectorAll('text')]
    .some(t => t.getAttribute('font-size') === '12.5'));
}"""


def diag_eval(pg, body):
    return pg.evaluate("""(body) => {
      const svgs = [...document.querySelectorAll('svg')];
      const svg = svgs.find(s => [...s.querySelectorAll('text')]
        .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return null;
      const fn = new Function('svg', body);
      return fn(svg);
    }""", body)


def texts(pg):
    return diag_eval(pg, "return [...svg.querySelectorAll('text')].map(t => t.textContent)")


def titles(pg):
    return diag_eval(pg, """return [...svg.querySelectorAll('text')]
      .filter(t => t.getAttribute('font-size') === '12.5').map(t => t.textContent)""")


def block_rect(pg, title):
    """Screen bbox of the block rect whose title text is `title`.

    Under nesting several rects contain the title point (the block and
    every ancestor); the block's own rect is the SMALLEST of them."""
    return pg.evaluate("""(title) => {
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
      let best = null;
      for (const r of svg.querySelectorAll('rect')) {
        const b = r.getBoundingClientRect();
        if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
            && b.width > 100
            && (!best || b.width * b.height < best.width * best.height)) {
          best = { left: b.left, top: b.top, right: b.right,
            bottom: b.bottom, width: b.width, height: b.height };
        }
      }
      return best;
    }""", title)


def knob_for(pg, label, exact=True, block=None):
    """Screen coords of the knob circle closest to the pin label.

    With `block` (a block title), only labels inside that block's rect
    are considered (nested children share pin names like clk_i)."""
    return pg.evaluate("""([label, exact, block]) => {
      const svgs = [...document.querySelectorAll('svg')];
      const svg = svgs.find(s => [...s.querySelectorAll('text')]
        .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return null;
      let bounds = null;
      if (block) {
        const t = [...svg.querySelectorAll('text')]
          .filter(x => x.getAttribute('font-size') === '12.5')
          .find(x => x.textContent === block);
        if (!t) return null;
        const tr = t.getBoundingClientRect();
        const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
        for (const r of svg.querySelectorAll('rect')) {
          const b = r.getBoundingClientRect();
          if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
              && b.width > 100
              && (!bounds || b.width * b.height < bounds.width * bounds.height)) {
            bounds = b;
          }
        }
        if (!bounds) return null;
      }
      const inside = (r) => !bounds || (
        r.left + r.width / 2 >= bounds.left - 3
        && r.left + r.width / 2 <= bounds.right + 3
        && r.top + r.height / 2 >= bounds.top - 3
        && r.top + r.height / 2 <= bounds.bottom + 3);
      const lab = [...svg.querySelectorAll('text')]
        .filter(t => t.getAttribute('font-size') === '10.5')
        .filter(t => inside(t.getBoundingClientRect()))
        .find(t => exact ? t.textContent === label : t.textContent.startsWith(label));
      if (!lab) return null;
      const lr = lab.getBoundingClientRect();
      let best = null, bestD = 1e9;
      for (const c of svg.querySelectorAll('circle')) {
        if (c.getAttribute('r') !== '4.6') continue; // knobs only, not net dots
        const r = c.getBoundingClientRect();
        const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
        const dx = Math.max(lr.left - cx, 0, cx - lr.right);
        const dy = Math.max(lr.top - cy, 0, cy - lr.bottom);
        const d = Math.hypot(dx, dy);
        if (d < bestD) { bestD = d; best = { x: cx, y: cy }; }
      }
      return best;
    }""", [label, exact, block])


def knobs_near(pg, label, count=2):
    """The `count` knob centers closest to a pin label, nearest first."""
    return pg.evaluate("""([label, count]) => {
      const svgs = [...document.querySelectorAll('svg')];
      const svg = svgs.find(s => [...s.querySelectorAll('text')]
        .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return [];
      const lab = [...svg.querySelectorAll('text')]
        .filter(t => t.getAttribute('font-size') === '10.5')
        .find(t => t.textContent.startsWith(label));
      if (!lab) return [];
      const lr = lab.getBoundingClientRect();
      const out = [];
      for (const c of svg.querySelectorAll('circle')) {
        if (c.getAttribute('r') !== '4.6') continue;
        const r = c.getBoundingClientRect();
        const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
        const dx = Math.max(lr.left - cx, 0, cx - lr.right);
        const dy = Math.max(lr.top - cy, 0, cy - lr.bottom);
        out.push({ x: cx, y: cy, d: Math.hypot(dx, dy) });
      }
      out.sort((a, b) => a.d - b.d);
      return out.slice(0, count);
    }""", [label, count])


def label_box(pg, text, block=None):
    return pg.evaluate("""([text, block]) => {
      const svgs = [...document.querySelectorAll('svg')];
      const svg = svgs.find(s => [...s.querySelectorAll('text')]
        .some(t => t.getAttribute('font-size') === '12.5'));
      if (!svg) return null;
      let bounds = null;
      if (block) {
        const t = [...svg.querySelectorAll('text')]
          .filter(x => x.getAttribute('font-size') === '12.5')
          .find(x => x.textContent === block);
        if (!t) return null;
        const tr = t.getBoundingClientRect();
        const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
        for (const r of svg.querySelectorAll('rect')) {
          const b = r.getBoundingClientRect();
          if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
              && b.width > 100
              && (!bounds || b.width * b.height < bounds.width * bounds.height)) {
            bounds = b;
          }
        }
        if (!bounds) return null;
      }
      for (const t of svg.querySelectorAll('text')) {
        if (t.getAttribute('font-size') !== '10.5'
            || (t.textContent || '').trim() !== text) continue;
        const r = t.getBoundingClientRect();
        if (bounds && (r.left < bounds.left - 3 || r.right > bounds.right + 3
            || r.top < bounds.top - 3 || r.bottom > bounds.bottom + 3)) continue;
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, top: r.top };
      }
      return null;
    }""", [text, block])


def knob_right(pg, label):
    return knob_for(pg, label, exact=False)


def main():
    cva6_kdb = checker_env.optional_fixture("WHAT_CVA6_KIND_KDB") or checker_env.fixture_path("WHAT_KIND_KDB")
    c910_kdb = checker_env.fixture_path("WHAT_C910_KDB")
    cva6_fst = checker_env.optional_fixture("WHAT_CVA6_FST")
    global PORT
    harness2.URL, port, _server, _server_root = checker_env.start_what_server(
        kdbs={"cva6.kdb": cva6_kdb, "c910.kdb": c910_kdb},
        waves={"cva6.fst": cva6_fst} if cva6_fst else {},
    )
    PORT = str(port)
    ck = harness2.Checker("diagram")
    pw, b, pg = start_browser(ck)
    try:
        harness2.connect(pg, port=PORT)
        harness2.load_kdb(pg, "cva6")
        dismiss_stray_dialogs(pg)

        # Select id_stage_i in the hierarchy (child of the top module;
        # the tree starts expanded, so expand only if needed).
        if pg.locator('span[title="work@cva6.id_stage_i"]').count() == 0:
            pg.locator('xpath=//span[@title="work@cva6"]/preceding-sibling::span[contains(@class,"tree-node-expand")]').first.click()
        pg.wait_for_selector('span[title="work@cva6.id_stage_i"]', timeout=8000)
        pg.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg.wait_for_timeout(600)

        # Open the Diagram tab (toolbar button) - seeds from the selection.
        pg.locator('button[title="Add Diagram Tab"]').first.click()
        pg.wait_for_function("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          return svgs.some(s => [...s.querySelectorAll('text')]
            .some(t => t.textContent === 'id_stage_i'));
        }""", timeout=10000)
        ck.report("seed-block", titles(pg) == ["id_stage_i"], f"titles={titles(pg)}")
        all_texts = texts(pg)
        ck.report("seed-subtitle", "work@id_stage" in all_texts, f"texts sample={all_texts[:6]}")
        ck.report("bus-issue-entry",
                  any(t.startswith("issue_entry_ ×2") for t in all_texts),
                  f"buses={[t for t in all_texts if '×' in t]}")
        ck.report("bus-compressed-join",
                  any(t.startswith("compressed_ ×4") for t in all_texts),
                  f"buses={[t for t in all_texts if '×' in t]}")
        ck.report("single-pins", "clk_i" in all_texts and "rst_ni" in all_texts,
                  f"has clk_i={'clk_i' in all_texts}")
        n_knobs = diag_eval(pg, "return svg.querySelectorAll('circle').length")
        ck.report("knob-count", n_knobs is not None and n_knobs >= 39, f"knobs={n_knobs}")

        # Default arrangement (Issue-4 amendment): IO items spread
        # half-and-half over the left and right edges, no direction rule.
        seed_rect = block_rect(pg, "id_stage_i")
        # Round-11 issue 1: the half/half spread is over PINS (one
        # label each), not pin x direction knobs — a bus's knobs now
        # sit together on one side, so knob counts per side may
        # differ while pin counts stay balanced.
        spread = pg.evaluate("""(b) => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          let left = 0, right = 0;
          const midX = (b.left + b.right) / 2;
          for (const t of svg.querySelectorAll('text')) {
            if (t.getAttribute('font-size') !== '10.5') continue;
            const name = (t.textContent || '').trim();
            if (name.startsWith('work@')) continue; // block subtitle
            const r = t.getBoundingClientRect();
            if (r.top < b.top - 3 || r.bottom > b.bottom + 3) continue;
            if (r.left + r.width / 2 < midX) left++; else right++;
          }
          return { left, right };
        }""", seed_rect)
        ck.report("spread-half-half",
                  spread is not None
                  and spread["left"] + spread["right"] >= 35
                  and abs(spread["left"] - spread["right"]) <= 2,
                  f"spread={spread}")

        # A mixed bus's knobs occupy separate spots (Issue-4): the two
        # knobs nearest the compressed_ label are well apart.
        ck2 = knobs_near(pg, "compressed_", 2)
        apart = (len(ck2) == 2 and (abs(ck2[0]["x"] - ck2[1]["x"]) >= 15
                                    or abs(ck2[0]["y"] - ck2[1]["y"]) >= 15))
        ck.report("bus-knobs-apart", apart, f"knobs={ck2}")

        # Inner extension on clk_i: right-click opens the extend
        # menu (both sides have targets); the inner side lists one
        # module, so its button is the module entry itself.
        k = knob_for(pg, "clk_i")
        ck.report("clk-knob-found", k is not None, f"knob={k}")
        pg.mouse.click(k["x"], k["y"])
        pg.wait_for_selector('.extend-menu', timeout=5000)
        pg.locator('.extend-menu-btn[data-side="inner"]').click()
        pg.wait_for_function("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          return svg && [...svg.querySelectorAll('text')]
            .some(t => t.textContent === 'i_cvxif_compressed_if_driver_i');
        }""", timeout=10000)
        ck.report("extend-inner-clk", titles(pg) is not None and len(titles(pg)) == 2,
                  f"titles={titles(pg)}")

        # Outer extension on clk_i via the menu -> parent work@cva6
        # (the outer side lists exactly one module here).
        k = knob_for(pg, "clk_i")
        pg.mouse.click(k["x"], k["y"])
        pg.wait_for_selector('.extend-menu', timeout=5000)
        pg.locator('.extend-menu-btn[data-side="outer"]').click()
        pg.wait_for_function("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          return svg && [...svg.querySelectorAll('text')]
            .filter(t => t.getAttribute('font-size') === '12.5')
            .some(t => t.textContent === 'work@cva6');
        }""", timeout=10000)
        ck.report("extend-outer-clk", len(titles(pg)) == 3, f"titles={titles(pg)}")

        # Nesting (Issue-2): the child sits inside the seed's rect, and
        # the seed sits inside its parent's rect.
        child_rect = block_rect(pg, "i_cvxif_compressed_if_driver_i")
        seed_rect = block_rect(pg, "id_stage_i")
        parent_rect = block_rect(pg, "work@cva6")
        ck.report("nested-child-inside",
                  child_rect is not None and seed_rect is not None
                  and child_rect["left"] >= seed_rect["left"] - 2
                  and child_rect["right"] <= seed_rect["right"] + 2
                  and child_rect["top"] >= seed_rect["top"] - 2
                  and child_rect["bottom"] <= seed_rect["bottom"] + 2,
                  f"child={child_rect} seed={seed_rect}")
        ck.report("nested-parent-wraps",
                  parent_rect is not None and seed_rect is not None
                  and seed_rect["left"] >= parent_rect["left"] - 2
                  and seed_rect["right"] <= parent_rect["right"] + 2
                  and seed_rect["top"] >= parent_rect["top"] - 2
                  and seed_rect["bottom"] <= parent_rect["bottom"] + 2,
                  f"seed={seed_rect} parent={parent_rect}")

        # --- Issue round 2 -------------------------------------------
        # (2) Line names are not drawn by default: no custom names have
        # been set and no wire is selected, so no .wire-label exists.
        n_labels = diag_eval(pg, "return svg.querySelectorAll('.wire-label').length")
        ck.report("wire-labels-off", n_labels == 0, f"labels={n_labels}")

        # (3) Wires are orthogonal polylines: no curve commands, and
        # every segment axis-aligned.
        ortho = diag_eval(pg, """const ds = [...svg.querySelectorAll('.wire-hit')]
          .map(p => p.getAttribute('d'));
        let bad = 0;
        for (const d of ds) {
          if (d.includes('C')) { bad++; continue; }
          const nums = d.replace(/[ML]/g, ' ').trim().split(/\\s+/).map(Number);
          for (let i = 2; i + 1 < nums.length + 0 && i < nums.length; i += 2) {
            const dx = Math.abs(nums[i] - nums[i - 2]);
            const dy = Math.abs(nums[i + 1] - nums[i - 1]);
            if (dx > 0.01 && dy > 0.01) bad++;
          }
        }
        return { n: ds.length, bad };""")
        ck.report("orthogonal-wires",
                  ortho is not None and ortho["n"] > 0 and ortho["bad"] == 0,
                  f"ortho={ortho}")

        # (4a) Boundary segmentation: no wire runs from the child (218)
        # straight to the top (45); the child wires to its parent
        # (216); at least one wire from the child terminates INSIDE the
        # parent (a .wire-dot strictly within the seed's rect).
        seg = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const pairs = [];
          const dots = [];
          for (const g of svg.querySelectorAll('g')) {
            const hit = g.querySelector('.wire-hit');
            if (!hit) continue;
            const pair = [hit.getAttribute('data-from-block'),
                          hit.getAttribute('data-to-block')];
            pairs.push(pair);
            const dot = g.querySelector('.wire-dot');
            if (dot) {
              const r = dot.getBoundingClientRect();
              dots.push({ pair, x: r.left + r.width / 2,
                          y: r.top + r.height / 2 });
            }
          }
          return { pairs, dots };
        }""")
        pairs = [tuple(p) for p in (seg["pairs"] if seg else [])]
        cross = [p for p in pairs if set(p) == {"218", "45"}]
        child_parent = [p for p in pairs if set(p) == {"218", "216"}]
        seed_r = block_rect(pg, "id_stage_i")
        term_dots = [d for d in (seg["dots"] if seg else [])
                     if set(d["pair"]) == {"218", "216"} and seed_r
                     and seed_r["left"] + 3 < d["x"] < seed_r["right"] - 3
                     and seed_r["top"] + 3 < d["y"] < seed_r["bottom"] - 3]
        ck.report("segmented-at-parent",
                  not cross and len(child_parent) > 0
                  and len(seg["dots"] if seg else []) == 0,
                  f"cross={cross} child_parent={len(child_parent)} "
                  f"term_dots={len(term_dots)} pairs={len(pairs)}")

        # (5) PinEditor shift-range multi-select: open the compressed_
        # bus editor, plain-click member 0 off, shift-click member 2:
        # the whole range 0..2 takes member 2's new (unchecked) state.
        lb = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '10.5')
            .find(x => (x.textContent || '').trim().startsWith('compressed_'));
          if (!t) return null;
          const r = t.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        }""")
        pg.mouse.click(lb["x"], lb["y"])
        pg.wait_for_timeout(500)
        checks = pg.locator('.pin-member-check')
        n_checks = checks.count()
        states0 = [checks.nth(i).is_checked() for i in range(n_checks)]
        if n_checks >= 3 and all(states0):
            checks.nth(0).click()
            pg.wait_for_timeout(200)
            checks.nth(2).click(modifiers=["Shift"])
            pg.wait_for_timeout(200)
            states = [checks.nth(i).is_checked() for i in range(n_checks)]
        else:
            states = states0
        ck.report("shift-range-select",
                  n_checks == 4 and states == [False, False, False, True],
                  f"n={n_checks} states={states}")
        pg.get_by_role("button", name="Cancel", exact=True).click()
        pg.wait_for_timeout(300)

        # Round 3's crossing-hop and arrange-ios cases moved to
        # phase 2 in round 7: with shown-set wires (Thread A) this
        # scenario draws too few wires to cross. The crossing counter
        # stays defined here for reference.
        def crossing_count():
            return diag_eval(pg, """const lines = [...svg.querySelectorAll('.wire-hit')]
          .map(p => {
            const nums = p.getAttribute('d').replace(/[ML]/g, ' ').trim()
              .split(/\\s+/).map(Number);
            const pts = [];
            for (let i = 0; i + 1 < nums.length; i += 2) pts.push([nums[i], nums[i + 1]]);
            return pts;
          });
        const cross = (a, b, c, d) => {
          const v1 = a[0] === b[0], v2 = c[0] === d[0];
          if (v1 === v2) return false;
          const v = v1 ? [a, b] : [c, d], h = v1 ? [c, d] : [a, b];
          const vx = v[0][0], hy = h[0][1];
          return vx > Math.min(h[0][0], h[1][0]) && vx < Math.max(h[0][0], h[1][0])
            && hy > Math.min(v[0][1], v[1][1]) && hy < Math.max(v[0][1], v[1][1]);
        };
        let n = 0;
        for (let i = 0; i < lines.length; i++) {
          for (let j = i + 1; j < lines.length; j++) {
            for (let si = 0; si + 1 < lines[i].length; si++) {
              for (let sj = 0; sj + 1 < lines[j].length; sj++) {
                if (cross(lines[i][si], lines[i][si + 1],
                          lines[j][sj], lines[j][sj + 1])) n++;
              }
            }
          }
        }
        return n;""")

        # Thread B (a): the parent reserves the left-inset width on
        # the right too when it grows around a child, so its
        # right-side IO names are not covered by the child.
        par_r = block_rect(pg, "id_stage_i")
        kid_r = block_rect(pg, "i_cvxif_compressed_if_driver_i")
        reserve = (par_r["right"] - kid_r["right"]
                   if par_r and kid_r else None)
        ck.report("container-right-reserve",
                  reserve is not None and reserve >= 100,
                  f"rightReserve={reserve}")

        # issue_entry_o is driven by local logic: it has NO inner
        # targets (Grill 3). The outer side offers TWO modules (the
        # parent work@cva6, already drawn, and the sibling
        # issue_stage_i behind the parent net), so the round-6 picker
        # menu appears; picking the sibling draws just it (wrapped in
        # its already-drawn parent).
        kb = knobs_near(pg, "issue_entry_", 2)
        k = kb[0]
        pg.mouse.click(k["x"], k["y"])
        pg.wait_for_selector('.extend-menu', timeout=5000)
        pg.locator('.extend-menu-btn[data-side="outer"]',
                   has_text="issue_stage_i").click()
        pg.wait_for_function("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          return svg && [...svg.querySelectorAll('text')]
            .some(t => t.textContent === 'issue_stage_i');
        }""", timeout=10000)
        ck.report("extend-picker-onesided",
                  pg.locator('.extend-menu').count() == 0
                  and len(titles(pg) or []) == 4,
                  f"titles={titles(pg)}")
        # Delete the sibling again to restore the 3-block diagram.
        rect = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '12.5')
            .find(x => x.textContent === 'issue_stage_i');
          if (!t) return null;
          const tr = t.getBoundingClientRect();
          const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
          let el = null, bb = null;
          for (const r of svg.querySelectorAll('rect')) {
            const b = r.getBoundingClientRect();
            if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
                && (!bb || b.width * b.height < bb.width * bb.height)) {
              el = r; bb = b;
            }
          }
          if (!el) return null;
          for (let gy = 0; gy < 10; gy++) {
            for (let gx = 0; gx < 10; gx++) {
              const x = bb.left + (gx + 0.5) * bb.width / 10;
              const y = bb.top + (gy + 0.5) * bb.height / 10;
              if (document.elementFromPoint(x, y) === el) return { x, y };
            }
          }
          return null;
        }""")
        pg.mouse.click(rect["x"], rect["y"])
        pg.wait_for_timeout(300)
        pg.get_by_role("button", name="Delete block").click()
        pg.wait_for_timeout(500)
        ck.report("extend-onesided-cleanup", len(titles(pg) or []) == 3,
                  f"titles={titles(pg)}")

        # Delete the child block (Grill 8): click its body, Delete block.
        rect = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '12.5')
            .find(x => x.textContent === 'i_cvxif_compressed_if_driver_i');
          if (!t) return null;
          const tr = t.getBoundingClientRect();
          const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
          let el = null, bb = null;
          for (const r of svg.querySelectorAll('rect')) {
            const b = r.getBoundingClientRect();
            if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
                && (!bb || b.width * b.height < bb.width * bb.height)) {
              el = r; bb = b;
            }
          }
          if (!el) return null;
          for (let gy = 0; gy < 10; gy++) {
            for (let gx = 0; gx < 10; gx++) {
              const x = bb.left + (gx + 0.5) * bb.width / 10;
              const y = bb.top + (gy + 0.5) * bb.height / 10;
              if (document.elementFromPoint(x, y) === el) return { x, y };
            }
          }
          return null;
        }""")
        pg.mouse.click(rect["x"], rect["y"])
        pg.wait_for_timeout(300)
        pg.get_by_role("button", name="Delete block").click()
        pg.wait_for_timeout(500)
        ck.report("delete-block",
                  titles(pg) is not None and len(titles(pg)) == 2
                  and "i_cvxif_compressed_if_driver_i" not in titles(pg),
                  f"titles={titles(pg)}")

        # Rename the seed block (Grill 10/12): double-click its title.
        tb = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .find(t => t.textContent === 'id_stage_i');
          const r = t.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        }""")
        pg.mouse.dblclick(tb["x"], tb["y"])
        inp = pg.locator('input[value="id_stage_i"]')
        inp.wait_for(state="visible", timeout=5000)
        inp.fill("MyStage")
        pg.keyboard.press("Enter")
        pg.wait_for_timeout(400)
        ck.report("rename-block", "MyStage" in (titles(pg) or []), f"titles={titles(pg)}")

        # Exports (Grill 13).
        pg.get_by_role("button", name=re.compile(r"^Export")).click()
        with pg.expect_download(timeout=8000) as dl:
            pg.get_by_role("button", name="drawio XML").click()
        d = dl.value
        with tempfile.TemporaryDirectory(prefix="what-diagram-export-") as export_dir:
            path = os.path.join(export_dir, "diagram.drawio")
            d.save_as(path)
            content = open(path).read()
            ck.report("export-drawio", d.suggested_filename == "diagram.drawio"
                      and "<mxfile" in content and "MyStage" in content,
                      f"file={d.suggested_filename} bytes={len(content)}")
        pg.get_by_role("button", name=re.compile(r"^Export")).click()
        with pg.expect_download(timeout=8000) as dl:
            pg.get_by_role("button", name="SVG").click()
        d = dl.value
        with tempfile.TemporaryDirectory(prefix="what-diagram-export-") as export_dir:
            path = os.path.join(export_dir, "diagram.svg")
            d.save_as(path)
            content = open(path).read()
            ck.report("export-svg", d.suggested_filename == "diagram.svg"
                      and "<svg" in content and "MyStage" in content,
                      f"file={d.suggested_filename} bytes={len(content)}")

        # --- Issue-1/3/4/5 interactions ---------------------------------

        # Free resize (Issue-3): select the seed (renamed MyStage) and
        # drag its east handle; the rect grows by the drag amount.
        sr = block_rect(pg, "MyStage")
        pg.mouse.click(sr["left"] + 16, sr["top"] + 21)
        pg.wait_for_timeout(300)
        handle = pg.locator('.resize-handle[data-handle="e"]')
        hb = handle.bounding_box()
        pg.mouse.move(hb["x"] + hb["width"] / 2, hb["y"] + hb["height"] / 2)
        pg.mouse.down()
        for i in range(1, 5):
            pg.mouse.move(hb["x"] + hb["width"] / 2 + 20 * i,
                          hb["y"] + hb["height"] / 2)
            pg.wait_for_timeout(50)
        pg.mouse.up()
        pg.wait_for_timeout(400)
        sr2 = block_rect(pg, "MyStage")
        ck.report("resize-block",
                  sr2 is not None and 65 <= sr2["width"] - sr["width"] <= 95,
                  f"width {sr['width']} -> {sr2['width']}")

        # Round 2 (1): clicking empty canvas clears the selection, so
        # the resize handles disappear. Find a point that hits the svg
        # background itself.
        empty_pt = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const r = svg.getBoundingClientRect();
          for (let gy = 0; gy < 12; gy++) {
            for (let gx = 0; gx < 16; gx++) {
              const x = r.left + (gx + 0.5) * r.width / 16;
              const y = r.top + (gy + 0.5) * r.height / 12;
              if (document.elementFromPoint(x, y) === svg) return { x, y };
            }
          }
          return null;
        }""")
        n_handles = pg.locator('.resize-handle').count()
        if empty_pt:
            pg.mouse.click(empty_pt["x"], empty_pt["y"])
            pg.wait_for_timeout(400)
        ck.report("resize-deselect",
                  n_handles > 0 and empty_pt is not None
                  and pg.locator('.resize-handle').count() == 0,
                  f"handles {n_handles} -> {pg.locator('.resize-handle').count()}")
        # Re-select MyStage for the following cases.
        sr = block_rect(pg, "MyStage")
        pg.mouse.click(sr["left"] + 16, sr["top"] + 21)
        pg.wait_for_timeout(300)

        # Pin drag repositions without merging (Issue-1: no dwell, no
        # merge): drag rst_ni's label down its edge.
        lb = label_box(pg, "rst_ni", block="MyStage")
        pg.mouse.move(lb["x"], lb["y"])
        pg.mouse.down()
        for i in range(1, 7):
            pg.mouse.move(lb["x"], lb["y"] + 8 * i)
            pg.wait_for_timeout(40)
        pg.mouse.up()
        pg.wait_for_timeout(400)
        lb2 = label_box(pg, "rst_ni", block="MyStage")
        all_texts = texts(pg)
        ck.report("pin-drag-reposition",
                  lb2 is not None and lb2["y"] - lb["y"] >= 30
                  and "rst_ni" in all_texts
                  and not any(t.strip() == "×2" for t in all_texts),
                  f"moved {lb['y']} -> {lb2['y'] if lb2 else None}")

        # Knobs are drag handles too (Issue-1): drag clk_i by its knob.
        k = knob_for(pg, "clk_i", block="MyStage")
        pg.mouse.move(k["x"], k["y"])
        pg.mouse.down()
        for i in range(1, 7):
            pg.mouse.move(k["x"], k["y"] + 8 * i)
            pg.wait_for_timeout(40)
        pg.mouse.up()
        pg.wait_for_timeout(400)
        k2 = knob_for(pg, "clk_i", block="MyStage")
        ck.report("knob-drag-reposition",
                  k2 is not None and k2["y"] - k["y"] >= 30,
                  f"knob {k['y']} -> {k2['y'] if k2 else None}")

        # A bus's knobs drag together rigidly (Issue-4 amendment):
        # drag the compressed_ label; both of the bus's knobs move by
        # the same delta. Knobs are tracked by DOM index (stable
        # across a drag): the two nearest to the label after the move
        # are NOT necessarily the bus's pair in the arranged layout.
        def all_knobs():
            return pg.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('circle')]
                .filter(c => c.getAttribute('r') === '4.6')
                .map(c => { const r = c.getBoundingClientRect();
                  return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; });
            }""")

        lb = label_box(pg, "compressed_ ×4", block="MyStage")
        kb_before = all_knobs()
        gi = min(range(len(kb_before)),
                 key=lambda i: (kb_before[i]["x"] - lb["x"]) ** 2
                 + (kb_before[i]["y"] - lb["y"]) ** 2)
        # Drag along the bus's edge, away from the block centre, so the
        # drag stays on one edge (a corner crossing changes Euclidean
        # gaps even though the perimeter-rigid invariant holds).
        br = block_rect(pg, "MyStage")
        grab = kb_before[gi]
        # The bus pair shares the grabbed knob's edge: same x (vertical
        # edge) or same y (horizontal edge).
        if any(abs(k["x"] - grab["x"]) <= 2 and abs(k["y"] - grab["y"]) > 4
               for k in kb_before):
            axis, sign = "y", (-1 if lb["y"] > (br["top"] + br["bottom"]) / 2 else 1)
        else:
            axis, sign = "x", (-1 if lb["x"] > (br["left"] + br["right"]) / 2 else 1)
        pg.mouse.move(lb["x"], lb["y"])
        pg.mouse.down()
        for i in range(1, 7):
            if axis == "y":
                pg.mouse.move(lb["x"], lb["y"] + sign * 6 * i)
            else:
                pg.mouse.move(lb["x"] + sign * 6 * i, lb["y"])
            pg.wait_for_timeout(40)
        pg.mouse.up()
        pg.wait_for_timeout(400)
        kb_after = all_knobs()
        dg = (kb_after[gi]["x"] - kb_before[gi]["x"],
              kb_after[gi]["y"] - kb_before[gi]["y"])
        partners = [i for i in range(len(kb_before)) if i != gi
                    and abs((kb_after[i]["x"] - kb_before[i]["x"]) - dg[0]) <= 2
                    and abs((kb_after[i]["y"] - kb_before[i]["y"]) - dg[1]) <= 2]
        rigid = (len(kb_after) == len(kb_before) and len(partners) == 1
                 and abs(dg[0]) + abs(dg[1]) >= 25)
        ck.report("bus-knobs-drag-together", rigid,
                  f"dragged knob {gi} delta={dg} partners={partners}")
        ck.report("bus-survives-drag",
                  any(t.startswith("compressed_ ×4") for t in texts(pg)),
                  "")

        # Hide an IO and restore it from the block's hidden list
        # (Issue-5). Assertions count labels inside the seed's rect
        # only: the parent block has its own rst_ni.
        def wait_idle():
            # Drain queued pointer/render work: dwell timing is
            # measured on the browser's clock, and heavy drag
            # sequences can leave the main thread seconds behind
            # wall-clock waits.
            pg.evaluate("""() => new Promise(r =>
              requestAnimationFrame(() =>
                requestAnimationFrame(() => setTimeout(r, 350))))""")

        def bounded_count(text, block="MyStage"):
            br = block_rect(pg, block)
            if br is None:
                return -1
            return pg.evaluate("""([b, text]) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              let n = 0;
              for (const t of svg.querySelectorAll('text')) {
                if (t.getAttribute('font-size') !== '10.5'
                    || (t.textContent || '').trim() !== text) continue;
                const r = t.getBoundingClientRect();
                const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
                if (cx >= b.left - 3 && cx <= b.right + 3
                    && cy >= b.top - 3 && cy <= b.bottom + 3) n++;
              }
              return n;
            }""", [br, text])

        lb = label_box(pg, "rst_ni", block="MyStage")
        pg.mouse.click(lb["x"], lb["y"])
        pg.wait_for_timeout(400)
        pg.get_by_role("button", name="Hide IO").click()
        pg.wait_for_timeout(400)
        ck.report("hide-io",
                  bounded_count("rst_ni") == 0
                  and pg.locator('.hidden-item[data-name="rst_ni"]').count() == 1,
                  f"bounded rst_ni={bounded_count('rst_ni')}")
        pg.locator('.hidden-item[data-name="rst_ni"] button').click()
        pg.wait_for_timeout(400)
        ck.report("unhide-io", bounded_count("rst_ni") == 1,
                  f"bounded rst_ni={bounded_count('rst_ni')}")

        # Wire rename in place + hide + restore (Issue-5).
        def wire_count():
            return diag_eval(pg, "return svg.querySelectorAll('.wire-hit').length")

        def wire_point(wire_id=None):
            return pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hits = [...svg.querySelectorAll('.wire-hit')];
              const g = svg.querySelector('g');
              const m = /translate\\(([\\-\\d.]+),([\\-\\d.]+)\\) scale\\(([\\-\\d.]+)\\)/
                .exec(g.getAttribute('transform'));
              const tx = parseFloat(m[1]), ty = parseFloat(m[2]), k = parseFloat(m[3]);
              const r = svg.getBoundingClientRect();
              const pointOf = (hit) => {
                const p = hit.getPointAtLength(hit.getTotalLength() / 2);
                return { x: r.left + tx + p.x * k, y: r.top + ty + p.y * k };
              };
              if (wireId) {
                const hit = hits.find(h => h.getAttribute('data-wire-id') === wireId);
                return hit ? { ...pointOf(hit), id: wireId } : null;
              }
              // First wire whose midpoint is hit-testable (nothing
              // rendered above it there) — arranged layouts are dense.
              for (const hit of hits) {
                const pt = pointOf(hit);
                if (document.elementFromPoint(pt.x, pt.y) === hit) {
                  return { ...pt, id: hit.getAttribute('data-wire-id') };
                }
              }
              return null;
            }""", wire_id)

        nw0 = wire_count()
        wp = wire_point()
        pg.mouse.click(wp["x"], wp["y"], button="right")
        pg.wait_for_selector('.style-menu', timeout=5000)
        pg.locator('.style-rename-btn').click()
        pg.wait_for_timeout(500)
        pg.keyboard.press("Control+a")
        pg.keyboard.type("mywire")
        pg.keyboard.press("Enter")
        pg.wait_for_timeout(500)
        ck.report("wire-rename",
                  any(t == "mywire" for t in (texts(pg) or [])),
                  f"wires={nw0}")
        wp = wire_point(wp["id"])
        pg.mouse.click(wp["x"], wp["y"])
        pg.wait_for_timeout(300)
        # The Delete handler lives on the diagram container; focus it.
        pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          let el = svg;
          while (el && !(el.tabIndex >= 0)) el = el.parentElement;
          if (el) el.focus();
        }""")
        pg.keyboard.press("Delete")
        pg.wait_for_timeout(500)
        ck.report("hide-wire", wire_count() == nw0 - 1,
                  f"wires {nw0} -> {wire_count()}")
        # The hidden list belongs to the selected block; try each block.
        unhidden = False
        for title in ["MyStage", "i_cvxif_compressed_if_driver_i", "work@cva6"]:
            br = block_rect(pg, title)
            if br is None:
                continue
            pg.mouse.click(br["left"] + 16, br["top"] + 21)
            pg.wait_for_timeout(400)
            item = pg.locator('.hidden-item[data-name="mywire"]')
            if item.count() == 1:
                item.locator('button').click()
                pg.wait_for_timeout(400)
                unhidden = wire_count() == nw0
                break
        ck.report("unhide-wire", unhidden, f"wires={wire_count()}")

        # Round 4: no automatic dashes — net wires and the hierarchy-
        # highlighted seed block all render solid until the user styles
        # them (the dashed rules are removed).
        def rect_style(title):
            return pg.evaluate("""(title) => {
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
                const b = r.getBoundingClientRect();
                if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
                    && b.width > 100
                    && (!best || b.width * b.height < best.width * best.height)) {
                  best = b; bestEl = r;
                }
              }
              if (!bestEl) return null;
              return { dash: bestEl.getAttribute('stroke-dasharray'),
                stroke: bestEl.getAttribute('stroke') };
            }""", title)

        def rect_hit_point(title):
            return pg.evaluate("""(title) => {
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
                const b = r.getBoundingClientRect();
                if (cx >= b.left && cx <= b.right && cy >= b.top && cy <= b.bottom
                    && b.width > 100
                    && (!best || b.width * b.height < best.width * best.height)) {
                  best = b; bestEl = r;
                }
              }
              if (!bestEl) return null;
              for (let gy = 4; gy < best.height - 4; gy += 7) {
                for (let gx = 4; gx < best.width - 4; gx += 7) {
                  const x = best.left + gx, y = best.top + gy;
                  if (document.elementFromPoint(x, y) === bestEl) return { x, y };
                }
              }
              return null;
            }""", title)

        def empty_point():
            return pg.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const r = svg.getBoundingClientRect();
              for (let gy = 0; gy < 12; gy++) {
                for (let gx = 0; gx < 16; gx++) {
                  const x = r.left + (gx + 0.5) * r.width / 16;
                  const y = r.top + (gy + 0.5) * r.height / 12;
                  if (document.elementFromPoint(x, y) === svg) return { x, y };
                }
              }
              return null;
            }""")

        n_dashed = diag_eval(pg, """return [...svg.querySelectorAll('path')]
          .filter(p => !p.classList.contains('wire-hit')
            && p.getAttribute('stroke-dasharray')).length""")
        seed_style0 = rect_style("MyStage")
        ck.report("no-default-dash",
                  n_dashed == 0 and seed_style0 is not None
                  and seed_style0["dash"] is None,
                  f"dashedPaths={n_dashed} seed={seed_style0}")

        # Round 4: right-click the seed block -> style menu -> dashed,
        # then red; the user's colour beats the amber highlight once the
        # block is deselected, and the pattern sticks.
        rp = rect_hit_point("MyStage")
        pg.mouse.click(rp["x"], rp["y"], button="right")
        pg.wait_for_selector('.style-menu', timeout=5000)
        pg.locator('.style-pattern-btn[data-pattern="dashed"]').click()
        pg.wait_for_timeout(400)
        st1 = rect_style("MyStage")
        pg.mouse.click(rp["x"], rp["y"], button="right")
        pg.wait_for_selector('.style-menu', timeout=5000)
        pg.locator('.style-color-btn[data-color="#f85149"]').click()
        pg.wait_for_timeout(400)
        ep = empty_point()
        pg.mouse.click(ep["x"], ep["y"])
        pg.wait_for_timeout(400)
        st2 = rect_style("MyStage")
        ck.report("style-block",
                  st1 is not None and st1["dash"] == "6 4"
                  and st2 is not None and st2["dash"] == "6 4"
                  and st2["stroke"] == "#f85149",
                  f"afterPattern={st1} afterColourDeselected={st2}")

        # Session persistence (Grill 12): the diagram rides the session,
        # not the KDB. Re-extend the child block, save a session, reload,
        # restore, and expect the diagram (with the rename) back.
        k = knob_for(pg, "clk_i", block="MyStage")
        pg.mouse.click(k["x"], k["y"])
        pg.wait_for_selector('.extend-menu', timeout=5000)
        pg.locator('.extend-menu-btn[data-side="inner"]').click()
        pg.wait_for_timeout(2000)

        def menu_click(text):
            return pg.evaluate("""(text) => {
              const els = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && (e.innerText || '').trim() === text);
              if (!els.length) return false;
              els[0].click();
              return true;
            }""", text)
        menu_click("File")
        pg.wait_for_timeout(500)
        menu_click("Save Session...")
        pg.wait_for_timeout(600)
        dlg = pg.locator('div[style*="z-index: 1000"]')
        dlg.locator('input').last.fill("diagtest")
        dlg.get_by_role("button", name="Save", exact=True).first.click()
        pg.wait_for_timeout(800)
        saved = pg.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_diagtest');
          if (!raw) return null;
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram);
          return d ? { blocks: d.blocks.length,
            seed: d.seedModuleId } : 'NO-DIAGRAM-FIELD';
        }""")
        ck.report("session-save-diagram",
                  saved is not None and saved != 'NO-DIAGRAM-FIELD'
                  and saved["blocks"] == 3 and saved["seed"] == 216,
                  f"saved={saved}")
        pg.reload()
        pg.wait_for_timeout(2500)
        dismiss_stray_dialogs(pg)
        menu_click("File")
        pg.wait_for_timeout(500)
        menu_click("Restore Session...")
        pg.wait_for_timeout(600)
        dlg = pg.locator('div[style*="z-index: 1000"]')
        dlg.get_by_text("diagtest").first.click()
        pg.wait_for_timeout(6000)
        dismiss_stray_dialogs(pg)
        restored_titles = titles(pg) or []
        ck.report("session-restore-diagram",
                  len(restored_titles) == 3 and "MyStage" in restored_titles
                  and "i_cvxif_compressed_if_driver_i" in restored_titles,
                  f"titles={restored_titles}")

        # Round 4: the block style set before the save rode the session
        # (blockStyles in the saved JSON + the restored rect is dashed).
        saved_styles = pg.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_diagtest');
          if (!raw) return null;
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram);
          return d && d.blockStyles ? d.blockStyles['216'] : null;
        }""")
        rs = rect_style("MyStage")
        ck.report("style-session-persist",
                  saved_styles is not None
                  and saved_styles.get("pattern") == "dashed"
                  and saved_styles.get("color") == "#f85149"
                  and rs is not None and rs["dash"] == "6 4",
                  f"saved={saved_styles} restoredRect={rs}")

        # Round 4: wire style scope — "this segment" styles one segment;
        # "whole net" styles every segment of the drawn net (segments
        # chained through the parent pin, stamped via data-net-group).
        try:
            pg.wait_for_function("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return false;
              const groups = {};
              for (const h of svg.querySelectorAll('.wire-hit')) {
                const g = h.getAttribute('data-net-group');
                if (g) (groups[g] = groups[g] || []).push(1);
              }
              return Object.values(groups).some(a => a.length >= 2);
            }""", timeout=20000)
        except Exception:
            pass
        chosen = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const g = svg.querySelector('g');
          const m = /translate\(([\-\d.]+),([\-\d.]+)\) scale\(([\-\d.]+)\)/
            .exec(g.getAttribute('transform'));
          const tx = parseFloat(m[1]), ty = parseFloat(m[2]), k = parseFloat(m[3]);
          const r = svg.getBoundingClientRect();
          const groups = {};
          const hits = [...svg.querySelectorAll('.wire-hit')];
          for (const h of hits) {
            const gr = h.getAttribute('data-net-group');
            if (gr) (groups[gr] = groups[gr] || []).push(h.getAttribute('data-wire-id'));
          }
          for (const h of hits) {
            const gr = h.getAttribute('data-net-group');
            if (!gr || (groups[gr] || []).length < 2) continue;
            const L = h.getTotalLength();
            for (const f of [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9]) {
              const p = h.getPointAtLength(L * f);
              const pt = { x: r.left + tx + p.x * k, y: r.top + ty + p.y * k };
              if (document.elementFromPoint(pt.x, pt.y) === h) {
                return { id: h.getAttribute('data-wire-id'), group: groups[gr] };
              }
            }
          }
          return null;
        }""")
        grp = chosen["group"] if chosen else None

        def wire_hit_point(wire_id):
            return pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wireId);
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\(([\-\d.]+),([\-\d.]+)\) scale\(([\-\d.]+)\)/
                .exec(g.getAttribute('transform'));
              const tx = parseFloat(m[1]), ty = parseFloat(m[2]), k = parseFloat(m[3]);
              const r = svg.getBoundingClientRect();
              const L = hit.getTotalLength();
              for (const f of [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9]) {
                const p = hit.getPointAtLength(L * f);
                const pt = { x: r.left + tx + p.x * k, y: r.top + ty + p.y * k };
                if (document.elementFromPoint(pt.x, pt.y) === hit) return pt;
              }
              return null;
            }""", wire_id)

        def group_dashes(ids):
            return pg.evaluate("""(ids) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const out = {};
              for (const h of svg.querySelectorAll('.wire-hit')) {
                const id = h.getAttribute('data-wire-id');
                if (!ids.includes(id)) continue;
                const vis = [...h.parentElement.querySelectorAll('path')]
                  .find(p => !p.classList.contains('wire-hit'));
                out[id] = vis ? vis.getAttribute('stroke-dasharray') : 'MISSING';
              }
              return out;
            }""", ids)

        wid0 = chosen["id"] if chosen else None
        wp4 = wire_hit_point(wid0) if wid0 else None
        seg_ok = net_ok = False
        if wp4:
            pg.mouse.click(wp4["x"], wp4["y"], button="right")
            pg.wait_for_selector('.style-menu', timeout=5000)
            pg.locator('.style-scope-btn[data-scope="segment"]').click()
            pg.locator('.style-pattern-btn[data-pattern="dotted"]').click()
            pg.wait_for_timeout(400)
            d1 = group_dashes(grp)
            seg_ok = (d1.get(wid0) == "2 3"
                      and all(v is None for k2, v in d1.items() if k2 != wid0)
                      and len(d1) == len(grp))
            pg.mouse.click(wp4["x"], wp4["y"], button="right")
            pg.wait_for_selector('.style-menu', timeout=5000)
            pg.locator('.style-scope-btn[data-scope="net"]').click()
            pg.locator('.style-pattern-btn[data-pattern="dashed"]').click()
            pg.wait_for_timeout(400)
            d2 = group_dashes(grp)
            net_ok = len(d2) == len(grp) and all(v == "6 4" for v in d2.values())
        ck.report("style-wire-segment", seg_ok,
                  f"group={len(grp) if grp else 0} wires")
        ck.report("style-wire-net", net_ok,
                  f"group={len(grp) if grp else 0} wires")

        # ---- Round 6: knob extend menu (right click
        # until round 11; LEFT click from round 12) ----
        kb = knob_for(pg, "clk_i", block="MyStage")
        pg.mouse.click(kb["x"], kb["y"])
        menu_seen = False
        try:
            pg.wait_for_selector('.extend-menu', timeout=5000)
            menu_seen = True
        except Exception:
            pass
        if menu_seen:
            pg.locator('.extend-menu-btn[data-side="inner"]').click()
            pg.wait_for_timeout(1200)
        ck.report("extend-menu-both",
                  menu_seen and pg.locator('.extend-menu').count() == 0
                  and len(titles(pg) or []) == 3,
                  f"menu={menu_seen} titles={titles(pg)}")
        kb2 = knob_for(pg, "clk_i",
                       block="i_cvxif_compressed_if_driver_i")
        pg.mouse.click(kb2["x"], kb2["y"])
        pg.wait_for_timeout(1500)
        ck.report("extend-menu-single",
                  pg.locator('.extend-menu').count() == 0
                  and len(titles(pg) or []) == 3,
                  f"titles={titles(pg)}")

        # ---- Round 5, item 3b: manual wire routing ----
        chosen2 = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const g = svg.querySelector('g');
          const m = /translate\(([\-\d.]+),([\-\d.]+)\) scale\(([\-\d.]+)\)/
            .exec(g.getAttribute('transform'));
          const tx = parseFloat(m[1]), ty = parseFloat(m[2]), k = parseFloat(m[3]);
          const r = svg.getBoundingClientRect();
          const groups = {};
          const hits = [...svg.querySelectorAll('.wire-hit')];
          for (const h of hits) {
            const gr = h.getAttribute('data-net-group');
            if (gr) (groups[gr] = groups[gr] || []).push(h.getAttribute('data-wire-id'));
          }
          for (const h of hits) {
            const gr = h.getAttribute('data-net-group');
            if (!gr || (groups[gr] || []).length < 2) continue;
            const L = h.getTotalLength();
            for (const f of [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9]) {
              const p = h.getPointAtLength(L * f);
              const pt = { x: r.left + tx + p.x * k, y: r.top + ty + p.y * k };
              if (document.elementFromPoint(pt.x, pt.y) === h) {
                return { id: h.getAttribute('data-wire-id'), group: groups[gr] };
              }
            }
          }
          return null;
        }""")
        wid2 = chosen2["id"] if chosen2 else None

        def hit_pts(wire_id):
            return pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wireId);
              if (!hit) return null;
              const nums = (hit.getAttribute('d')
                .match(/-?\d+(\.\d+)?/g) || []).map(Number);
              const pts = [];
              for (let i = 0; i + 1 < nums.length; i += 2) {
                pts.push([nums[i], nums[i + 1]]);
              }
              return pts;
            }""", wire_id)

        def handle_pts():
            return pg.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('.route-point')].map(r => {
                const b = r.getBoundingClientRect();
                return { x: b.left + b.width / 2,
                  y: b.top + b.height / 2,
                  idx: r.getAttribute('data-point-index') };
              });
            }""")

        def dedupe(pts):
            out = []
            for p in pts or []:
                if not out or out[-1] != p:
                    out.append(p)
            return out

        def simplify(pts):
            # Same shape: drop duplicates and collinear intermediates.
            pts = dedupe(pts)
            if len(pts) < 3:
                return pts
            out = [pts[0]]
            for i in range(1, len(pts) - 1):
                a, b, c = out[-1], pts[i], pts[i + 1]
                if (a[0] == b[0] == c[0]) or (a[1] == b[1] == c[1]):
                    continue
                out.append(b)
            out.append(pts[-1])
            return out

        # A wire can carry a stored route into this section (an
        # earlier click-drag freezes the materialized auto corners
        # into wireRoutes); clear it first so the capture below is
        # the wire's true auto route.
        if wid2:
            pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wireId);
              const r = hit.getBoundingClientRect();
              hit.dispatchEvent(new MouseEvent('contextmenu',
                { bubbles: true, cancelable: true,
                  clientX: r.left + r.width / 2,
                  clientY: r.top + r.height / 2 }));
            }""", wid2)
            try:
                pg.wait_for_selector('.style-reset-route-btn',
                                     timeout=1500)
                pg.locator('.style-reset-route-btn').click()
                pg.wait_for_timeout(400)
            except Exception:
                bd = pg.locator('.style-menu-backdrop')
                if bd.count():
                    bd.first.click()
                pg.wait_for_timeout(300)
        # Round-8: a jitter press (2px drift) on an un-routed wire
        # must not freeze its auto route into stored waypoints.
        jitter_ok = False
        if wid2:
            wpj = wire_hit_point(wid2)
            if wpj:
                pg.mouse.move(wpj["x"], wpj["y"])
                pg.mouse.down()
                pg.mouse.move(wpj["x"] + 2, wpj["y"] + 1, steps=2)
                pg.mouse.up()
                pg.wait_for_timeout(400)
                jitter_ok = len(handle_pts()) == 0
        ck.report("route-jitter-no-freeze", jitter_ok,
                  f"handles={len(handle_pts())}")

        auto_pts = hit_pts(wid2) if wid2 else None

        def clk_edge_dump():
            out = {}
            for blk in ("work@cva6", "MyStage",
                        "i_cvxif_compressed_if_driver_i"):
                kk = knob_for(pg, "clk_i", block=blk)
                rr = block_rect(pg, blk)
                if not kk or not rr:
                    out[blk] = None
                    continue
                d = {"left": abs(kk["x"] - rr["left"]),
                     "right": abs(kk["x"] - rr["right"]),
                     "top": abs(kk["y"] - rr["top"]),
                     "bottom": abs(kk["y"] - rr["bottom"])}
                out[blk] = min(d, key=d.get)
            return out
        edge0 = clk_edge_dump()
        menu_click("File")
        pg.wait_for_timeout(500)
        menu_click("Save Session...")
        pg.wait_for_timeout(600)
        dlg2 = pg.locator('div[style*="z-index: 1000"]')
        dlg2.locator('input').last.fill("routedbg")
        dlg2.get_by_role("button", name="Save", exact=True).first.click()
        pg.wait_for_timeout(800)
        dbg_state = pg.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_routedbg');
          if (!raw) return null;
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          const seed = (d.blocks || []).find(b => b.moduleId === 216);
          const clk = seed ? seed.pins.find(pn =>
            pn.members.some(m => m.gid === 13790)) : null;
          return { wireRoutes: d.wireRoutes || {},
                   shown: (d.shownConns || []).length,
                   seedClkSpots: clk ? clk.spots : null };
        }""")
        n_pts0 = 0
        add_ok = False
        wp2 = wire_hit_point(wid2) if wid2 else None
        if wp2:
            pg.mouse.dblclick(wp2["x"], wp2["y"])
            pg.wait_for_timeout(600)
            n_pts0 = len(handle_pts())
            add_ok = n_pts0 >= 2 and simplify(hit_pts(wid2)) == simplify(auto_pts)
        edge1 = clk_edge_dump()
        ck.report("route-add-point", add_ok,
                  f"points={n_pts0} shapeKept={simplify(hit_pts(wid2)) == simplify(auto_pts) if wid2 else False}"
                  f" clkEdge={edge0}->{edge1}")

        reset_ok = False
        if wid2:
            pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wireId);
              const r = hit.getBoundingClientRect();
              hit.dispatchEvent(new MouseEvent('contextmenu',
                { bubbles: true, cancelable: true,
                  clientX: r.left + r.width / 2,
                  clientY: r.top + r.height / 2 }));
            }""", wid2)
            wp4b = True
            if wp4b:
                pg.wait_for_selector('.style-menu', timeout=5000)
                pg.locator('.style-reset-route-btn').click()
                pg.wait_for_timeout(500)
                reset_ok = (len(handle_pts()) == 0
                            and simplify(hit_pts(wid2)) == simplify(auto_pts))
        ck.report("route-reset", reset_ok,
                  f"handles={len(handle_pts())} ptsEq={simplify(hit_pts(wid2)) == simplify(auto_pts) if wid2 else False} wp={'y' if wp4b else 'n'}"
                  f" auto={simplify(auto_pts) if wid2 else None}"
                  f" now={simplify(hit_pts(wid2)) if wid2 else None}"
                  f" clkEdge={edge0}->{edge1}->"
                  f"{clk_edge_dump()} dbg={dbg_state}")

        # Re-add turn points (cleared by the reset) for the drag cases.
        if wid2:
            wp_re = wire_hit_point(wid2)
            if wp_re:
                pg.mouse.dblclick(wp_re["x"], wp_re["y"])
                pg.wait_for_timeout(600)

        drag_ok = False
        if n_pts0:
            hp = handle_pts()
            p0 = hp[0]
            pg.mouse.move(p0["x"], p0["y"])
            pg.mouse.down()
            pg.mouse.move(p0["x"] + 30, p0["y"] + 18, steps=6)
            pg.mouse.up()
            pg.wait_for_timeout(500)
            hp2 = handle_pts()
            # Round 20: handle 0 is the end knob on the seed
            # pin's row; its straight pin leg declines the y
            # component, so the knob takes (30, 0), not (30, 18).
            drag_ok = (len(hp2) == n_pts0
                       and abs(hp2[0]["x"] - p0["x"] - 30) <= 6
                       and abs(hp2[0]["y"] - p0["y"]) <= 6)
        ck.report("route-drag-point", drag_ok)

        seg_ok = False
        seg_detail = ""
        if wid2:
            # Round 15: only knob-bounded segments slide, so build
            # one deterministically: reset the route, re-add the
            # channel points, drag the segment between the first
            # two knobs sideways. Round 19: the slide propagates
            # through the route — all three knobs move together.
            pg.evaluate("""(wireId) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wireId);
              const r = hit.getBoundingClientRect();
              hit.dispatchEvent(new MouseEvent('contextmenu',
                { bubbles: true, cancelable: true,
                  clientX: r.left + r.width / 2,
                  clientY: r.top + r.height / 2 }));
            }""", wid2)
            pg.wait_for_selector('.style-menu', timeout=5000)
            pg.locator('.style-reset-route-btn').click()
            pg.wait_for_timeout(500)
            wp_s = wire_hit_point(wid2)
            if wp_s:
                pg.mouse.dblclick(wp_s["x"], wp_s["y"])
                pg.wait_for_timeout(600)
            hp = handle_pts()
            if len(hp) >= 4:
                # Round 28: the double-click's pair coincides
                # and a zero-length segment transfers nothing,
                # so stretch the pair first (second knob down
                # the channel) — the classic chain this case
                # and route-delete-point were built on.
                pg.mouse.move(hp[2]["x"], hp[2]["y"])
                pg.mouse.down()
                pg.mouse.move(hp[2]["x"], hp[2]["y"] + 30, steps=6)
                pg.mouse.up()
                pg.wait_for_timeout(500)
                hp = handle_pts()
            if len(hp) >= 3:
                gx = (hp[0]["x"] + hp[1]["x"]) / 2
                gy = (hp[0]["y"] + hp[1]["y"]) / 2
                pg.mouse.move(gx, gy)
                pg.mouse.down()
                pg.mouse.move(gx + 24, gy, steps=6)
                pg.mouse.up()
                pg.wait_for_timeout(500)
                hp2 = handle_pts()
                seg_ok = (len(hp2) == len(hp)
                          and abs(hp2[0]["x"] - hp[0]["x"] - 24) <= 6
                          and abs(hp2[1]["x"] - hp[1]["x"] - 24) <= 6
                          and abs(hp2[2]["x"] - hp[2]["x"] - 24) <= 6)
                seg_detail = f"n={len(hp)}->{len(hp2)}"
        ck.report("route-drag-segment", seg_ok, seg_detail)

        # Round 26, ruled (a): Delete removes a knob only when
        # it is redundant. hp[1] is the point added on the
        # vertical channel — collinear, so it goes (exactly one
        # knob removed, route survives). hp[0] is a genuine
        # corner — its delete is refused (next case).
        del_ok = False
        hp = handle_pts()
        if len(hp) >= 3:
            n_before = len(hp)
            pg.mouse.click(hp[1]["x"], hp[1]["y"])
            pg.wait_for_timeout(300)
            pg.keyboard.press("Delete")
            pg.wait_for_timeout(500)
            del_ok = len(handle_pts()) == n_before - 1
        ck.report("route-delete-point", del_ok)

        refuse_ok = False
        hp = handle_pts()
        if len(hp) >= 3:
            # Re-base (2026-12-21): under the current left/right
            # pin arrangement the segment slide above stacks the
            # round-28 pair onto hp[0], so after the collinear
            # delete hp[0] still has a coincident twin — and a
            # coincident knob is redundant under the same ruling,
            # so its delete is correctly NOT refused. Build the
            # genuine corner the neighbouring cases' way: drag
            # the twin off hp[0] along the channel — the twin's
            # hit rect paints on top of the stack, so a bare
            # drag grabs it directly, while hp[0] cannot follow
            # (its straight pin leg declines the vertical
            # component, round 20). hp[0] stays where the
            # horizontal pin leg meets the vertical channel
            # segment — a true corner, whose delete the case
            # then asserts.
            base = hp[0]
            corner_ok = False
            for _try in range(3):
                hp = handle_pts()
                at_base = [p for p in hp
                           if abs(p["x"] - base["x"]) <= 2
                           and abs(p["y"] - base["y"]) <= 2]
                lifted = any(abs(p["x"] - base["x"]) <= 2
                             and p["y"] < base["y"] - 15
                             for p in hp)
                if len(at_base) == 1 and lifted:
                    corner_ok = True
                    break
                pg.mouse.move(base["x"], base["y"])
                pg.mouse.down()
                for i in range(1, 7):
                    pg.mouse.move(base["x"], base["y"] - 5 * i)
                    pg.wait_for_timeout(30)
                pg.mouse.up()
                pg.wait_for_timeout(500)
            if corner_ok:
                n_before = len(handle_pts())
                pg.mouse.click(base["x"], base["y"])
                pg.wait_for_timeout(300)
                pg.keyboard.press("Delete")
                pg.wait_for_timeout(500)
                refuse_ok = len(handle_pts()) == n_before
        ck.report("r26-delete-corner-refused", refuse_ok,
                  "a corner knob's delete leaves the route untouched")

        # Round-9 issue 1: a routed wire whose both ends live inside
        # the seed must travel with the seed when the seed is
        # dragged. Uses the clk wire between the child (218) and the
        # seed (216).
        mv_ok = False
        mv_detail = ""
        wid_clk = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
            const f = h.getAttribute('data-from-block');
            const t = h.getAttribute('data-to-block');
            return (f === '218' && t === '216')
              || (f === '216' && t === '218');
          });
          return hit ? hit.getAttribute('data-wire-id') : null;
        }""")
        if wid_clk:
            wpc = wire_hit_point(wid_clk)
            if wpc:
                pg.mouse.click(wpc["x"], wpc["y"])
                pg.wait_for_timeout(300)
            if not handle_pts():
                wpc = wire_hit_point(wid_clk)
                if wpc:
                    pg.mouse.dblclick(wpc["x"], wpc["y"])
                    pg.wait_for_timeout(600)
            hp0 = handle_pts()
            sr9 = block_rect(pg, "MyStage")
            grab = None
            if sr9:
                grab = pg.evaluate("""(rect) => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  for (let x = rect.left + 6; x < rect.right - 6; x += 10) {
                    const el = document.elementFromPoint(x, rect.top + 21);
                    if (el && el.tagName === 'rect') {
                      const b = el.getBoundingClientRect();
                      if (Math.abs(b.width - (rect.right - rect.left)) < 3
                        && Math.abs(b.left - rect.left) < 3) {
                          return { x, y: rect.top + 21 };
                        }
                    }
                  }
                  return null;
                }""", sr9)
            if hp0 and grab:
                cx0 = sum(q["x"] for q in hp0) / len(hp0)
                cy0 = sum(q["y"] for q in hp0) / len(hp0)
                pg.mouse.move(grab["x"], grab["y"])
                pg.mouse.down()
                pg.mouse.move(grab["x"] + 36, grab["y"] + 6, steps=8)
                pg.mouse.up()
                pg.wait_for_timeout(500)
                hp1 = handle_pts()
                if not hp1:
                    wpc = wire_hit_point(wid_clk)
                    if wpc:
                        pg.mouse.click(wpc["x"], wpc["y"])
                        pg.wait_for_timeout(300)
                        hp1 = handle_pts()
                if hp1:
                    cx1 = sum(q["x"] for q in hp1) / len(hp1)
                    cy1 = sum(q["y"] for q in hp1) / len(hp1)
                    mv_ok = (abs(cx1 - cx0 - 36) <= 8
                             and abs(cy1 - cy0 - 6) <= 8)
                    mv_detail = (f"centroid ({cx0:.0f},{cy0:.0f}) -> "
                                 f"({cx1:.0f},{cy1:.0f})")
                else:
                    mv_detail = "no handles after drag"
            else:
                mv_detail = f"hp0={len(hp0)} grab={grab}"
        ck.report("route-moves-with-parent", mv_ok, mv_detail)

        # Round-10 improvement 1: resize anchoring. Move clk_i to
        # the seed's bottom edge near its right end, widen the seed
        # from the east — the pin must NOT move — then shrink hard:
        # the east edge must stop a margin short of the pin.
        ra_ok = False
        ra_detail = ""
        srA = block_rect(pg, "MyStage")
        srcA = label_box(pg, "clk_i", block="MyStage")
        if srA and srcA:
            pg.mouse.click(srA["left"] + 16, srA["top"] + 21)
            pg.wait_for_timeout(300)
            pg.mouse.move(srcA["x"], srcA["y"])
            pg.mouse.down()
            txA = srA["right"] - 30
            tyA = srA["bottom"] - 3
            for i in range(1, 7):
                pg.mouse.move(srcA["x"] + (txA - srcA["x"]) * i / 6,
                              srcA["y"] + (tyA - srcA["y"]) * i / 6)
                pg.wait_for_timeout(40)
            pg.mouse.up()
            pg.wait_for_timeout(400)
            kb0 = knob_for(pg, "clk_i", block="MyStage")
            if kb0:
                hb = pg.locator('.resize-handle[data-handle="e"]') \
                    .bounding_box()
                pg.mouse.move(hb["x"] + hb["width"] / 2,
                              hb["y"] + hb["height"] / 2)
                pg.mouse.down()
                for i in range(1, 5):
                    pg.mouse.move(hb["x"] + hb["width"] / 2 + 20 * i,
                                  hb["y"] + hb["height"] / 2)
                    pg.wait_for_timeout(50)
                pg.mouse.up()
                pg.wait_for_timeout(400)
                kb1 = knob_for(pg, "clk_i", block="MyStage")
                srB = block_rect(pg, "MyStage")
                if kb1 and srB:
                    hb = pg.locator('.resize-handle[data-handle="e"]') \
                        .bounding_box()
                    pg.mouse.move(hb["x"] + hb["width"] / 2,
                                  hb["y"] + hb["height"] / 2)
                    pg.mouse.down()
                    for i in range(1, 7):
                        pg.mouse.move(hb["x"] + hb["width"] / 2 - 100 * i,
                                      hb["y"] + hb["height"] / 2)
                        pg.wait_for_timeout(50)
                    pg.mouse.up()
                    pg.wait_for_timeout(400)
                    kb2 = knob_for(pg, "clk_i", block="MyStage")
                    srC = block_rect(pg, "MyStage")
                    if kb2 and srC:
                        gap = srC["right"] - kb2["x"]
                        # The pin floor guarantees gap >= margin;
                        # the child-extent floor may legitimately
                        # stop the edge earlier (gap larger).
                        ra_ok = (abs(kb1["x"] - kb0["x"]) <= 3
                                 and abs(kb2["x"] - kb0["x"]) <= 3
                                 and srC["width"] < srB["width"]
                                 and gap >= 10)
                        ra_detail = (f"pinX {kb0['x']:.0f} -> {kb1['x']:.0f}"
                                     f" -> {kb2['x']:.0f}, "
                                     f"final gap {gap:.0f}")
                    else:
                        ra_detail = "knob/rect lost after shrink"
                else:
                    ra_detail = "knob/rect lost after grow"
            else:
                ra_detail = "clk_i knob not found on bottom edge"
        ck.report("resize-pin-anchor", ra_ok, ra_detail)

        # Round-10 improvement 2: the selected block's IO panel
        # lists every IO with a Hide toggle.
        n_io = pg.locator(".io-item").count()
        row = pg.locator('.io-item[data-name="clk_i"]')
        panel_ok = n_io >= 35 and row.count() == 1
        panel_detail = f"ioItems={n_io}"
        if panel_ok:
            row.locator("button").first.click()
            pg.wait_for_timeout(500)
            hid = pg.locator('.hidden-item[data-name="clk_i"]')
            # bounded_count scopes to the seed's rect, which also
            # contains the child's own clk_i label: 2 = seed+child,
            # 1 = child only (the seed's is hidden).
            gone = bounded_count("clk_i") == 1 and hid.count() == 1
            if gone:
                hid.locator("button").first.click()
                pg.wait_for_timeout(500)
                panel_ok = bounded_count("clk_i") == 2
                panel_detail += f" hide/unhide ok, back={bounded_count('clk_i')}"
            else:
                panel_ok = False
                panel_detail += f" after hide: labels={bounded_count('clk_i')} hiddenRows={hid.count()}"
        ck.report("block-io-panel", panel_ok, panel_detail)

        # Restore clk_i to the seed's left edge: the anchor case
        # left it on the bottom edge, whose label renders outside
        # the block rect and escapes the block-scoped label lookups
        # the dwell cases below rely on. kb2/srC are the anchor
        # case's final measurements of that pin and the seed.
        try:
            pg.mouse.move(kb2["x"], kb2["y"])
            pg.mouse.down()
            txR = srC["left"] + 2
            # Land well clear of rst_ni's spot: dropping the pin
            # exactly on another pin leaves the two coincident, and
            # a dwell merge between coincident pins never arms.
            tyR = srC["top"] + 87
            for i in range(1, 7):
                pg.mouse.move(kb2["x"] + (txR - kb2["x"]) * i / 6,
                              kb2["y"] + (tyR - kb2["y"]) * i / 6)
                pg.wait_for_timeout(40)
            pg.mouse.up()
            pg.wait_for_timeout(400)
        except Exception:
            pass


        # Round-9 issue 2: cancel a dwell early — the progress
        # ring must disappear on release.
        wait_idle()
        def ring_count():
            return pg.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              return svg
                ? svg.querySelectorAll('circle[r="10"]').length : 0;
            }""")
        src = label_box(pg, "clk_i", block="MyStage")
        dst = knob_for(pg, "rst_ni", block="MyStage")
        pg.mouse.move(src["x"], src["y"])
        pg.mouse.down()
        for i in range(1, 7):
            pg.mouse.move(src["x"] + (dst["x"] - src["x"]) * i / 6,
                          src["y"] + (dst["y"] - src["y"]) * i / 6)
            pg.wait_for_timeout(40)
        pg.wait_for_timeout(700)
        ring_seen = ring_count() > 0
        pg.mouse.up()
        pg.wait_for_timeout(500)
        ck.report("dwell-ring-clears-on-cancel",
                  ring_seen and ring_count() == 0,
                  f"ringSeen={ring_seen} after={ring_count()}")


        # ---- Round 6 phase 2: broadcast picker + Revert ----
        # Fresh page (fresh OPFS), seeded from the TOP module: its
        # clk_i fans out to all 10 children — the user's issue-1 case.
        pg2 = b.new_page(viewport={"width": 1600, "height": 950})
        pg2.on("console",
               lambda m: ck.log.write(f"[pg2 {m.type}] {m.text}\n"))
        pg2.on("pageerror",
               lambda e: ck.log.write(f"[pg2 pageerror] {e}\n"))
        harness2.connect(pg2, port=PORT)
        harness2.load_kdb(pg2, "cva6")
        dismiss_stray_dialogs(pg2)
        pg2.locator('span[title="work@cva6"]').first.click()
        pg2.wait_for_timeout(600)
        pg2.locator('button[title="Add Diagram Tab"]').first.click()
        pg2.wait_for_timeout(1500)

        def wait_titles(page, want, timeout_s=20):
            for _ in range(timeout_s * 5):
                if sorted(titles(page) or []) == sorted(want):
                    return True
                page.wait_for_timeout(200)
            return False

        ck.report("picker-seed", titles(pg2) == ["work@cva6"],
                  f"titles={titles(pg2)}")
        k = knob_for(pg2, "clk_i", block="work@cva6")
        pg2.mouse.click(k["x"], k["y"])
        pg2.wait_for_selector('.extend-menu', timeout=8000)
        n_mods = pg2.locator(
            '.extend-menu-btn[data-side="inner"][data-module]'
            ':not([data-module="all"])').count()
        ck.report("picker-fanout-list", n_mods >= 5,
                  f"inner modules listed={n_mods}")
        pg2.locator('.extend-menu-btn[data-side="inner"]',
                    has_text="i_frontend").click()
        ok = wait_titles(pg2, ["work@cva6", "i_frontend"])
        ck.report("picker-draw-one", ok, f"titles={titles(pg2)}")
        k = knob_for(pg2, "clk_i", block="work@cva6")
        pg2.mouse.click(k["x"], k["y"])
        pg2.wait_for_selector('.extend-menu', timeout=8000)
        pg2.locator('.extend-menu-btn[data-side="inner"]'
                    '[data-module="all"]').click()
        ok = False
        for _ in range(100):
            if len(titles(pg2) or []) == 11:
                ok = True
                break
            pg2.wait_for_timeout(200)
        ck.report("picker-draw-all", ok, f"titles={titles(pg2)}")

        # Round-11 issue 6: after a fan-out extension, every drawn
        # child sits inside the parent and no two children overlap —
        # arrangement runs before placement and overlaps are resolved.
        fan_titles = [t for t in (titles(pg2) or []) if t != "work@cva6"]
        fan_rects = {t: block_rect(pg2, t) for t in fan_titles}
        top_r = block_rect(pg2, "work@cva6")
        def _ovl(a, b):
            ox = min(a["right"], b["right"]) - max(a["left"], b["left"])
            oy = min(a["bottom"], b["bottom"]) - max(a["top"], b["top"])
            return ox > 2 and oy > 2
        fan_ok = (top_r is not None and len(fan_rects) >= 3
                  and all(r is not None for r in fan_rects.values()))
        if fan_ok:
            for r in fan_rects.values():
                if (r["left"] < top_r["left"] - 2
                        or r["top"] < top_r["top"] - 2
                        or r["right"] > top_r["right"] + 2
                        or r["bottom"] > top_r["bottom"] + 2):
                    fan_ok = False
            _ts = list(fan_rects)
            for _i in range(len(_ts)):
                for _j in range(_i + 1, len(_ts)):
                    if _ovl(fan_rects[_ts[_i]], fan_rects[_ts[_j]]):
                        fan_ok = False
        ck.report("r11-extend-no-overlap", fan_ok,
                  f"children={len(fan_rects)}")
        pg2.get_by_role("button", name="Revert").click()
        ok = wait_titles(pg2, ["work@cva6", "i_frontend"], 10)
        ck.report("revert-expansion-1", ok, f"titles={titles(pg2)}")
        pg2.get_by_role("button", name="Revert").click()
        ok = wait_titles(pg2, ["work@cva6"], 10)
        dis = pg2.get_by_role("button", name="Revert").is_disabled()
        ck.report("revert-expansion-2", ok and dis,
                  f"titles={titles(pg2)} revertDisabled={dis}")
        # Dwell merge (Issue-1, ruled 2 s): drag the top block's
        # clk_i onto rst_ni's knob, hold, release -> the two merge
        # into one bus (no common prefix, so the label is '×2').
        # Runs on this fresh page: on the phase-1 page the VM's CPU
        # contention starves the renderer until the browser-side
        # dwell clock barely advances during a wall-clock hold.
        src2 = label_box(pg2, "clk_i", block="work@cva6")
        dst2 = knob_for(pg2, "rst_ni", block="work@cva6")
        pg2.mouse.move(src2["x"], src2["y"])
        pg2.mouse.down()
        for i in range(1, 7):
            pg2.mouse.move(src2["x"] + (dst2["x"] - src2["x"]) * i / 6,
                           src2["y"] + (dst2["y"] - src2["y"]) * i / 6)
            pg2.wait_for_timeout(40)
        pg2.wait_for_timeout(2400)
        pg2.mouse.up()
        pg2.wait_for_timeout(600)
        texts2 = texts(pg2)
        ck.report("dwell-merge",
                  any("×2" in t for t in texts2) and "clk_i" not in texts2,
                  f"x2={[t for t in texts2 if '×2' in t]} "
                  f"clk_present={'clk_i' in texts2}")
        # Undo the merge: the cases below still need clk_i as a
        # pin of the top block.
        pg2.get_by_role("button", name="Revert").click()
        pg2.wait_for_timeout(700)
        # Drag the seed block, then Ctrl+Z restores its position.
        r0 = block_rect(pg2, "work@cva6")
        pt = pg2.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '12.5')
            .find(x => x.textContent === 'work@cva6');
          const tr = t.getBoundingClientRect();
          const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
          let el = null, bb = null;
          for (const r of svg.querySelectorAll('rect')) {
            const b = r.getBoundingClientRect();
            if (cx >= b.left && cx <= b.right && cy >= b.top
                && cy <= b.bottom && b.width > 100
                && (!bb || b.width * b.height < bb.width * bb.height)) {
              el = r; bb = b;
            }
          }
          if (!el) return null;
          for (let gy = 0; gy < 12; gy++) {
            for (let gx = 0; gx < 12; gx++) {
              const x = bb.left + (gx + 0.5) * bb.width / 12;
              const y = bb.top + (gy + 0.5) * bb.height / 12;
              if (document.elementFromPoint(x, y) === el) return { x, y };
            }
          }
          return null;
        }""")
        moved = False
        if pt:
            pg2.mouse.move(pt["x"], pt["y"])
            pg2.mouse.down()
            pg2.mouse.move(pt["x"] + 70, pt["y"] + 10, steps=8)
            pg2.mouse.up()
            pg2.wait_for_timeout(600)
            r1 = block_rect(pg2, "work@cva6")
            moved = (r1 is not None and r0 is not None
                     and r1["left"] > r0["left"] + 30)
        if moved:
            pg2.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const host = svg && svg.closest('div[tabindex]');
              if (host) host.focus();
            }""")
            pg2.keyboard.press("Control+z")
            pg2.wait_for_timeout(600)
        r2 = block_rect(pg2, "work@cva6")
        ck.report("revert-move-ctrlz",
                  moved and r2 is not None and r0 is not None
                  and abs(r2["left"] - r0["left"]) <= 3,
                  f"before={r0 and r0['left']} after={r2 and r2['left']} "
                  f"moved={moved}")
        # Issue 4: zoom, switch away to another tab and back — the
        # view and the revert history must survive the unmount.
        def g_transform(page):
            return page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return null;
              const g = svg.querySelector('g');
              return g ? g.getAttribute('transform') : null;
            }""")
        t0 = g_transform(pg2)
        cx2 = 1050
        cy2 = 450
        pg2.mouse.move(cx2, cy2)
        pg2.mouse.wheel(0, -600)
        pg2.wait_for_timeout(700)
        t1 = g_transform(pg2)
        zoomed = t0 is not None and t1 is not None and t1 != t0
        # One undoable action so the revert stack is non-empty.
        kk = knob_for(pg2, "clk_i", block="work@cva6")
        pg2.mouse.click(kk["x"], kk["y"])
        pg2.wait_for_selector('.extend-menu', timeout=8000)
        pg2.locator('.extend-menu-btn[data-side="inner"]',
                    has_text="id_stage_i").click()
        ok = wait_titles(pg2, ["work@cva6", "id_stage_i"], 15)
        rev_before = not pg2.get_by_role("button",
                                         name="Revert").is_disabled()
        # Switch away: another tab if one exists, else add a source tab.
        away = pg2.evaluate("""() => {
          const btns = [...document.querySelectorAll('.tab-button')];
          const other = btns.find(b => !b.classList.contains('active'));
          if (other) { other.click(); return 'other-tab'; }
          const add = [...document.querySelectorAll('button')]
            .find(b => (b.getAttribute('title') || '').includes('Source'));
          if (add) { add.click(); return 'added-source'; }
          return null;
        }""")
        pg2.wait_for_timeout(900)
        back = pg2.evaluate("""() => {
          const btns = [...document.querySelectorAll('.tab-button')];
          const d = btns.find(b => (b.textContent || '').includes('cva6'));
          if (d) { d.click(); return true; }
          return false;
        }""")
        pg2.wait_for_timeout(900)
        t2 = g_transform(pg2)
        rev_after = not pg2.get_by_role("button",
                                        name="Revert").is_disabled()
        ck.report("tab-switch-preserves",
                  zoomed and ok and away is not None and back
                  and t2 == t1 and rev_before and rev_after,
                  f"zoomed={zoomed} drew={ok} away={away} back={back} "
                  f"transformKept={t2 == t1} revert={rev_before}/{rev_after}")
        # Undo the extra draw to restore the single-block diagram.
        pg2.get_by_role("button", name="Revert").click()
        wait_titles(pg2, ["work@cva6"], 10)
        pg2.mouse.move(cx2, cy2)
        pg2.mouse.wheel(0, 600)
        pg2.wait_for_timeout(500)

        # Round 3 cases, phase-2 form: clk + rst fans at the top,
        # then invert rst_ni above clk_i on the top's edge so the two
        # fans cross; hops must appear; Arrange IOs must cut them.
        def fan_stats(page):
            return page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hits = [...svg.querySelectorAll('.wire-hit')];
              const arcs = [...svg.querySelectorAll('path')]
                .filter(p => (p.getAttribute('d') || '').includes(' A ')).length;
              const lines = hits.map(h => {
                const nums = (h.getAttribute('d').match(/-?\\d+(\\.\\d+)?/g) || []).map(Number);
                const pts = [];
                for (let i = 0; i + 1 < nums.length; i += 2) pts.push([nums[i], nums[i + 1]]);
                return pts;
              });
              const segX = (a, b, c, d) => {
                const v1 = a[0] === b[0], v2 = c[0] === d[0];
                if (v1 === v2) return false;
                const v = v1 ? [a, b] : [c, d], h = v1 ? [c, d] : [a, b];
                const x = v[0][0], y = h[0][1];
                return x > Math.min(h[0][0], h[1][0]) && x < Math.max(h[0][0], h[1][0])
                  && y > Math.min(v[0][1], v[1][1]) && y < Math.max(v[0][1], v[1][1]);
              };
              let cross = 0;
              for (let i = 0; i < lines.length; i++)
                for (let j = i + 1; j < lines.length; j++)
                  for (let a = 0; a + 1 < lines[i].length; a++)
                    for (let c = 0; c + 1 < lines[j].length; c++)
                      if (segX(lines[i][a], lines[i][a + 1], lines[j][c], lines[j][c + 1])) cross++;
              return { wires: hits.length, crossings: cross, arcs };
            }""")
        fan_broken = None
        for pin in ("clk_i", "rst_ni"):
            kk = knob_for(pg2, pin, block="work@cva6")
            opened = False
            for attempt in range(4):
                pg2.mouse.click(kk["x"], kk["y"])
                try:
                    pg2.wait_for_selector('.extend-menu', timeout=8000)
                    opened = True
                    break
                except Exception:
                    kk = knob_for(pg2, pin, block="work@cva6")
            if not opened:
                fan_broken = (f"pin={pin} knob={kk} "
                              f"titles={titles(pg2)}")
                break
            pg2.locator('.extend-menu-btn[data-side="inner"]'
                        '[data-module="all"]').click()
            for _ in range(150):
                if len(titles(pg2) or []) == 11:
                    break
                pg2.wait_for_timeout(200)
            pg2.wait_for_timeout(800)
            if pin == "clk_i":
                # The container is taller than the viewport now; zoom
                # out and pan so the rst_ni knob is on-screen for its
                # turn.
                pg2.mouse.move(900, 500)
                for _ in range(4):
                    pg2.mouse.wheel(0, 600)
                    pg2.wait_for_timeout(150)
                for _ in range(6):
                    kk2 = knob_for(pg2, "rst_ni", block="work@cva6")
                    if kk2 and 80 < kk2["y"] < 850:
                        break
                    pt0 = pg2.evaluate("""() => {
                      const svgs = [...document.querySelectorAll('svg')];
                      const svg = svgs.find(s => [...s.querySelectorAll('text')]
                        .some(t => t.getAttribute('font-size') === '12.5'));
                      const r = svg.getBoundingClientRect();
                      for (let gy = 120; gy < r.height - 60; gy += 40) {
                        for (let gx = 60; gx < r.width - 60; gx += 40) {
                          const el = document.elementFromPoint(
                            r.left + gx, r.top + gy);
                          if (el === svg) return { x: r.left + gx,
                            y: r.top + gy };
                        }
                      }
                      return null;
                    }""")
                    if not pt0 or not kk2:
                        break
                    dy = 450 - kk2["y"]
                    pg2.mouse.move(pt0["x"], pt0["y"])
                    pg2.mouse.down()
                    pg2.mouse.move(pt0["x"], pt0["y"] + dy, steps=8)
                    pg2.mouse.up()
                    pg2.wait_for_timeout(300)
        if fan_broken:
            ck.report("crossing-hop", False, f"menu never opened: {fan_broken}")
            ck.report("arrange-ios", False, "skipped: fan setup failed")
            st0 = st1 = st2 = None
            arranged = False
        if not fan_broken:
            # Re-base (Q6/Q7, 2026-12-21): the fan wires now
            # carry creation stub routes. This case's subject is
            # pin arrangement, not wire creation, so clear every
            # wire in the diagram back to its plain route first
            # (Reset route, the product's own gesture — a
            # re-route carries no stub). On the stub routes the
            # arrange pass slides the stub knobs instead of
            # re-routing from the rearranged pins, and the
            # crossings grow instead of shrinking. The menu is
            # opened by dispatching on the wire's own element
            # (its id selects the wire); the coordinates are
            # clamped into the viewport — they only position
            # the menu.
            for wid in pg2.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return [];
              return [...svg.querySelectorAll('.wire-hit')]
                .map(h => h.getAttribute('data-wire-id'));
            }""") or []:
                pg2.evaluate("""(wireId) => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  const hit = [...svg.querySelectorAll('.wire-hit')]
                    .find(h => h.getAttribute('data-wire-id') === wireId);
                  if (!hit) return;
                  const sr = svg.getBoundingClientRect();
                  const r = hit.getBoundingClientRect();
                  const cx = Math.max(sr.left + 60,
                    Math.min(sr.right - 60, r.left + r.width / 2));
                  const cy = Math.max(sr.top + 60,
                    Math.min(sr.bottom - 60, r.top + r.height / 2));
                  hit.dispatchEvent(new MouseEvent('contextmenu',
                    { bubbles: true, cancelable: true,
                      clientX: cx, clientY: cy }));
                }""", wid)
                try:
                    pg2.wait_for_selector('.style-reset-route-btn',
                                          timeout=1500)
                    pg2.locator('.style-reset-route-btn').click()
                    pg2.wait_for_timeout(300)
                except Exception:
                    bd2 = pg2.locator('.style-menu-backdrop')
                    if bd2.count():
                        bd2.first.click()
                    pg2.wait_for_timeout(200)

        st0 = fan_stats(pg2) if not fan_broken else None
        if st0 is not None and st0["crossings"] == 0:
            # Force crossings only if the natural fan has none. In
            # the plain-route geometry (round 11; the fan wires'
            # creation stubs were reset away above) the crossings live
            # while rst_ni sits in the band below clk_i on the
            # parent, where the two nets' fan wires interleave in
            # the channel; dragging rst DOWN keeps/enters that
            # band. (The pre-round-11 setup dragged rst above clk;
            # with the stub gone that aligns the fans and the wires
            # legitimately stop crossing — probe-verified.)
            k_clk0 = knob_for(pg2, "clk_i", block="work@cva6")
            k_rst0 = knob_for(pg2, "rst_ni", block="work@cva6")
            if k_clk0 and k_rst0:
                pg2.mouse.move(k_rst0["x"], k_rst0["y"])
                pg2.mouse.down()
                pg2.mouse.move(k_rst0["x"], k_clk0["y"] + 150,
                               steps=10)
                pg2.mouse.up()
                pg2.wait_for_timeout(800)
        st1 = fan_stats(pg2) if not fan_broken else None
        if not fan_broken:
            ck.report("crossing-hop",
                      st1 is not None and st1["crossings"] > 0
                      and st1["arcs"] >= 1,
                      f"before={st0} afterDrag={st1}")
        sr2 = block_rect(pg2, "work@cva6") if not fan_broken else None
        arranged = False
        sel_pt = None
        if sr2:
            sel_pt = pg2.evaluate("""(rect) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const el = [...svg.querySelectorAll('rect')].find(r => {
                const b = r.getBoundingClientRect();
                return Math.abs(b.width - (rect.right - rect.left)) < 3
                  && Math.abs(b.left - rect.left) < 3
                  && Math.abs(b.top - rect.top) < 3;
              });
              if (!el) return null;
              const opts = { bubbles: true, cancelable: true,
                clientX: rect.left + 30, clientY: rect.top + 21,
                button: 0, pointerId: 1, isPrimary: true };
              el.dispatchEvent(new PointerEvent('pointerdown', opts));
              el.dispatchEvent(new PointerEvent('pointerup', opts));
              return { x: rect.left + 30, y: rect.top + 21 };
            }""", sr2)
            pg2.wait_for_timeout(500)
            if not pg2.get_by_role("button",
                                   name="Arrange IOs").is_disabled():
                pg2.get_by_role("button", name="Arrange IOs").click()
                pg2.wait_for_timeout(1200)
                arranged = True
        st2 = fan_stats(pg2) if not fan_broken else None
        if not fan_broken:
            ck.report("arrange-ios",
                      arranged and st1 is not None and st2 is not None
                      and st2["crossings"] < st1["crossings"],
                      f"crossings {st1 and st1['crossings']} -> "
                      f"{st2 and st2['crossings']} arranged={arranged} "
                      f"selPt={sel_pt if sr2 else None}")

        # ---- Round 11 phase 3: pin placement / drag / split ----
        # Fresh page (fresh OPFS), seeded from id_stage_i again.
        pg3 = b.new_page(viewport={"width": 1600, "height": 950})
        pg3.on("console",
               lambda m: ck.log.write(f"[pg3 {m.type}] {m.text}\n"))
        pg3.on("pageerror",
               lambda e: ck.log.write(f"[pg3 pageerror] {e}\n"))
        harness2.connect(pg3, port=PORT)
        harness2.load_kdb(pg3, "cva6")
        dismiss_stray_dialogs(pg3)
        if pg3.locator('span[title="work@cva6.id_stage_i"]').count() == 0:
            pg3.locator('xpath=//span[@title="work@cva6"]/preceding-sibling::span[contains(@class,"tree-node-expand")]').first.click()
        pg3.wait_for_selector('span[title="work@cva6.id_stage_i"]',
                              timeout=8000)
        pg3.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg3.wait_for_timeout(600)
        pg3.locator('button[title="Add Diagram Tab"]').first.click()
        pg3.wait_for_timeout(1800)

        def seed_dump(page):
            return page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return null;
              const rects = [...svg.querySelectorAll('rect')]
                .map(r => r.getBoundingClientRect())
                .filter(r => r.width > 100);
              if (!rects.length) return null;
              const R = rects.reduce((a, b) =>
                (a.width * a.height <= b.width * b.height ? a : b));
              const edgeOf = (k) => Math.abs(k.x - R.left) < 3 ? 'L'
                : Math.abs(k.x - R.right) < 3 ? 'R'
                : Math.abs(k.y - R.top) < 3 ? 'T'
                : Math.abs(k.y - R.bottom) < 3 ? 'B' : '?';
              const knobs = [...svg.querySelectorAll('circle')]
                .filter(c => c.getAttribute('r') === '4.6')
                .map(c => { const r = c.getBoundingClientRect();
                  return { x: r.left + r.width / 2,
                           y: r.top + r.height / 2 }; });
              const labels = [...svg.querySelectorAll('text')]
                .filter(t => t.getAttribute('font-size') === '10.5')
                .map(t => { const r = t.getBoundingClientRect();
                  return { name: (t.textContent || '').trim(),
                    l: r.left, r: r.right, t: r.top, b: r.bottom,
                    x: r.left + r.width / 2, y: r.top + r.height / 2 }; });
              const ownKnobs = (lab) => knobs.filter(k => {
                const dx = Math.max(lab.l - k.x, 0, k.x - lab.r);
                const dy = Math.max(lab.t - k.y, 0, k.y - lab.b);
                return Math.hypot(dx, dy) <= 16;
              }).map(k => ({ ...k, edge: edgeOf(k) }));
              return {
                rect: { left: R.left, top: R.top,
                        right: R.right, bottom: R.bottom },
                knobs: knobs.map(k => ({ ...k, edge: edgeOf(k) })),
                labels: labels.map(lab => ({
                  name: lab.name, x: lab.x, y: lab.y,
                  own: ownKnobs(lab) })),
              };
            }""")

        # Issues 1 + 5 share one saved session: assert from the
        # saved JSON that every multi-direction pin's spots sit on
        # ONE edge (issue 1 — exact, no DOM heuristics: issue_entry_
        # is a single-direction bus and legitimately has one knob),
        # then rewrite that pin's spots into the legacy split
        # layout, restore, and check the drag is rigid in the plane
        # (issue 5).
        def menu_click3(text):
            return pg3.evaluate("""(text) => {
              const els = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && (e.innerText || '').trim() === text);
              if (!els.length) return false;
              els[0].click();
              return true;
            }""", text)
        menu_click3("File")
        pg3.wait_for_timeout(500)
        menu_click3("Save Session...")
        pg3.wait_for_timeout(600)
        dlg3 = pg3.locator('div[style*="z-index: 1000"]')
        dlg3.locator('input').last.fill("r11shear")
        dlg3.get_by_role("button", name="Save", exact=True).first.click()
        pg3.wait_for_timeout(800)
        probe = pg3.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_r11shear');
          if (!raw) return { err: 'no-session' };
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          const blk = (d.blocks || [])
            .find(b => b.moduleId === 216);
          if (!blk) return { err: 'no-block' };
          let multi = 0, united = true, chosen = null;
          for (const p of blk.pins) {
            const spots = Object.values(p.spots || {});
            if (spots.length >= 2) {
              multi++;
              if (new Set(spots.map(x => x.edge)).size !== 1) {
                united = false;
              }
              if (!chosen) chosen = p;
            }
          }
          if (!chosen) return { err: 'no-multi', multi, united };
          const keys = Object.keys(chosen.spots);
          chosen.spots[keys[0]] = { edge: 'left', pos: 60 };
          chosen.spots[keys[1]] = { edge: 'right', pos: 120 };
          localStorage.setItem('hwda_session_r11shear',
                               JSON.stringify(s));
          return { multi, united,
                   label: chosen.members.length > 1
                     ? chosen.autoName + ' \u00d7' + chosen.members.length
                     : chosen.autoName };
        }""")
        ck.report("r11-bus-knobs-united",
                  bool(probe and probe.get("united")
                       and probe.get("multi", 0) >= 1),
                  f"probe={probe}")
        shear_ok = False
        shear_detail = f"probe={probe}"
        if probe and not probe.get("err"):
            pg3.reload()
            pg3.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg3)
            menu_click3("File")
            pg3.wait_for_timeout(500)
            menu_click3("Restore Session...")
            pg3.wait_for_timeout(600)
            dlg3 = pg3.locator('div[style*="z-index: 1000"]')
            dlg3.get_by_text("r11shear").first.click()
            pg3.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg3)
            def dom_knobs(page):
                return page.evaluate("""() => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  return [...svg.querySelectorAll('circle')]
                    .filter(c => c.getAttribute('r') === '4.6')
                    .map(c => { const r = c.getBoundingClientRect();
                      return { x: r.left + r.width / 2,
                               y: r.top + r.height / 2 }; });
                }""")
            lab3 = label_box(pg3, probe["label"], block="id_stage_i")
            kb3 = dom_knobs(pg3)
            rect3 = block_rect(pg3, "id_stage_i")
            gi = None
            if lab3 and kb3:
                gi = min(range(len(kb3)),
                         key=lambda i: (kb3[i]["x"] - lab3["x"]) ** 2
                         + (kb3[i]["y"] - lab3["y"]) ** 2)
            if (gi is not None and rect3 and gi + 1 < len(kb3)
                    and abs(kb3[gi + 1]["x"] - rect3["right"]) <= 3):
                comp0 = kb3[gi + 1]
                grab3 = kb3[gi]
                pg3.mouse.move(grab3["x"], grab3["y"])
                pg3.mouse.down()
                for i in range(1, 9):
                    pg3.mouse.move(grab3["x"] + 2 * i,
                                   grab3["y"] - 19 * i)
                    pg3.wait_for_timeout(30)
                pg3.mouse.up()
                pg3.wait_for_timeout(500)
                kb4 = dom_knobs(pg3)
                if len(kb4) == len(kb3):
                    comp1 = kb4[gi + 1]
                    # Round 23 supersedes the round-11 shear
                    # assertion: the chain is rigid on the arc, so
                    # dragging the left knob UP moves the right
                    # companion DOWN the arc by the same travel.
                    shear_ok = comp1["y"] > comp0["y"] + 40
                    shear_detail += (f" companion {comp0['y']:.0f} -> "
                                     f"{comp1['y']:.0f}")
                else:
                    shear_detail += f" knob count {len(kb3)} -> {len(kb4)}"
            else:
                shear_detail += f" gi={gi} lab={lab3} rect={rect3}"
        ck.report("r23-bus-arc-chain", shear_ok, shear_detail)

        # Issue 3: a click (and a 3 px jitter drag) must not move a
        # pin; a real drag must.
        k0 = knob_for(pg3, "clk_i", block="id_stage_i")
        pg3.mouse.click(k0["x"], k0["y"])
        pg3.wait_for_timeout(400)
        # Round 12: a plain knob click opens the extend menu;
        # dismiss it (backdrop click) before the drag steps.
        if pg3.locator('.extend-menu').count():
            pg3.mouse.click(1580, 130)
            pg3.wait_for_timeout(300)
        k1 = knob_for(pg3, "clk_i", block="id_stage_i")
        click_ok = (k1 is not None
                    and abs(k1["x"] - k0["x"]) <= 1
                    and abs(k1["y"] - k0["y"]) <= 1)
        pg3.mouse.move(k0["x"], k0["y"])
        pg3.mouse.down()
        pg3.mouse.move(k0["x"], k0["y"] + 3, steps=2)
        pg3.mouse.up()
        pg3.wait_for_timeout(400)
        if pg3.locator('.extend-menu').count():
            pg3.mouse.click(1580, 130)
            pg3.wait_for_timeout(300)
        k2 = knob_for(pg3, "clk_i", block="id_stage_i")
        jitter_ok = (k2 is not None and abs(k2["y"] - k0["y"]) <= 1
                     and abs(k2["x"] - k0["x"]) <= 1)
        pg3.mouse.move(k0["x"], k0["y"])
        pg3.mouse.down()
        for i in range(1, 7):
            pg3.mouse.move(k0["x"], k0["y"] + 8 * i)
            pg3.wait_for_timeout(30)
        pg3.mouse.up()
        pg3.wait_for_timeout(400)
        k3 = knob_for(pg3, "clk_i", block="id_stage_i")
        drag_ok = k3 is not None and k3["y"] - k0["y"] >= 25
        ck.report("r11-pin-click-no-move",
                  bool(click_ok and jitter_ok and drag_ok),
                  f"click={click_ok} jitter={jitter_ok} drag={drag_ok} "
                  f"k0={k0} k3={k3}")


        # Issue 4, re-based under the Q6 ruling (2026-12-21):
        # round 11 removed the creation stub; Q6 reinstates it.
        # Extend clk_i inward: the created wire's first vertex
        # after the seed-end knob steps OUTWARD by the clearance
        # stub — one pin pitch past the seed's left edge (no
        # other wire occupies that side yet). The stub is an
        # ordinary wire segment, not part of the block; the
        # drag after the geometry check proves its end knob is
        # a plain route knob (see below).
        kk = knob_for(pg3, "clk_i", block="id_stage_i")
        pg3.mouse.click(kk["x"], kk["y"])
        pg3.wait_for_selector('.extend-menu', timeout=5000)
        pg3.locator('.extend-menu-btn[data-side="inner"]').first.click()
        pg3.wait_for_timeout(1800)
        wire = pg3.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
            const f = h.getAttribute('data-from-block');
            const t = h.getAttribute('data-to-block');
            return (f === '216' && t === '218')
              || (f === '218' && t === '216');
          });
          if (!hit) return null;
          const nums = hit.getAttribute('d').replace(/[ML]/g, ' ')
            .trim().split(/\s+/).map(Number);
          const pts = [];
          for (let i = 0; i + 1 < nums.length; i += 2) {
            pts.push([nums[i], nums[i + 1]]);
          }
          return { from: hit.getAttribute('data-from-block'), pts };
        }""")
        stub_ok = False
        stub_detail = f"wire={wire}"
        if wire and len(wire["pts"]) >= 2:
            if wire["from"] == "216":
                e0, e1 = wire["pts"][0], wire["pts"][1]
            else:
                e0, e1 = wire["pts"][-1], wire["pts"][-2]
            stub_ok = (abs(e1[0] - (e0[0] - 19)) <= 3
                       and abs(e1[1] - e0[1]) <= 1.5)
            stub_detail = f"seedEnd={e0} next={e1}"
        # The stub-end knob drags like any route knob: select
        # the wire and drag that knob diagonally — the straight
        # stub leg (a plain pin leg, round 20) takes the
        # along-axis component and declines the perpendicular.
        adj_ok = False
        adj_detail = ""
        if wire:
            wpt = pg3.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return null;
              const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
                const f = h.getAttribute('data-from-block');
                const t = h.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              });
              if (!hit) return null;
              const g = svg.querySelector('g');
              const tf = (g.getAttribute('transform') || '')
                .replace(/[a-z()]/g, ' ').trim()
                .split(/[\s,]+/).filter(s => s.length).map(Number);
              const sr = svg.getBoundingClientRect();
              const L = hit.getTotalLength();
              for (const f of [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9]) {
                const p = hit.getPointAtLength(L * f);
                const pt = { x: sr.left + tf[0] + p.x * tf[2],
                             y: sr.top + tf[1] + p.y * tf[2] };
                if (document.elementFromPoint(pt.x, pt.y) === hit) {
                  return pt;
                }
              }
              return null;
            }""")
            if wpt:
                pg3.mouse.click(wpt["x"], wpt["y"])
                pg3.wait_for_timeout(500)

            def stub_handles():
                return pg3.evaluate("""() => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  if (!svg) return [];
                  return [...svg.querySelectorAll('.route-point')].map(e => {
                    const r = e.getBoundingClientRect();
                    return { x: r.left + r.width / 2,
                             y: r.top + r.height / 2,
                             i: +(e.getAttribute('data-point-index') || 0) };
                  }).sort((a, b) => a.i - b.i);
                }""")

            hs0 = stub_handles()
            if hs0:
                knob = hs0[0] if wire["from"] == "216" else hs0[-1]
                x0, y0 = knob["x"], knob["y"]
                pg3.mouse.move(x0, y0)
                pg3.mouse.down()
                for i in range(1, 7):
                    pg3.mouse.move(x0 - 25 * i / 6, y0 + 20 * i / 6)
                    pg3.wait_for_timeout(30)
                pg3.mouse.up()
                pg3.wait_for_timeout(500)
                hs1 = stub_handles()
                if len(hs1) == len(hs0):
                    knob1 = hs1[0] if wire["from"] == "216" else hs1[-1]
                    adj_ok = (abs((knob1["x"] - x0) + 25) <= 7
                              and abs(knob1["y"] - y0) <= 3)
                    adj_detail = (f"knob ({x0:.0f},{y0:.0f}) -> "
                                  f"({knob1['x']:.0f},{knob1['y']:.0f})")
                else:
                    adj_detail = f"handles {len(hs0)} -> {len(hs1)}"
            else:
                adj_detail = "no route handles after select"
        ck.report("r11-creation-stub", stub_ok and adj_ok,
                  f"{stub_detail} adj: {adj_detail}")

        # Round 12 issue 1: dragging the wire's FIRST or LAST
        # segment must not create new segments — those legs are
        # pinned at the pin, so the free waypoint slides only
        # along the pin's departure axis (here: horizontally).
        def wire_pts3(page):
            return page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
                const f = h.getAttribute('data-from-block');
                const t = h.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              });
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\\(([\\-\\d.]+),([\\-\\d.]+)\\) scale\\(([\\-\\d.]+)\\)/
                .exec(g.getAttribute('transform'));
              const r = svg.getBoundingClientRect();
              const nums = hit.getAttribute('d').replace(/[ML]/g, ' ')
                .trim().split(/\\s+/).map(Number);
              const pts = [];
              for (let i = 0; i + 1 < nums.length; i += 2) {
                pts.push([nums[i], nums[i + 1]]);
              }
              return { pts, tx: parseFloat(m[1]), ty: parseFloat(m[2]),
                       k: parseFloat(m[3]), l: r.left, t: r.top };
            }""")

        def grabbable3(page, seg_idx):
            # A point on segment seg_idx (or, when None, on the
            # longest segment) whose top element is the wire-hit
            # path itself. Pin labels are drag handles and
            # legitimately cover parts of a wire (on pg3 the
            # child's debug_req_i label sits on this wire's middle
            # segment), so fixed grab points are fragile.
            return page.evaluate("""(segIdx) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return null;
              const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
                const f = h.getAttribute('data-from-block');
                const t = h.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              });
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\\(([\\-\\d.]+),([\\-\\d.]+)\\) scale\\(([\\-\\d.]+)\\)/
                .exec(g.getAttribute('transform'));
              const tx = parseFloat(m[1]), ty = parseFloat(m[2]),
                    k = parseFloat(m[3]);
              const sr = svg.getBoundingClientRect();
              const nums = hit.getAttribute('d').replace(/[ML]/g, ' ')
                .trim().split(/\\s+/).map(Number);
              const pts = [];
              for (let i = 0; i + 1 < nums.length; i += 2) {
                pts.push([nums[i], nums[i + 1]]);
              }
              const toScreen = (cx, cy) =>
                [sr.left + tx + cx * k, sr.top + ty + cy * k];
              const distSeg = (px, py, a, b) => {
                const dx = b[0] - a[0], dy = b[1] - a[1];
                const L2 = dx * dx + dy * dy;
                let t = L2 ? ((px - a[0]) * dx + (py - a[1]) * dy) / L2 : 0;
                t = Math.max(0, Math.min(1, t));
                return Math.hypot(px - (a[0] + t * dx),
                                  py - (a[1] + t * dy));
              };
              let order = pts.slice(0, -1).map((_, i) => i);
              if (segIdx == null) {
                order.sort((a, b) => {
                  const la = Math.hypot(pts[a + 1][0] - pts[a][0],
                                        pts[a + 1][1] - pts[a][1]);
                  const lb = Math.hypot(pts[b + 1][0] - pts[b][0],
                                        pts[b + 1][1] - pts[b][1]);
                  return lb - la;
                });
              } else {
                order = [segIdx];
              }
              for (const si of order) {
                const a = pts[si], b = pts[si + 1];
                const dx = b[0] - a[0], dy = b[1] - a[1];
                const L = Math.hypot(dx, dy) || 1;
                const px = -dy / L, py = dx / L;
                for (const frac of [0.5, 0.35, 0.65, 0.2, 0.8, 0.1, 0.9]) {
                  for (const off of [0, -4, 4, -7, 7]) {
                    const cx = a[0] + dx * frac + px * off / k;
                    const cy = a[1] + dy * frac + py * off / k;
                    const [sx, sy] = toScreen(cx, cy);
                    if (document.elementFromPoint(sx, sy) !== hit) {
                      continue;
                    }
                    let best = 1e9, bi = -1;
                    for (let j = 0; j + 1 < pts.length; j++) {
                      const d = distSeg(cx, cy, pts[j], pts[j + 1]);
                      if (d < best) { best = d; bi = j; }
                    }
                    if (bi === si) return { x: sx, y: sy };
                  }
                }
              }
              return null;
            }""", seg_idx)

        def drag_seg3(page, w, i0, frac, dx, dy):
            g0 = grabbable3(page, i0)
            if not g0:
                return False
            sx, sy = g0["x"], g0["y"]
            page.mouse.move(sx, sy)
            page.mouse.down()
            for i in range(1, 7):
                page.mouse.move(sx + dx * w["k"] * i / 6,
                                sy + dy * w["k"] * i / 6)
                page.wait_for_timeout(30)
            page.mouse.up()
            page.wait_for_timeout(600)
            return True

        # Re-base (Q7, 2026-12-21): r15 edits segments; it
        # does not test creation.
        # Clear the wire's creation stub route first (Reset
        # route, the product's own gesture; a re-route carries
        # no stub), restoring the plain route the construction
        # below was built on. The menu is opened by dispatching
        # on the wire's element (page 1's route-reset pattern).
        pg3.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const hit = svg && svg.querySelector('.wire-hit');
          if (!hit) return false;
          const r = hit.getBoundingClientRect();
          hit.dispatchEvent(new MouseEvent('contextmenu',
            { bubbles: true, cancelable: true,
              clientX: r.left + r.width / 2,
              clientY: r.top + r.height / 2 }));
          return true;
        }""")
        try:
            pg3.wait_for_selector('.style-reset-route-btn',
                                   timeout=3000)
            pg3.locator('.style-reset-route-btn').click()
            pg3.wait_for_timeout(500)
        except Exception:
            _bd = pg3.locator('.style-menu-backdrop')
            if _bd.count():
                _bd.first.click()
            pg3.wait_for_timeout(300)

        wA = wire_pts3(pg3)
        seg_ok = False
        seg_detail = f"wA={wA['pts'] if wA else None}"
        if wA and len(wA["pts"]) == 4:
            # Round 15, ruling (a): the LAST segment (knob -> pin)
            # must not move at all...
            drag_seg3(pg3, wA, 2, 0.5, 30, 0)
            wB = wire_pts3(pg3)
            same_last = (wB is not None and len(wB["pts"]) == 4 and all(
                abs(a[0] - b[0]) <= 1 and abs(a[1] - b[1]) <= 1
                for a, b in zip(wA["pts"], wB["pts"])))
            # ... nor the FIRST segment (pin -> knob) ...
            drag_seg3(pg3, wB, 0, 0.8, 0, 30)
            wC = wire_pts3(pg3)
            same_first = (wC is not None and len(wC["pts"]) == 4 and all(
                abs(a[0] - b[0]) <= 1 and abs(a[1] - b[1]) <= 1
                for a, b in zip(wA["pts"], wC["pts"])))
            # ... while the MIDDLE segment (knob -> knob) slides.
            drag_seg3(pg3, wC, 1, 0.5, 30, 0)
            wD = wire_pts3(pg3)
            slid_mid = (wD is not None and len(wD["pts"]) == 4
                        and wD["pts"][1][0] - wC["pts"][1][0] >= 15
                        and wD["pts"][2][0] - wC["pts"][2][0] >= 15)
            seg_ok = bool(same_last and same_first and slid_mid)
            seg_detail += (f" sameLast={same_last} "
                           f"sameFirst={same_first} slidMid={slid_mid} "
                           f"wD={wD['pts'] if wD else None}")
        ck.report("r15-seg-drag-knob-bounded", seg_ok, seg_detail)

        # Round 14 issue 1: the wire's label sits ON the drawn
        # path and follows when a segment is dragged.
        def clk_wire_id3():
            return pg3.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const h = [...svg.querySelectorAll('.wire-hit')].find(x => {
                const f = x.getAttribute('data-from-block');
                const t = x.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              });
              return h ? h.getAttribute('data-wire-id') : null;
            }""")

        def hit_mid3(wid):
            return pg3.evaluate("""(wid) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wid);
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\(([-\d.]+)[ ,]+([-\d.]+)\)\s*scale\(([-\d.]+)\)/
                .exec(g.getAttribute('transform') || '');
              const sr = svg.getBoundingClientRect();
              const p = hit.getPointAtLength(hit.getTotalLength() / 2);
              return { x: sr.left + parseFloat(m[1]) + p.x * parseFloat(m[3]),
                       y: sr.top + parseFloat(m[2]) + p.y * parseFloat(m[3]) };
            }""", wid)

        def wire_pts3(wid):
            return pg3.evaluate("""(wid) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')]
                .find(h => h.getAttribute('data-wire-id') === wid);
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\(([-\d.]+)[ ,]+([-\d.]+)\)\s*scale\(([-\d.]+)\)/
                .exec(g.getAttribute('transform') || '');
              const sr = svg.getBoundingClientRect();
              const tx = parseFloat(m[1]), ty = parseFloat(m[2]),
                    k = parseFloat(m[3]);
              const nums = (hit.getAttribute('d') || '')
                .match(/-?\d+\.?\d*/g).map(Number);
              const out = [];
              for (let i = 0; i + 1 < nums.length; i += 2) {
                out.push({ x: sr.left + tx + nums[i] * k,
                           y: sr.top + ty + nums[i + 1] * k });
              }
              return out;
            }""", wid)

        def label_pos3():
            return pg3.evaluate("""() => {
              const t = document.querySelector('.wire-label');
              if (!t) return null;
              const r = t.getBoundingClientRect();
              return { x: r.left + r.width / 2, y: r.top + r.height / 2,
                       text: t.textContent };
            }""")

        def dist_to_wire(pt, pts):
            import math as _m
            best = 1e9
            for i in range(1, len(pts)):
                ax, ay = pts[i - 1]["x"], pts[i - 1]["y"]
                bx, by = pts[i]["x"], pts[i]["y"]
                dx, dy = bx - ax, by - ay
                L2 = dx * dx + dy * dy
                t = 0 if L2 == 0 else max(0, min(1,
                    ((pt["x"] - ax) * dx + (pt["y"] - ay) * dy) / L2))
                best = min(best, _m.hypot(pt["x"] - (ax + t * dx),
                                          pt["y"] - (ay + t * dy)))
            return best

        lab_ok = False
        lab_detail = ""
        wid3 = clk_wire_id3()
        if wid3:
            hm = grabbable3(pg3, None) or hit_mid3(wid3)
            pg3.mouse.click(hm["x"], hm["y"], button="right")
            pg3.wait_for_selector('.style-menu', timeout=5000)
            pg3.locator('.style-rename-btn').click()
            pg3.wait_for_timeout(500)
            pg3.keyboard.press("Control+a")
            pg3.keyboard.type("CLKNET")
            pg3.keyboard.press("Enter")
            pg3.wait_for_timeout(600)
            L0 = label_pos3()
            P0 = wire_pts3(wid3)
            if L0 and P0 and len(P0) >= 4:
                g0 = grabbable3(pg3, 1)
                if g0:
                    gx, gy = g0["x"], g0["y"]
                else:
                    gx = P0[1]["x"]
                    gy = P0[1]["y"] + 0.4 * (P0[2]["y"] - P0[1]["y"])
                pg3.mouse.move(gx, gy)
                pg3.mouse.down()
                for i in range(1, 6):
                    pg3.mouse.move(gx - 12 * i, gy)
                    pg3.wait_for_timeout(40)
                pg3.mouse.up()
                pg3.wait_for_timeout(500)
                L1 = label_pos3()
                P1 = wire_pts3(wid3)
                if L1 and P1:
                    import math as _m2
                    moved = _m2.hypot(L1["x"] - L0["x"],
                                      L1["y"] - L0["y"])
                    onpath = dist_to_wire(L1, P1)
                    lab_ok = (L1["text"] == "CLKNET" and moved >= 10
                              and onpath <= 7)
                    lab_detail = (f"label {L0['x']:.0f}->{L1['x']:.0f} "
                                  f"onpath={onpath:.1f}")
            else:
                lab_detail = f"L0={L0} P0={P0}"
        ck.report("r14-label-follows-route", lab_ok,
                  lab_detail or f"wid={wid3}")

        # Round 14 issue 2 (ruling a): moving the child block
        # makes the wire's turn points at the child end follow;
        # the leg into the child pin stays horizontal (no stub).
        fol_ok = False
        fol_detail = ""
        if wid3:
            hm = grabbable3(pg3, None) or hit_mid3(wid3)
            pg3.mouse.click(hm["x"], hm["y"])
            pg3.wait_for_timeout(400)
            def handles3():
                hs = pg3.evaluate("""() => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  return [...svg.querySelectorAll('.route-point')].map(r => {
                    const b = r.getBoundingClientRect();
                    return { x: b.left + b.width / 2,
                             y: b.top + b.height / 2,
                             idx: Number(r.getAttribute('data-point-index')) };
                  });
                }""")
                return sorted(hs or [], key=lambda h: h["idx"])

            H0 = handles3()
            K0 = knob_for(pg3, "clk_i",
                          block="i_cvxif_compressed_if_driver_i")
            grab = pg3.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const t = [...svg.querySelectorAll('text')]
                .find(x => x.getAttribute('font-size') === '12.5'
                  && x.textContent
                    === 'i_cvxif_compressed_if_driver_i');
              if (!t) return null;
              const tr = t.getBoundingClientRect();
              const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
              let el = null, bb = null;
              for (const r of svg.querySelectorAll('rect')) {
                const b = r.getBoundingClientRect();
                if (cx >= b.left && cx <= b.right && cy >= b.top
                    && cy <= b.bottom && b.width > 100
                    && (!bb || b.width * b.height < bb.width * bb.height)) {
                  el = r; bb = b;
                }
              }
              if (!el) return null;
              for (let gy = 1; gy < 12; gy++) {
                for (let gx = 1; gx < 12; gx++) {
                  const x = bb.left + (gx + 0.5) * bb.width / 12;
                  const y = bb.top + (gy + 0.5) * bb.height / 12;
                  if (document.elementFromPoint(x, y) === el) {
                    return { x, y };
                  }
                }
              }
              return null;
            }""")
            if H0 and K0 and grab:
                pg3.mouse.move(grab["x"], grab["y"])
                pg3.mouse.down()
                for i in range(1, 9):
                    pg3.mouse.move(grab["x"], grab["y"] + 5 * i)
                    pg3.wait_for_timeout(40)
                pg3.mouse.up()
                pg3.wait_for_timeout(600)
                K1 = knob_for(pg3, "clk_i",
                              block="i_cvxif_compressed_if_driver_i")
                # Re-select by clicking the wire's last leg (the
                # path midpoint carries the wire's label, and the
                # first leg carries the pin's label).
                P1 = wire_pts3(wid3)
                if P1 and len(P1) >= 2:
                    # Click the last leg where the wire-hit path
                    # is the top element: a seed pin label overlays
                    # the leg's first half after the child moves.
                    for frac in (0.4, 0.6, 0.75, 0.25, 0.9, 0.97):
                        lx = P1[-2]["x"] + frac * (P1[-1]["x"]
                                                   - P1[-2]["x"])
                        ly = P1[-2]["y"] + frac * (P1[-1]["y"]
                                                   - P1[-2]["y"])
                        top = pg3.evaluate("""([x, y]) => {
                          const e = document.elementFromPoint(x, y);
                          return e ? (e.getAttribute('class') || '')
                                   : '';
                        }""", [lx, ly])
                        if 'wire-hit' in (top or ''):
                            break
                    pg3.mouse.click(lx, ly)
                pg3.wait_for_timeout(400)
                H1 = handles3()
                if K1 and H1 and len(H1) == len(H0) and len(H0) >= 2 and P1:
                    kdrop = K1["y"] - K0["y"]
                    drops = [H1[i]["y"] - H0[i]["y"]
                             for i in range(len(H0))]
                    level = abs(H1[-1]["y"] - K1["y"])
                    verts_ok = len(P1) == len(H1) + 2 and all(
                        abs(P1[i + 1]["x"] - H1[i]["x"]) <= 3
                        and abs(P1[i + 1]["y"] - H1[i]["y"]) <= 3
                        for i in range(len(H1)))
                    fol_ok = (kdrop >= 30 and drops[-1] >= 30
                              and abs(drops[0]) <= 4 and level <= 3
                              and verts_ok)
                    fol_detail = (f"K0y={K0['y']:.0f} kdrop={kdrop:.0f} drops="
                                  f"{[round(d) for d in drops]} "
                                  f"lastLegLevel={level:.1f} vertsOk={verts_ok} "
                                  f"H0={[(round(h['x']), round(h['y'])) for h in H0]} "
                                  f"H1={[(round(h['x']), round(h['y'])) for h in H1]}")
                else:
                    fol_detail = f"K1={K1} H0={H0} H1={H1} P1={P1}"
            else:
                fol_detail = f"H0={H0} K0={K0} grab={grab}"
        ck.report("r17-child-move-knob-slides", fol_ok,
                  fol_detail or f"wid={wid3}")

        # Round 17: moving an IO (pin drag) slides the knob nearest
        # that pin along its channel; the far knob stays, the count
        # is unchanged, and no knob-less turn appears.
        pin_ok, pin_detail = False, ""
        S0 = pg3.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          if (!svg) return null;
          const labels = [...svg.querySelectorAll('text')]
            .filter(t => t.getAttribute('font-size') === '10.5'
              && (t.textContent || '').trim() === 'clk_i');
          if (!labels.length) return null;
          let lab = null;
          for (const t of labels) {
            const r = t.getBoundingClientRect();
            if (!lab || r.left < lab.left) {
              lab = { left: r.left, cx: r.left + r.width / 2,
                      cy: r.top + r.height / 2 };
            }
          }
          let best = null;
          for (const c of svg.querySelectorAll('circle')) {
            if (c.getAttribute('r') !== '4.6') continue;
            const bb = c.getBoundingClientRect();
            const k = { x: bb.left + bb.width / 2,
                        y: bb.top + bb.height / 2 };
            const d = Math.hypot(k.x - lab.cx, k.y - lab.cy);
            if (!best || d < best.d) best = { ...k, d };
          }
          return best;
        }""")
        if S0 and H1 and len(H1) >= 2:
            pg3.mouse.move(S0["x"], S0["y"])
            pg3.mouse.down()
            for i in range(1, 6):
                pg3.mouse.move(S0["x"], S0["y"] + 5 * i)
                pg3.wait_for_timeout(40)
            pg3.mouse.up()
            pg3.wait_for_timeout(500)
            P2 = wire_pts3(wid3)
            if P2 and len(P2) >= 2:
                for frac in (0.4, 0.6, 0.75, 0.25, 0.9, 0.97):
                    lx = P2[-2]["x"] + frac * (P2[-1]["x"] - P2[-2]["x"])
                    ly = P2[-2]["y"] + frac * (P2[-1]["y"] - P2[-2]["y"])
                    top = pg3.evaluate("""([x, y]) => {
                      const e = document.elementFromPoint(x, y);
                      return e ? (e.getAttribute('class') || '') : '';
                    }""", [lx, ly])
                    if 'wire-hit' in (top or ''):
                        break
                pg3.mouse.click(lx, ly)
            pg3.wait_for_timeout(400)
            H2 = handles3()
            if H2 and len(H2) == len(H1):
                d_first = H2[0]["y"] - H1[0]["y"]
                dx_first = abs(H2[0]["x"] - H1[0]["x"])
                d_last = abs(H2[-1]["y"] - H1[-1]["y"])
                pin_ok = (d_first >= 14 and dx_first <= 3
                          and d_last <= 3)
                pin_detail = (
                    f"dFirst={d_first:.0f} dxFirst={dx_first:.0f} "
                    f"dLast={d_last:.0f} "
                    f"H1={[(round(h['x']), round(h['y'])) for h in H1]} "
                    f"H2={[(round(h['x']), round(h['y'])) for h in H2]}")
            else:
                pin_detail = f"H1={H1} H2={H2}"
        else:
            pin_detail = f"S0={S0} H1={H1}"
        ck.report("r17-pin-move-knob-slides", pin_ok, pin_detail)

        # The split case runs on its own fresh page (pg4): the
        # shear case leaves the seed's one multi-direction bus
        # straddling two edges at pos ~0, which pollutes the
        # split's placement arithmetic.
        pg4 = b.new_page(viewport={"width": 1600, "height": 950})
        pg4.on("console",
               lambda m: ck.log.write(f"[pg4 {m.type}] {m.text}\n"))
        pg4.on("pageerror",
               lambda e: ck.log.write(f"[pg4 pageerror] {e}\n"))
        harness2.connect(pg4, port=PORT)
        harness2.load_kdb(pg4, "cva6")
        dismiss_stray_dialogs(pg4)
        if pg4.locator('span[title="work@cva6.id_stage_i"]').count() == 0:
            pg4.locator('xpath=//span[@title="work@cva6"]/preceding-sibling::span[contains(@class,"tree-node-expand")]').first.click()
        pg4.wait_for_selector('span[title="work@cva6.id_stage_i"]',
                              timeout=8000)
        pg4.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg4.wait_for_timeout(600)
        pg4.locator('button[title="Add Diagram Tab"]').first.click()
        pg4.wait_for_timeout(1800)

        # Round 17 (issue 3): dragging a knob across its neighbour
        # must not push the neighbour — the healing pass no longer
        # runs on the diagram's own commits.
        rst0 = knob_for(pg4, "rst_ni")
        clk0 = knob_for(pg4, "clk_i")
        push_ok, push_detail = False, ""
        if rst0 and clk0:
            pg4.mouse.move(clk0["x"], clk0["y"])
            pg4.mouse.down()
            for i in range(1, 7):
                pg4.mouse.move(clk0["x"], clk0["y"] + 6 * i)
                pg4.wait_for_timeout(60)
            pg4.mouse.up()
            pg4.wait_for_timeout(500)
            rst1 = knob_for(pg4, "rst_ni")
            clk1 = knob_for(pg4, "clk_i")
            if rst1 and clk1:
                push_ok = (abs(rst1["y"] - rst0["y"]) <= 2
                           and abs(rst1["x"] - rst0["x"]) <= 2
                           and clk1["y"] - clk0["y"] >= 25)
                push_detail = (
                    f"rst ({rst0['x']:.0f},{rst0['y']:.0f}) -> "
                    f"({rst1['x']:.0f},{rst1['y']:.0f}); "
                    f"clk dy={clk1['y'] - clk0['y']:.0f}")
            else:
                push_detail = f"rst1={rst1} clk1={clk1}"
        else:
            push_detail = f"rst0={rst0} clk0={clk0}"
        ck.report("r17-knob-drag-no-push", push_ok, push_detail)

        # Round 15, ruling (a): a mixed bus's label is centred
        # between its two knobs.
        lab15 = pg4.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '10.5')
            .find(x => (x.textContent || '').trim().startsWith('compressed_'));
          if (!t) return null;
          const r = t.getBoundingClientRect();
          const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
          const ks = [...svg.querySelectorAll('circle')]
            .filter(c => c.getAttribute('r') === '4.6')
            .map(c => { const b = c.getBoundingClientRect();
              return { x: b.left + b.width / 2,
                       y: b.top + b.height / 2,
                       d: Math.hypot(b.left + b.width / 2 - cx,
                                     b.top + b.height / 2 - cy) }; })
            .sort((a, b2) => a.d - b2.d).slice(0, 2)
            .sort((a, b2) => a.y - b2.y);
          return { cy, ks };
        }""")
        lab_ok = False
        lab_detail = f"{lab15}"
        if lab15 and len(lab15["ks"]) == 2:
            k0, k1 = lab15["ks"]
            mid = (k0["y"] + k1["y"]) / 2
            lab_ok = (abs(lab15["cy"] - mid) <= 4
                      and 12 <= abs(k1["y"] - k0["y"]) <= 26)
            lab_detail = (f"cy={lab15['cy']:.1f} mid={mid:.1f} "
                          f"span={abs(k1['y'] - k0['y']):.1f}")
        ck.report("r15-bus-label-centred", lab_ok, lab_detail)

        # Issue 2: split one member off compressed_; the new IO must
        # land on the SAME edge, right after the source bus.
        lb = pg4.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '10.5')
            .find(x => (x.textContent || '').trim().startsWith('compressed_'));
          if (!t) return null;
          const r = t.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        }""")
        pg4.mouse.click(lb["x"], lb["y"])
        pg4.wait_for_timeout(500)
        rows3 = pg4.locator('.pin-member-check')
        n_rows3 = rows3.count()
        if n_rows3 >= 2:
            rows3.nth(0).click()
            pg4.wait_for_timeout(200)
            pg4.get_by_role("button", name="Apply", exact=True).click()
            pg4.wait_for_timeout(700)
        d1 = seed_dump(pg4)
        split_ok = False
        split_detail = f"rows={n_rows3}"
        if d1:
            src_lab = next((l for l in d1["labels"]
                            if l["name"].startswith("compressed_")
                            and "\u00d7" in l["name"]), None)
            new_lab = next((l for l in d1["labels"]
                            if l["name"].startswith("compressed_")
                            and "\u00d7" not in l["name"]), None)
            if src_lab and new_lab and src_lab["own"] and new_lab["own"]:
                src_edge = src_lab["own"][0]["edge"]
                # Round 12 refines the placement rule: the new IO
                # takes the next AVAILABLE slot on the same edge —
                # a full row of clearance from every other knob on
                # that edge. The seed's left edge is fully packed,
                # so it appends at the end and the block grows.
                nk = min(new_lab["own"],
                         key=lambda k2: (k2["x"] - new_lab["x"]) ** 2
                         + (k2["y"] - new_lab["y"]) ** 2)
                others = [k for k in d1["knobs"]
                          if k["edge"] == nk["edge"]
                          and not (abs(k["x"] - nk["x"]) < 1
                                   and abs(k["y"] - nk["y"]) < 1)]
                if nk["edge"] in ("L", "R"):
                    clear = all(abs(k["y"] - nk["y"]) >= 18
                                for k in others)
                else:
                    clear = all(abs(k["x"] - nk["x"]) >= 18
                                for k in others)
                split_ok = nk["edge"] == src_edge and clear
                split_detail += (f" srcEdge={src_edge} new={nk} "
                                 f"clear={clear} others={len(others)}")
            else:
                split_detail += f" labels={[l['name'] for l in d1['labels'] if 'compressed' in l['name']]}"
        ck.report("r11-split-same-edge", split_ok, split_detail)

        # Round 12 issue 2: the bus editor's Select all /
        # Deselect all buttons drive every member checkbox.
        lb2 = pg4.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '10.5')
            .find(x => (x.textContent || '').trim().startsWith('compressed_')
              && (x.textContent || '').includes('\u00d7'));
          if (!t) return null;
          const r = t.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        }""")
        selall_ok = False
        n_rows4 = 0
        if lb2:
            pg4.mouse.click(lb2["x"], lb2["y"])
            pg4.wait_for_timeout(500)
            rows4 = pg4.locator('.pin-member-check')
            n_rows4 = rows4.count()
            if n_rows4 >= 2 and pg4.locator('.pin-deselect-all').count():
                pg4.locator('.pin-deselect-all').click()
                pg4.wait_for_timeout(200)
                n_off = pg4.evaluate("""() => [...document.querySelectorAll('.pin-member-check')].filter(c => !c.checked).length""")
                pg4.locator('.pin-select-all').click()
                pg4.wait_for_timeout(200)
                n_on = pg4.evaluate("""() => [...document.querySelectorAll('.pin-member-check')].filter(c => c.checked).length""")
                selall_ok = n_off == n_rows4 and n_on == n_rows4
            if pg4.get_by_role("button", name="Cancel",
                               exact=True).count():
                pg4.get_by_role("button", name="Cancel",
                                exact=True).click()
                pg4.wait_for_timeout(300)
        ck.report("r12-editor-select-all", selall_ok,
                  f"rows={n_rows4}")

        # Round 12 issue 3: the extend menu opens on LEFT click;
        # a right click no longer opens it.
        kk4 = knob_for(pg4, "clk_i", block="id_stage_i")
        pg4.mouse.click(kk4["x"], kk4["y"], button="right")
        pg4.wait_for_timeout(800)
        no_menu = pg4.locator('.extend-menu').count() == 0
        pg4.mouse.click(kk4["x"], kk4["y"])
        menu_left = False
        try:
            pg4.wait_for_selector('.extend-menu', timeout=5000)
            menu_left = True
        except Exception:
            pass
        if menu_left:
            pg4.mouse.click(1580, 130)
            pg4.wait_for_timeout(300)
        ck.report("r12-extend-left-click", bool(no_menu and menu_left),
                  f"rightNoMenu={no_menu} leftMenu={menu_left}")

        # Round 13 issue 1: a bus-to-bus connection is ONE wire.
        # Extend clk (single) and compressed_ (both knobs) inward:
        # the two compressed_ OUT members connect the seed's
        # compressed_ pin to the same child pin with the same
        # directions, so they must render as ONE bus wire.
        def extend_inner4(label, nth_knob=0):
            ks = pg4.evaluate("""(label) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const t = [...svg.querySelectorAll('text')]
                .filter(x => x.getAttribute('font-size') === '10.5')
                .find(x => (x.textContent || '').trim().startsWith(label));
              if (!t) return [];
              // The pin's knobs live in the label's own <g>.
              const g = t.closest('g');
              if (!g) return [];
              return [...g.querySelectorAll('circle')]
                .filter(c => c.getAttribute('r') === '4.6')
                .map(c => { const r = c.getBoundingClientRect();
                  return { x: r.left + r.width / 2,
                           y: r.top + r.height / 2 }; })
                .sort((a, b) => a.y - b.y);
            }""", label)
            if not ks or nth_knob >= len(ks):
                return False
            k = ks[nth_knob]
            pg4.mouse.click(k["x"], k["y"])
            try:
                pg4.wait_for_selector('.extend-menu', timeout=5000)
            except Exception:
                return False
            btn = pg4.locator(
                '.extend-menu-btn[data-side="inner"][data-module="218"]')
            if btn.count() == 0:
                btn = pg4.locator(
                    '.extend-menu-btn[data-side="inner"]').first
            btn.click()
            pg4.wait_for_timeout(1500)
            return True

        e1 = extend_inner4("clk_i")
        e2 = extend_inner4("compressed_", 0)
        e3 = extend_inner4("compressed_", 1)
        wires4 = pg4.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          return [...svg.querySelectorAll('.wire-hit')]
            .filter(h => {
              const f = h.getAttribute('data-from-block');
              const t = h.getAttribute('data-to-block');
              return (f === '216' && t === '218')
                || (f === '218' && t === '216');
            })
            .map(h => h.getAttribute('data-wire-id'));
        }""")
        bus_ids = [w for w in (wires4 or [])
                   if w and w.startswith("bus:")]
        ck.report("r13-bus-wire-grouped",
                  bool(e1 and e2 and e3 and wires4
                       and len(wires4) == 3 and len(bus_ids) == 1),
                  f"e={e1},{e2},{e3} wires={wires4}")

        # Round 13 issue 2: a saved diagram carrying two knobs at
        # the same spot (the round-11 split placement) heals on
        # load — the later knob moves a full row away.
        def menu_click4(text):
            return pg4.evaluate("""(text) => {
              const els = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && (e.innerText || '').trim() === text);
              if (!els.length) return false;
              els[0].click();
              return true;
            }""", text)

        menu_click4("File")
        pg4.wait_for_timeout(400)
        menu_click4("Save Session...")
        pg4.wait_for_timeout(500)
        dlg4 = pg4.locator('div[style*="z-index: 1000"]')
        dlg4.locator('input').last.fill("r13heal")
        dlg4.get_by_role("button", name="Save", exact=True).first.click()
        pg4.wait_for_timeout(800)
        edit = pg4.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_r13heal');
          if (!raw) return { err: 'no-session' };
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          const blk = (d.blocks || [])
            .find(b => b.moduleId === 216);
          if (!blk) return { err: 'no-block' };
          const pinOf = (name) => blk.pins.find(p =>
            p.members.some(m => m.name === name));
          const clk = pinOf('clk_i'), rst = pinOf('rst_ni');
          if (!clk || !rst) return { err: 'no-pins' };
          const cd = Object.keys(clk.spots)[0];
          const rd = Object.keys(rst.spots)[0];
          rst.spots[rd] = { edge: clk.spots[cd].edge,
                            pos: clk.spots[cd].pos };
          localStorage.setItem('hwda_session_r13heal',
                               JSON.stringify(s));
          return { ok: true };
        }""")
        heal_ok = False
        heal_detail = f"edit={edit}"
        if edit and edit.get("ok"):
            def knob_total4():
                return pg4.evaluate("""() => {
                  const svgs = [...document.querySelectorAll('svg')];
                  const svg = svgs.find(s => [...s.querySelectorAll('text')]
                    .some(t => t.getAttribute('font-size') === '12.5'));
                  return [...svg.querySelectorAll('circle')]
                    .filter(c => c.getAttribute('r') === '4.6').length;
                }""")
            n_before = knob_total4()
            pg4.reload()
            pg4.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg4)
            menu_click4("File")
            pg4.wait_for_timeout(500)
            menu_click4("Restore Session...")
            pg4.wait_for_timeout(600)
            dlg4 = pg4.locator('div[style*="z-index: 1000"]')
            dlg4.get_by_text("r13heal").first.click()
            pg4.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg4)
            kc = knob_for(pg4, "clk_i", block="id_stage_i")
            kr = knob_for(pg4, "rst_ni", block="id_stage_i")
            n_after = knob_total4()
            if kc and kr:
                dist = (abs(kr["y"] - kc["y"])
                        + abs(kr["x"] - kc["x"]))
                heal_ok = dist >= 18 and n_after == n_before
                heal_detail += (f" dist={dist:.0f} "
                                f"knobs {n_before}->{n_after}")
        ck.report("r13-coincident-knob-healed", heal_ok, heal_detail)

        # Round 15: a hidden ("deleted") wire must come back when
        # its IO is extended again; and a block must be deletable
        # from its right-click menu, wires going with it.
        pg5 = b.new_page(viewport={"width": 1600, "height": 950})
        harness2.connect(pg5, port=PORT)
        harness2.load_kdb(pg5, "cva6")
        pg5.wait_for_timeout(1500)
        dismiss_stray_dialogs(pg5)
        if pg5.locator('span[title="work@cva6.id_stage_i"]').count() == 0:
            pg5.locator('xpath=//span[@title="work@cva6"]/preceding-sibling::span[contains(@class,"tree-node-expand")]').first.click()
        pg5.wait_for_selector('span[title="work@cva6.id_stage_i"]',
                              timeout=8000)
        pg5.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg5.wait_for_timeout(600)
        pg5.locator('button[title="Add Diagram Tab"]').first.click()
        pg5.wait_for_timeout(1800)

        def wire_count5():
            return pg5.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('.wire-hit')].filter(h => {
                const f = h.getAttribute('data-from-block');
                const t = h.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              }).length;
            }""")

        def hit_mid5():
            return pg5.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = [...svg.querySelectorAll('.wire-hit')].find(h => {
                const f = h.getAttribute('data-from-block');
                const t = h.getAttribute('data-to-block');
                return (f === '216' && t === '218')
                  || (f === '218' && t === '216');
              });
              if (!hit) return null;
              const g = svg.querySelector('g');
              const m = /translate\(([-\d.]+)[ ,]+([-\d.]+)\)\s*scale\(([-\d.]+)\)/
                .exec(g.getAttribute('transform') || '');
              const sr = svg.getBoundingClientRect();
              const p = hit.getPointAtLength(hit.getTotalLength() / 2);
              return { x: sr.left + parseFloat(m[1]) + p.x * parseFloat(m[3]),
                       y: sr.top + parseFloat(m[2]) + p.y * parseFloat(m[3]) };
            }""")

        kk5 = knob_for(pg5, "clk_i", block="id_stage_i")
        pg5.mouse.click(kk5["x"], kk5["y"])
        pg5.wait_for_timeout(900)
        pg5.locator('.extend-menu-btn[data-side="inner"][data-module="218"]').click()
        pg5.wait_for_timeout(1200)
        n_drawn = wire_count5()
        hm5 = hit_mid5()
        if hm5:
            pg5.mouse.click(hm5["x"], hm5["y"])
            pg5.wait_for_timeout(400)
            pg5.keyboard.press("Delete")
            pg5.wait_for_timeout(600)
        n_hidden = wire_count5()
        kk5 = knob_for(pg5, "clk_i", block="id_stage_i")
        pg5.mouse.click(kk5["x"], kk5["y"])
        pg5.wait_for_timeout(900)
        btn5 = pg5.locator('.extend-menu-btn[data-side="inner"][data-module="218"]')
        if btn5.count():
            btn5.first.click()
            pg5.wait_for_timeout(1200)
        n_back = wire_count5()
        ck.report("r15-hidden-wire-reextend",
                  n_drawn == 1 and n_hidden == 0 and n_back == 1,
                  f"drawn={n_drawn} hidden={n_hidden} back={n_back}")

        grab5 = pg5.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .find(x => x.getAttribute('font-size') === '12.5'
              && x.textContent === 'i_cvxif_compressed_if_driver_i');
          if (!t) return null;
          const tr = t.getBoundingClientRect();
          const cx = tr.left + tr.width / 2, cy = tr.top + tr.height / 2;
          let el = null, bb = null;
          for (const r of svg.querySelectorAll('rect')) {
            const b = r.getBoundingClientRect();
            if (cx >= b.left && cx <= b.right && cy >= b.top
                && cy <= b.bottom && b.width > 100
                && (!bb || b.width * b.height < bb.width * bb.height)) {
              el = r; bb = b;
            }
          }
          if (!el) return null;
          for (let gy = 1; gy < 12; gy++) {
            for (let gx = 1; gx < 12; gx++) {
              const x = bb.left + (gx + 0.5) * bb.width / 12;
              const y = bb.top + (gy + 0.5) * bb.height / 12;
              if (document.elementFromPoint(x, y) === el) return { x, y };
            }
          }
          return null;
        }""")
        del_ok = False
        del_detail = f"grab={grab5}"
        if grab5:
            pg5.mouse.click(grab5["x"], grab5["y"], button="right")
            pg5.wait_for_selector('.style-menu', timeout=5000)
            pg5.locator('.style-delete-block-btn').click()
            pg5.wait_for_timeout(700)
            t5 = titles(pg5)
            del_ok = ("i_cvxif_compressed_if_driver_i" not in t5
                      and "id_stage_i" in t5 and wire_count5() == 0)
            del_detail = f"titles={t5} wires={wire_count5()}"
        ck.report("r15-block-delete-menu", del_ok, del_detail)

        # Round 16 (ruling b): multiple diagram tabs — every
        # "Add Diagram Tab" click opens a NEW tab seeded from the
        # current selection; duplicates allowed; tabs independent.
        def tab_labels5():
            return pg5.evaluate("""() =>
              [...document.querySelectorAll('.tab-button .tab-label')]
                .map(e => (e.textContent || '').trim())""")

        def click_tab5(label, nth=0):
            return pg5.evaluate("""([label, nth]) => {
              const btns = [...document.querySelectorAll('.tab-button')]
                .filter(b => {
                  const l = b.querySelector('.tab-label');
                  return l && (l.textContent || '').trim() === label;
                });
              if (nth >= btns.length) return false;
              btns[nth].click();
              return true;
            }""", [label, nth])

        labs0 = tab_labels5()
        pg5.locator('span[title="work@cva6.i_frontend"]').first.click()
        pg5.wait_for_timeout(600)
        pg5.locator('button[title="Add Diagram Tab"]').first.click()
        pg5.wait_for_timeout(2500)
        labs1 = tab_labels5()
        t_front = titles(pg5)
        back1 = click_tab5("id_stage_i")
        pg5.wait_for_timeout(900)
        t_seed = titles(pg5)
        back2 = click_tab5("i_frontend")
        pg5.wait_for_timeout(900)
        t_front2 = titles(pg5)
        # Duplicate seed: i_frontend is still selected; another
        # click opens a second i_frontend tab (ruling b).
        pg5.locator('button[title="Add Diagram Tab"]').first.click()
        pg5.wait_for_timeout(2500)
        labs2 = tab_labels5()
        dup = (labs2 or []).count("i_frontend") == 2
        # Close the duplicate via its tab-close x.
        pg5.evaluate("""() => {
          const btns = [...document.querySelectorAll('.tab-button')]
            .filter(b => {
              const l = b.querySelector('.tab-label');
              return l && (l.textContent || '').trim() === 'i_frontend';
            });
          const c = btns[btns.length - 1].querySelector('.tab-close');
          if (c) c.click();
        }""")
        pg5.wait_for_timeout(700)
        labs3 = tab_labels5()
        multi_ok = bool(
            labs0 is not None and "id_stage_i" in labs0
            and labs1 is not None and "i_frontend" in labs1
            and "id_stage_i" in labs1
            and t_front == ["i_frontend"]
            and back1 and "id_stage_i" in (t_seed or [])
            and back2 and t_front2 == ["i_frontend"]
            and dup
            and (labs3 or []).count("i_frontend") == 1)
        ck.report("r16-multiple-diagram-tabs", multi_ok,
                  f"labs0={labs0} labs1={labs1} front={t_front} "
                  f"seed={t_seed} front2={t_front2} labs2={labs2} "
                  f"labs3={labs3}")

        # Round 17 (issue 2): on c910, a diagram tab's wires must be
        # back almost immediately after switching to it — the
        # connection cache is shared across tabs now (pre-fix the
        # old tab sat blank ~2.7 s while its private cache
        # c910 is served by the same isolated local server; keeping both
        # fixtures loaded preserves the connection-cache test without a restart.
        pg6 = b.new_page(viewport={"width": 1600, "height": 950})
        pg6.on("console",
               lambda m: ck.log.write(f"[pg6 {m.type}] {m.text}\n"))
        harness2.connect(pg6, port=PORT)
        harness2.load_kdb(pg6, "c910")
        pg6.wait_for_timeout(2000)
        dismiss_stray_dialogs(pg6)

        def wires6():
            return pg6.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return -1;
              return svg.querySelectorAll('.wire-hit').length;
            }""")

        tab_ok, tab_detail = False, ""
        pg6.locator('span[title="work@openC910.x_ct_top_0"]').first.click()
        pg6.wait_for_timeout(500)
        pg6.locator('button[title="Add Diagram Tab"]').first.click()
        pg6.wait_for_timeout(2500)
        kk6 = knob_for(pg6, "biu_pad_", exact=False)
        if kk6:
            pg6.mouse.click(kk6["x"], kk6["y"])
            pg6.wait_for_selector('.extend-menu', timeout=10000)
            pg6.locator('.extend-menu-btn[data-side="inner"]'
                        '[data-module="7208"]').click()
            n0 = -1
            for _ in range(100):
                n0 = wires6()
                if n0 >= 1:
                    break
                pg6.wait_for_timeout(200)
            pg6.locator('span[title="work@openC910"]').first.click()
            pg6.wait_for_timeout(500)
            pg6.locator('button[title="Add Diagram Tab"]').first.click()
            pg6.wait_for_timeout(2000)
            t0 = time.time()
            pg6.evaluate("""() => {
              const btns = [...document.querySelectorAll('.tab-button')]
                .filter(x => {
                  const l = x.querySelector('.tab-label');
                  return l && (l.textContent || '').trim()
                    === 'x_ct_top_0';
                });
              if (btns.length) btns[0].click();
            }""")
            back_s = None
            for _ in range(150):
                if wires6() >= 1:
                    back_s = time.time() - t0
                    break
                pg6.wait_for_timeout(50)
            tab_ok = bool(n0 >= 1 and back_s is not None
                          and back_s < 1.2)
            tab_detail = (f"tab1 wires={n0} switch-back="
                          f"{back_s if back_s is None else round(back_s, 2)}s")
        else:
            tab_detail = "biu_pad_ knob not found on the c910 seed"
        ck.report("r17-c910-tab-switch-wires", tab_ok, tab_detail)

        # Round 18 (ruled (a)): knob drags move the wire's
        # segments. Fresh page on cva6, seed id_stage_i, extend
        # clk_i inward, materialize a 3-knob route on the channel.
        pg7 = b.new_page(viewport={"width": 1600, "height": 950})
        pg7.on("console",
               lambda m: ck.log.write(f"[pg7 {m.type}] {m.text}\n"))
        harness2.connect(pg7, port=PORT)
        harness2.load_kdb(pg7, "cva6")
        pg7.wait_for_timeout(1500)
        dismiss_stray_dialogs(pg7)

        def handles7():
            return pg7.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return [];
              return [...svg.querySelectorAll('.route-point')].map(e => {
                const r = e.getBoundingClientRect();
                return { x: r.left + r.width / 2,
                         y: r.top + r.height / 2,
                         i: +(e.getAttribute('data-point-index') || 0) };
              }).sort((a, b) => a.i - b.i);
            }""")

        def wire_pts7():
            return pg7.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return [];
              const hit = svg.querySelector('.wire-hit');
              if (!hit) return [];
              const g = svg.querySelector('g');
              const m = /translate\\(([\\-\\d.]+),([\\-\\d.]+)\\) scale\\(([\\-\\d.]+)\\)/
                .exec(g.getAttribute('transform'));
              const sr = svg.getBoundingClientRect();
              const nums = (hit.getAttribute('d').match(/[\\-\\d.]+/g) || []).map(Number);
              const pts = [];
              for (let i = 0; i + 1 < nums.length; i += 2) {
                pts.push({ x: nums[i], y: nums[i + 1] });
              }
              return pts.map(pt => ({
                x: sr.left + (+m[1]) + pt.x * (+m[3]),
                y: sr.top + (+m[2]) + pt.y * (+m[3]) }));
            }""")

        pg7.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg7.wait_for_timeout(500)
        pg7.locator('button[title="Add Diagram Tab"]').first.click()
        pg7.wait_for_timeout(2500)
        kk7 = knob_for(pg7, "clk_i")
        if kk7:
            pg7.mouse.click(kk7["x"], kk7["y"])
            pg7.wait_for_selector('.extend-menu', timeout=10000)
            pg7.locator('.extend-menu-btn[data-side="inner"]'
                        '[data-module="218"]').click()
            pg7.wait_for_timeout(1500)
        # Re-base (Q7, 2026-12-21): the round-18/20 cases
        # edit a classic 3-knob route.
        # Clear the wire's creation stub route first (Reset
        # route, the product's own gesture; a re-route carries
        # no stub), restoring the plain route the construction
        # below was built on. The menu is opened by dispatching
        # on the wire's element (page 1's route-reset pattern).
        pg7.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const hit = svg && svg.querySelector('.wire-hit');
          if (!hit) return false;
          const r = hit.getBoundingClientRect();
          hit.dispatchEvent(new MouseEvent('contextmenu',
            { bubbles: true, cancelable: true,
              clientX: r.left + r.width / 2,
              clientY: r.top + r.height / 2 }));
          return true;
        }""")
        try:
            pg7.wait_for_selector('.style-reset-route-btn',
                                   timeout=3000)
            pg7.locator('.style-reset-route-btn').click()
            pg7.wait_for_timeout(500)
        except Exception:
            _bd = pg7.locator('.style-menu-backdrop')
            if _bd.count():
                _bd.first.click()
            pg7.wait_for_timeout(300)

        gp7 = grabbable3(pg7, 1)
        if gp7:
            pg7.mouse.dblclick(gp7["x"], gp7["y"])
            pg7.wait_for_timeout(700)
        H0 = handles7()
        # Round 27: the double-click adds two knobs now; the
        # round-18/20 cases below are built on the classic
        # 3-knob route, so delete one added knob (collinear —
        # deletable under round 26) to restore it.
        if len(H0) == 4:
            pg7.mouse.dblclick(H0[2]["x"], H0[2]["y"])
            pg7.wait_for_timeout(600)
            H0 = handles7()

        def drag_handle7(idx, dx, dy):
            h = handles7()
            if len(h) <= idx:
                return False
            x0, y0 = h[idx]["x"], h[idx]["y"]
            pg7.mouse.move(x0, y0)
            pg7.mouse.down()
            steps = 8
            for s in range(1, steps + 1):
                pg7.mouse.move(x0 + dx * s / steps, y0 + dy * s / steps)
                pg7.wait_for_timeout(30)
            pg7.mouse.up()
            pg7.wait_for_timeout(500)
            return True

        # Case A: drag the middle knob diagonally. It takes the
        # full delta; both neighbours (vertical segments) take
        # only the x transfer; no vertex appears between the
        # stored knobs.
        comp_ok, comp_detail = False, f"H0={len(H0)}"
        if len(H0) == 3 and drag_handle7(1, 35, 30):
            H1 = handles7()
            V1 = wire_pts7()
            if len(H1) == 3:
                d = [(H1[i]["x"] - H0[i]["x"], H1[i]["y"] - H0[i]["y"])
                     for i in range(3)]
                idxs = []
                for h in H1:
                    best, bi = 1e9, -1
                    for vi, v in enumerate(V1):
                        dd = abs(v["x"] - h["x"]) + abs(v["y"] - h["y"])
                        if dd < best:
                            best, bi = dd, vi
                    idxs.append(bi if best <= 5 else -1)
                between = []
                if min(idxs) >= 0 and idxs[0] < idxs[1] < idxs[2]:
                    between = V1[idxs[0] + 1:idxs[2]]
                comp_ok = bool(
                    abs(d[1][0] - 35) <= 7 and abs(d[1][1] - 30) <= 7
                    and abs(d[0][0] - 35) <= 7 and abs(d[0][1]) <= 7
                    and abs(d[2][0] - 35) <= 7 and abs(d[2][1]) <= 7
                    and len(between) == 1)
                comp_detail = f"d={[(round(a), round(b)) for a, b in d]} idxs={idxs} between={len(between)}"
        ck.report("r18-knob-drag-composes", comp_ok, comp_detail)

        # Case B (round 20): drag the end knob diagonally — its
        # pin leg is straight (the knob shares the child pin's
        # row), so the leg declines the y component; the knob
        # moves in x only and the chain transfers x.
        H1 = handles7()
        end_ok, end_detail = False, ""
        if len(H1) == 3 and drag_handle7(2, 30, 20):
            H2 = handles7()
            if len(H2) == 3:
                d = [(H2[i]["x"] - H1[i]["x"], H2[i]["y"] - H1[i]["y"])
                     for i in range(3)]
                end_ok = bool(
                    abs(d[2][0] - 30) <= 7 and abs(d[2][1]) <= 3
                    and abs(d[1][0] - 30) <= 7 and abs(d[1][1]) <= 3
                    and abs(d[0][0] - 30) <= 7 and abs(d[0][1]) <= 3)
                end_detail = f"d={[(round(a), round(b)) for a, b in d]}"
        ck.report("r20-end-knob-leg-vote", end_ok, end_detail)

        # Case C: park knob 0 exactly on the seed's clk_i IO node
        # (the wire's first vertex), deselect the wire, then grab
        # the spot — the control knob must be picked, not the IO.
        pick_ok, pick_detail = False, ""
        V = wire_pts7()
        H2 = handles7()
        if V and len(H2) == 3:
            tgt = V[0]
            drag_handle7(0, tgt["x"] - H2[0]["x"], tgt["y"] - H2[0]["y"])
            H3 = handles7()
            parked = (len(H3) == 3
                      and abs(H3[0]["x"] - tgt["x"]) <= 5
                      and abs(H3[0]["y"] - tgt["y"]) <= 5)
            pg7.mouse.click(1500, 150)
            pg7.wait_for_timeout(500)
            deselected = len(handles7()) == 0
            pg7.mouse.move(tgt["x"], tgt["y"])
            pg7.mouse.down()
            for s in range(1, 7):
                pg7.mouse.move(tgt["x"] + 25 * s / 6, tgt["y"])
                pg7.wait_for_timeout(30)
            pg7.mouse.up()
            pg7.wait_for_timeout(500)
            H4 = handles7()
            pin_still = pg7.evaluate("""(t) => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(x => x.getAttribute('font-size') === '12.5'));
              if (!svg) return false;
              return [...svg.querySelectorAll('circle')].some(c => {
                if (c.getAttribute('r') !== '4.6') return false;
                const r = c.getBoundingClientRect();
                return Math.abs(r.left + r.width / 2 - t.x) <= 2.5
                    && Math.abs(r.top + r.height / 2 - t.y) <= 2.5;
              });
            }""", tgt)
            pick_ok = bool(parked and deselected and len(H4) == 3
                           and abs(H4[0]["x"] - tgt["x"] - 25) <= 7
                           and abs(H4[0]["y"] - tgt["y"]) <= 7
                           and pin_still)
            pick_detail = (f"parked={parked} desel={deselected} "
                           f"H4={len(H4)} pinStill={pin_still}")
        ck.report("r18-knob-over-io-picked-first", pick_ok, pick_detail)

        # Round 19 (ruled (a)): the AND allow-check. pg8: a
        # segment slide propagates through the whole route; a
        # diagonal stored segment (synthesized by editing the
        # saved session, as a legacy route would carry one)
        # drops the component that would deform it.
        pg8 = b.new_page(viewport={"width": 1600, "height": 950})
        pg8.on("console",
               lambda m: ck.log.write(f"[pg8 {m.type}] {m.text}\n"))
        harness2.connect(pg8, port=PORT)
        harness2.load_kdb(pg8, "cva6")
        pg8.wait_for_timeout(1500)
        dismiss_stray_dialogs(pg8)

        def handles8(page):
            return page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              if (!svg) return [];
              return [...svg.querySelectorAll('.route-point')].map(e => {
                const r = e.getBoundingClientRect();
                return { x: r.left + r.width / 2,
                         y: r.top + r.height / 2,
                         i: +(e.getAttribute('data-point-index') || 0) };
              }).sort((a, b) => a.i - b.i);
            }""")

        def drag_handle8(page, idx, dx, dy):
            h = handles8(page)
            if len(h) <= idx:
                return False
            x0, y0 = h[idx]["x"], h[idx]["y"]
            page.mouse.move(x0, y0)
            page.mouse.down()
            for s in range(1, 9):
                page.mouse.move(x0 + dx * s / 8, y0 + dy * s / 8)
                page.wait_for_timeout(30)
            page.mouse.up()
            page.wait_for_timeout(500)
            return True

        def seed_extend8(page):
            page.locator('span[title="work@cva6.id_stage_i"]').first.click()
            page.wait_for_timeout(500)
            page.locator('button[title="Add Diagram Tab"]').first.click()
            page.wait_for_timeout(2500)
            kk = knob_for(page, "clk_i")
            if kk:
                page.mouse.click(kk["x"], kk["y"])
                page.wait_for_selector('.extend-menu', timeout=10000)
                page.locator('.extend-menu-btn[data-side="inner"]'
                             '[data-module="218"]').click()
                page.wait_for_timeout(1500)
            # Re-base (Q7, 2026-12-21): the pg8/pg9
            # cases edit a classic 3-knob route.
            # Clear the wire's creation stub route first (Reset
            # route, the product's own gesture; a re-route carries
            # no stub), restoring the plain route the construction
            # below was built on. The menu is opened by dispatching
            # on the wire's element (page 1's route-reset pattern).
            page.evaluate("""() => {
              const svgs = [...document.querySelectorAll('svg')];
              const svg = svgs.find(s => [...s.querySelectorAll('text')]
                .some(t => t.getAttribute('font-size') === '12.5'));
              const hit = svg && svg.querySelector('.wire-hit');
              if (!hit) return false;
              const r = hit.getBoundingClientRect();
              hit.dispatchEvent(new MouseEvent('contextmenu',
                { bubbles: true, cancelable: true,
                  clientX: r.left + r.width / 2,
                  clientY: r.top + r.height / 2 }));
              return true;
            }""")
            try:
                page.wait_for_selector('.style-reset-route-btn',
                                       timeout=3000)
                page.locator('.style-reset-route-btn').click()
                page.wait_for_timeout(500)
            except Exception:
                _bd = page.locator('.style-menu-backdrop')
                if _bd.count():
                    _bd.first.click()
                page.wait_for_timeout(300)

            gp = grabbable3(page, 1)
            if gp:
                page.mouse.dblclick(gp["x"], gp["y"])
                page.wait_for_timeout(700)
            # Round 27: two knobs are added now; the pg8/pg9
            # cases are built on 3-knob routes, so delete one
            # added knob (collinear, round 26) to restore them.
            h8n = handles8(page)
            if len(h8n) == 4:
                page.mouse.dblclick(h8n[2]["x"], h8n[2]["y"])
                page.wait_for_timeout(600)

        seed_extend8(pg8)
        # Lengthen the route so segment midpoints are grabbable:
        # P2 down 50, then P1 down 40 (monotonic, well spaced).
        drag_handle8(pg8, 2, 0, 50)
        drag_handle8(pg8, 1, 0, 40)
        HA = handles8(pg8)
        slide_ok, slide_detail = False, f"HA={len(HA)}"
        if len(HA) == 3:
            mx = HA[0]["x"]
            my = HA[0]["y"] + 0.35 * (HA[1]["y"] - HA[0]["y"])
            pg8.mouse.move(mx, my)
            pg8.mouse.down()
            for s in range(1, 9):
                pg8.mouse.move(mx + 30 * s / 8, my)
                pg8.wait_for_timeout(30)
            pg8.mouse.up()
            pg8.wait_for_timeout(500)
            HB = handles8(pg8)
            if len(HB) == 3:
                dd = [HB[i]["x"] - HA[i]["x"] for i in range(3)]
                slide_ok = all(abs(v - 30) <= 7 for v in dd)
                slide_detail = f"dx={[round(v) for v in dd]}"
        ck.report("r19-seg-slide-propagates", slide_ok, slide_detail)

        # Round 20: the pin leg votes. This route's seed-side
        # leg is straight (pin and first knob share a row): a
        # vertical drag of the end knob is declined by the leg
        # even though the inner segment would extend; a
        # horizontal drag is allowed and the route slides.
        HR0 = handles8(pg8)
        pin_ok, pin_detail = False, f"HR={len(HR0)}"
        if len(HR0) == 3 and drag_handle8(pg8, 0, 0, 25):
            HR1 = handles8(pg8)
            still = (len(HR1) == 3 and all(
                abs(HR1[i]["x"] - HR0[i]["x"]) <= 3
                and abs(HR1[i]["y"] - HR0[i]["y"]) <= 3
                for i in range(3)))
            if drag_handle8(pg8, 0, 25, 0):
                HR2 = handles8(pg8)
                if len(HR2) == 3:
                    dxs = [round(HR2[i]["x"] - HR0[i]["x"]) for i in range(3)]
                    dys = [round(HR2[i]["y"] - HR0[i]["y"]) for i in range(3)]
                    pin_ok = bool(still
                                  and all(abs(v - 25) <= 7 for v in dxs)
                                  and all(abs(v) <= 3 for v in dys))
                    pin_detail = f"still={still} dx={dxs} dy={dys}"
        ck.report("r20-pin-leg-restricts-end-knob", pin_ok, pin_detail)

        def menu_click8(text):
            return pg8.evaluate("""(text) => {
              const els = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && (e.innerText || '').trim() === text);
              if (!els.length) return false;
              els[0].click();
              return true;
            }""", text)

        def save_edit_restore8(name, edit_js):
            menu_click8("File")
            pg8.wait_for_timeout(400)
            menu_click8("Save Session...")
            pg8.wait_for_timeout(500)
            dlg = pg8.locator('div[style*="z-index: 1000"]')
            dlg.locator('input').last.fill(name)
            dlg.get_by_role("button", name="Save", exact=True).first.click()
            pg8.wait_for_timeout(800)
            ed = pg8.evaluate(edit_js, name)
            if not (ed and ed.get("ok")):
                return ed
            pg8.reload()
            pg8.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg8)
            menu_click8("File")
            pg8.wait_for_timeout(500)
            menu_click8("Restore Session...")
            pg8.wait_for_timeout(600)
            dlg = pg8.locator('div[style*="z-index: 1000"]')
            dlg.get_by_text(name).first.click()
            pg8.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg8)
            return ed

        EDIT_DIAG = """(name) => {
          const raw = localStorage.getItem('hwda_session_' + name);
          if (!raw) return { err: 'no-session' };
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          const routes = d.wireRoutes || {};
          const pts = routes['13790:13886'];
          if (!pts || pts.length !== 3) return { err: 'no-route' };
          pts[2] = { x: pts[1].x + 25, y: pts[1].y + 13 };
          localStorage.setItem('hwda_session_' + name,
                               JSON.stringify(s));
          return { ok: true };
        }"""
        ed = save_edit_restore8("r19diag", EDIT_DIAG)
        diag_ok, diag_detail = False, f"edit={ed}"
        gp8 = grabbable3(pg8, None)
        if gp8:
            pg8.mouse.click(gp8["x"], gp8["y"])
            pg8.wait_for_timeout(400)
        HD0 = handles8(pg8)
        if len(HD0) == 3 and drag_handle8(pg8, 0, 30, 0):
            HD1 = handles8(pg8)
            if len(HD1) == 3:
                d0 = (HD1[0]["x"] - HD0[0]["x"], HD1[0]["y"] - HD0[0]["y"])
                d1 = (HD1[1]["x"] - HD0[1]["x"], HD1[1]["y"] - HD0[1]["y"])
                d2 = (HD1[2]["x"] - HD0[2]["x"], HD1[2]["y"] - HD0[2]["y"])
                part1 = (abs(d0[0]) <= 3 and abs(d0[1]) <= 3
                         and abs(d1[0]) <= 3 and abs(d1[1]) <= 3
                         and abs(d2[0]) <= 3 and abs(d2[1]) <= 3)
                drag_handle8(pg8, 2, 20, 0)
                HD2 = handles8(pg8)
                part2 = (len(HD2) == 3
                         and abs(HD2[2]["x"] - HD1[2]["x"]) <= 3
                         and abs(HD2[2]["y"] - HD1[2]["y"]) <= 3)
                diag_ok = bool(part1 and part2)
                diag_detail = (f"d0={d0} d1={d1} d2={d2} "
                               f"frozen={part2}")
        ck.report("r19-diagonal-restricts-knob", diag_ok, diag_detail)

        # pg9: a stacked (coincident) knob exits single-axis only.
        pg9 = b.new_page(viewport={"width": 1600, "height": 950})
        pg9.on("console",
               lambda m: ck.log.write(f"[pg9 {m.type}] {m.text}\n"))
        harness2.connect(pg9, port=PORT)
        harness2.load_kdb(pg9, "cva6")
        pg9.wait_for_timeout(1500)
        dismiss_stray_dialogs(pg9)
        seed_extend8(pg9)

        def menu_click9(text):
            return pg9.evaluate("""(text) => {
              const els = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && (e.innerText || '').trim() === text);
              if (!els.length) return false;
              els[0].click();
              return true;
            }""", text)

        menu_click9("File")
        pg9.wait_for_timeout(400)
        menu_click9("Save Session...")
        pg9.wait_for_timeout(500)
        dlg9 = pg9.locator('div[style*="z-index: 1000"]')
        dlg9.locator('input').last.fill("r19stack")
        dlg9.get_by_role("button", name="Save", exact=True).first.click()
        pg9.wait_for_timeout(800)
        ed9 = pg9.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_r19stack');
          if (!raw) return { err: 'no-session' };
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          const routes = d.wireRoutes || {};
          const pts = routes['13790:13886'];
          if (!pts || pts.length !== 3) return { err: 'no-route' };
          pts[1] = { x: pts[0].x, y: pts[0].y };
          localStorage.setItem('hwda_session_r19stack',
                               JSON.stringify(s));
          return { ok: true };
        }""")
        stack_ok, stack_detail = False, f"edit={ed9}"
        if ed9 and ed9.get("ok"):
            pg9.reload()
            pg9.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg9)
            menu_click9("File")
            pg9.wait_for_timeout(500)
            menu_click9("Restore Session...")
            pg9.wait_for_timeout(600)
            dlg9 = pg9.locator('div[style*="z-index: 1000"]')
            dlg9.get_by_text("r19stack").first.click()
            pg9.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg9)
            gp9 = grabbable3(pg9, None)
            if gp9:
                pg9.mouse.click(gp9["x"], gp9["y"])
                pg9.wait_for_timeout(400)
            HS0 = handles8(pg9)
            if len(HS0) == 3:
                x0, y0 = HS0[1]["x"], HS0[1]["y"]
                pg9.mouse.move(x0, y0)
                pg9.mouse.down()
                for s in range(1, 9):
                    pg9.mouse.move(x0 + 30 * s / 8, y0 + 12 * s / 8)
                    pg9.wait_for_timeout(30)
                pg9.mouse.up()
                pg9.wait_for_timeout(500)
                HS1 = handles8(pg9)
                if len(HS1) == 3:
                    e0 = (HS1[0]["x"] - HS0[0]["x"], HS1[0]["y"] - HS0[0]["y"])
                    e1 = (HS1[1]["x"] - HS0[1]["x"], HS1[1]["y"] - HS0[1]["y"])
                    e2 = (HS1[2]["x"] - HS0[2]["x"], HS1[2]["y"] - HS0[2]["y"])
                    # Round 25 supersedes round 19 here: the
                    # zero-length segment no longer votes, so
                    # the stacked knob exits (+30,+12) in full
                    # (leaving a diagonal segment behind).
                    stack_ok = bool(
                        abs(e1[0] - 30) <= 7 and abs(e1[1] - 12) <= 3
                        and abs(e0[0]) <= 3 and abs(e0[1]) <= 3
                        and abs(e2[0] - 30) <= 7 and abs(e2[1]) <= 3)
                    stack_detail = f"e0={e0} e1={e1} e2={e2}"
        ck.report("r25-stacked-knob-full-exit", stack_ok, stack_detail)

        # Round 20, positive control: edit pg9's saved route so
        # the far pin leg is a true L (last knob off the child
        # pin's row) — the end knob then moves diagonally, the
        # chain transferring x to the other knobs.
        menu_click9("File")
        pg9.wait_for_timeout(400)
        menu_click9("Save Session...")
        pg9.wait_for_timeout(500)
        dlg9 = pg9.locator('div[style*="z-index: 1000"]')
        dlg9.locator('input').last.fill("r20lleg")
        dlg9.get_by_role("button", name="Save", exact=True).first.click()
        pg9.wait_for_timeout(800)
        edl = pg9.evaluate("""() => {
          const raw = localStorage.getItem('hwda_session_r20lleg');
          if (!raw) return { err: 'no-session' };
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram) || {};
          // Round 25: source the route from the pristine
          // r19stack session — pg9's current route now carries
          // the diagonal segment the full-exit drag leaves
          // behind, whose vote would (correctly) eat the x
          // component this case is about.
          const rawStack = localStorage.getItem('hwda_session_r19stack');
          if (!rawStack) return { err: 'no-stack-session' };
          const ss = JSON.parse(rawStack);
          const sd = (ss.diagrams && ss.diagrams.length
            ? ss.diagrams[0].state : ss.diagram) || {};
          const pts = ((sd.wireRoutes || {})['13790:13886'] || [])
            .map(p => ({ x: p.x, y: p.y }));
          if (pts.length !== 3) return { err: 'no-route' };
          pts[2] = { x: pts[2].x, y: pts[2].y + 26 };
          d.wireRoutes = d.wireRoutes || {};
          d.wireRoutes['13790:13886'] = pts;
          localStorage.setItem('hwda_session_r20lleg',
                               JSON.stringify(s));
          return { ok: true };
        }""")
        lleg_ok, lleg_detail = False, f"edit={edl}"
        if edl and edl.get("ok"):
            pg9.reload()
            pg9.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg9)
            menu_click9("File")
            pg9.wait_for_timeout(500)
            menu_click9("Restore Session...")
            pg9.wait_for_timeout(600)
            dlg9 = pg9.locator('div[style*="z-index: 1000"]')
            dlg9.get_by_text("r20lleg").first.click()
            pg9.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg9)
            gp9 = grabbable3(pg9, None)
            if gp9:
                pg9.mouse.click(gp9["x"], gp9["y"])
                pg9.wait_for_timeout(400)
            HL0 = handles8(pg9)
            if len(HL0) == 3 and drag_handle8(pg9, 2, 15, 20):
                HL1 = handles8(pg9)
                if len(HL1) == 3:
                    f0 = (HL1[0]["x"] - HL0[0]["x"], HL1[0]["y"] - HL0[0]["y"])
                    f1 = (HL1[1]["x"] - HL0[1]["x"], HL1[1]["y"] - HL0[1]["y"])
                    f2 = (HL1[2]["x"] - HL0[2]["x"], HL1[2]["y"] - HL0[2]["y"])
                    lleg_ok = bool(
                        abs(f2[0] - 15) <= 7 and abs(f2[1] - 20) <= 7
                        and abs(f1[0] - 15) <= 7 and abs(f1[1]) <= 3
                        and abs(f0[0]) <= 3 and abs(f0[1]) <= 3)
                    lleg_detail = f"f0={f0} f1={f1} f2={f2}"
        ck.report("r20-l-leg-end-knob-free", lleg_ok, lleg_detail)

        # ---- Round 21: a parent drag translates its internal
        # wires by the block's exact delta (ruling a). pg10.
        pg10 = b.new_page()
        harness2.connect(pg10, port=PORT)
        harness2.load_kdb(pg10, "cva6")
        pg10.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg10)

        def handles10():
            return pg10.evaluate("""() => {
              return [...document.querySelectorAll('.route-point')]
                .map(e => {
                  const r = e.getBoundingClientRect();
                  return { x: r.left + r.width / 2,
                           y: r.top + r.height / 2,
                           i: +(e.getAttribute('data-point-index') || 0) };
                }).sort((a, b2) => a.i - b2.i);
            }""")

        pg10.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg10.wait_for_timeout(500)
        pg10.locator('button[title="Add Diagram Tab"]').first.click()
        pg10.wait_for_timeout(2500)
        kk = knob_for(pg10, "clk_i")
        pg10.mouse.click(kk["x"], kk["y"])
        pg10.wait_for_selector('.extend-menu', timeout=10000)
        pg10.locator('.extend-menu-btn[data-side="inner"]'
                     '[data-module="218"]').click()
        pg10.wait_for_timeout(1500)
        gp = grabbable3(pg10, 1)
        if gp:
            pg10.mouse.click(gp["x"], gp["y"])
            pg10.wait_for_timeout(300)
            pg10.mouse.dblclick(gp["x"], gp["y"])
            pg10.wait_for_timeout(600)
        H = handles10()
        if len(H) >= 3:
            # Offset the route into a non-trivial shape first.
            pg10.mouse.move(H[1]["x"], H[1]["y"])
            pg10.mouse.down()
            for s in range(1, 7):
                pg10.mouse.move(H[1]["x"] + 30 * s / 6,
                                H[1]["y"] + 24 * s / 6)
                pg10.wait_for_timeout(25)
            pg10.mouse.up()
            pg10.wait_for_timeout(400)
        H0 = handles10()
        pr0 = block_rect(pg10, "id_stage_i")
        gx, gy = pr0["right"] - 30, pr0["top"] + 20
        pg10.mouse.move(gx, gy)
        pg10.mouse.down()
        for s in range(1, 9):
            pg10.mouse.move(gx + 45 * s / 8, gy + 30 * s / 8)
            pg10.wait_for_timeout(30)
        pg10.mouse.up()
        pg10.wait_for_timeout(600)
        pr1 = block_rect(pg10, "id_stage_i")
        bdx = pr1["left"] - pr0["left"]
        bdy = pr1["top"] - pr0["top"]
        gp = grabbable3(pg10, None)
        if gp:
            pg10.mouse.click(gp["x"], gp["y"])
            pg10.wait_for_timeout(400)
        H1 = handles10()
        rigid = (len(H0) == len(H1) and len(H0) >= 2
                 and abs(bdx) > 20 and abs(bdy) > 10)
        if rigid:
            for a, c in zip(H0, H1):
                if (abs((c["x"] - a["x"]) - bdx) > 3
                        or abs((c["y"] - a["y"]) - bdy) > 3):
                    rigid = False
        ck.report("r21-parent-drag-internal-rigid", rigid,
                  f"block delta=({bdx:.0f},{bdy:.0f}), "
                  f"knobs {len(H0)}->{len(H1)}, "
                  f"deltas={[(round(c['x'] - a['x']), round(c['y'] - a['y'])) for a, c in zip(H0, H1)]}")

        # ---- Round 22: companion knob survives a clamp drag;
        # the diagram is not text-selectable. pg11.
        pg11 = b.new_page()
        harness2.connect(pg11, port=PORT)
        harness2.load_kdb(pg11, "cva6")
        pg11.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg11)

        def bus_knobs11():
            return pg11.evaluate("""() => {
              const t = [...document.querySelectorAll('text')]
                .find(x => (x.textContent || '').startsWith('compressed_'));
              if (!t) return [];
              const g = t.closest('g');
              return [...g.querySelectorAll('circle')].map(c => {
                const r = c.getBoundingClientRect();
                return { x: r.left + r.width / 2,
                         y: r.top + r.height / 2 };
              });
            }""")

        pg11.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg11.wait_for_timeout(500)
        pg11.locator('button[title="Add Diagram Tab"]').first.click()
        pg11.wait_for_timeout(2500)
        kb0 = bus_knobs11()
        kk = knob_for(pg11, "compressed_", exact=False)
        pg11.mouse.move(kk["x"], kk["y"])
        pg11.mouse.down()
        for s in range(1, 11):
            pg11.mouse.move(kk["x"] + 20 * s / 10,
                            kk["y"] - 170 * s / 10)
            pg11.wait_for_timeout(30)
        pg11.mouse.up()
        pg11.wait_for_timeout(600)
        kb1 = bus_knobs11()
        sep = -1
        if len(kb1) == 2:
            sep = ((kb1[0]["x"] - kb1[1]["x"]) ** 2
                   + (kb1[0]["y"] - kb1[1]["y"]) ** 2) ** 0.5
        ck.report("r22-companion-survives-clamp",
                  len(kb0) == 2 and len(kb1) == 2 and sep >= 12,
                  f"knobs {len(kb0)}->{len(kb1)}, separation={sep:.1f}")

        sel_info = pg11.evaluate("""() => {
          const svg = [...document.querySelectorAll('svg')]
            .find(s => [...s.querySelectorAll('text')]
              .some(t => t.getAttribute('font-size') === '12.5'));
          const div = svg.closest('div[tabindex]');
          return { us: getComputedStyle(div).userSelect };
        }""")
        pr = block_rect(pg11, "id_stage_i")
        pg11.mouse.move(pr["left"] - 60, pr["top"] + 21)
        pg11.mouse.down()
        pg11.mouse.move(pr["left"] + 120, pr["top"] + 21, steps=8)
        pg11.mouse.up()
        pg11.wait_for_timeout(300)
        sel_text = pg11.evaluate("() => window.getSelection().toString()")
        ck.report("r22-diagram-not-selectable",
                  sel_info["us"] == "none" and sel_text == "",
                  f"userSelect={sel_info['us']}, selection={sel_text!r}")

        # ---- Page 12 (round 23, Thread A): companion spacing is
        # invariant. Seed id_stage_i; the compressed_ bus's two
        # knobs start 19 px apart on the left edge. Drag one knob
        # up past the corner: the chain crosses onto the top edge
        # and the arc distance must stay 19. Then set the gap to
        # 34 in the PinEditor and check it lands; then grow the
        # block north and check the spacing survives the resize.
        pg12 = b.new_page()
        harness2.connect(pg12, port=PORT)
        harness2.load_kdb(pg12, "cva6")
        pg12.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg12)

        def bus_geom12():
            return pg12.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              const g = svg.querySelector('g');
              const m = /translate\\(([-\\d.]+),([-\\d.]+)\\) scale\\(([-\\d.]+)\\)/.exec(g.getAttribute('transform'));
              const sr = svg.getBoundingClientRect();
              const toC = (sx, sy) => ({ x: (sx - sr.left - parseFloat(m[1])) / parseFloat(m[3]),
                                         y: (sy - sr.top - parseFloat(m[2])) / parseFloat(m[3]) });
              const t = [...svg.querySelectorAll('text')]
                .find(x => (x.textContent || '').startsWith('compressed_'));
              if (!t) return { knobs: [], rect: null };
              const pgel = t.closest('g');
              const knobs = [...pgel.querySelectorAll('circle')].map(c => {
                const r = c.getBoundingClientRect();
                return toC(r.left + r.width / 2, r.top + r.height / 2);
              });
              const tt = [...svg.querySelectorAll('text')]
                .find(x => x.getAttribute('font-size') === '12.5'
                  && (x.textContent || '').trim() === 'id_stage_i');
              const lr = tt.getBoundingClientRect();
              let best = null;
              for (const r of svg.querySelectorAll('rect')) {
                const bb = r.getBoundingClientRect();
                if (lr.left >= bb.left - 2 && lr.right <= bb.right + 2
                    && lr.top >= bb.top - 2 && lr.bottom <= bb.bottom + 2) {
                  if (!best || bb.width * bb.height < best.w * best.h) {
                    const tl = toC(bb.left, bb.top);
                    best = { x: tl.x, y: tl.y, w: bb.width / parseFloat(m[3]), h: bb.height / parseFloat(m[3]) };
                  }
                }
              }
              return { knobs, rect: best };
            }""")

        def bus_gap12():
            g = bus_geom12()
            if len(g["knobs"]) != 2 or not g["rect"]:
                return None
            rect = g["rect"]
            top = rect["w"] - 48
            side = rect["h"] - 58
            total = 2 * top + 2 * side

            def arc(pt):
                if abs(pt["y"] - rect["y"]) < 2.5:
                    return pt["x"] - (rect["x"] + 24)
                if abs(pt["x"] - (rect["x"] + rect["w"])) < 2.5:
                    return top + (pt["y"] - (rect["y"] + 50))
                if abs(pt["y"] - (rect["y"] + rect["h"])) < 2.5:
                    return top + side + (top - (pt["x"] - (rect["x"] + 24)))
                return top + side + top + (side - (pt["y"] - (rect["y"] + 50)))
            a = sorted(arc(k) for k in g["knobs"])
            return min(a[1] - a[0], total - (a[1] - a[0]))

        pg12.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg12.wait_for_timeout(500)
        pg12.locator('button[title="Add Diagram Tab"]').first.click()
        pg12.wait_for_timeout(2500)
        gap0 = bus_gap12()
        kk = knob_for(pg12, "compressed_", exact=False)
        pg12.mouse.move(kk["x"], kk["y"])
        pg12.mouse.down()
        for s in range(1, 11):
            pg12.mouse.move(kk["x"] + 20 * s / 10, kk["y"] - 170 * s / 10)
            pg12.wait_for_timeout(30)
        pg12.mouse.up()
        pg12.wait_for_timeout(600)
        gap1 = bus_gap12()
        ck.report("r23-companion-spacing-fixed",
                  gap0 is not None and gap1 is not None
                  and abs(gap1 - gap0) <= 2,
                  f"arc gap {gap0} -> {gap1} across the corner")

        lb12 = pg12.evaluate("""() => {
          const svg = [...document.querySelectorAll('svg')]
            .find(s => [...s.querySelectorAll('text')]
              .some(t => t.getAttribute('font-size') === '12.5'));
          const t = [...svg.querySelectorAll('text')]
            .filter(x => x.getAttribute('font-size') === '10.5')
            .find(x => (x.textContent || '').trim().startsWith('compressed_')
              && (x.textContent || '').includes('\\u00d7'));
          if (!t) return null;
          const r = t.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        }""")
        edit_ok = False
        gap2 = None
        if lb12:
            pg12.mouse.click(lb12["x"], lb12["y"])
            pg12.wait_for_timeout(600)
            inp = pg12.locator('.pin-gap-input')
            if inp.count() == 1:
                inp.first.fill("34")
                inp.first.press("Enter")
                pg12.wait_for_timeout(600)
                gap2 = bus_gap12()
                edit_ok = gap2 is not None and abs(gap2 - 34) <= 2.5
            if pg12.get_by_role("button", name="Cancel",
                                exact=True).count():
                pg12.get_by_role("button", name="Cancel",
                                 exact=True).click()
                pg12.wait_for_timeout(300)
        ck.report("r23-gap-editable-in-panel", edit_ok,
                  f"gap after panel edit -> {gap2} (want 34)")

        # North resize: grow the seed 60 px upward; the spacing
        # (34 by now) must survive — the seam absorbs the growth.
        rs_ok = False
        gap3 = None
        sr12 = block_rect(pg12, "id_stage_i")
        if sr12:
            pg12.mouse.click(sr12["left"] + 16, sr12["top"] + 21)
            pg12.wait_for_timeout(400)
            hb = pg12.locator('.resize-handle[data-handle="n"]') \
                .bounding_box()
            if hb:
                cx = hb["x"] + hb["width"] / 2
                cy = hb["y"] + hb["height"] / 2
                pg12.mouse.move(cx, cy)
                pg12.mouse.down()
                for i in range(1, 7):
                    pg12.mouse.move(cx, cy - 10 * i)
                    pg12.wait_for_timeout(40)
                pg12.mouse.up()
                pg12.wait_for_timeout(500)
                gap3 = bus_gap12()
                rs_ok = gap3 is not None and abs(gap3 - 34) <= 2.5
        ck.report("r23-resize-keeps-spacing", rs_ok,
                  f"gap after north resize -> {gap3} (want 34)")

        # ---- Page 13 (round 23, Thread B): the sub-block panel.
        # Seed i_frontend, draw i_ras inside it, then hide and
        # unhide i_ras from i_frontend's sub-block panel. The
        # parent keeps its size; the wire goes with the block.
        pg13 = b.new_page()
        harness2.connect(pg13, port=PORT)
        harness2.load_kdb(pg13, "cva6")
        pg13.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg13)
        pg13.locator('span[title="work@cva6.i_frontend"]').first.click()
        pg13.wait_for_timeout(500)
        pg13.locator('button[title="Add Diagram Tab"]').first.click()
        pg13.wait_for_timeout(2500)

        def wire_ids13():
            return pg13.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              return [...new Set([...svg.querySelectorAll('path[data-wire-id]')]
                .map(p => p.getAttribute('data-wire-id')))];
            }""")

        kk = knob_for(pg13, "flush_bp_i", block="i_frontend")
        pg13.mouse.click(kk["x"], kk["y"])
        pg13.wait_for_selector('.extend-menu', timeout=8000)
        pg13.locator('.extend-menu-btn[data-side="inner"]',
                     has_text="i_ras").click()
        pg13.wait_for_timeout(1500)
        drawn = "i_ras" in (titles(pg13) or [])
        w_before = wire_ids13()
        fr = block_rect(pg13, "i_frontend")
        panel_ok = False
        hide_ok = False
        unhide_ok = False
        if drawn and fr:
            pg13.mouse.click(fr["left"] + 16, fr["top"] + 21)
            pg13.wait_for_timeout(500)
            row = pg13.locator('.subblock-item[data-name="i_ras"]')
            panel_ok = row.count() == 1
            if panel_ok:
                row.locator("button").click()
                pg13.wait_for_timeout(700)
                fr2 = block_rect(pg13, "i_frontend")
                w_after = wire_ids13()
                hide_ok = ("i_ras" not in (titles(pg13) or [])
                           and len(w_after) < len(w_before)
                           and fr2 is not None
                           and abs(fr2["width"] - fr["width"]) <= 2
                           and abs(fr2["height"] - fr["height"]) <= 2
                           and pg13.locator(
                               '.subblock-hidden-item[data-name="i_ras"]'
                           ).count() == 1)
                if hide_ok:
                    pg13.locator(
                        '.subblock-hidden-item[data-name="i_ras"] button'
                    ).click()
                    pg13.wait_for_timeout(700)
                    unhide_ok = "i_ras" in (titles(pg13) or [])
        ck.report("r23-subblock-panel", panel_ok,
                  "i_ras listed in i_frontend's sub-block panel")
        ck.report("r23-subblock-hide", hide_ok,
                  f"wires {len(w_before)} -> "
                  f"{len(wire_ids13()) if hide_ok else '?'}; parent size kept")
        ck.report("r23-subblock-unhide", unhide_ok, "i_ras restored")

        # ---- Page 14 (round 24): the sub-block panel lists ALL
        # sub-blocks of the selected module — the hierarchy's child
        # instances, drawn or not. A fresh i_frontend seed (nothing
        # drawn) lists its 7 children as undrawn rows; Draw adds
        # the block only (0 wires), and the row flips to drawn.
        pg14 = b.new_page()
        harness2.connect(pg14, port=PORT)
        harness2.load_kdb(pg14, "cva6")
        pg14.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg14)
        pg14.locator('span[title="work@cva6.i_frontend"]').first.click()
        pg14.wait_for_timeout(500)
        pg14.locator('button[title="Add Diagram Tab"]').first.click()
        pg14.wait_for_timeout(2500)
        fr14 = block_rect(pg14, "i_frontend")
        all_ok = False
        draw_ok = False
        if fr14:
            pg14.mouse.click(fr14["left"] + 16, fr14["top"] + 21)
            pg14.wait_for_timeout(500)
            undrawn = pg14.locator(".subblock-undrawn-item")
            names = undrawn.evaluate_all(
                "els => els.map(e => e.dataset.name)")
            all_ok = (undrawn.count() == 7
                      and pg14.locator(".subblock-item").count() == 0
                      and {"i_ras", "i_btb", "i_bht", "i_instr_realign",
                           "i_instr_queue"} <= set(names))
            if all_ok:
                pg14.locator(
                    '.subblock-undrawn-item[data-name="i_ras"] button'
                ).click()
                pg14.wait_for_timeout(1200)
                nwires = pg14.evaluate("""() => {
                  const svg = [...document.querySelectorAll('svg')]
                    .find(s => [...s.querySelectorAll('text')]
                      .some(t => t.getAttribute('font-size') === '12.5'));
                  return new Set([...svg.querySelectorAll('path[data-wire-id]')]
                    .map(p => p.getAttribute('data-wire-id'))).size;
                }""")
                draw_ok = ("i_ras" in (titles(pg14) or [])
                           and nwires == 0
                           and pg14.locator(
                               '.subblock-item[data-name="i_ras"]'
                           ).count() == 1
                           and pg14.locator(
                               '.subblock-undrawn-item[data-name="i_ras"]'
                           ).count() == 0)
                if draw_ok:
                    pg14.locator(
                        '.subblock-item[data-name="i_ras"] button').click()
                    pg14.wait_for_timeout(700)
                    hid = ("i_ras" not in (titles(pg14) or [])
                           and pg14.locator(
                               '.subblock-hidden-item[data-name="i_ras"]'
                           ).count() == 1)
                    pg14.locator(
                        '.subblock-hidden-item[data-name="i_ras"] button'
                    ).click()
                    pg14.wait_for_timeout(700)
                    draw_ok = draw_ok and hid and \
                        "i_ras" in (titles(pg14) or [])
        ck.report("r24-subblock-panel-all", all_ok,
                  "fresh seed: 7 undrawn sub-block rows, 0 drawn")
        ck.report("r24-subblock-draw-naked", draw_ok,
                  "Draw adds i_ras with 0 wires; hide/unhide still work")

        # ---- Page 15 (round 25): snap + stack cycling + the
        # zero-length no-vote rule, on the clk wire edited (via
        # saved sessions) into an exact L and a Z with a mid-route
        # stack.
        pg15 = b.new_page()
        harness2.connect(pg15, port=PORT)
        harness2.load_kdb(pg15, "cva6")
        pg15.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg15)
        pg15.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg15.wait_for_timeout(500)
        pg15.locator('button[title="Add Diagram Tab"]').first.click()
        pg15.wait_for_timeout(2500)
        kk15 = knob_for(pg15, "clk_i", block="id_stage_i")
        pg15.mouse.click(kk15["x"], kk15["y"])
        pg15.wait_for_selector('.extend-menu', timeout=8000)
        pg15.locator('.extend-menu-btn[data-side="inner"]').first.click()
        pg15.wait_for_timeout(1500)

        def menu_click15(text):
            pg15.evaluate("""(text) => {
              const items = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && e.textContent.trim() === text);
              if (items.length) items[0].click();
            }""", text)

        def xform15():
            return pg15.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              const g = svg.querySelector('g');
              const m = /translate\(([-\d.]+)[ ,]+([-\d.]+)\) scale\(([-\d.]+)\)/
                .exec(g.getAttribute('transform'));
              const r = svg.getBoundingClientRect();
              return { tx: +m[1], ty: +m[2], k: +m[3],
                       left: r.left, top: r.top };
            }""")

        def to_screen15(pt):
            t = xform15()
            return {"x": t["left"] + t["tx"] + pt["x"] * t["k"],
                    "y": t["top"] + t["ty"] + pt["y"] * t["k"]}

        def handles15():
            return pg15.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('.route-point')].map(h => {
                const r = h.getBoundingClientRect();
                return { idx: +(h.getAttribute('data-point-index') || -1),
                         x: r.left + r.width / 2,
                         y: r.top + r.height / 2 };
              }).sort((a, b2) => a.idx - b2.idx);
            }""")

        def drag15(x, y, dx, dy):
            pg15.mouse.move(x, y)
            pg15.mouse.down()
            pg15.mouse.move(x + dx, y + dy, steps=10)
            pg15.mouse.up()
            pg15.wait_for_timeout(450)

        def save_as15(name):
            menu_click15("File"); pg15.wait_for_timeout(500)
            menu_click15("Save Session..."); pg15.wait_for_timeout(600)
            d0 = pg15.locator('div[style*="z-index: 1000"]')
            d0.locator('input').last.fill(name)
            d0.get_by_role("button", name="Save",
                           exact=True).first.click()
            pg15.wait_for_timeout(800)

        def derive15(name, pts):
            return pg15.evaluate("""([wid, name, pts]) => {
              const raw = localStorage.getItem('hwda_session_' + name);
              if (!raw) return 'nosession';
              const s = JSON.parse(raw);
              const d = (s.diagrams && s.diagrams.length
                ? s.diagrams[0].state : s.diagram);
              d.wireRoutes = d.wireRoutes || {};
              d.wireRoutes[wid] = pts;
              localStorage.setItem('hwda_session_' + name,
                JSON.stringify(s));
              return 'ok';
            }""", ["13790:13886", name, pts])

        def restore15(name):
            pg15.reload()
            pg15.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg15)
            menu_click15("File"); pg15.wait_for_timeout(500)
            menu_click15("Restore Session...")
            pg15.wait_for_timeout(600)
            d2 = pg15.locator('div[style*="z-index: 1000"]')
            d2.get_by_text(name).first.click()
            pg15.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg15)

        titles15 = titles(pg15) or []
        child15 = [t for t in titles15 if t != "id_stage_i"][0]
        ka15 = knob_for(pg15, "clk_i", block="id_stage_i")
        kb15 = knob_for(pg15, "clk_i", block=child15)
        t15 = xform15()

        def snap15(v):
            return round(v * 2) / 2

        A15 = {"x": snap15((ka15["x"] - t15["left"] - t15["tx"]) / t15["k"]),
               "y": snap15((ka15["y"] - t15["top"] - t15["ty"]) / t15["k"])}
        B15 = {"x": snap15((kb15["x"] - t15["left"] - t15["tx"]) / t15["k"]),
               "y": snap15((kb15["y"] - t15["top"] - t15["ty"]) / t15["k"])}
        K15 = {"x": B15["x"], "y": A15["y"]}
        save_as15("r25L")
        save_as15("r25Z")
        snap_ok = False
        cyc_ok = False
        novote_ok = False
        if derive15("r25L", [K15]) == 'ok':
            restore15("r25L")
            As = to_screen15(A15); Ks = to_screen15(K15)
            pg15.mouse.click(As["x"] + 0.8 * (Ks["x"] - As["x"]), As["y"])
            pg15.wait_for_timeout(500)
            pg15.mouse.dblclick((As["x"] + Ks["x"]) / 2, As["y"])
            pg15.wait_for_timeout(600)
            hs = handles15()
            if len(hs) == 3:
                # Round 27: the double-click added two knobs
                # (N1, N2 at the segment's thirds). Snap N2 onto
                # the corner knob K, then cycle the stack and
                # drag the buried N2 along its axis.
                n2, kk = hs[1], hs[2]
                drag15(n2["x"], n2["y"], (kk["x"] - 7) - n2["x"], 0)
                hs = handles15()
                gap = (abs(hs[1]["x"] - hs[2]["x"])
                       + abs(hs[1]["y"] - hs[2]["y"]))
                snap_ok = gap <= 1.5
                if snap_ok:
                    sx, sy = hs[2]["x"], hs[2]["y"]
                    pg15.mouse.click(sx, sy)
                    pg15.wait_for_timeout(400)
                    before = handles15()
                    drag15(sx, sy, 35, 0)
                    hs = handles15()
                    cyc_ok = (
                        abs((hs[1]["x"] - before[1]["x"]) - 35) <= 3.5
                        and abs(hs[1]["y"] - before[1]["y"]) <= 2.5
                        and abs(hs[2]["x"] - before[2]["x"]) <= 2
                        and abs(hs[2]["y"] - before[2]["y"]) <= 2
                        and abs(hs[0]["x"] - before[0]["x"]) <= 2
                        and abs(hs[0]["y"] - before[0]["y"]) <= 2)
        Z15 = [{"x": 120, "y": A15["y"]}, {"x": 160, "y": A15["y"]},
               {"x": 160, "y": A15["y"]}, {"x": 160, "y": 120}]
        if derive15("r25Z", Z15) == 'ok':
            restore15("r25Z")
            p0s = to_screen15(Z15[0]); p1s = to_screen15(Z15[1])
            pg15.mouse.click((p0s["x"] + p1s["x"]) / 2, p0s["y"])
            pg15.wait_for_timeout(500)
            hs = handles15()
            if len(hs) == 4:
                tt = xform15()
                p2 = hs[2]
                drag15(p2["x"], p2["y"], 25 * tt["k"], -20 * tt["k"])
                hs2 = handles15()
                d2x = (hs2[2]["x"] - hs[2]["x"]) / tt["k"]
                d2y = (hs2[2]["y"] - hs[2]["y"]) / tt["k"]
                d3x = (hs2[3]["x"] - hs[3]["x"]) / tt["k"]
                d3y = (hs2[3]["y"] - hs[3]["y"]) / tt["k"]
                novote_ok = (abs(d2x - 25) <= 3.5 and abs(d2y + 20) <= 3.5
                             and abs(d3x - 25) <= 3.5 and abs(d3y) <= 3.5
                             and abs(hs2[0]["x"] - hs[0]["x"]) <= 2
                             and abs(hs2[1]["x"] - hs[1]["x"]) <= 2)
        ck.report("r25-snap-forms-stack", snap_ok,
                  "knob released 7px short of the corner lands exactly on it")
        ck.report("r25-stack-cycle-grabs-buried", cyc_ok,
                  "click cycles the stack; the buried knob takes its axis")
        ck.report("r25-zero-length-no-vote", novote_ok,
                  "stacked knob exits diagonally (+25,-20) in full")

        # ---- Page 16 (round 26): deleting one of two coincident
        # knobs removes exactly that one; the route survives.
        pg16 = b.new_page()
        harness2.connect(pg16, port=PORT)
        harness2.load_kdb(pg16, "cva6")
        pg16.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg16)
        pg16.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg16.wait_for_timeout(500)
        pg16.locator('button[title="Add Diagram Tab"]').first.click()
        pg16.wait_for_timeout(2500)
        kk16 = knob_for(pg16, "clk_i", block="id_stage_i")
        pg16.mouse.click(kk16["x"], kk16["y"])
        pg16.wait_for_selector('.extend-menu', timeout=8000)
        pg16.locator('.extend-menu-btn[data-side="inner"]').first.click()
        pg16.wait_for_timeout(1500)

        def menu_click16(text):
            pg16.evaluate("""(text) => {
              const items = [...document.querySelectorAll('*')]
                .filter(e => e.children.length === 0
                  && e.textContent.trim() === text);
              if (items.length) items[0].click();
            }""", text)

        def xform16():
            return pg16.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              const g = svg.querySelector('g');
              const m = /translate\(([-\d.]+)[ ,]+([-\d.]+)\) scale\(([-\d.]+)\)/
                .exec(g.getAttribute('transform'));
              const r = svg.getBoundingClientRect();
              return { tx: +m[1], ty: +m[2], k: +m[3],
                       left: r.left, top: r.top };
            }""")

        def handles16():
            return pg16.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('.route-point')].map(h => {
                const r = h.getBoundingClientRect();
                return { idx: +(h.getAttribute('data-point-index') || -1),
                         x: r.left + r.width / 2,
                         y: r.top + r.height / 2 };
              }).sort((a, b2) => a.idx - b2.idx);
            }""")

        titles16 = titles(pg16) or []
        child16 = [t for t in titles16 if t != "id_stage_i"][0]
        ka16 = knob_for(pg16, "clk_i", block="id_stage_i")
        kb16 = knob_for(pg16, "clk_i", block=child16)
        t16 = xform16()

        def snap16(v):
            return round(v * 2) / 2

        A16 = {"x": snap16((ka16["x"] - t16["left"] - t16["tx"]) / t16["k"]),
               "y": snap16((ka16["y"] - t16["top"] - t16["ty"]) / t16["k"])}
        Z16 = [{"x": 120, "y": A16["y"]}, {"x": 160, "y": A16["y"]},
               {"x": 160, "y": A16["y"]}, {"x": 160, "y": 120}]
        menu_click16("File"); pg16.wait_for_timeout(500)
        menu_click16("Save Session..."); pg16.wait_for_timeout(600)
        dlg16 = pg16.locator('div[style*="z-index: 1000"]')
        dlg16.locator('input').last.fill("r26Z")
        dlg16.get_by_role("button", name="Save", exact=True).first.click()
        pg16.wait_for_timeout(800)
        ed16 = pg16.evaluate("""(pts) => {
          const raw = localStorage.getItem('hwda_session_r26Z');
          if (!raw) return 'nosession';
          const s = JSON.parse(raw);
          const d = (s.diagrams && s.diagrams.length
            ? s.diagrams[0].state : s.diagram);
          d.wireRoutes = d.wireRoutes || {};
          d.wireRoutes['13790:13886'] = pts;
          localStorage.setItem('hwda_session_r26Z', JSON.stringify(s));
          return 'ok';
        }""", Z16)
        coinc_ok = False
        if ed16 == 'ok':
            pg16.reload()
            pg16.wait_for_timeout(2500)
            dismiss_stray_dialogs(pg16)
            menu_click16("File"); pg16.wait_for_timeout(500)
            menu_click16("Restore Session...")
            pg16.wait_for_timeout(600)
            dlg16 = pg16.locator('div[style*="z-index: 1000"]')
            dlg16.get_by_text("r26Z").first.click()
            pg16.wait_for_timeout(6000)
            dismiss_stray_dialogs(pg16)
            tt = xform16()
            p0s = {"x": tt["left"] + tt["tx"] + Z16[0]["x"] * tt["k"],
                   "y": tt["top"] + tt["ty"] + Z16[0]["y"] * tt["k"]}
            p1s = {"x": tt["left"] + tt["tx"] + Z16[1]["x"] * tt["k"],
                   "y": tt["top"] + tt["ty"] + Z16[1]["y"] * tt["k"]}
            pg16.mouse.click((p0s["x"] + p1s["x"]) / 2, p0s["y"])
            pg16.wait_for_timeout(500)
            hs = handles16()
            if len(hs) == 4:
                stack = hs[2]
                pg16.mouse.dblclick(stack["x"], stack["y"])
                pg16.wait_for_timeout(600)
                hs2 = handles16()
                coinc_ok = (len(hs2) == 3
                            and any(abs(h["x"] - stack["x"]) <= 2
                                    and abs(h["y"] - stack["y"]) <= 2
                                    for h in hs2))
        ck.report("r26-delete-coincident-knob", coinc_ok,
                  "one of a coincident pair deleted; the other stays")

        # ---- Page 17 (round 27): a double-click adds two knobs
        # at the clicked segment's thirds; the piece between
        # them is knob-bounded and slides in place.
        pg17 = b.new_page()
        harness2.connect(pg17, port=PORT)
        harness2.load_kdb(pg17, "cva6")
        pg17.wait_for_timeout(1200)
        dismiss_stray_dialogs(pg17)
        pg17.locator('span[title="work@cva6.id_stage_i"]').first.click()
        pg17.wait_for_timeout(500)
        pg17.locator('button[title="Add Diagram Tab"]').first.click()
        pg17.wait_for_timeout(2500)
        kk17 = knob_for(pg17, "clk_i", block="id_stage_i")
        pg17.mouse.click(kk17["x"], kk17["y"])
        pg17.wait_for_selector('.extend-menu', timeout=8000)
        pg17.locator('.extend-menu-btn[data-side="inner"]').first.click()
        pg17.wait_for_timeout(1500)

        def handles17():
            return pg17.evaluate("""() => {
              const svg = [...document.querySelectorAll('svg')]
                .find(s => [...s.querySelectorAll('text')]
                  .some(t => t.getAttribute('font-size') === '12.5'));
              return [...svg.querySelectorAll('.route-point')].map(h => {
                const r = h.getBoundingClientRect();
                return { idx: +(h.getAttribute('data-point-index') || -1),
                         x: r.left + r.width / 2,
                         y: r.top + r.height / 2 };
              }).sort((a, b2) => a.idx - b2.idx);
            }""")

        def drag17(x, y, dx, dy):
            pg17.mouse.move(x, y)
            pg17.mouse.down()
            pg17.mouse.move(x + dx, y + dy, steps=8)
            pg17.mouse.up()
            pg17.wait_for_timeout(450)

        two_ok = False
        stretch_ok = False
        slide_ok = False
        # Re-base (Q7, 2026-12-21): round 27 builds its
        # knobs on the plain route.
        # Clear the wire's creation stub route first (Reset
        # route, the product's own gesture; a re-route carries
        # no stub), restoring the plain route the construction
        # below was built on. The menu is opened by dispatching
        # on the wire's element (page 1's route-reset pattern).
        pg17.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          const hit = svg && svg.querySelector('.wire-hit');
          if (!hit) return false;
          const r = hit.getBoundingClientRect();
          hit.dispatchEvent(new MouseEvent('contextmenu',
            { bubbles: true, cancelable: true,
              clientX: r.left + r.width / 2,
              clientY: r.top + r.height / 2 }));
          return true;
        }""")
        try:
            pg17.wait_for_selector('.style-reset-route-btn',
                                   timeout=3000)
            pg17.locator('.style-reset-route-btn').click()
            pg17.wait_for_timeout(500)
        except Exception:
            _bd = pg17.locator('.style-menu-backdrop')
            if _bd.count():
                _bd.first.click()
            pg17.wait_for_timeout(300)

        gp17 = grabbable3(pg17, 1)
        if gp17:
            pg17.mouse.dblclick(gp17["x"], gp17["y"])
            pg17.wait_for_timeout(700)
        hs = handles17()
        if len(hs) == 4:
            # Round 28: the two added knobs coincide at the
            # click point, on the channel between the corners.
            two_ok = (abs(hs[1]["x"] - hs[2]["x"]) <= 1.5
                      and abs(hs[1]["y"] - hs[2]["y"]) <= 1.5
                      and abs(hs[1]["x"] - hs[0]["x"]) <= 2
                      and hs[0]["y"] + 2 < hs[1]["y"]
                      and hs[1]["y"] < hs[3]["y"] - 2)
            # Cycle the stack (one plain click), then drag the
            # buried knob out +40y to stretch the segment.
            sx, sy = hs[2]["x"], hs[2]["y"]
            pg17.mouse.click(sx, sy)
            pg17.wait_for_timeout(400)
            drag17(sx, sy, 0, 40)
            hs = handles17()
            if len(hs) == 4:
                stretch_ok = (abs(hs[1]["y"] - (sy + 40)) <= 4
                              and abs(hs[2]["y"] - sy) <= 2)
                # Slide the stretched piece. grabbable3 cannot
                # name segment 2 here (segment 1 spans its whole
                # range after the stretch, so its nearest-seg
                # acceptance always picks 1) — take segment 2's
                # midpoint from the path points directly; the
                # product's nearest-seg picks segment 1, also
                # knob-bounded, and the slide carries both
                # knobs identically (probe dbg_r28).
                mid17 = pg17.evaluate("""() => {
                  const svg = [...document.querySelectorAll('svg')]
                    .find(s => [...s.querySelectorAll('text')]
                      .some(t => t.getAttribute('font-size') === '12.5'));
                  const hit = [...svg.querySelectorAll('.wire-hit')]
                    .find(h => {
                      const f = h.getAttribute('data-from-block');
                      const t = h.getAttribute('data-to-block');
                      return (f === '216' && t === '218')
                        || (f === '218' && t === '216');
                    });
                  if (!hit) return null;
                  const g = svg.querySelector('g');
                  const m = /translate\\(([-\\d.]+),([-\\d.]+)\\) scale\\(([-\\d.]+)\\)/
                    .exec(g.getAttribute('transform'));
                  const sr = svg.getBoundingClientRect();
                  const nums = hit.getAttribute('d')
                    .replace(/[ML]/g, ' ').trim().split(/\\s+/)
                    .map(Number);
                  const pts = [];
                  for (let i = 0; i + 1 < nums.length; i += 2) {
                    pts.push([sr.left + (+m[1]) + nums[i] * (+m[3]),
                              sr.top + (+m[2]) + nums[i + 1] * (+m[3])]);
                  }
                  if (pts.length < 4) return null;
                  const x = (pts[2][0] + pts[3][0]) / 2;
                  const y = (pts[2][1] + pts[3][1]) / 2;
                  return document.elementFromPoint(x, y) === hit
                    ? { x, y } : null;
                }""")
                if mid17:
                    before = hs
                    drag17(mid17["x"], mid17["y"], 24, 0)
                    hs = handles17()
                    if len(hs) == 4:
                        slide_ok = (
                            abs((hs[1]["x"] - before[1]["x"]) - 24) <= 6
                            and abs((hs[2]["x"] - before[2]["x"]) - 24) <= 6
                            and abs(hs[1]["y"] - before[1]["y"]) <= 3
                            and abs(hs[2]["y"] - before[2]["y"]) <= 3)
        ck.report("r27-dblclick-two-knobs", two_ok and stretch_ok and slide_ok,
                  f"two={two_ok} stretch={stretch_ok} slide={slide_ok} "
                  f"handles={len(hs)}")

    finally:
        ck.summary()
        try:
            b.close()
        except Exception:
            pass
        try:
            pw.stop()
        except Exception:
            pass


if __name__ == "__main__":
    main()
