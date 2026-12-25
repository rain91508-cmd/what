"""Regression: re-simulation refresh (user report, 2026-12-07).

With the OPFS tile cache ENABLED (a persisted user setting),
re-running a simulation must show the NEW data, and the open
waveform tab must stay open and re-render in place instead of
being closed.

Scenario (the user's exact one): digital clock, change the hr
reset value 5'd0 -> 5'd1, Compile, Simulate again. The TB's
reset check failing proves the new code ran; hr must then read
0x01 in the still-open wave tab, with no signal re-adding.
"""
import os
import sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for, show_hierarchy, wave_names
from check_reopen import simlog_text, ensure_wave_tab, add_signal
from playwright.sync_api import sync_playwright

from project_zip import project_zip
ZIP = project_zip("digital-clock")


def signal_value(pg, name):
    def probe():
        vals = pg.evaluate(
            "() => { const names=[...document.querySelectorAll("
            "'.waveform-signal-name')]; const out={};"
            " names.forEach((n,i)=>{ const v=document.querySelectorAll("
            "'.waveform-signal-value')[i]; out[(n.textContent||'').trim()]="
            " v ? v.textContent : null; }); return out; }")
        for k, v in vals.items():
            if k.startswith(name):
                return v
        return None
    return probe


def value_at(pg, name, frac=0.25):
    box = pg.locator("canvas.waveform-canvas").first.bounding_box()
    pg.mouse.click(box["x"] + box["width"] * frac,
                   box["y"] + box["height"] * 0.5)
    pg.wait_for_timeout(1500)
    return wait_for(signal_value(pg, name), timeout=20)


def wave_tab_count(pg):
    return pg.evaluate(
        "() => [...document.querySelectorAll('.tab-button')]"
        ".filter(b => b.textContent.includes('Waveform')).length")


def edit_dut_hr(pg):
    pg.evaluate("""() => {
      const btns = [...document.querySelectorAll(
        '.design-browser-panel button')];
      const filesBtn = btns.find(b => b.innerText.trim() === 'Files');
      if (filesBtn) filesBtn.click();
    }""")
    pg.wait_for_timeout(700)
    row = None
    for r in pg.locator(".project-file-row").all():
        if r.inner_text().split("\n")[0].strip() == "digital_clock.v":
            row = r
            break
    assert row is not None, "no DUT row"
    row.dblclick()
    ok = wait_for(lambda: pg.query_selector(
        ".project-source-window .monaco-editor"), timeout=20)
    assert ok, "editor did not open"
    ed = pg.locator(".project-source-window .monaco-editor").first
    ed.click()
    pg.wait_for_timeout(400)
    pg.keyboard.press("Control+a")
    pg.keyboard.press("Control+c")
    pg.wait_for_timeout(400)
    txt = pg.evaluate("() => navigator.clipboard.readText()")
    assert "hr  <= 5'd0;" in txt, "reset line missing"
    pg.evaluate("(t) => navigator.clipboard.writeText(t)",
                txt.replace("hr  <= 5'd0;", "hr  <= 5'd1;"))
    pg.keyboard.press("Control+v")
    pg.wait_for_timeout(500)
    pg.keyboard.press("Control+s")
    pg.wait_for_timeout(800)


def main():
    ck = harness2.Checker("resim2")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True, args=[
            "--headless=new",
            "--enable-features=FileSystemAccessAPI",
            "--enable-experimental-web-platform-features"])
        ctx = browser.new_context(viewport={"width": 1600, "height": 950},
                                  permissions=["clipboard-read",
                                               "clipboard-write"])
        # The user's configuration: OPFS tile cache enabled.
        ctx.add_init_script(
            "localStorage.setItem('opfs_cache_enabled', 'true')")
        pg = ctx.new_page()
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2500)
        pg.evaluate("""async () => {
          const reg = await navigator.serviceWorker.getRegistration();
          if (reg && reg.active && !navigator.serviceWorker.controller) {
            location.reload();
          }
        }""")
        pg.wait_for_timeout(3500)

        assert menu(pg, "Import Project...", bar="Project"), "menu import"
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ok = wait_for(lambda: pg.query_selector(".menu-bar-project-chip"),
                      timeout=20)
        ck.report("import", bool(ok))

        pg.locator(".toolbar-compile-btn").click()
        node = wait_for(lambda: show_hierarchy(pg), timeout=120)
        ck.report("compiled", bool(node), "design.kdb compiled and hierarchy shown")
        if node:
            node.click()
            pg.wait_for_timeout(800)

        pg.locator(".toolbar-simulate-btn").click()
        passed = wait_for(lambda: ("CLOCK TEST PASSED" in simlog_text(pg))
                          or None, timeout=90)
        ck.report("sim-a-passed", bool(passed))
        ensure_wave_tab(pg)
        ok_hr = add_signal(pg, ck, "hr")
        ck.report("add-hr", ok_hr, f"names: {wave_names(pg)}")
        v_a = value_at(pg, "hr")
        ck.report("hr-a-is-0", v_a in ("0x0", "0x00"), f"hr run A: {v_a}")
        tabs_a = wave_tab_count(pg)

        edit_dut_hr(pg)
        pg.locator(".toolbar-compile-btn").click()
        pg.wait_for_timeout(4000)
        pg.locator(".toolbar-simulate-btn").click()
        log_b = wait_for(lambda: (lambda t: t if ("CHECK FAILED" in t or
                                                  "TEST FAILED" in t)
                                  else None)(simlog_text(pg)), timeout=90)
        ck.report("sim-b-ran-new-code", bool(log_b),
                  "TB reset check failed => new code simulated")

        tabs_b = wave_tab_count(pg)
        ck.report("wave-tab-preserved", tabs_a >= 1 and tabs_b == tabs_a,
                  f"wave tabs before/after re-sim: {tabs_a}/{tabs_b}")
        # The wave tab is preserved but not active (the DUT tab
        # is); switch to it - its contents must have survived.
        pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.tab-button')]
            .find(x => x.textContent.includes('Waveform'));
          if (b) b.click();
        }""")
        pg.wait_for_timeout(2500)
        names_b = wave_names(pg)
        ck.report("signals-preserved",
                  any(n.startswith("hr") for n in names_b),
                  f"wave signals after re-sim: {names_b}")
        # The preserved tab still displays run A's value; the
        # refresh lands asynchronously - wait for the flip.
        box = pg.locator("canvas.waveform-canvas").first.bounding_box()
        pg.mouse.click(box["x"] + box["width"] * 0.25,
                       box["y"] + box["height"] * 0.5)
        v_b = wait_for(lambda: (lambda v: v if v in ("0x1", "0x01")
                                else None)(signal_value(pg, "hr")()),
                       timeout=30)
        ck.report("hr-b-is-1", v_b is not None,
                  f"hr run B (same tab, no re-add): {v_b}")
        ctx.close()
        browser.close()
    ck.summary()


if __name__ == "__main__":
    main()
