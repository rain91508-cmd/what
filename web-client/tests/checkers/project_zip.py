"""Pack-on-demand access to the demo projects for the checkers.

Demo projects are tracked in git as unzipped trees under
examples/projects/<name>/ (see examples/pack_projects.py); the
browser import flow consumes a .zip file, so project_zip(name)
packs the tree deterministically into a cache directory and returns
the zip path. The cache key is a digest of the tree's file names and
contents, so a packed zip is rebuilt only when the tree changes.
"""
import hashlib
import sys
import tempfile
from pathlib import Path

CHECKER_DIR = Path(__file__).resolve().parent
REPO_ROOT = CHECKER_DIR.parents[2]
PROJECTS_DIR = REPO_ROOT / "examples" / "projects"

sys.path.insert(0, str(REPO_ROOT / "examples"))
from pack_projects import pack_tree  # noqa: E402

_CACHE = Path(tempfile.gettempdir()) / "what-project-zips"


def _tree_digest(tree: Path) -> str:
    h = hashlib.sha256()
    for p in sorted((q for q in tree.rglob("*") if q.is_file()),
                    key=lambda q: q.relative_to(tree).as_posix()):
        h.update(p.relative_to(tree).as_posix().encode())
        h.update(hashlib.sha256(p.read_bytes()).digest())
    return h.hexdigest()[:16]


def project_zip(name: str) -> str:
    """Return the path of a zip packed from examples/projects/<name>/."""
    tree = PROJECTS_DIR / name
    if not (tree / "what-project.json").is_file():
        raise FileNotFoundError(f"demo project tree not found: {tree}")
    out = _CACHE / f"{name}-{_tree_digest(tree)}.zip"
    if not out.is_file():
        _CACHE.mkdir(parents=True, exist_ok=True)
        tmp = out.with_name(out.name + ".part")
        pack_tree(tree, tmp)
        tmp.replace(out)
    return str(out)
