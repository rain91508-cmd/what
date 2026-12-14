"""Host-independent environment helpers for browser regression checkers."""
from __future__ import annotations

import atexit
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

CHECKER_DIR = Path(__file__).resolve().parent
REPO_ROOT = CHECKER_DIR.parents[2]
CLIENT_DIST = Path(os.environ.get("WHAT_DIST_DIR", REPO_ROOT / "web-client" / "dist")).expanduser().resolve()
SERVER_BIN = Path(os.environ.get("WHAT_SERVER_BIN", REPO_ROOT / "server" / "target" / "release" / "what-server")).expanduser().resolve()


class CheckerSetupError(RuntimeError):
    """An actionable missing-input or local setup error."""


def configured_url(default: str) -> str:
    """Return WHAT_URL when set, otherwise the checker's usual local URL."""
    return os.environ.get("WHAT_URL", default).rstrip("/") + "/"


def fixture_path(env_name: str, *defaults: Path) -> Path:
    """Resolve a required fixture, allowing callers to run from any checkout."""
    configured = os.environ.get(env_name)
    candidates = [Path(configured).expanduser()] if configured else []
    candidates.extend(defaults)
    for candidate in candidates:
        path = candidate.expanduser().resolve()
        if path.is_file():
            return path
    tried = ", ".join(str(p.expanduser()) for p in candidates) or "no default path"
    raise CheckerSetupError(
        f"Missing checker input {env_name}. Set {env_name} to the local fixture file; tried: {tried}"
    )


def optional_fixture(env_name: str, *defaults: Path) -> Path | None:
    configured = os.environ.get(env_name)
    candidates = [Path(configured).expanduser()] if configured else []
    candidates.extend(defaults)
    return next((p.expanduser().resolve() for p in candidates if p.expanduser().is_file()), None)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _stop_process(proc: subprocess.Popen | None, temp_root: Path | None = None) -> None:
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    if temp_root is not None:
        shutil.rmtree(temp_root, ignore_errors=True)


def start_static_server(directory: Path, *, cors: bool = False) -> tuple[str, subprocess.Popen]:
    """Start a loopback static server on an available port."""
    directory = Path(directory).resolve()
    port = free_port()
    if cors:
        cmd = [sys.executable, str(CHECKER_DIR / "cors_static_server.py"), str(port), str(directory)]
    else:
        cmd = [sys.executable, "-m", "http.server", str(port), "--bind", "127.0.0.1", "--directory", str(directory)]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    atexit.register(_stop_process, proc)
    url = f"http://127.0.0.1:{port}/"
    _wait_http(url, proc, timeout=10)
    return url, proc


def start_what_server(
    *,
    kdbs: dict[str, Path] | None = None,
    waves: dict[str, Path] | None = None,
    port: int | None = None,
) -> tuple[str, int, subprocess.Popen, Path]:
    """Start an isolated local WHAT server with named fixture copies."""
    if not SERVER_BIN.is_file():
        raise CheckerSetupError(
            f"WHAT server binary not found at {SERVER_BIN}; build it with `cargo build --release --manifest-path {REPO_ROOT / 'server' / 'Cargo.toml'}` or set WHAT_SERVER_BIN."
        )
    if not CLIENT_DIST.is_dir():
        raise CheckerSetupError(f"Built client not found at {CLIENT_DIST}; build web-client or set WHAT_DIST_DIR.")
    root = Path(tempfile.mkdtemp(prefix="what-checker-server-"))
    kdb_dir, wave_dir = root / "kdb", root / "waves"
    kdb_dir.mkdir()
    wave_dir.mkdir()
    try:
        for name, source in (kdbs or {}).items():
            shutil.copy2(Path(source), kdb_dir / name)
        for name, source in (waves or {}).items():
            shutil.copy2(Path(source), wave_dir / name)
    except Exception:
        shutil.rmtree(root, ignore_errors=True)
        raise
    chosen_port = int(port or free_port())
    log_path = root / "server.log"
    log = log_path.open("w")
    proc = subprocess.Popen(
        [str(SERVER_BIN), "--host", "127.0.0.1", "--port", str(chosen_port),
         "--kdb-dir", str(kdb_dir), "--wave-dir", str(wave_dir),
         "--web-dir", str(CLIENT_DIST)],
        stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
    )
    atexit.register(_stop_process, proc, root)
    url = f"http://127.0.0.1:{chosen_port}/"
    try:
        _wait_http(url + "health", proc, timeout=30)
    except Exception:
        try:
            details = log_path.read_text(errors="replace")[-2000:]
        except OSError:
            details = ""
        _stop_process(proc, root)
        raise CheckerSetupError(f"Local WHAT server failed to start on port {chosen_port}. {details}")
    return url, chosen_port, proc, root


def _wait_http(url: str, proc: subprocess.Popen | None, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    last_error = "not ready"
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise CheckerSetupError(f"Local server exited early (status {proc.returncode}).")
        try:
            with urllib.request.urlopen(url, timeout=1):
                return
        except Exception as exc:
            last_error = str(exc)
            time.sleep(0.25)
    raise CheckerSetupError(f"Local server did not respond at {url}: {last_error}")


def make_static_index(data_dir: Path) -> None:
    generator = REPO_ROOT / "examples" / "make_static_index.py"
    subprocess.run([sys.executable, str(generator), str(data_dir)], check=True)


def create_static_fixture(*, kdbs: dict[str, Path] | None = None,
                          waves: dict[str, Path] | None = None,
                          projects: dict[str, Path] | None = None) -> Path:
    """Create a temporary static root with kdb_fst/ and a fresh manifest."""
    root = Path(tempfile.mkdtemp(prefix="what-checker-static-"))
    atexit.register(shutil.rmtree, root, ignore_errors=True)
    data_dir = root / "kdb_fst"
    data_dir.mkdir()
    for mapping in (kdbs or {}, waves or {}, projects or {}):
        for name, source in mapping.items():
            shutil.copy2(Path(source), data_dir / name)
    make_static_index(data_dir)
    return root
