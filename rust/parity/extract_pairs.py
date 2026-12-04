"""Check the Rust text extraction against every PDF/.txt pair of a tree.

    python extract_pairs.py list SNAP > pairs.txt
    pdftext --batch SNAP OUT pairs.txt          # the Rust extractor
    python extract_pairs.py compare SNAP OUT pairs.txt

A pair is X.pdf with its sidecar X.txt. Council agendas are skipped: their
agenda.txt comes from agenda.htm, not the PDF.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path


def pairs(root: Path) -> list[str]:
    out = []
    for dirpath, _, names in os.walk(root):
        d = Path(dirpath)
        for n in names:
            if not n.lower().endswith(".pdf"):
                continue
            stem = n.rsplit(".", 1)[0]
            if not (d / f"{stem}.txt").exists():
                continue
            if stem == "agenda" and (d / "agenda.htm").exists():
                continue
            out.append(str((d / n).relative_to(root)))
    return sorted(out)


def compare(root: Path, out: Path, rels: list[str]) -> int:
    same = pages_same = pages = 0
    bad = []
    for rel in rels:
        stem = rel.rsplit(".", 1)[0]
        ref = (root / f"{stem}.txt").read_bytes().decode("utf-8")
        got_path = out / f"{rel[:-4]}.txt"
        if not got_path.exists():
            bad.append(f"{rel}: no output (extraction failed)")
            continue
        got = got_path.read_bytes().decode("utf-8")
        rp, gp = ref.split("\f"), got.split("\f")
        pages += len(rp)
        pages_same += sum(a == b for a, b in zip(rp, gp))
        if got == ref:
            same += 1
        else:
            first = next((i for i, (a, b) in enumerate(zip(rp, gp)) if a != b), min(len(rp), len(gp)))
            bad.append(f"{rel}: first differing page {first + 1} of {len(rp)}")
    print(f"files {same}/{len(rels)} byte-identical, pages {pages_same}/{pages}")
    for b in bad:
        print("  ", b)
    return 1 if bad else 0


if __name__ == "__main__":
    mode, root = sys.argv[1], Path(sys.argv[2])
    if mode == "list":
        print("\n".join(pairs(root)))
    else:
        rels = [ln for ln in Path(sys.argv[4]).read_text().splitlines() if ln]
        sys.exit(compare(root, Path(sys.argv[3]), rels))
