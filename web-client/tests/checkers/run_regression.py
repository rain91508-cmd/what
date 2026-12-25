#!/usr/bin/env python3
"""Run the WHAT browser regression suites on a local CI host.

Starts the WHAT server on 127.0.0.1:18080 with examples/cva6_test.kdb
exposed as `cva6`, then starts a COOP/COEP reverse proxy on
127.0.0.1:18081. Checkers load the client from the proxy (so browser
debug sessions are cross-origin isolated) and connect to the API on
18080. The suites below are the basic and in-repo project regressions
that do not need external fixtures.
"""
from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

CHECKER_DIR = Path(__file__).resolve().parent
REPO_ROOT = CHECKER_DIR.parents[2]
DIST = Path(os.environ.get("WHAT_DIST_DIR", REPO_ROOT / "web-client" / "dist")).expanduser().resolve()
SERVER_BIN = Path(
    os.environ.get("WHAT_SERVER_BIN", REPO_ROOT / "server" / "target" / "release" / "what-server")
).expanduser().resolve()
CVA6_KDB = REPO_ROOT / "examples" / "cva6_test.kdb"

SERVER_PORT = 18080
PROXY_PORT = 18081

# Checkers that need more RAM than a GitHub-hosted runner provides.
# They stay in their local suites; CI skips them with --ci.
CI_EXCLUDED_CHECKERS = {
    "check_veer_gate.py",
}

SUITES: dict[str, list[str]] = {
    "basic": [
        "check_toolbar.py",
        "check_search.py",
        "check_loads.py",
        "check_tabui.py",
        "check_shelltcc.py",
    ],
    "project-digital-clock": [
        "check_annotate.py",
        "check_gate_diagram_reopen.py",
        "check_jumpreuse.py",
        "check_livetrace.py",
        "check_localnoconnect.py",
        "check_msgtabs.py",
        "check_reopen.py",
        "check_resim.py",
        "check_resim2.py",
        "check_shell.py",
        "check_shellmake.py",
        "check_shellsim.py",
        "check_splitorigin.py",
        "check_wavefallback.py",
    ],
    "project-picorv32": [
        "check_explorer.py",
        "check_localsim.py",
        "check_picodemo.py",
        "check_resim_btn.py",
        "check_save_toolbar.py",
        "check_shelljs.py",
        "check_shellrename.py",
        "check_staticproj.py",
        "check_staticproj_default.py",
        "check_wavedraw.py",
        "check_waveflat.py",
        "check_wavefuzz.py",
        "check_wavegap.py",
        "check_waveprobe.py",
        "check_waverender.py",
        "check_waveresim.py",
        "check_wavetrue.py",
    ],
    "project-e203": [
        "check_bigfile_scroll.py",
        "check_e203.py",
        "check_e203_debug.py",
        "check_e203_gate.py",
    ],
    "project-ditdah": [
        "check_bp_source.py",
        "check_disasm.py",
        "check_ditdah.py",
        "check_ditdah_debug.py",
    ],
    "project-verilator-sim": [
        "check_cv32e40p.py",
        "check_ibex.py",
        "check_veer.py",
    ],
    "project-verilator-debug": [
        "check_cv32e40p_debug.py",
        "check_ibex_debug.py",
        "check_veer_debug.py",
    ],
    "project-verilator-gate": [
        "check_cv32e40p_gate.py",
        "check_ibex_gate.py",
        "check_veer_gate.py",
    ],
}


def wait_http(url: str, proc: subprocess.Popen | None = None, timeout: float = 60) -> None:
    deadline = time.monotonic() + timeout
    last_error = "not ready"
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"process exited early with status {proc.returncode}")
        try:
            with urllib.request.urlopen(url, timeout=2):
                return
        except Exception as exc:  # noqa: BLE001 - report the last connection error
            last_error = str(exc)
            time.sleep(0.25)
    raise RuntimeError(f"timed out waiting for {url}: {last_error}")


class CoopProxyHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    target = f"http://127.0.0.1:{SERVER_PORT}"

    def _proxy(self) -> None:
        length = int(self.headers.get("Content-Length", "0") or "0")
        body = self.rfile.read(length) if length else None
        headers = {
            key: value
            for key, value in self.headers.items()
            if key.lower() not in {"host", "connection", "accept-encoding", "content-length", "transfer-encoding"}
        }
        request = urllib.request.Request(
            self.target + self.path,
            data=body,
            headers=headers,
            method=self.command,
        )
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                data = response.read()
                self.send_response(response.status)
                for key, value in response.headers.items():
                    if key.lower() in {"connection", "transfer-encoding", "content-length"}:
                        continue
                    self.send_header(key, value)
                self._isolation_headers()
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(data)
        except urllib.error.HTTPError as exc:
            data = exc.read()
            self.send_response(exc.code)
            for key, value in exc.headers.items():
                if key.lower() in {"connection", "transfer-encoding", "content-length"}:
                    continue
                self.send_header(key, value)
            self._isolation_headers()
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(data)
        except Exception as exc:  # noqa: BLE001 - surface proxy failures to the browser
            data = str(exc).encode()
            self.send_response(502)
            self._isolation_headers()
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(data)

    def _isolation_headers(self) -> None:
        self.send_header("Cross-Origin-Opener-Policy", "same-origin")
        self.send_header("Cross-Origin-Embedder-Policy", "require-corp")

    def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler API
        self._proxy()

    def do_HEAD(self) -> None:  # noqa: N802
        self._proxy()

    def do_POST(self) -> None:  # noqa: N802
        self._proxy()

    def do_PUT(self) -> None:  # noqa: N802
        self._proxy()

    def do_DELETE(self) -> None:  # noqa: N802
        self._proxy()

    def do_OPTIONS(self) -> None:  # noqa: N802
        self._proxy()

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        pass


def start_host() -> tuple[subprocess.Popen, ThreadingHTTPServer, Path]:
    if not SERVER_BIN.is_file():
        raise RuntimeError(f"WHAT server binary not found: {SERVER_BIN}")
    if not DIST.is_dir():
        raise RuntimeError(f"built web client not found: {DIST}")
    if not CVA6_KDB.is_file():
        raise RuntimeError(f"cva6 fixture not found: {CVA6_KDB}")

    root = Path(tempfile.mkdtemp(prefix="what-ci-host-"))
    kdb_dir = root / "kdb"
    wave_dir = root / "waves"
    kdb_dir.mkdir()
    wave_dir.mkdir()
    shutil.copy2(CVA6_KDB, kdb_dir / "cva6.kdb")
    log_path = root / "server.log"
    log = log_path.open("w")
    server = subprocess.Popen(
        [
            str(SERVER_BIN),
            "--host", "127.0.0.1",
            "--port", str(SERVER_PORT),
            "--kdb-dir", str(kdb_dir),
            "--wave-dir", str(wave_dir),
            "--web-dir", str(DIST),
        ],
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        wait_http(f"http://127.0.0.1:{SERVER_PORT}/health", server, timeout=60)
    except Exception:
        server.terminate()
        log.close()
        details = log_path.read_text(errors="replace")[-2000:]
        raise RuntimeError(f"WHAT server failed to start. {details}")

    proxy = ThreadingHTTPServer(("127.0.0.1", PROXY_PORT), CoopProxyHandler)
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    try:
        wait_http(f"http://127.0.0.1:{PROXY_PORT}/health", timeout=30)
    except Exception:
        proxy.shutdown()
        proxy.server_close()
        server.terminate()
        log.close()
        raise
    return server, proxy, root


def stop_host(server: subprocess.Popen, proxy: ThreadingHTTPServer, root: Path) -> None:
    proxy.shutdown()
    proxy.server_close()
    if server.poll() is None:
        server.terminate()
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait(timeout=5)
    shutil.rmtree(root, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", choices=sorted(SUITES), required=True)
    parser.add_argument("--list", action="store_true", help="list checkers in the suite and exit")
    parser.add_argument("--ci", action="store_true", help="skip checkers that exceed GitHub-hosted runner resources")
    args = parser.parse_args()

    checkers = SUITES[args.suite]
    if args.ci:
        checkers = [c for c in checkers if c not in CI_EXCLUDED_CHECKERS]
    if args.list:
        print("\n".join(checkers))
        return 0

    server, proxy, root = start_host()
    env = os.environ.copy()
    env.update({
        "WHAT_URL": f"http://127.0.0.1:{PROXY_PORT}/",
        "WHAT_API_PORT": str(SERVER_PORT),
        "WHAT_SERVER_BIN": str(SERVER_BIN),
        "WHAT_DIST_DIR": str(DIST),
        "WHAT_CVA6_KDB": str(CVA6_KDB),
        "WHAT_STATIC_KDB": str(CVA6_KDB),
        "PYTHONUNBUFFERED": "1",
    })
    failures: list[str] = []
    try:
        for checker in checkers:
            print(f"::group::{checker}", flush=True)
            result = subprocess.run(
                [sys.executable, str(CHECKER_DIR / checker)],
                cwd=CHECKER_DIR,
                env=env,
            )
            print("::endgroup::", flush=True)
            if result.returncode != 0:
                failures.append(checker)
                print(f"::error::{checker} failed with exit code {result.returncode}", flush=True)
    finally:
        stop_host(server, proxy, root)

    if failures:
        print(f"FAILED {len(failures)}/{len(checkers)} checkers: {', '.join(failures)}", flush=True)
        return 1
    print(f"PASSED {len(checkers)}/{len(checkers)} checkers in suite {args.suite}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
