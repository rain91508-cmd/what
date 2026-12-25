#!/usr/bin/env python3
"""WHAT ditdah-a1-hello demo gate (ad-hoc, 2026-12-16).

Imports the examples/projects/ditdah-a1-hello tree (packed on
demand by project_zip), builds it from the
Shell tab with make (verilator -> what-kdb -> clang++ -> elf2hex),
runs make sim (wasirun) and checks the console carries both harts'
"hart N online" lines (the two harts print concurrently, so the
byte stream interleaves the two lines character-wise; the check is
an interleaving/subsequence test, not a substring test), WHAT_DONE,
and the OPFS artifacts build/design.kdb + build/dump.fst.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_splitorigin import menu, wait_for
from check_shell import show_shell_tab, term_text, type_line

from project_zip import project_zip
ZIP = project_zip("ditdah-a1-hello")
PROJ = 'ditdah-a1-hello'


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
            const f = await fh.getFile();
            return { size: f.size,
                     text: await f.slice(0, 200000).text() };
          } catch { return null; }
        }""".replace('PROJNAME', PROJ),
        rel,
    )


def opfs_wait(pg, rel, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        got = opfs_read(pg, rel)
        if got:
            return got
        time.sleep(2)
    return None


def is_subseq(s, pat):
    it = iter(s)
    return all(any(c == ch for c in it) for ch in pat)


def main():
    # check_splitorigin's import chain repoints harness2.URL at the
    # 18099 scratch server; pin it back to the production tunnel.
    harness2.URL = 'http://127.0.0.1:18081/'
    ck = harness2.Checker('ditdah')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2000)
        # A local mirror can be selected with WHAT_TOOLCHAIN_BASE;
        # otherwise the client uses the default CDN toolchain.
        toolchain_base = os.environ.get('WHAT_TOOLCHAIN_BASE')
        if toolchain_base:
            pg.evaluate("(base) => localStorage.setItem('what:toolchainBase', base)", toolchain_base)
            pg.reload()
            pg.wait_for_timeout(3000)
        menu(pg, 'Import Project...', bar='Project')
        pg.wait_for_timeout(600)
        pg.locator("input[type=file][accept='.zip']").first.set_input_files(ZIP)
        ck.report('project-imported',
                  bool(wait_for(lambda: PROJ in pg.content(), 30)))

        mk = opfs_wait(pg, 'Makefile', timeout=30)
        ck.report('makefile-at-root',
                  bool(mk) and 'what_tier_a_ditdah' in (mk['text'] or ''),
                  'root Makefile restored by import')

        show_shell_tab(pg)
        # Warm the toolchain first: in a fresh profile the first
        # verilator/clang++ use downloads the pinned packages; a
        # make recipe that hits an unwarmed tool fails 'not found'.
        type_line(pg, 'verilator --version')
        warm = wait_for(lambda: 'Verilator' in term_text(pg), timeout=600, poll=2)
        ck.report('toolchain-warm', bool(warm), term_text(pg)[-200:])
        type_line(pg, 'make')
        t0 = time.time()
        sim = None
        while time.time() - t0 < 9000:
            sim = opfs_read(pg, 'build/sim.wasm')
            if sim:
                break
            if int(time.time() - t0) % 240 < 4:
                ck.say(f'make running {int(time.time()-t0)}s; term tail:',
                       term_text(pg)[-200:].replace('\n', ' | '))
            time.sleep(3)
        ck.report('make-sim-wasm', bool(sim),
                  f'after {int(time.time()-t0)}s')
        fw = opfs_wait(pg, 'build/firmware64.hex', timeout=120)
        kdb = opfs_read(pg, 'build/design.kdb')
        ck.report('make-artifacts', bool(fw) and bool(kdb),
                  f'fw={bool(fw)} kdb={bool(kdb)}')
        if not sim:
            ck.say('term tail at make timeout:', term_text(pg)[-600:])
            ck.summary()
            return

        type_line(pg, 'make sim')
        ok = wait_for(
            lambda: 'WHAT_DONE' in term_text(pg) or 'WHAT_TIMEOUT' in term_text(pg),
            timeout=1200, poll=2)
        txt = term_text(pg)
        ck.say('sim term tail:', txt[-500:])
        # The two harts print concurrently; the byte stream
        # interleaves the two lines character-wise (native run:
        # "hhaarrtt  10  oonnlliinnee"), so each line is checked as
        # a subsequence, never as a substring.
        both = (is_subseq(txt, 'hart 0 online')
                and is_subseq(txt, 'hart 1 online'))
        ck.report('sim-both-harts', bool(ok) and both,
                  f'done={"WHAT_DONE" in txt} timeout={"WHAT_TIMEOUT" in txt}')
        fst = opfs_wait(pg, 'build/dump.fst', timeout=60)
        ck.report('dump-fst', bool(fst) and fst['size'] > 0,
                  f"size={(fst or {}).get('size')}")
        ck.summary()
    finally:
        try:
            browser.close()
            pw.stop()
        except Exception:
            pass


if __name__ == '__main__':
    main()
