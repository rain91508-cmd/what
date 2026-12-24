#!/usr/bin/env python3
"""WHAT shell Phase 4 gate: TCC as a shell tool (both RISC-V
targets) + lazy background tool downloads.

Scratch mode (no project): C files are written straight into the
shell-scratch OPFS folder, then compiled/linked from the Shell
tab. Objects are read back from OPFS and checked as real ELF
(class, type, e_machine=243). A second context delays the
tcc64.wasm route to prove the UI/shell stay alive while a tool
downloads, and that a command needing the tool blocks until the
download lands.
"""
import os
import base64
import sys
import time
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import harness2
from check_shell import show_shell_tab, term_text, type_line, wait_shell_idle
from checker_env import CLIENT_DIST

FEAT = r'''
#include <stddef.h>
#include <stdarg.h>
static long long acc;
long long mul_ll(long long a, long long b) { return a * b; }
int fib(int n) { return n < 2 ? n : fib(n-1) + fib(n-2); }
struct P { int x; long long y; };
int use_struct(struct P *p) { return p->x + (int)p->y; }
double dadd(double a, double b) { return a + b; }
int sum(int n, ...) { va_list ap; va_start(ap, n); int s = 0;
  for (int i = 0; i < n; i++) s += va_arg(ap, int); va_end(ap); return s; }
int main(void) { acc = mul_ll(3, 4);
  return fib(10) + use_struct(0) + (int)dadd(1.5, 2.5) + sum(2, 1, 2); }
'''

MIN32 = r'''
int fib(int n) { return n < 2 ? n : fib(n-1) + fib(n-2); }
struct P { int x; int y; };
int use_struct(struct P *p) { return p->x + p->y; }
int main(void) { return fib(10) + use_struct(0); }
'''

LINK64 = r'''
long long table[4];
long long div_ll(long long a, long long b) { return a / b; }
void _start(void) { table[0] = div_ll(100, 7); table[1] = table[0] * 3 + 1;
  for (;;) { } }
'''

LINK32 = r'''
int table[4];
int div_i(int a, int b) { return a / b; }
void _start(void) { table[0] = div_i(100, 7); table[1] = table[0] * 3 + 1;
  for (;;) { } }
'''

FILES = {'feat.c': FEAT, 'min.c': MIN32, 'link64.c': LINK64, 'link32.c': LINK32}


def write_scratch(pg, name, text):
    pg.evaluate(
        """async ([name, text]) => {
          const root = await navigator.storage.getDirectory();
          const dir = await root.getDirectoryHandle('shell-scratch',
            { create: true });
          const fh = await dir.getFileHandle(name, { create: true });
          const w = await fh.createWritable();
          await w.write(text);
          await w.close();
        }""",
        [name, text],
    )


def read_scratch(pg, name):
    b64 = pg.evaluate(
        """async (name) => {
          try {
            const root = await navigator.storage.getDirectory();
            const dir = await root.getDirectoryHandle('shell-scratch');
            const fh = await dir.getFileHandle(name);
            const f = await fh.getFile();
            const buf = new Uint8Array(await f.arrayBuffer());
            let s = '';
            for (const b of buf) s += String.fromCharCode(b);
            return btoa(s);
          } catch { return ''; }
        }""",
        name,
    )
    return base64.b64decode(b64) if b64 else b''


def is_elf(data, cls=None, typ=None):
    if len(data) < 20 or data[:4] != b'\x7fELF':
        return False
    if cls is not None and data[4] != cls:
        return False
    if typ is not None and int.from_bytes(data[16:18], 'little') != typ:
        return False
    return int.from_bytes(data[18:20], 'little') == 243


def term_has(pg, needle, timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        if needle in term_text(pg):
            return True
        time.sleep(0.4)
    return False


def read_scratch_wait(pg, name, timeout=12):
    """The shell flush lands a beat after the rc echo; poll."""
    end = time.time() + timeout
    while time.time() < end:
        data = read_scratch(pg, name)
        if data:
            return data
        time.sleep(0.5)
    return b''


def run_rc(pg, line, timeout=60):
    """Run a line ending with an rc echo; return True on rc=0."""
    type_line(pg, f'{line}; echo rc=$?')
    return term_has(pg, 'rc=0', timeout)


def start_slow_tcc_server(delay=8):
    wasm = (CLIENT_DIST / 'tcc' / 'tcc64.wasm').read_bytes()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            time.sleep(delay)
            self.send_response(200)
            self.send_header('Content-Type', 'application/wasm')
            self.send_header('Content-Length', str(len(wasm)))
            self.send_header('Access-Control-Allow-Origin', '*')
            self.end_headers()
            self.wfile.write(wasm)

        def log_message(self, *args):
            pass

    srv = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, f'http://127.0.0.1:{srv.server_address[1]}/tcc64.wasm'


def main():
    harness2.URL = harness2.configured_url('http://127.0.0.1:18081/')
    ck = harness2.Checker('shelltcc')
    pw, browser, pg = harness2.start_browser(ck)
    try:
        pg.goto(harness2.URL)
        pg.wait_for_timeout(2500)
        show_shell_tab(pg)
        for name, text in FILES.items():
            write_scratch(pg, name, text)

        ck.report('tcc64-compiles', run_rc(pg, 'tcc64 -c feat.c -o feat64.o'),
                  'full-feature C -> object')
        obj = read_scratch_wait(pg, "feat64.o")
        ck.report('tcc64-elf64', is_elf(obj, cls=2, typ=1),
                  f'{len(obj)} bytes')

        ck.report('tcc32-compiles', run_rc(pg, 'tcc32 -c min.c -o min32.o'),
                  'int-only C -> object')
        obj = read_scratch_wait(pg, "min32.o")
        ck.report('tcc32-elf32', is_elf(obj, cls=1, typ=1),
                  f'{len(obj)} bytes')

        ck.report('tcc-default-is-64', run_rc(pg, 'tcc -c feat.c -o def.o'),
                  'plain tcc targets rv64')
        ck.report('tcc-default-elf64',
                  is_elf(read_scratch_wait(pg, "def.o"), cls=2, typ=1), '')

        ck.report('tcc64-links', run_rc(pg, 'tcc64 -nostdlib link64.c -o prog64.elf'),
                  'freestanding link with libtcc1')
        ck.report('tcc64-elf-exec',
                  is_elf(read_scratch_wait(pg, "prog64.elf"), cls=2, typ=2), '')

        ck.report('tcc32-links', run_rc(pg, 'tcc32 -nostdlib link32.c -o prog32.elf'),
                  'freestanding link with libtcc1')
        ck.report('tcc32-elf-exec',
                  is_elf(read_scratch_wait(pg, "prog32.elf"), cls=1, typ=2), '')

        type_line(pg, 'tcc64 -c nope.c; echo rc=$?')
        ok = term_has(pg, 'rc=1', 30) and term_has(pg, 'no such file', 5)
        ck.report('tcc-missing-file-rc1', ok, 'missing source fails rc=1')

        # --- lazy download gate, in a fresh context whose tcc64
        # wasm route is delayed: the shell must stay usable, the
        # status strip must show the download, and the tcc command
        # must block until the download lands.
        slow_srv, slow_url = start_slow_tcc_server(delay=8)
        ctx2 = browser.new_context(service_workers='block',
                                   viewport={'width': 1600, 'height': 950})
        ctx2.route('**/tcc/tcc64.wasm', lambda route: route.continue_(url=slow_url))
        try:
            pg2 = ctx2.new_page()
            pg2.goto(harness2.URL)
            pg2.wait_for_timeout(2500)
            show_shell_tab(pg2)
            type_line(pg2, 'echo ui-alive')
            alive = term_has(pg2, 'ui-alive', 10)
            ck.report('ui-alive-during-download', alive,
                      'shell answers while tcc64 is still downloading')
            strip_txt = ''
            end = time.time() + 30
            while time.time() < end:
                strip = pg2.locator('.shell-tools-status')
                strip_txt = strip.inner_text() if strip.count() else ''
                if 'TCC (RISC-V 64)' in strip_txt:
                    break
                time.sleep(0.5)
            ck.report('download-status-strip', 'TCC (RISC-V 64)' in strip_txt,
                      strip_txt.strip()[:60])
            write_scratch(pg2, 'feat.c', FEAT)
            type_line(pg2, 'tcc64 -c feat.c -o lazy.o; echo rc=$?')
            waited = term_has(pg2, 'waiting for tool download', 15)
            done = term_has(pg2, 'rc=0', 60)
            ck.report('command-blocks-until-download', waited and done,
                      f'waited={waited} done={done}')
            ck.report('lazy-object-is-elf64',
                      is_elf(read_scratch_wait(pg2, "lazy.o"), cls=2, typ=1), '')
        finally:
            ctx2.close()
            slow_srv.shutdown()
            slow_srv.server_close()
    finally:
        ck.summary()
        browser.close()
        pw.stop()


if __name__ == '__main__':
    main()
