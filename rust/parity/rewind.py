"""Rewind a copy of the archive, so that a parity run downloads again.

    python rewind.py DATA_DIR DAYS TODAY

A snapshot taken after the nightly run gives the scrapers nothing to do.
This forgets every meeting dated within DAYS of TODAY or later: its
manifest entry, its folder, and its probed_empty date. It also removes
the by-laws and policies those meetings cited, unless an older meeting
cites them too. The next scrape then rediscovers and refetches all of it,
through discovery, download, text extraction, by-laws and places.

Both copies get the same rewind, so the two runs start equal.
"""

from __future__ import annotations

import datetime as dt
import json
import shutil
import sys
from pathlib import Path


def main() -> None:
    data, days, today = Path(sys.argv[1]), int(sys.argv[2]), dt.date.fromisoformat(sys.argv[3])
    cutoff = (today - dt.timedelta(days=days)).isoformat()
    for manifest_path in sorted(data.glob("*/manifest.json")):
        body = manifest_path.parent
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        meetings = manifest["meetings"]
        gone = [k for k, m in meetings.items() if m["date"] >= cutoff]
        kept_refs = {b.get("pdf") for k, m in meetings.items() if k not in gone for b in m.get("bylaws", [])}
        dropped = set()
        for key in gone:
            for b in meetings[key].get("bylaws", []):
                pdf = b.get("pdf")
                if pdf and pdf not in kept_refs and pdf not in dropped:
                    dropped.add(pdf)
                    for p in (body / pdf, body / (pdf.rsplit(".", 1)[0] + ".txt")):
                        p.unlink(missing_ok=True)
            del meetings[key]
            shutil.rmtree(body / "meetings" / key, ignore_errors=True)
        for d in [d for d in manifest.get("probed_empty", {}) if d >= cutoff]:
            del manifest["probed_empty"][d]
        manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        print(f"{body.name}: forgot {len(gone)} meeting(s), {len(dropped)} by-law file(s)")


if __name__ == "__main__":
    main()
