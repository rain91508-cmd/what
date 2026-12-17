#!/usr/bin/env python3
"""Fetch lazy-download tools from the dedicated GitHub prerelease.

The assets (today: riscv-clang firmware toolchain and the example
KDB/FST data package) are too large for git and for a single
Cloudflare Pages file, so they live in ONE special prerelease of
this repo (tools-lazy-vN; see web-client/tools/lazy-tools.json,
the source of truth, and docs/lazy-tools.md). The Pages build
runs this script (folded into scripts/bundle-static-data.sh): it
downloads each manifest asset, verifies size + sha256 against the
manifest pinned in git, and unpacks it into dist/. Any mismatch,
missing asset or network failure is a hard error -- the deploy
must never silently ship without them (firmware compile and the
example designs would 404 at runtime).

The repo is public, so GH_TOKEN is optional: when set (the
Cloudflare Pages build has it as a secret) it is sent only to
api.github.com to avoid unauthenticated rate limits; the redirect
to the signed storage URL is followed without it. Without a token
the same public API calls are made unauthenticated.

An asset may declare flattenDirs + includeExtensions (the
examples package): only matching files directly under those
tarball directories are extracted, by basename, into unpackTo;
everything else in the tarball is ignored. skipOversized drops
files over Pages' 25 MiB limit with a warning instead of failing
(the 29.7 MB waves/c910-smoke-bus.fst).

Local dev / offline:
  WHAT_LAZY_TOOLS_DIR=/path/to/assets  use local asset files
                                       (same names) instead of
                                       downloading; hashes are
                                       still verified.
  --public                             unpack into public/ instead
                                       of dist/ (vite dev server).
Downloaded assets are cached in web-client/.lazy-tools-cache/
(gitignored), keyed by sha256, so repeat local builds are offline.
"""
import argparse
import hashlib
import json
import os
import shutil
import sys
import tarfile
import urllib.error
import urllib.request
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
WEB_CLIENT = SCRIPT_DIR.parent
MANIFEST = WEB_CLIENT / "tools" / "lazy-tools.json"
CACHE = WEB_CLIENT / ".lazy-tools-cache"
PAGES_FILE_LIMIT = 25 * 1024 * 1024


def fail(msg):
    print(f"ERROR: {msg}", file=sys.stderr)
    sys.exit(1)


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class NoAuthRedirect(urllib.request.HTTPRedirectHandler):
    """Follow redirects but never forward the Authorization header
    to the (signed, third-party) storage host."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is not None:
            new.remove_header("Authorization")
        return new


def api_get(url, token, accept="application/vnd.github+json"):
    headers = {
        "Accept": accept,
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "what-fetch-lazy-tools",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    opener = urllib.request.build_opener(NoAuthRedirect)
    return opener.open(req, timeout=120)


def download_asset(repo, release, name, dest):
    # Public repo: token optional, used when present (Pages secret)
    # to avoid unauthenticated GitHub API rate limits.
    token = os.environ.get("GH_TOKEN", "").strip()
    try:
        with api_get(
                f"https://api.github.com/repos/{repo}/releases/tags/{release}",
                token) as resp:
            rel = json.load(resp)
    except urllib.error.HTTPError as e:
        fail(f"GitHub API: release {release} in {repo}: HTTP {e.code} "
             "(missing release, rate-limited unauthenticated request, "
             "or GH_TOKEN lacks Contents read).")
    except OSError as e:
        fail(f"GitHub API unreachable for release {release}: {e}")
    asset = next((a for a in rel.get("assets", []) if a["name"] == name),
                 None)
    if asset is None:
        have = ", ".join(a["name"] for a in rel.get("assets", [])) or "none"
        fail(f"asset {name} not in release {release} (has: {have}).")
    print(f"Downloading {name} ({asset['size']} bytes) from "
          f"{repo} release {release} ...")
    try:
        with api_get(
                f"https://api.github.com/repos/{repo}/releases/assets/"
                f"{asset['id']}",
                token, accept="application/octet-stream") as resp, \
                open(dest, "wb") as out:
            shutil.copyfileobj(resp, out, 1 << 20)
    except (urllib.error.HTTPError, OSError) as e:
        fail(f"downloading {name} failed: {e}")


def obtain(asset, manifest):
    """Return a verified local path for one manifest asset."""
    name, want_sha, want_size = asset["name"], asset["sha256"], asset["size"]
    local_dir = os.environ.get("WHAT_LAZY_TOOLS_DIR", "").strip()
    if local_dir:
        src = Path(local_dir) / name
        if not src.is_file():
            fail(f"WHAT_LAZY_TOOLS_DIR={local_dir} but {src} does not exist.")
        path = src
    else:
        CACHE.mkdir(parents=True, exist_ok=True)
        path = CACHE / f"{want_sha}-{name}"
        if not path.is_file():
            tmp = path.with_suffix(path.suffix + ".part")
            download_asset(manifest["repo"], manifest["release"], name, tmp)
            tmp.replace(path)
    size = path.stat().st_size
    if size != want_size:
        fail(f"{name}: size {size} != manifest {want_size}. "
             "Refusing to deploy unverified tools.")
    digest = sha256_of(path)
    if digest != want_sha:
        fail(f"{name}: sha256 {digest} != manifest {want_sha}. "
             "Refusing to deploy unverified tools.")
    print(f"Verified {name}: {size} bytes, sha256 ok.")
    return path


def unpack(asset, tarball, out_root):
    dest = (out_root / asset.get("unpackTo", ".")).resolve()
    dest.mkdir(parents=True, exist_ok=True)
    flatten_dirs = asset.get("flattenDirs")
    extensions = tuple(asset.get("includeExtensions", ()))
    with tarfile.open(tarball, "r:*") as tar:
        members = tar.getmembers()
        if flatten_dirs:
            # Examples package: extract only matching files directly
            # under the named tarball dirs, by basename, into dest.
            # The rest of the tarball (e.g. projects/*.zip, whose
            # in-git copies are authoritative) is ignored.
            seen = set()
            extracted = 0
            for member in members:
                if not member.isfile():
                    continue
                parts = Path(member.name).parts
                if len(parts) != 2 or parts[0] not in flatten_dirs:
                    continue
                if extensions and not member.name.endswith(extensions):
                    continue
                if member.size >= PAGES_FILE_LIMIT:
                    if asset.get("skipOversized"):
                        print(f"WARNING: skipping {member.name} "
                              f"({member.size} bytes) -- over the "
                              "25 MiB Pages file limit.")
                        continue
                    fail(f"{asset['name']}: {member.name} is "
                         f"{member.size} bytes, over Cloudflare Pages' "
                         "25 MiB/file limit.")
                base = parts[1]
                if base in seen:
                    fail(f"{asset['name']}: duplicate flattened name "
                         f"{base}.")
                seen.add(base)
                src = tar.extractfile(member)
                if src is None:
                    fail(f"{asset['name']}: cannot read {member.name}.")
                with src, open(dest / base, "wb") as out:
                    shutil.copyfileobj(src, out, 1 << 20)
                extracted += 1
            if not extracted:
                fail(f"{asset['name']}: no files matched flattenDirs="
                     f"{flatten_dirs} extensions={extensions}.")
            print(f"Flattened {extracted} file(s) from {asset['name']} "
                  f"into {dest}")
        else:
            for member in members:
                target = (dest / member.name).resolve()
                if dest not in target.parents and target != dest:
                    fail(f"{asset['name']}: unsafe path in tarball: "
                         f"{member.name}")
                if member.isfile() and member.size >= PAGES_FILE_LIMIT:
                    fail(f"{asset['name']}: {member.name} is {member.size} "
                         "bytes, over Cloudflare Pages' 25 MiB/file "
                         "limit. Ship it gzip-compressed (.gzdata) "
                         "instead.")
            tar.extractall(dest, filter="data")
    for rel in asset.get("expect", []):
        if not (out_root / rel).is_file():
            fail(f"{asset['name']}: expected {rel} after unpack, missing.")
    print(f"Unpacked {asset['tool']} {asset['version']} into {dest}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--public", action="store_true",
                    help="unpack into public/ (vite dev) instead of dist/")
    ap.add_argument("--out", help="explicit output root (overrides --public)")
    args = ap.parse_args()

    if not MANIFEST.is_file():
        fail(f"manifest not found: {MANIFEST}")
    manifest = json.loads(MANIFEST.read_text())
    out_root = Path(args.out) if args.out else (
        WEB_CLIENT / ("public" if args.public else "dist"))
    if not args.public and not args.out and not out_root.is_dir():
        fail(f"{out_root} does not exist; run `npm run build` first "
             "(or --public for the dev server).")
    out_root.mkdir(parents=True, exist_ok=True)
    for asset in manifest["assets"]:
        unpack(asset, obtain(asset, manifest), out_root)
    print(f"Lazy tools ready in {out_root} "
          f"(release {manifest['release']}).")


if __name__ == "__main__":
    main()
