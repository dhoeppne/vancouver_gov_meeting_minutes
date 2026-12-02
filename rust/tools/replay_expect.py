"""Replay the recorded fixtures through the Python scraper, and save what
it writes as the expected archives of the Rust tests.

    python rust/tools/replay_expect.py rust/tests/fixtures

For each run in fixtures/index.json, the body function of scrape.py runs
on an empty data dir with a fetcher that answers from the recording.
expected/<body>.json holds the manifest (without last_run) and the
SHA-256 of every file written.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import logging
import os
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import record_fixtures as rf  # noqa: E402
import scrape  # noqa: E402


class Replayer:
    def __init__(self, entries: dict):
        self.entries = entries
        self.council_dir_listing_ok = True

    def content_length(self, url):
        return None

    def get(self, url, allow_404=False, light=False, timeout=30, retries=3):
        entry = self.entries.get("GET " + url, {"status": 404})
        return rf.replay_response(entry, url, allow_404)

    def post(self, url, data):
        entry = self.entries.get("POST " + url + " " + json.dumps(data, sort_keys=True), {"status": 404})
        return rf.replay_response(entry, url, False)


def tree(root: Path) -> dict:
    out = {}
    for dirpath, _, names in os.walk(root):
        for n in names:
            p = Path(dirpath) / n
            out[str(p.relative_to(root))] = hashlib.sha256(p.read_bytes()).hexdigest()
    return dict(sorted(out.items()))


def main() -> None:
    fixtures = Path(sys.argv[1]).resolve()
    rf.FIXTURES = fixtures
    index = json.loads((fixtures / "index.json").read_text())
    (fixtures / "expected").mkdir(exist_ok=True)
    logging.basicConfig(level=logging.WARNING)
    for run in index["runs"]:
        body = run["body"]
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            scrape.DATA_DIR = data
            args = SimpleNamespace(dry_run=False, window_start=dt.date.fromisoformat(run["window_start"]))
            body_dir = data / scrape.BODY_DIRS[body]
            counters = scrape.BODY_FUNCS[body](Replayer(index["entries"]), body_dir,
                                               dt.date.fromisoformat(run["today"]), args)
            manifest = (body_dir / "manifest.json").read_text(encoding="utf-8")
            manifest = "".join(ln for ln in manifest.splitlines(keepends=True)
                               if not ln.startswith('  "last_run": '))
            files = tree(data)
            files.pop(f"{scrape.BODY_DIRS[body]}/manifest.json")
            unresolved = f"{scrape.BODY_DIRS[body]}/bylaws/_unresolved.json"
            if unresolved in files:  # holds date.today(), the day of the run
                files[unresolved] = "(varies)"
            expected = {"counters": counters, "manifest": manifest, "files": files}
            (fixtures / "expected" / f"{body}.json").write_text(json.dumps(expected, indent=1) + "\n")
            print(f"{body}: {counters}, {len(files)} files")


if __name__ == "__main__":
    main()
