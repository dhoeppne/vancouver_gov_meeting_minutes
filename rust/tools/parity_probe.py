"""Differential test: Rust parsers against scrape.py's Python, on files.

    python rust/tools/parity_probe.py html PROBE_BIN FILE...

Runs `PROBE_BIN html FILE...` and the same extraction with bs4, then
prints each file whose results differ. Exit status 1 on any difference.
"""

import json
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

from bs4 import BeautifulSoup  # noqa: E402

import scrape  # noqa: E402


def python_html(path: str) -> dict:
    text = Path(path).read_bytes().decode("utf-8", errors="replace")
    soup = BeautifulSoup(text, "html.parser")
    links = [[a["href"], a.get_text(" ", strip=True)] for a in soup.find_all("a", href=True)]
    rows = [
        [[td.get_text(" ", strip=True) for td in tr.find_all("td")], tr.get_text(" ", strip=True)]
        for tr in soup.find_all("tr")
    ]
    return {"path": path, "text": scrape.html_to_text(text), "links": links, "rows": rows}


def main() -> int:
    mode, probe, files = sys.argv[1], sys.argv[2], sys.argv[3:]
    assert mode == "html"
    out = subprocess.run([probe, "html", *files], capture_output=True, text=True, check=True).stdout
    bad = 0
    for line, path in zip(out.splitlines(), files):
        rust = json.loads(line)
        py = python_html(path)
        for key in ("text", "links", "rows"):
            if rust[key] != py[key]:
                bad += 1
                print(f"DIFF {key}: {path}")
                if key == "text":
                    import difflib
                    for d in list(difflib.unified_diff(py[key].splitlines(), rust[key].splitlines(), "py", "rs", n=0, lineterm=""))[:12]:
                        print("   ", d[:160])
                else:
                    print("    py:", json.dumps(py[key])[:300])
                    print("    rs:", json.dumps(rust[key])[:300])
    print(f"{len(files)} files, {bad} differences")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
