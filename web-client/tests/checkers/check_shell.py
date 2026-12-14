#!/usr/bin/env python3
"""Phase 1 regression: the Shell message tab (wasi-sh over OPFS).

No server connection, service workers blocked. Imports the clock
project, then drives the shell: ls/cat/pipes over the project files,
file creation landing on OPFS, cwd/env persistence across one-shot
guests, an edit made in the shell reaching the open editor (the
project model's clean-file refresh), and scratch mode after the
project closes.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from harness2 import Checker, start_browser
from check_splitorigin import menu, wait_for

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "digital-clock.zip")


def show_shell_tab(pg):
    btn = pg.locator('.message-tab-btn[data-tab="shell"]')
    if btn.count() > 0 and btn.first.is_visible():
        btn.first.click()
        return
    pg.locator('.message-tab-menu-btn').click()
    pg.wait_for_timeout(200)
    pg.locator('.message-tab-menu-item[data-tab="shell"]').click()


def term_text(pg):
    return pg.evaluate(
        "() => { const r = document.querySelector('.xterm-rows');"
        " return r ? r.innerText : ''; }"
    )


def wait_shell_idle(pg, timeout=30):
    """The pane drops keystrokes typed while a command runs, and a
    line now also warms the tool instances, so typing must start
    from an idle prompt: last terminal line is the prompt and the
    text is stable."""
    import time

    def idle():
        lines = [l for l in term_text(pg).splitlines() if l.strip()]
        return bool(lines) and lines[-1].rstrip().endswith('$')

    t0 = time.time()
    while time.time() - t0 < timeout:
        if idle():
            before = term_text(pg)
            pg.wait_for_timeout(400)
            if term_text(pg) == before and idle():
                return True
        pg.wait_for_timeout(250)
    return False


def type_line(pg, line):
    wait_shell_idle(pg)
    pg.locator('.shell-pane').click()
    pg.wait_for_timeout(150)
    pg.keyboard.type(line, delay=8)
    pg.keyboard.press('Enter')


def expect_in_term(pg, ck, tag, needle, timeout=25):
    ok = wait_for(lambda: needle in term_text(pg), timeout=timeout)
    ck.report(tag, ok, term_text(pg)[-400:] if not ok else '')


def main():
    ck = Checker('shell')
    _pw, browser, pg = start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2500)

        # Import the clock project.
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        pg.wait_for_timeout(2500)
        ck.report('project-imported', 'digital-clock' in pg.content())

        show_shell_tab(pg)
        pg.wait_for_timeout(800)
        ck.report('shell-tab-open', pg.locator('.shell-pane').count() > 0)

        type_line(pg, 'ls')
        expect_in_term(pg, ck, 'ls-shows-project', 'what-project.json')

        type_line(pg, 'ls src')
        expect_in_term(pg, ck, 'ls-src', 'tb_digital_clock.v')

        type_line(pg, "grep -c '^module' src/digital_clock.v")
        expect_in_term(pg, ck, 'grep-count', '\n1\n')

        type_line(pg, 'echo shelltest > src/note.txt')
        pg.wait_for_timeout(600)
        on_opfs = pg.evaluate(
            """async () => {
              const root = await navigator.storage.getDirectory();
              const projects = await root.getDirectoryHandle('projects');
              const proj = await projects.getDirectoryHandle('digital-clock');
              const src = await proj.getDirectoryHandle('src');
              try {
                const fh = await src.getFileHandle('note.txt');
                return await (await fh.getFile()).text();
              } catch { return null; }
            }"""
        )
        ck.report('shell-write-on-opfs', on_opfs is not None and 'shelltest' in on_opfs,
                  repr(on_opfs))

        type_line(pg, 'cd src')
        pg.wait_for_timeout(400)
        type_line(pg, 'pwd')
        expect_in_term(pg, ck, 'cwd-persists', '/src')

        type_line(pg, 'cd /')
        type_line(pg, 'export SPIKE_X=42')
        pg.wait_for_timeout(400)
        type_line(pg, 'echo val=$SPIKE_X')
        expect_in_term(pg, ck, 'env-persists', 'val=42')

        type_line(pg, "echo '// shell-edit' >> src/digital_clock.v")
        # Wait for the line to fully finish (prompt back and stable)
        # before opening the tab: tool warm-up makes lines slower,
        # and the editor is created from the refreshed model, so it
        # must open after the refresh has landed.
        import time as _t
        t0 = _t.time()
        while _t.time() - t0 < 30:
            lines = [l for l in term_text(pg).splitlines() if l.strip()]
            if lines and lines[-1].rstrip().endswith('$'):
                before = term_text(pg)
                pg.wait_for_timeout(400)
                if term_text(pg) == before:
                    break
            pg.wait_for_timeout(250)
        # Open the live DUT tab: the appended comment must be in the
        # editor (the project model refreshed the clean file). Poll:
        # a shell line now also warms the tool instances, so the
        # refresh can land later than the fixed waits assumed.
        row = pg.locator('.project-file-row', has_text='digital_clock.v').first
        row.dblclick()
        pg.wait_for_timeout(2500)
        # The appended comment is the file's last line: scroll the
        # editor to the end so Monaco renders it.
        editor_text = ''
        for _ in range(12):
            pg.locator('.project-source-window .view-lines').click()
            pg.keyboard.press('Control+End')
            pg.wait_for_timeout(700)
            editor_text = pg.evaluate(
                "() => { const v = document.querySelector('.project-source-window .view-lines');"
                " return v ? v.innerText : ''; }"
            )
            if 'shell-edit' in editor_text:
                break
        ck.report('shell-edit-reaches-editor', 'shell-edit' in editor_text,
                  editor_text[-200:])

        # Close the project: the shell falls back to the scratch root.
        menu(pg, 'Close Project (digital-clock)', bar='Project')
        pg.wait_for_timeout(1200)
        dlg = pg.locator('.unsaved-changes-dialog')
        if dlg.count() > 0 and dlg.first.is_visible():
            pg.get_by_role('button', name='Close without Saving').click()
            pg.wait_for_timeout(1000)
        show_shell_tab(pg)
        pg.wait_for_timeout(600)
        type_line(pg, 'echo scratch-ok > s.txt; cat s.txt')
        expect_in_term(pg, ck, 'scratch-mode-works', 'scratch-ok')
    finally:
        ck.summary()
        browser.close()


if __name__ == '__main__':
    main()
