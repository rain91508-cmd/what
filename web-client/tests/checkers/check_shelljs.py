#!/usr/bin/env python3
"""WHAT shell JS scripting gate (feature, 2026-12-08): a `js`
host builtin runs a JavaScript file against the project
filesystem — argv/env, a synchronous fs surface, print/console,
exit codes — from the shell prompt and from Makefile recipes.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, type_line, term_text, wait_shell_idle
from check_picodemo import opfs_read, term_has

ZIP = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "examples", "projects", "picorv32-hello.zip")

GEN_JS = """// checker fixture: report the fib argument and stamp a file.
const src = fs.readFile('src/hello.c');
const m = src.match(/fib\\((\\d+)\\)/);
if (!m) { console.error('no fib call found'); exit(2); }
print('gen: fib arg is', m[1]);
print('argv:', argv.join(' '));
fs.writeFile('build/fibinfo.txt', 'fib(' + m[1] + ')\\n');
"""

BOOM_JS = "throw new Error('kaboom from script');\n"
EXIT_JS = "print('about to exit');\nexit(3);\n"


def opfs_write(pg, rel, text):
    return pg.evaluate("""async ({ rel, text }) => {
      let dir = await navigator.storage.getDirectory();
      dir = await dir.getDirectoryHandle('projects');
      dir = await dir.getDirectoryHandle('picorv32-hello');
      const parts = rel.split('/');
      for (let i = 0; i < parts.length - 1; i++)
        dir = await dir.getDirectoryHandle(parts[i], { create: true });
      const fh = await dir.getFileHandle(parts[parts.length - 1],
        { create: true });
      const w = await fh.createWritable();
      await w.write(text);
      await w.close();
      return true;
    }""", {'rel': rel, 'text': text})


def opfs_text(pg, rel):
    r = opfs_read(pg, rel)
    return None if r is None else r.get('text', '')


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('shelljs')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  wait_for(lambda: 'picorv32-hello' in pg.content(), 25))
        opfs_write(pg, 'gen.js', GEN_JS)
        opfs_write(pg, 'boom.js', BOOM_JS)
        opfs_write(pg, 'exit.js', EXIT_JS)
        show_shell_tab(pg)

        type_line(pg, 'js gen.js alpha beta; echo rc=$?')
        ck.report('script-runs-with-argv',
                  term_has(pg, 'gen: fib arg is 12', 30)
                  and term_has(pg, 'argv: gen.js alpha beta', 5)
                  and term_has(pg, 'rc=0', 5))
        ck.report('script-wrote-file',
                  (opfs_text(pg, 'build/fibinfo.txt') or '').strip() == 'fib(12)')

        type_line(pg, 'js boom.js; echo rc=$?')
        ck.report('throwing-script-fails-with-message',
                  term_has(pg, 'kaboom from script', 30)
                  and term_has(pg, 'rc=1', 5))

        type_line(pg, 'js exit.js; echo rc=$?')
        ck.report('exit-code-propagates',
                  term_has(pg, 'about to exit', 30)
                  and term_has(pg, 'rc=3', 5))

        type_line(pg, 'js nope.js; echo rc=$?')
        ck.report('missing-script-fails',
                  term_has(pg, 'rc=1', 30))

        # Makefile recipe integration: a `gen` target whose
        # recipe is the js command.
        mk = opfs_text(pg, 'Makefile') or ''
        opfs_write(pg, 'Makefile', mk + '\n\ngen:\n\tjs gen.js\n')
        type_line(pg, 'rm -f build/fibinfo.txt')
        wait_shell_idle(pg)
        type_line(pg, 'make gen; echo rc=$?')
        ck.report('make-recipe-runs-js',
                  term_has(pg, 'rc=0', 60)
                  and (opfs_text(pg, 'build/fibinfo.txt') or '').strip() == 'fib(12)')
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
