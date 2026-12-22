#!/usr/bin/env python3
"""Pack the demo projects from their unzipped source trees.

Demo projects are tracked in git as unzipped directory trees under
examples/projects/<name>/ (each holding what-project.json, a Makefile,
sources, ...). Those trees are the single source of truth; .zip files
exist only as build products:

  * the static bundle (web-client/scripts/bundle-static-data.sh) packs
    every tree into dist/kdb_fst/<name>.zip for the deployed site;
  * the prerelease pack (examples/gen_kdbs.sh packaging step) packs
    every tree into projects/<name>.zip inside
    examples_kdb_waves.tar.xz;
  * the browser checkers pack one tree on demand
    (web-client/tests/checkers/project_zip.py imports pack_tree).

Packing is deterministic: entries are sorted by path, timestamps are
pinned to the zip epoch (1980-01-01), permissions are normalised to
0644 and the deflate level is fixed, so the same tree always produces
the same zip bytes on any machine. Directory entries are not stored
(the project importer derives them from file paths).

Usage:
    pack_projects.py pack <projects-dir> <out-dir>
        Write <out-dir>/<name>.zip for every project tree.
    pack_projects.py tarball <projects-dir> <kdb-dir> <waves-dir> <out.tar.xz>
        Assemble the prerelease package: kdb/ and waves/ copied from
        the given directories, projects/ packed from the trees (plus
        projects/README.md when present next to the trees). Tar
        metadata is normalised the same way, so the tarball is
        reproducible too.
"""
import io
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)
FILE_ATTR = 0o100644 << 16


def project_trees(projects_dir: Path):
    """Every demo project tree: a direct subdirectory of projects_dir
    holding a what-project.json manifest."""
    return sorted(
        (d for d in projects_dir.iterdir()
         if d.is_dir() and (d / "what-project.json").is_file()),
        key=lambda d: d.name)


def pack_tree(tree: Path, out_zip: Path) -> Path:
    """Pack one project tree into a deterministic zip."""
    files = sorted(
        (p for p in tree.rglob("*")
         if p.is_file() and not (len(p.relative_to(tree).parts) > 1
                                 and p.relative_to(tree).parts[0] == "build")),
        key=lambda p: p.relative_to(tree).as_posix())
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED,
                         compresslevel=9) as zf:
        for path in files:
            info = zipfile.ZipInfo(
                path.relative_to(tree).as_posix(), date_time=ZIP_EPOCH)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3
            info.external_attr = FILE_ATTR
            zf.writestr(info, path.read_bytes(), compresslevel=9)
    return out_zip


def cmd_pack(projects_dir: Path, out_dir: Path) -> int:
    trees = project_trees(projects_dir)
    if not trees:
        print(f"error: no project trees under {projects_dir}",
              file=sys.stderr)
        return 1
    out_dir.mkdir(parents=True, exist_ok=True)
    for tree in trees:
        out = pack_tree(tree, out_dir / f"{tree.name}.zip")
        print(f"packed {tree.name} -> {out} ({out.stat().st_size} bytes)")
    return 0


def _tar_add(tar: tarfile.TarFile, arcname: str, data: bytes = None,
             is_dir: bool = False):
    info = tarfile.TarInfo(arcname)
    info.mtime = 0
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    if is_dir:
        info.type = tarfile.DIRTYPE
        info.mode = 0o755
        tar.addfile(info)
    else:
        info.mode = 0o644
        info.size = len(data)
        tar.addfile(info, io.BytesIO(data))


def cmd_tarball(projects_dir: Path, kdb_dir: Path, waves_dir: Path,
                out_path: Path) -> int:
    for label, d in (("kdb", kdb_dir), ("waves", waves_dir)):
        if not d.is_dir():
            print(f"error: {label} dir not found: {d}", file=sys.stderr)
            return 1
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        packed = {}
        for tree in project_trees(projects_dir):
            z = pack_tree(tree, stage / f"{tree.name}.zip")
            packed[f"projects/{tree.name}.zip"] = z.read_bytes()
        readme = projects_dir / "README.md"
        members = {"kdb/": None, "waves/": None, "projects/": None}
        for d, label in ((kdb_dir, "kdb"), (waves_dir, "waves")):
            for f in sorted((p for p in d.rglob("*") if p.is_file()),
                            key=lambda p: p.relative_to(d).as_posix()):
                members[f"{label}/{f.relative_to(d).as_posix()}"] = \
                    f.read_bytes()
        members.update(packed)
        if readme.is_file():
            members["projects/README.md"] = readme.read_bytes()
        out_path.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(out_path, "w:xz", preset=6) as tar:
            for arcname in sorted(members):
                data = members[arcname]
                if data is None:
                    _tar_add(tar, arcname, is_dir=True)
                else:
                    _tar_add(tar, arcname, data)
    print(f"wrote {out_path} ({out_path.stat().st_size} bytes)")
    return 0


def main(argv) -> int:
    if len(argv) == 4 and argv[1] == "pack":
        return cmd_pack(Path(argv[2]), Path(argv[3]))
    if len(argv) == 6 and argv[1] == "tarball":
        return cmd_tarball(Path(argv[2]), Path(argv[3]), Path(argv[4]),
                           Path(argv[5]))
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
