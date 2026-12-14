"""Hierarchy-link regression checker: instances instantiated inside
generate scopes (cva6 frontend's i_ras / i_btb / i_bht, the gen-loop
i_instr_scan) must appear in the hierarchy panel under i_frontend.
Before the interpreter fix, kdb_build_listener resolved a module's
parent by stripping exactly one segment off its UHDM full name, so
every generate-scope instance was recorded parentless (213 of 357
instances in cva6) and never showed in the tree.

Starts an isolated local server with the kind-annotated cva6 KDB
regenerated with the fixed interpreter. Output: "SUMMARY hierarchy:
N/N passed".
"""
import os
import sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
import checker_env

kind_kdb = checker_env.fixture_path("WHAT_KIND_KDB")
cva6_fst = checker_env.optional_fixture("WHAT_CVA6_FST")
harness2.URL, PORT, _server, _server_root = checker_env.start_what_server(
    kdbs={"cva6.kdb": kind_kdb},
    waves={"cva6.fst": cva6_fst} if cva6_fst else {},
)
PORT = str(PORT)
ck = harness2.Checker("hierarchy")
pw, b, pg = harness2.start_browser(ck)
pg.set_default_timeout(15000)


def dismiss_stray_dialogs(pg):
    for _ in range(3):
        if pg.locator(".dialog-overlay").count() == 0:
            return
        cancel = pg.locator(".dialog").get_by_role("button", name="Cancel", exact=True)
        if cancel.count():
            cancel.first.click()
        else:
            pg.keyboard.press("Escape")
        pg.wait_for_timeout(400)


def span(name):
    return pg.locator(f'span[title="{name}"]')


def expand(name):
    """Click the named node's expand toggle, but only if it is
    currently collapsed (toggle shows ▶); the top node starts
    expanded, and a blind click would collapse it."""
    if span(name).count() == 0:
        return False
    clicked = pg.evaluate("""(name) => {
      const s = document.querySelector(`span[title="${name}"]`);
      const el = s.previousElementSibling;
      if (el && el.classList.contains('tree-node-expand')
          && el.textContent.includes('▶')) {
        el.click();
        return true;
      }
      return false;
    }""", name)
    if clicked:
        time.sleep(1.2)
    return True


try:
    harness2.connect(pg, port=PORT)
    ck.say("kdb load:", harness2.load_kdb(pg, "cva6"))
    dismiss_stray_dialogs(pg)

    expand("work@cva6")
    expand("work@cva6.i_frontend")
    kids = ["i_instr_realign", "i_instr_queue", "i_ras", "i_btb",
            "i_bht", "i_instr_scan"]
    missing = [k for k in kids
               if span(f"work@cva6.i_frontend.{k}").count() == 0]
    ck.report("hier-frontend-children", not missing,
              f"missing={missing}")

    # Selecting i_ras in the tree and seeding a diagram from it
    # proves the full name resolves end to end.
    seeded = False
    if span("work@cva6.i_frontend.i_ras").count():
        span("work@cva6.i_frontend.i_ras").first.click()
        time.sleep(0.8)
        pg.locator('button[title="Add Diagram Tab"]').first.click()
        time.sleep(1.5)
        seeded = pg.evaluate("""() => {
          const svgs = [...document.querySelectorAll('svg')];
          const svg = svgs.find(s => [...s.querySelectorAll('text')]
            .some(t => t.getAttribute('font-size') === '12.5'));
          if (!svg) return false;
          return [...svg.querySelectorAll('text')]
            .some(t => t.textContent === 'i_ras');
        }""")
    ck.report("hier-ras-select-seed", seeded)
finally:
    ck.summary()
    try: b.close()
    except Exception: pass
    try: pw.stop()
    except Exception: pass
