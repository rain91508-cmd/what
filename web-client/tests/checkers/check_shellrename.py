#!/usr/bin/env python3
"""WHAT shell rename gate (found 2026-12-08 while verifying the
re-sim issues): the backing store's own rename never completed
its OPFS sync — the flush timed out and every write on the line
was silently lost, so `mv` and `sed -i` appeared to succeed
(RC=0) but changed nothing. The shell worker now decomposes a
rename into create/write/unlink primitives. This checker pins:
mv to a new name, mv over an existing file, sed -i in place,
and mv of a directory all persist, with no flush warning.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, type_line, term_text, wait_shell_idle
from check_picodemo import opfs_read

from project_zip import project_zip
ZIP = project_zip("picorv32-hello")


def opfs_text(pg, rel):
    r = opfs_read(pg, rel)
    return None if r is None else r.get('text', '')


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('shellrename')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: 'picorv32-hello' in pg.content(), 25))
        show_shell_tab(pg)

        type_line(pg, "sed 's/fib(12)/fib(13)/' include/firmware/hello.c > src/renamed.c")
        wait_shell_idle(pg)
        ck.report('setup-copy-written',
                  'fib(13)' in (opfs_text(pg, 'src/renamed.c') or ''))

        type_line(pg, 'mv src/renamed.c src/moved.c')
        wait_shell_idle(pg)
        pg.wait_for_timeout(400)
        ck.report('mv-new-name-persists',
                  'fib(13)' in (opfs_text(pg, 'src/moved.c') or '')
                  and opfs_text(pg, 'src/renamed.c') is None)

        type_line(pg, 'mv src/moved.c include/firmware/hello.c')
        wait_shell_idle(pg)
        pg.wait_for_timeout(400)
        ck.report('mv-over-existing-persists',
                  'fib(13)' in (opfs_text(pg, 'include/firmware/hello.c') or '')
                  and opfs_text(pg, 'src/moved.c') is None)

        type_line(pg, "sed -i 's/fib(13)/fib(14)/' include/firmware/hello.c")
        wait_shell_idle(pg)
        pg.wait_for_timeout(400)
        ck.report('sed-i-persists',
                  'fib(14)' in (opfs_text(pg, 'include/firmware/hello.c') or ''))

        type_line(pg, 'mkdir -p sub/deep && cp include/firmware/hello.c sub/deep/x.c && mv sub sub2')
        wait_shell_idle(pg)
        pg.wait_for_timeout(400)
        ck.report('mv-directory-persists',
                  'fib(14)' in (opfs_text(pg, 'sub2/deep/x.c') or '')
                  and opfs_text(pg, 'sub/deep/x.c') is None)

        ck.report('no-flush-warning',
                  'flush did not confirm' not in term_text(pg),
                  'the terminal shows no flush warning')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
