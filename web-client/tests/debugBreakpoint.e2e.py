#!/usr/bin/env python3
"""End-to-end regression for source breakpoints in the PicoRV32 debug UI."""

from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

from playwright.sync_api import (
    Error as PlaywrightError,
    Page,
    TimeoutError as PlaywrightTimeoutError,
    sync_playwright,
)


sys.path.insert(0, str(Path(__file__).resolve().parent / "checkers"))
from project_zip import project_zip  # noqa: E402

DEFAULT_BASE_URL = "http://localhost:5180"
BREAKPOINT_SOURCE = "include/firmware/hello.c:50"


def describe_page(page: Page) -> str:
    """Return useful state without hiding the original Playwright exception."""
    try:
        location = page.get_by_test_id("debug-location").inner_text(timeout=1000)
    except PlaywrightError:
        location = "<unavailable>"
    try:
        status = page.locator("[data-testid=debug-window]").get_attribute("data-status", timeout=1000)
    except PlaywrightError:
        status = "<unavailable>"
    try:
        rows = page.locator("[data-testid=debug-breakpoint-row]").all_inner_texts()
    except PlaywrightError:
        rows = []
    return f"url={page.url!r}, debug_status={status!r}, location={location!r}, breakpoint_rows={rows!r}"


def wait_for(page: Page, expression: str, timeout: int, what: str) -> None:
    try:
        page.wait_for_function(expression, timeout=timeout)
    except PlaywrightTimeoutError as exc:
        raise AssertionError(f"Timed out waiting for {what}; {describe_page(page)}") from exc


@contextmanager
def isolated_browser(playwright, executable: str | None):
    options = {"headless": True, "args": ["--headless=new", "--no-sandbox", "--disable-dev-shm-usage"]}
    if executable:
        options["executable_path"] = executable
    with tempfile.TemporaryDirectory(prefix="what-debug-breakpoint-") as profile:
        context = playwright.chromium.launch_persistent_context(
            profile, viewport={"width": 1500, "height": 1000}, **options
        )
        try:
            yield context
        except Exception:
            if context.pages:
                print(f"diagnostics: {describe_page(context.pages[0])}", file=sys.stderr, flush=True)
            raise
        finally:
            context.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "base_url",
        nargs="?",
        default=os.environ.get("WHAT_BASE_URL", DEFAULT_BASE_URL),
        help=f"web-client URL (default: WHAT_BASE_URL or {DEFAULT_BASE_URL})",
    )
    args = parser.parse_args()

    demo_zip = Path(project_zip("picorv32-hello"))
    if not demo_zip.is_file():
        raise FileNotFoundError(f"packed PicoRV32 demo is missing: {demo_zip}")

    executable = (
        os.environ.get("WHAT_BROWSER_EXECUTABLE")
        or os.environ.get("BROWSER_EXECUTABLE_PATH")
        or os.environ.get("PLAYWRIGHT_BROWSER_EXECUTABLE_PATH")
    )
    def on_page_error(error: object) -> None:
        print(f"PAGE ERROR: {error}", file=sys.stderr, flush=True)

    try:
        with sync_playwright() as playwright:
            with isolated_browser(playwright, executable) as context:
                page = context.pages[0] if context.pages else context.new_page()
                page.on("pageerror", on_page_error)
                page.on("console", lambda message: print(f"BROWSER {message.type}: {message.text}", flush=True)
                         if message.type == "error" else None)
                page.goto(args.base_url.rstrip("/") + "/", wait_until="domcontentloaded", timeout=30000)
                page.get_by_role("button", name="Open Project...", exact=True).wait_for(timeout=30000)

                isolated = page.evaluate("crossOriginIsolated")
                print(f"crossOriginIsolated={isolated}", flush=True)
                if not isolated:
                    raise AssertionError(
                        "browser is not cross-origin isolated; serve the app with "
                        "Cross-Origin-Opener-Policy: same-origin and "
                        "Cross-Origin-Embedder-Policy: require-corp"
                    )

                page.get_by_text("Project", exact=True).click()
                with page.expect_file_chooser(timeout=10000) as chooser_info:
                    page.get_by_text("Import Project...", exact=True).click()
                chooser_info.value.set_files(str(demo_zip))

                wait_for(
                    page,
                    "document.querySelector('button[title=Compile]') && "
                    "!document.querySelector('button[title=Compile]').disabled",
                    30000,
                    "Compile to become enabled after importing PicoRV32 demo",
                )
                page.get_by_role("button", name="Compile", exact=True).click()
                wait_for(
                    page,
                    "document.querySelector('button[title=Debug]') && "
                    "!document.querySelector('button[title=Debug]').disabled",
                    180000,
                    "PicoRV32 compilation to finish",
                )
                print("compile finished", flush=True)

                page.get_by_role("button", name="Debug", exact=True).click()
                wait_for(
                    page,
                    "document.querySelector('[data-testid=debug-window][data-status=paused]')",
                    120000,
                    "debug session to pause at its initial location",
                )
                print(f"initial location={page.get_by_test_id('debug-location').inner_text()!r}", flush=True)

                gutter = page.locator("[data-testid=debug-source-pane] .line-numbers").filter(
                    has_text=re.compile(r"^50$")
                ).first
                try:
                    gutter.wait_for(timeout=30000)
                except PlaywrightTimeoutError as exc:
                    raise AssertionError(f"source gutter line 50 was not rendered; {describe_page(page)}") from exc
                gutter.click()

                page.get_by_text("Breakpoints", exact=True).click()
                row = page.get_by_test_id("debug-breakpoint-row").first
                try:
                    row.wait_for(timeout=20000)
                except PlaywrightTimeoutError as exc:
                    raise AssertionError(f"breakpoint row did not appear after clicking line 50; {describe_page(page)}") from exc
                wait_for(
                    page,
                    "document.querySelector('[data-testid=debug-breakpoint-row][data-status=resolved]')",
                    30000,
                    "line-50 breakpoint to resolve",
                )
                row_text = row.inner_text()
                status = row.get_attribute("data-status")
                print(f"resolved breakpoint: status={status!r}, row={row_text!r}", flush=True)
                if BREAKPOINT_SOURCE not in row_text:
                    raise AssertionError(f"breakpoint row does not identify {BREAKPOINT_SOURCE}: {row_text!r}")
                if not re.search(r"@\s+0x[0-9a-fA-F]+\b", row_text):
                    raise AssertionError(f"breakpoint row does not contain a resolved address: {row_text!r}")

                page.get_by_test_id("debug-resume").click()
                wait_for(
                    page,
                    "document.querySelector('[data-testid=debug-breakpoint-row][data-hit=true]')",
                    30000,
                    "resolved breakpoint to be hit after resume",
                )
                hit_location = page.get_by_test_id("debug-location").inner_text()
                hit_row = page.get_by_test_id("debug-breakpoint-row").first
                print(f"breakpoint hit: location={hit_location!r}, row={hit_row.inner_text()!r}", flush=True)
                if BREAKPOINT_SOURCE not in hit_location:
                    raise AssertionError(
                        f"execution stopped at an unexpected location; expected {BREAKPOINT_SOURCE!r}, "
                        f"got {hit_location!r}"
                    )

                print("PASS: line-50 breakpoint resolved and stopped execution", flush=True)
                return 0
    except Exception as exc:
        print(f"FAIL: {exc}", file=sys.stderr, flush=True)
        return 1

if __name__ == "__main__":
    raise SystemExit(main())
