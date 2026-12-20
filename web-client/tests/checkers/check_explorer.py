#!/usr/bin/env python3
"""WHAT file explorer gate (explorer grill, 2026-12-08).

On the picorv32-hello project: the Files panel is a true folder
tree (everything but what-state.json), manifest members are
badged, files open by extension with per-language highlighting
(C for hello.c, JSON for what-project.json, shell for the
Makefile), binaries open in the hex viewer, explorer edits save
back, CRUD works with manifest auto-sync, and membership toggles
without touching the file.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, type_line, wait_shell_idle

from project_zip import project_zip
ZIP = project_zip("picorv32-hello")
PROJ = 'picorv32-hello'
HELLO = 'include/firmware/hello.c'


def show_files(pg):
    pg.evaluate("""() => {
      const b = [...document.querySelectorAll('button, [role=tab], div, span')]
        .find(e => (e.innerText || '').trim() === 'Files');
      if (b) b.click();
    }""")
    pg.wait_for_timeout(600)


def row(pg, path):
    return pg.evaluate("""(path) => {
      const el = document.querySelector(
        `.project-file-row[data-path="${path}"]`);
      return el ? true : false;
    }""", path)


def click_row(pg, path, dbl=False):
    box = pg.evaluate("""(path) => {
      const el = document.querySelector(
        `.project-file-row[data-path="${path}"]`);
      if (!el) return null;
      el.scrollIntoView();
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""", path)
    if not box:
        return False
    if dbl:
        pg.mouse.dblclick(box['x'], box['y'])
    else:
        pg.mouse.click(box['x'], box['y'])
    pg.wait_for_timeout(500)
    return True


def reveal_row(pg, path):
    # Rows render only under expanded folders ('include' starts
    # expanded, deeper folders collapsed), and a tree refresh (e.g.
    # after a shell build) can collapse them again. Click an
    # ancestor folder only when its child row is not yet rendered —
    # a folder click toggles, so never click one whose child
    # already shows.
    parts = path.split('/')
    for i in range(1, len(parts)):
        folder = '/'.join(parts[:i])
        child = '/'.join(parts[:i + 1])
        if row(pg, path) or row(pg, child):
            continue
        click_row(pg, folder)
    return row(pg, path)


def mode_id(pg, data_file):
    return pg.evaluate("""(df) => {
      const w = document.querySelector(
        `.project-source-window[data-file="${df}"]`);
      return w ? (w.getAttribute('data-language') || '') : null;
    }""", data_file)


def panel_button(pg, text):
    box = pg.evaluate("""(label) => {
      const b = [...document.querySelectorAll('.design-browser-panel button')]
        .find(x => x.textContent.trim() === label && !x.disabled);
      if (!b) return null;
      const r = b.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    }""", text)
    if not box:
        return False
    pg.mouse.click(box['x'], box['y'])
    pg.wait_for_timeout(400)
    return True


def opfs_read(pg, rel):
    return pg.evaluate(
        """async (rel) => {
          try {
            const root = await navigator.storage.getDirectory();
            let dir = await root.getDirectoryHandle('projects');
            dir = await dir.getDirectoryHandle('PROJNAME');
            const parts = rel.split('/');
            for (let i = 0; i < parts.length - 1; i++)
              dir = await dir.getDirectoryHandle(parts[i]);
            const fh = await dir.getFileHandle(parts[parts.length - 1]);
            return await (await fh.getFile()).text();
          } catch { return null; }
        }""".replace('PROJNAME', PROJ),
        rel,
    )


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('explorer')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: PROJ in pg.content(), 25))
        show_files(pg)

        ck.report('tree-lists-root-files',
                  wait_for(lambda: row(pg, 'Makefile'), 15) and
                  row(pg, 'what-project.json') and row(pg, 'src'))
        ck.report('state-json-hidden', not row(pg, 'what-state.json'))
        ck.report('src-expanded-with-members',
                  reveal_row(pg, 'src/picorv32.v') and
                  row(pg, 'src/picorv32_gate_top.v'))
        ck.report('firmware-row-visible',
                  reveal_row(pg, HELLO),
                  'hello.c listed under include/firmware')
        badge = pg.evaluate("""() => {
          const el = document.querySelector(
            '.project-file-row[data-path="include/firmware/hello.c"] .project-member-badge');
          return !!el;
        }""")
        ck.report('member-badge', badge, 'hello.c badged as project source')

        # Build in the shell; the tree must pick up build/ by itself.
        show_shell_tab(pg)
        type_line(pg, 'make')
        wait_shell_idle(pg, timeout=150)
        show_files(pg)
        ck.report('tree-refreshes-after-shell-build',
                  wait_for(lambda: reveal_row(pg, 'build/design.kdb')
                           or None, 20) and
                  row(pg, 'build/hello.elf'),
                  'build/ appears without a manual refresh')
        art = pg.evaluate("""() => {
          const el = document.querySelector(
            '.project-file-row[data-path="build/design.kdb"]');
          return el ? el.getAttribute('data-artifact') : null;
        }""")
        ck.report('artifact-row-compat', art == 'design.kdb')

        # Makefile opens as a shell-language editor tab and saves.
        click_row(pg, 'Makefile', dbl=True)
        win = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='Makefile']"), 10)
        ck.report('makefile-tab', bool(win))
        ck.report('makefile-language', mode_id(pg, 'Makefile') == 'shell',
                  f"mode={mode_id(pg, 'Makefile')}")
        if win:
            ed = pg.locator(
                ".project-source-window[data-file='Makefile'] .monaco-editor"
            ).first
            ed.click()
            pg.keyboard.press('Control+End')
            pg.keyboard.type('\n# explorer-check\n')
            pg.wait_for_timeout(400)
            pg.keyboard.press('Control+s')
            pg.wait_for_timeout(1200)
            mk = opfs_read(pg, 'Makefile')
            ck.report('explorer-edit-saves',
                      bool(mk) and 'explorer-check' in mk)

        # hello.c is a manifest member: full-path tab, C language.
        # (The build refresh re-collapsed the tree; reveal again.)
        reveal_row(pg, HELLO)
        click_row(pg, HELLO, dbl=True)
        win = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='include/firmware/hello.c']"),
            10)
        ck.report('hello-tab', bool(win))
        ck.report('hello-language-c', mode_id(pg, HELLO) == 'c',
                  f"mode={mode_id(pg, HELLO)}")

        # what-project.json: JSON language, opens fine.
        click_row(pg, 'what-project.json', dbl=True)
        win = wait_for(lambda: pg.query_selector(
            ".project-source-window[data-file='what-project.json']"), 10)
        ck.report('manifest-json-tab', bool(win))
        ck.report('manifest-json-language',
                  mode_id(pg, 'what-project.json') == 'json',
                  f"mode={mode_id(pg, 'what-project.json')}")

        # The ELF opens in the hex viewer showing the ELF magic.
        click_row(pg, 'build/hello.elf', dbl=True)
        hexwin = wait_for(lambda: pg.query_selector(
            ".hex-window[data-file='build/hello.elf']"), 10)
        hextext = ''
        if hexwin:
            hextext = pg.evaluate("""() =>
              document.querySelector('.hex-window').innerText""")
        ck.report('hex-viewer-elf', '7f 45 4c 46' in hextext,
                  'ELF magic visible in hex view')

        # CRUD: create a file at root, a folder, rename, delete.
        # (Select a root-level file first so New targets the root.)
        show_files(pg)
        click_row(pg, 'Makefile')
        panel_button(pg, 'New File')
        inp = pg.locator('.design-browser-panel input:not([type=file])').first
        inp.fill('notes.txt')
        inp.press('Enter')
        ck.report('crud-create-file',
                  wait_for(lambda: row(pg, 'notes.txt'), 10))
        click_row(pg, 'Makefile')
        panel_button(pg, 'New Folder')
        inp = pg.locator('.design-browser-panel input:not([type=file])').first
        inp.fill('docs')
        inp.press('Enter')
        ck.report('crud-create-folder',
                  wait_for(lambda: row(pg, 'docs'), 10))
        click_row(pg, 'notes.txt')
        panel_button(pg, 'Rename')
        inp = pg.locator('.project-file-row-editing input').first
        inp.fill('notes2.txt')
        inp.press('Enter')
        ck.report('crud-rename',
                  wait_for(lambda: row(pg, 'notes2.txt'), 10) and
                  not row(pg, 'notes.txt'))
        click_row(pg, 'notes2.txt')
        panel_button(pg, 'Delete')
        pg.wait_for_timeout(400)
        # The confirm strip's Delete is the LAST one in DOM order
        # (the action-row Delete would just re-arm the strip).
        box = pg.evaluate("""() => {
          const bs = [...document.querySelectorAll(
            '.design-browser-panel button')]
            .filter(x => x.textContent.trim() === 'Delete' && !x.disabled);
          const b = bs[bs.length - 1];
          if (!b) return null;
          const r = b.getBoundingClientRect();
          return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
        }""")
        if box:
            pg.mouse.click(box['x'], box['y'])
            pg.wait_for_timeout(400)
        ck.report('crud-delete',
                  wait_for(lambda: not row(pg, 'notes2.txt'), 10))

        # Membership toggle: remove hello.c from the project (the
        # file stays), then add it back.
        reveal_row(pg, HELLO)
        click_row(pg, HELLO)
        panel_button(pg, 'Remove from Project')
        pg.wait_for_timeout(800)
        manifest = opfs_read(pg, 'what-project.json')
        badge = pg.evaluate("""() => {
          const el = document.querySelector(
            '.project-file-row[data-path="include/firmware/hello.c"] .project-member-badge');
          return !!el;
        }""")
        ck.report('remove-from-project',
                  bool(manifest) and '"hello.c"' not in manifest and
                  not badge and row(pg, HELLO),
                  'badge gone, manifest updated, file kept')
        reveal_row(pg, HELLO)
        click_row(pg, HELLO)
        panel_button(pg, 'Add to Project')
        pg.wait_for_timeout(800)
        manifest = opfs_read(pg, 'what-project.json')
        ck.report('add-to-project',
                  bool(manifest) and '"hello.c"' in manifest)

        # Guard: what-project.json cannot be deleted from the panel.
        click_row(pg, 'what-project.json')
        del_enabled = pg.evaluate("""() => {
          const b = [...document.querySelectorAll('.design-browser-panel button')]
            .find(x => x.textContent.trim() === 'Delete');
          return b ? !b.disabled : null;
        }""")
        ck.report('manifest-delete-guarded', del_enabled is False)
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
