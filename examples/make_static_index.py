#!/usr/bin/env python3
"""Generate what-index.json for hosting WHAT data on a static server.

A static server (plain file hosting — nginx, GitHub Pages, python
http.server, ...) cannot run the WHAT API. The web client detects
this at connect time: it races GET /api/wave/list against GET
/kdb_fst/what-index.json and uses whichever succeeds first. In
static mode the KDB and waveform lists come from this manifest,
the KDB/FST files are fetched by plain path, and all waveform data
is served locally by the in-browser wave core (the "Serve locally"
option is forced on and cannot be changed).

Usage:
    python3 make_static_index.py <data-dir> [--out <file>]

Scans <data-dir> (non-recursively) for *.kdb, *.fst and *.zip
files and writes <data-dir>/what-index.json (or --out). The .zip
files are downloadable demo projects, listed under "projects".
<data-dir> must be served as the folder kdb_fst/ under the root
the web client connects to, with the manifest and the data files
next to each other, e.g.:

    python3 make_static_index.py /srv/www/kdb_fst
    # /srv/www/kdb_fst now holds what-index.json, *.kdb, *.fst,
    # *.zip and the web client itself is served from /srv/www

Manifest entries carry the file size and a sha256 checksum; the
checksum lets the client skip re-downloading a KDB it already has.
Entry paths are relative to the manifest itself — never full URLs.
"""
import argparse
import hashlib
import json
import sys
from pathlib import Path


def sha256_of(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def entries(data_dir: Path, suffix: str):
    out = []
    for f in sorted(data_dir.glob(f"*{suffix}")):
        out.append({
            "name": f.stem,
            "path": f.name,
            "size": f.stat().st_size,
            "checksum": sha256_of(f),
        })
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("data_dir", help="directory holding .kdb / .fst files")
    ap.add_argument("--out", default=None,
                    help="output file (default: <data-dir>/what-index.json)")
    args = ap.parse_args()

    data_dir = Path(args.data_dir)
    if not data_dir.is_dir():
        print(f"error: not a directory: {data_dir}", file=sys.stderr)
        return 1

    index = {"kdbs": entries(data_dir, ".kdb"),
             "waves": entries(data_dir, ".fst"),
             "projects": entries(data_dir, ".zip")}
    out = Path(args.out) if args.out else data_dir / "what-index.json"
    out.write_text(json.dumps(index, indent=2) + "\n")
    print(f"wrote {out}: {len(index['kdbs'])} kdb(s), "
          f"{len(index['waves'])} wave(s), "
          f"{len(index['projects'])} project(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
