"""Compare the archives that the Python and Rust scrapers wrote.

    python diff_trees.py SNAP PY RS [--json OUT]

SNAP is the snapshot both runs started from, or "-" for none. Each difference between PY
and RS is listed with what each run did to that path relative to SNAP,
so a file one run fetched and the other did not stands out from a file
both fetched but wrote differently.

Ignored by design: the `last_run` timestamp of each manifest, and the
scrapers' own `.part`/`.tmp` leftovers if a run was killed. Exit status 1
when anything else differs.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
from pathlib import Path

IGNORED_SUFFIXES = (".part", ".tmp")
#: Top-level entries that the agents own, not the scraper.
NOT_SCRAPER = ("briefs", "_backup-")


def files(root: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for dirpath, dirs, names in os.walk(root):
        rel_dir = Path(dirpath).relative_to(root)
        if rel_dir == Path("."):
            dirs[:] = [d for d in dirs if not d.startswith(NOT_SCRAPER)]
        elif len(rel_dir.parts) == 1:
            dirs[:] = [d for d in dirs if d != "reports"]
        for n in names:
            p = Path(dirpath) / n
            rel = str(p.relative_to(root))
            if rel.endswith(IGNORED_SUFFIXES):
                continue
            out[rel] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out


def kind(rel: str) -> str:
    name = rel.rsplit("/", 1)[-1]
    if name == "manifest.json":
        return "manifest"
    if name == "places.json":
        return "places"
    ext = name.rsplit(".", 1)[-1].lower() if "." in name else ""
    return {"pdf": "pdf", "txt": "txt", "htm": "htm", "json": "json"}.get(ext, "other")


def change(snap: dict, tree: dict, rel: str) -> str:
    if rel not in tree:
        return "deleted" if rel in snap else "absent"
    if rel not in snap:
        return "new"
    return "same" if snap[rel] == tree[rel] else "changed"


def json_paths(a, b, prefix=""):
    """Paths at which two JSON values differ."""
    if isinstance(a, dict) and isinstance(b, dict):
        out = []
        for k in list(a) + [k for k in b if k not in a]:
            if k not in a or k not in b:
                out.append(f"{prefix}/{k}: only in {'py' if k in a else 'rs'}")
            else:
                out += json_paths(a[k], b[k], f"{prefix}/{k}")
        if not out and list(a) != list(b):
            out.append(f"{prefix}: key order differs")
        return out
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        out = []
        for i, (x, y) in enumerate(zip(a, b)):
            out += json_paths(x, y, f"{prefix}[{i}]")
        return out
    if a != b or type(a) is not type(b):
        return [f"{prefix}: py={json.dumps(a)[:120]} rs={json.dumps(b)[:120]}"]
    return []


def without_last_run(path: Path) -> tuple[str, dict]:
    text = path.read_text(encoding="utf-8")
    data = json.loads(text)
    data.pop("last_run", None)
    lines = [ln for ln in text.splitlines(keepends=True) if not ln.startswith('  "last_run": ')]
    return "".join(lines), data


def main() -> int:
    snap_root, py_root, rs_root = (Path(a) for a in sys.argv[1:4])
    out_json = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
    snap = {} if str(snap_root) == "-" else files(snap_root)
    py, rs = files(py_root), files(rs_root)

    report: dict = {"counts": {}, "differences": []}
    for rel in sorted(set(py) | set(rs)):
        k = kind(rel)
        c = report["counts"].setdefault(k, {"total": 0, "identical": 0})
        c["total"] += 1
        if py.get(rel) == rs.get(rel):
            c["identical"] += 1
            continue
        entry: dict = {"path": rel, "kind": k, "py": change(snap, py, rel), "rs": change(snap, rs, rel)}
        if k == "manifest" and rel in py and rel in rs:
            ptext, pdata = without_last_run(py_root / rel)
            rtext, rdata = without_last_run(rs_root / rel)
            if ptext == rtext:
                c["identical"] += 1
                c["identical_but_last_run"] = c.get("identical_but_last_run", 0) + 1
                continue
            entry["json"] = json_paths(pdata, rdata)
        elif k in ("places", "json") and rel in py and rel in rs:
            entry["json"] = json_paths(json.loads((py_root / rel).read_text()), json.loads((rs_root / rel).read_text()))
        report["differences"].append(entry)

    for k, c in sorted(report["counts"].items()):
        print(f"{k:9} {c['identical']:6}/{c['total']:<6} identical"
              + (f" ({c['identical_but_last_run']} manifests differ only in last_run)" if "identical_but_last_run" in c else ""))
    print(f"{len(report['differences'])} difference(s)")
    for d in report["differences"]:
        print(f"  {d['kind']:8} {d['path']}  py:{d['py']} rs:{d['rs']}")
        for line in d.get("json", [])[:15]:
            print(f"           {line}")
    if out_json:
        Path(out_json).write_text(json.dumps(report, indent=1) + "\n")
    return 1 if report["differences"] else 0


if __name__ == "__main__":
    sys.exit(main())
