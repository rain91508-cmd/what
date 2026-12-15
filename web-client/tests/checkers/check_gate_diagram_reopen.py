#!/usr/bin/env python3
"""Regression: a gate-level diagram remains symbolic after project reopen.

Imports the digital-clock demo, uses the project toolbar to synthesize and
compile its gate-level KDB, expands the DUT's sec output, then closes and
reopens the project. The project reopen path must load the same gate-level
KDB graph that the saved diagram's module IDs refer to.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker, start_browser

harness2.URL = harness2.configured_url("http://127.0.0.1:3000/")
ZIP = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "..", "..", "..",
    "examples", "projects", "digital-clock.zip",
)


def wait_for(fn, timeout=60, description="condition"):
    deadline = time.time() + timeout
    while time.time() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(0.25)
    raise TimeoutError(f"timed out waiting for {description}")


def menu(page, label, bar="Project"):
    page.locator(".menu-bar-item").filter(has_text=bar).first.click()
    page.wait_for_timeout(250)
    items = page.locator(".menu-dropdown-item")
    for i in range(items.count()):
        if items.nth(i).inner_text().strip() == label:
            items.nth(i).click()
            return
    raise RuntimeError(f"menu item not found: {label}")


def run_toolbar_action(page, selector, success_text, description, timeout=180):
    button = page.locator(selector)
    wait_for(button.is_enabled, 15, f"{description} button enabled")
    button.click()
    wait_for(
        lambda: button.is_enabled() and success_text in page.locator("body").inner_text(),
        timeout,
        description,
    )


def main():
    checker = Checker("gate-diagram-reopen")
    _pw, browser, page = start_browser(checker)
    page.on("pageerror", lambda error: checker.log.write(f"[pageerror] {error}\n"))
    try:
        page.goto(harness2.URL, wait_until="domcontentloaded", timeout=60000)
        page.wait_for_timeout(3000)
        menu(page, "Import Project...")
        page.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        wait_for(lambda: page.locator(".menu-bar-project-chip").count() > 0,
                 30, "digital-clock project import")
        checker.report("clock-project-imported", True)

        run_toolbar_action(
            page, "button.toolbar-synthesize-btn",
            "Synthesis complete: build/synth-gates.v", "gate synthesis",
        )
        run_toolbar_action(
            page, "button.toolbar-compile-gates-btn",
            "Gate-level testbench compilation complete", "gate-level compile",
        )
        checker.report("gate-level-build-completed", True)

        artifacts = page.evaluate("""async () => {
          try {
            const root = await navigator.storage.getDirectory();
            const projects = await root.getDirectoryHandle('projects');
            const project = await projects.getDirectoryHandle('digital-clock');
            const build = await project.getDirectoryHandle('build');
            const read = async name => {
              try {
                const file = await (await build.getFileHandle(name)).getFile();
                return new Uint8Array(await file.arrayBuffer());
              } catch { return null; }
            };
            const [design, gates] = await Promise.all([read('design.kdb'), read('gates.kdb')]);
            const same = design && gates && design.length === gates.length
              && design.every((byte, index) => byte === gates[index]);
            return { hasDesign: !!design, hasGates: !!gates, same };
          } catch { return { hasDesign: false, hasGates: false, same: false }; }
        }""")
        checker.report(
            "gate-kdb-is-reopen-artifact",
            artifacts["hasDesign"] and artifacts["hasGates"] and artifacts["same"],
            str(artifacts),
        )

        page.locator(".design-browser-panel button").filter(has_text="Hierarchy").first.click()
        dut = wait_for(
            lambda: page.locator('span[title*=".dut"]').first
            if page.locator('span[title*=".dut"]').count() else None,
            45, "digital-clock DUT hierarchy row",
        )
        dut.click()
        page.wait_for_timeout(600)
        page.locator('button[title="Add Diagram Tab"]').click()
        wait_for(lambda: page.locator("svg circle title").count() > 0,
                 20, "DUT diagram extension knobs")

        output_knob = None
        circles = page.locator("svg circle")
        for index in range(circles.count()):
            circle = circles.nth(index)
            title = circle.locator("title")
            if title.count() and "output — click to extend" in (title.text_content() or ""):
                output_knob = circle
                break
        if output_knob is None:
            raise AssertionError("DUT diagram has no output knob to expand")
        output_knob.click(force=True)
        page.wait_for_timeout(300)
        expand_all = page.locator('.extend-menu-btn[data-side="inner"][data-module="all"]')
        if expand_all.count():
            expand_all.click()
        else:
            inner_targets = page.locator('.extend-menu-btn[data-side="inner"]')
            if not inner_targets.count():
                raise AssertionError("DUT output extension menu has no inner targets")
            inner_targets.first.click()

        wait_for(lambda: page.locator('[data-symbol-port="Q"]').count() >= 1,
                 30, "expanded CMOS flip-flop symbols")
        before = page.evaluate("""() => ({
          q: document.querySelectorAll('[data-symbol-port="Q"]').length,
          wires: document.querySelectorAll('.wire-hit').length
        })""")
        checker.report(
            "gate-symbols-render-before-close",
            before["q"] >= 1 and before["wires"] >= 1,
            str(before),
        )

        page.locator('button[title="Close Project"]').click()
        wait_for(lambda: page.locator(".menu-bar-project-chip").count() == 0,
                 20, "project close")
        menu(page, "Open Project...")
        page.locator('.open-project-row[data-project="digital-clock"]').click()
        page.locator(".dialog-footer button.primary").click()
        wait_for(lambda: page.locator(".menu-bar-project-chip").count() > 0,
                 60, "project reopen")
        wait_for(lambda: page.locator(".tab-button").count() > 0,
                 30, "restored diagram tab")
        page.wait_for_timeout(1200)

        after = page.evaluate("""() => ({
          q: document.querySelectorAll('[data-symbol-port="Q"]').length,
          wires: document.querySelectorAll('.wire-hit').length,
          activeTab: document.querySelector('.tab-button.active')?.innerText.trim() || ''
        })""")
        checker.report(
            "gate-symbols-and-wires-render-after-reopen",
            after["q"] >= before["q"] and after["wires"] >= before["wires"],
            str(after),
        )
    finally:
        checker.summary()
        browser.close()
        _pw.stop()


if __name__ == "__main__":
    main()
