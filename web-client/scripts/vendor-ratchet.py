#!/usr/bin/env python3
"""Vendor the Ratchet seed sources into web-client/public/ratchet/.

WHAT compiles Ratchet models with the in-browser rustc, which cannot
load proc macros and has no cargo. So the browser needs, as plain
files it can fetch:

  - the ratchet / ratchet-stdlib / ratchet-kdb sources (verbatim,
    unexpanded; ratchet-expand.wasm expands the macro-using files
    before rustc sees them), and
  - the exact registry dependency sources those crates need
    (fst-writer and its transitive deps), one of them patched to drop
    a proc-macro dependency (thiserror) the browser build cannot use.
    Files a seed .rs pulls in via include_str!/include_bytes!/include!
    from outside src/ are vendored too (today: twox-hash's README.md,
    its crate doc), or the browser build would fail on the include.

This script copies both from a ratchet checkout plus the local cargo
registry cache, and writes the manifests that pin what was copied:

  public/ratchet/
    src/{ratchet,ratchet_stdlib,ratchet_kdb}/*.rs   ratchet crates
    deps/<crate>/src/**/*.rs                       registry deps
    seed-files.json   sorted relative paths of every seed file
                      (all .rs, plus any include_str! targets)
    PIN.json          ratchet commit, dep versions + checksums,
                      patches, build recipe, expand-wasm hash
    README.md         layout + update procedure
    THIRD-PARTY-NOTICES.txt
    ratchet-expand.wasm   (built by tools/ratchet-expand/build.sh;
                           preserved by this script, hashed into PIN)

Usage:
  python3 web-client/scripts/vendor-ratchet.py [ratchet-checkout]
      (default: ~/workspace/ratchet)

The dependency versions below are pinned here, not read from the
checkout: they are the versions the browser build recipe (editions,
feature cfgs, extern order -- recorded in PIN.json) was verified
against. If the checkout's Cargo.lock does not contain a pinned
version, this script fails rather than vendoring something untested.
Re-running is idempotent and deterministic (no timestamps); only the
generated paths above are replaced, ratchet-expand.wasm is kept.
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
WEB_CLIENT = SCRIPT_DIR.parent
REPO = WEB_CLIENT.parent
DEST = WEB_CLIENT / "public" / "ratchet"
EXPAND_LOCK = REPO / "tools" / "ratchet-expand" / "Cargo.lock"

# (crate dir in the ratchet checkout, seed dir under public/ratchet/src)
RATCHET_CRATES = [
    ("ratchet", "ratchet"),
    ("ratchet-stdlib", "ratchet_stdlib"),
    ("ratchet-kdb", "ratchet_kdb"),
]
# Build recipe for the ratchet crates (sequential rustc, no cargo):
# edition, --extern crate names. ratchet additionally needs
# CARGO_PKG_VERSION in the environment (env! in src/sim.rs, the FST
# header version string); the script fills in the vendored version.
RATCHET_BUILD = {
    "ratchet": {"edition": "2021", "externs": ["fst_writer"]},
    "ratchet-stdlib": {"edition": "2021", "externs": ["ratchet"]},
    "ratchet-kdb": {"edition": "2021", "externs": ["ratchet"]},
}

# Registry dependencies, in build order (each entry's externs are
# built before it). cfg = feature cfgs cargo would have passed for
# the feature set ratchet's dependency graph selects.
DEPS = [
    # via miniz_oxide default-features=false: no "std" feature
    {"name": "adler2", "version": "2.0.1", "edition": "2021",
     "crate_name": "adler2", "cfg": [], "externs": []},
    # default features = with-alloc (no std)
    {"name": "miniz_oxide", "version": "0.9.1", "edition": "2021",
     "crate_name": "miniz_oxide", "cfg": ['feature="with-alloc"'],
     "externs": ["adler2"]},
    # via lz4_flex default-features=false + xxhash32 only
    {"name": "twox-hash", "version": "2.1.5", "edition": "2021",
     "crate_name": "twox_hash", "cfg": ['feature="xxhash32"'],
     "externs": []},
    # default features: std(=alloc), safe-encode, safe-decode, frame,
    # checked-decode
    {"name": "lz4_flex", "version": "0.14.2", "edition": "2021",
     "crate_name": "lz4_flex",
     "cfg": ['feature="std"', 'feature="alloc"', 'feature="safe-encode"',
             'feature="safe-decode"', 'feature="frame"',
             'feature="checked-decode"'],
     "externs": ["twox_hash"]},
    # edition 2024; thiserror derive patched out (see below)
    {"name": "fst-writer", "version": "0.3.2", "edition": "2024",
     "crate_name": "fst_writer", "cfg": [],
     "externs": ["lz4_flex", "miniz_oxide"], "patched": True},
]

# fst-writer's FstWriteError derives thiserror::Error; proc macros are
# unavailable to the in-browser rustc, so the vendored copy replaces
# the derive with hand-written Display/Error/From impls producing the
# same messages. Applied to deps/fst-writer/src/lib.rs after copying;
# the script fails if the upstream text no longer matches exactly.
FST_WRITER_PATCH_OLD = '''#[derive(Debug, thiserror::Error)]
pub enum FstWriteError {
    #[error("I/O operation failed")]
    Io(#[from] std::io::Error),
    #[error("The string is too large (max length: {0}): {1}")]
    StringTooLong(usize, String),
    #[error("Cannot change the time from {0} to {1}. Time must always increase!")]
    TimeDecrease(u64, u64),
    #[error("Invalid signal id: {0:?}")]
    InvalidSignalId(FstSignalId),
    #[error("Invalid bit-vector signal character: {0}")]
    InvalidCharacter(char),
}'''
FST_WRITER_PATCH_NEW = '''#[derive(Debug)]
pub enum FstWriteError {
    Io(std::io::Error),
    StringTooLong(usize, String),
    TimeDecrease(u64, u64),
    InvalidSignalId(FstSignalId),
    InvalidCharacter(char),
}
impl std::fmt::Display for FstWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => write!(f, "I/O operation failed"),
            Self::StringTooLong(a, b) => {
                write!(f, "The string is too large (max length: {a}): {b}")
            }
            Self::TimeDecrease(a, b) => write!(
                f,
                "Cannot change the time from {a} to {b}. Time must always increase!"
            ),
            Self::InvalidSignalId(id) => write!(f, "Invalid signal id: {id:?}"),
            Self::InvalidCharacter(c) => {
                write!(f, "Invalid bit-vector signal character: {c}")
            }
        }
    }
}
impl std::error::Error for FstWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<std::io::Error> for FstWriteError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}'''

PATCHES = [{
    "crate": "fst-writer 0.3.2",
    "file": "deps/fst-writer/src/lib.rs",
    "description": (
        "Removed the thiserror::Error derive on FstWriteError (proc "
        "macros are unavailable to the in-browser rustc) and replaced "
        "it with hand-written Display, std::error::Error, and "
        "From<std::io::Error> impls producing identical messages. "
        "Applied by web-client/scripts/vendor-ratchet.py; no other "
        "vendored file is modified."
    ),
}]

UPDATE_PROCEDURE = [
    "Update the ratchet checkout to the commit to vendor.",
    "Re-copy crates/ratchet-derive from that checkout into "
    "tools/ratchet-expand/vendor/ratchet-derive/ (src/lib.rs and "
    "LICENSE-MIT/LICENSE-APACHE verbatim; keep the pinned Cargo.toml "
    "and README.md there).",
    "Rebuild the expander: tools/ratchet-expand/build.sh (installs "
    "web-client/public/ratchet/ratchet-expand.wasm).",
    "Re-vendor the seed: python3 web-client/scripts/vendor-ratchet.py "
    "<ratchet-checkout> (refreshes src/, deps/, seed-files.json, "
    "PIN.json including the new wasm sha256, README.md, "
    "THIRD-PARTY-NOTICES.txt).",
    "Verify: expand the vendored stdlib tree with the new "
    "ratchet-expand.wasm and check no ratchet macro tokens remain; "
    "build a model end to end in the browser shell.",
    "Commit the seed, PIN.json, ratchet-expand.wasm, and the vendored "
    "ratchet-derive together so the pin always matches the tree.",
]

GENERATED = ["src", "deps", "seed-files.json", "PIN.json", "README.md",
             "THIRD-PARTY-NOTICES.txt"]


def fail(msg):
    print(f"ERROR: {msg}", file=sys.stderr)
    sys.exit(1)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def read_toml(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def git(checkout, *args):
    r = subprocess.run(["git", "-C", str(checkout), *args],
                       capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"git {' '.join(args)} in {checkout}: {r.stderr.strip()}")
    return r.stdout.strip()


def registry_crate_dir(name, version):
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    roots = sorted((cargo_home / "registry" / "src").glob("index.crates.io-*"))
    for root in roots:
        d = root / f"{name}-{version}"
        if d.is_dir():
            return d
    fail(f"{name} {version} not found in the cargo registry cache "
         f"({cargo_home}/registry/src); run `cargo fetch` in a project "
         f"depending on it first")


def crate_license(crate_dir):
    """License expression from the registry crate's original manifest."""
    orig = crate_dir / "Cargo.toml.orig"
    manifest = read_toml(orig if orig.exists() else crate_dir / "Cargo.toml")
    lic = manifest.get("package", {}).get("license")
    if not lic:
        fail(f"no license field in {crate_dir}/Cargo.toml.orig")
    return lic


def license_texts(crate_dir):
    """[(file name, text)] for LICENSE* files, identical texts merged."""
    by_text = {}
    for p in sorted(crate_dir.iterdir()):
        if p.is_file() and p.name.upper().startswith("LICENSE"):
            by_text.setdefault(p.read_text(), []).append(p.name)
    if not by_text:
        fail(f"no LICENSE file in {crate_dir}")
    return [(", ".join(names), text) for text, names in by_text.items()]


def lock_checksums(lock_path):
    """{(name, version): checksum} for registry packages in a Cargo.lock."""
    out = {}
    for pkg in read_toml(lock_path).get("package", []):
        if "checksum" in pkg:
            out[(pkg["name"], pkg["version"])] = pkg["checksum"]
    return out


INCLUDE_RE = re.compile(
    r'include(?:_str|_bytes)?!\s*\(\s*"([^"]+)"\s*\)')


def copy_rs_tree(src, dst, what):
    """Copy .rs files from src to dst preserving structure.

    Fails on anything else under src: a non-.rs file (include_str!
    data, a build script's output) would silently break the browser
    build if dropped, so vendoring must stop and be re-thought.
    include_str!/include_bytes!/include! targets are copied as well,
    at the same relative position to dst as they hold to src --
    twox-hash's crate doc is include_str!("../README.md"), and
    without the file the browser build fails. Returns (copied .rs
    paths, copied extra paths), both relative to DEST.
    """
    copied = []
    extras = []
    for p in sorted(src.rglob("*")):
        if p.is_dir():
            continue
        if p.suffix != ".rs":
            fail(f"{what}: unexpected non-.rs file {p}; the seed copies "
                 f"only .rs sources, check whether the browser build "
                 f"needs this file")
        rel = p.relative_to(src)
        target = dst / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(p, target)
        copied.append(target.relative_to(DEST).as_posix())
        for inc in INCLUDE_RE.findall(p.read_text()):
            inc_src = (p.parent / inc).resolve()
            if not inc_src.is_file():
                fail(f"{what}: {p} includes {inc!r}, which does not "
                     f"exist at {inc_src}")
            inc_dst = Path(os.path.normpath(
                dst / os.path.relpath(inc_src, src.resolve())))
            if DEST.resolve() not in inc_dst.resolve().parents:
                fail(f"{what}: {p} includes {inc!r} ({inc_src}), which "
                     f"would land outside the seed at {inc_dst}; "
                     f"cannot vendor that")
            if inc_dst.resolve() == target.resolve():
                continue
            if not inc_dst.exists():
                inc_dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(inc_src, inc_dst)
            rel_dst = inc_dst.relative_to(DEST).as_posix()
            if rel_dst not in copied and rel_dst not in extras:
                extras.append(rel_dst)
    if not copied:
        fail(f"{what}: no .rs files under {src}")
    return copied, extras


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("checkout", nargs="?", default="~/workspace/ratchet",
                    help="ratchet checkout (default: ~/workspace/ratchet)")
    args = ap.parse_args()
    checkout = Path(args.checkout).expanduser().resolve()
    if not (checkout / "crates").is_dir() or not (checkout / "Cargo.lock").is_file():
        fail(f"{checkout} does not look like a ratchet checkout "
             f"(no crates/ or Cargo.lock)")

    commit = git(checkout, "rev-parse", "HEAD")
    # Dirty only counts for paths this script vendors (plus the
    # manifests/licenses it reads): an untracked example elsewhere in
    # the checkout does not make the seed diverge from the commit.
    vendored_paths = [
        p for c, _ in RATCHET_CRATES
        for p in (f"crates/{c}/src", f"crates/{c}/Cargo.toml")] + [
        "crates/ratchet-derive/src", "Cargo.toml", "Cargo.lock",
        "LICENSE-MIT", "LICENSE-APACHE"]
    dirty = bool(git(checkout, "status", "--porcelain", "--",
                     *vendored_paths))
    if dirty:
        print(f"WARNING: {checkout} has uncommitted changes; the seed "
              f"will not match commit {commit} exactly (recorded in "
              f"PIN.json)", file=sys.stderr)

    workspace = read_toml(checkout / "Cargo.toml")
    ratchet_license = workspace.get("workspace", {}).get("package", {}).get("license")
    if not ratchet_license:
        fail(f"no workspace license in {checkout}/Cargo.toml")
    checksums = lock_checksums(checkout / "Cargo.lock")

    # Resolve and validate everything before touching the destination.
    ratchet_info = []
    for crate, seed_dir in RATCHET_CRATES:
        crate_dir = checkout / "crates" / crate
        manifest = read_toml(crate_dir / "Cargo.toml")["package"]
        build = dict(RATCHET_BUILD[crate])
        if crate == "ratchet":
            build["env"] = {"CARGO_PKG_VERSION": manifest["version"]}
        ratchet_info.append({
            "name": crate,
            "version": manifest["version"],
            "seedDir": f"src/{seed_dir}",
            "crateName": seed_dir,
            **build,
            "_src": crate_dir / "src",
        })

    dep_info = []
    for dep in DEPS:
        checksum = checksums.get((dep["name"], dep["version"]))
        if not checksum:
            fail(f"{dep['name']} {dep['version']} is not in "
                 f"{checkout}/Cargo.lock; the pinned browser build "
                 f"recipe may no longer match this checkout")
        crate_dir = registry_crate_dir(dep["name"], dep["version"])
        dep_info.append({
            "name": dep["name"],
            "version": dep["version"],
            "checksum": checksum,
            "license": crate_license(crate_dir),
            "seedDir": f"deps/{dep['name']}/src",
            "edition": dep["edition"],
            "crateName": dep["crate_name"],
            "cfg": dep["cfg"],
            "externs": dep["externs"],
            "patched": bool(dep.get("patched")),
            "_dir": crate_dir,
        })

    # Replace the generated tree; ratchet-expand.wasm is preserved.
    DEST.mkdir(parents=True, exist_ok=True)
    for name in GENERATED:
        p = DEST / name
        if p.is_dir():
            shutil.rmtree(p)
        elif p.exists():
            p.unlink()

    seed_files = []
    for info in ratchet_info:
        # Flat src/*.rs only, as upstream lays it out; a subdirectory
        # appearing upstream must be noticed, not silently recursed.
        subdirs = [p for p in info["_src"].iterdir() if p.is_dir()]
        if subdirs:
            fail(f"{info['name']}: unexpected subdirectory "
                 f"{subdirs[0]} in crate src; update vendor-ratchet.py")
        copied, extras = copy_rs_tree(
            info["_src"], DEST / info["seedDir"], info["name"])
        info["extraFiles"] = extras
        seed_files += copied + extras
    for info in dep_info:
        copied, extras = copy_rs_tree(
            info["_dir"] / "src", DEST / info["seedDir"],
            f"{info['name']} {info['version']}")
        info["extraFiles"] = extras
        seed_files += copied + extras

    fst_lib = DEST / "deps" / "fst-writer" / "src" / "lib.rs"
    text = fst_lib.read_text()
    if text.count(FST_WRITER_PATCH_OLD) != 1:
        fail("fst-writer thiserror patch does not apply cleanly to "
             f"{fst_lib}; upstream changed, update the patch in "
             "vendor-ratchet.py")
    fst_lib.write_text(text.replace(FST_WRITER_PATCH_OLD, FST_WRITER_PATCH_NEW))

    seed_files.sort()
    (DEST / "seed-files.json").write_text(
        json.dumps(seed_files, indent=2) + "\n")

    wasm = DEST / "ratchet-expand.wasm"
    wasm_info = None
    if wasm.is_file():
        wasm_info = {"file": "ratchet-expand.wasm",
                     "size": wasm.stat().st_size,
                     "sha256": sha256_file(wasm)}
    else:
        print("WARNING: ratchet-expand.wasm not present; PIN.json "
              "records null. Run tools/ratchet-expand/build.sh, then "
              "re-run this script.", file=sys.stderr)

    pin = {
        "description": (
            "Pin for the vendored Ratchet seed in this directory. "
            "Generated by web-client/scripts/vendor-ratchet.py; do "
            "not edit by hand."
        ),
        "ratchet": {
            "commit": commit,
            "dirty": dirty,
            "license": ratchet_license,
            "crates": [{k: v for k, v in i.items() if not k.startswith("_")}
                       for i in ratchet_info],
        },
        "dependencies": [{k: v for k, v in i.items() if not k.startswith("_")}
                         for i in dep_info],
        "patches": PATCHES,
        "ratchetExpandWasm": wasm_info,
        "seedFiles": {"manifest": "seed-files.json",
                      "count": len(seed_files)},
        "updateProcedure": UPDATE_PROCEDURE,
    }
    (DEST / "PIN.json").write_text(json.dumps(pin, indent=2) + "\n")

    write_readme(commit, dirty, ratchet_license, ratchet_info, dep_info,
                 wasm_info, len(seed_files))
    write_notices(checkout, commit, ratchet_license, dep_info)

    total = sum((DEST / f).stat().st_size for f in seed_files)
    print(f"vendored ratchet @ {commit[:12]}{' (dirty)' if dirty else ''} "
          f"from {checkout}")
    for info in ratchet_info:
        n = sum(1 for f in seed_files if f.startswith(info["seedDir"] + "/"))
        print(f"  {info['seedDir']}: {info['name']} {info['version']}, {n} files")
    for info in dep_info:
        n = sum(1 for f in seed_files if f.startswith(info["seedDir"] + "/"))
        print(f"  {info['seedDir']}: {info['name']} {info['version']}"
              f"{' (patched)' if info['patched'] else ''}, {n} files")
    print(f"  seed-files.json: {len(seed_files)} files, {total} bytes total")
    if wasm_info:
        print(f"  ratchet-expand.wasm: {wasm_info['size']} bytes "
              f"sha256={wasm_info['sha256']}")


def build_recipe_lines(ratchet_info, dep_info):
    lines = []
    for info in dep_info:
        cfg = " ".join(f'--cfg \'{c}\'' for c in info["cfg"])
        externs = " ".join(f"--extern {e}=lib{e}.rlib" for e in info["externs"])
        lines.append(
            f"{info['crateName']}: --edition {info['edition']} "
            f"--crate-type rlib --crate-name {info['crateName']} "
            f"{cfg} {externs} {info['seedDir']}/lib.rs".replace("  ", " "))
    for info in ratchet_info:
        externs = " ".join(f"--extern {e}=lib{e}.rlib" for e in info["externs"])
        env = ""
        if "env" in info:
            env = " ".join(f"{k}={v}" for k, v in info["env"].items()) + " "
        lines.append(
            f"{info['crateName']}: {env}--edition {info['edition']} "
            f"--crate-type rlib --crate-name {info['crateName']} "
            f"{externs} {info['seedDir']}/lib.rs".replace("  ", " "))
    return lines


def write_readme(commit, dirty, ratchet_license, ratchet_info, dep_info,
                 wasm_info, seed_count):
    dep_rows = "\n".join(
        f"| {i['name']} | {i['version']} | {i['license']} | "
        f"`{i['seedDir']}/` |{' patched (see below)' if i['patched'] else ''} |"
        for i in dep_info)
    crate_rows = "\n".join(
        f"| {i['name']} | {i['version']} | `{i['seedDir']}/` |"
        for i in ratchet_info)
    recipe = "\n".join(build_recipe_lines(ratchet_info, dep_info))
    steps = "\n".join(f"{n}. {s}" for n, s in enumerate(UPDATE_PROCEDURE, 1))
    wasm_line = (
        f"`ratchet-expand.wasm` ({wasm_info['size']} bytes, sha256 "
        f"`{wasm_info['sha256']}`) is built from "
        f"`tools/ratchet-expand/` by its `build.sh`."
        if wasm_info else
        "`ratchet-expand.wasm` is built from `tools/ratchet-expand/` "
        "by its `build.sh` (not present when this seed was vendored).")
    (DEST / "README.md").write_text(f"""# Vendored Ratchet seed

Plain-file sources the browser needs to compile Ratchet models with
the in-browser rustc (no cargo, no proc macros): the ratchet crates
verbatim and unexpanded, plus the exact registry dependency sources
they need. Files using Ratchet macros must pass through
`ratchet-expand.wasm` before rustc; expansion is syntactic only, the
Ratchet compiler driver's semantic checks do not run in the browser.

Generated by `web-client/scripts/vendor-ratchet.py` — do not edit by
hand. `PIN.json` is the machine-readable pin (commit, checksums,
patches, build recipe, wasm hash); `seed-files.json` lists every seed
file ({seed_count} files: every `.rs`, plus any
`include_str!` targets such as twox-hash's README) as sorted paths
relative to this directory. {wasm_line}

## Provenance

Ratchet commit `{commit}`{' (checkout had uncommitted changes when vendored)' if dirty else ''},
license {ratchet_license}:

| crate | version | seed dir |
|---|---|---|
{crate_rows}

Registry dependencies (checksums in `PIN.json`):

| crate | version | license | seed dir | |
|---|---|---|---|---|
{dep_rows}

Full license texts: `THIRD-PARTY-NOTICES.txt`.

## Patch

`deps/fst-writer/src/lib.rs` is the only modified file: the
`thiserror::Error` derive on `FstWriteError` is replaced with
hand-written `Display` / `std::error::Error` /
`From<std::io::Error>` impls producing identical messages, because
proc macros are unavailable to the in-browser rustc. The vendor
script applies it and fails if upstream text drifts.

## Build recipe

Sequential `rustc --target wasm32-wasip1 -O -C overflow-checks=on`
per crate, in this order (`-L dependency=<out dir>` throughout;
`CARGO_PKG_VERSION` must be in ratchet's environment for its `env!`
FST version string):

```
{recipe}
```

## Update procedure

{steps}
""")


def write_notices(checkout, commit, ratchet_license, dep_info):
    sections = []

    def section(title, license_expr, source, texts):
        body = [f"{'=' * 72}\n{title}\nLicense: {license_expr}\n"
                f"Source: {source}\n"]
        for name, text in texts:
            body.append(f"{'-' * 72}\n{name}:\n\n{text.rstrip()}\n")
        sections.append("\n".join(body))

    section(
        "ratchet, ratchet-stdlib, ratchet-kdb (seed sources) and "
        "ratchet-derive (vendored in tools/ratchet-expand, compiled "
        "into ratchet-expand.wasm)",
        ratchet_license,
        f"ratchet repository, commit {commit}",
        license_texts(checkout))

    for info in dep_info:
        section(f"{info['name']} {info['version']}"
                f"{' (patched, see PIN.json)' if info['patched'] else ''}",
                info["license"],
                f"crates.io, checksum {info['checksum']}",
                license_texts(info["_dir"]))

    # Crates compiled into ratchet-expand.wasm (syn/quote/...), from
    # the tool's committed lockfile.
    if EXPAND_LOCK.is_file():
        for (name, version), checksum in sorted(
                lock_checksums(EXPAND_LOCK).items()):
            crate_dir = registry_crate_dir(name, version)
            section(f"{name} {version} (compiled into ratchet-expand.wasm)",
                    crate_license(crate_dir),
                    f"crates.io, checksum {checksum}",
                    license_texts(crate_dir))
    else:
        print(f"WARNING: {EXPAND_LOCK} not found; THIRD-PARTY-NOTICES "
              f"omits the ratchet-expand.wasm dependencies",
              file=sys.stderr)

    header = (
        "Third-party notices for the vendored Ratchet seed and "
        "ratchet-expand.wasm\nin this directory. Generated by "
        "web-client/scripts/vendor-ratchet.py from\nthe license files "
        "of the exact vendored versions; see PIN.json for the pin.\n\n")
    (DEST / "THIRD-PARTY-NOTICES.txt").write_text(
        header + "\n".join(sections))


if __name__ == "__main__":
    main()
