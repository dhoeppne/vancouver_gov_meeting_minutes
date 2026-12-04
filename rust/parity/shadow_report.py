"""Daily diff report of a shadow run: the live archive against the shadow.

    python shadow_report.py LIVE SHADOW REPORT_DIR

Runs forever. Each day at REPORT_AT (HH:MM local time in REPORT_TZ, default
03:30 America/Vancouver, an hour after both scrapes start) it diffs LIVE, written by the Python scraper, against
SHADOW, written by the Rust one, with diff_trees.py. The report goes to
REPORT_DIR/<date>.txt and .json; REPORT_DIR/latest.json names the last.
`--once` writes one report now and exits. `--healthcheck` exits 0 when
the last report is younger than 26 hours, or none is due yet.
"""

from __future__ import annotations

import datetime as dt
import io
import json
import os
import sys
import time
import zoneinfo
from contextlib import redirect_stdout
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import diff_trees  # noqa: E402

STARTED = Path("/tmp/shadow_report.started")


def report(live: Path, shadow: Path, out: Path) -> int:
    day = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d")
    out.mkdir(parents=True, exist_ok=True)
    buf = io.StringIO()
    sys.argv = ["diff_trees.py", "-", str(live), str(shadow), "--json", str(out / f"{day}.json")]
    with redirect_stdout(buf):
        code = diff_trees.main()
    text = buf.getvalue().replace(" py:", " live:").replace(" rs:", " shadow:")
    (out / f"{day}.txt").write_text(text)
    (out / "latest.json").write_text(json.dumps({"day": day, "differences": code != 0,
                                                  "at": dt.datetime.now(dt.timezone.utc).isoformat()}) + "\n")
    print(f"shadow report {day}: " + text.strip().splitlines()[-1] if code else f"shadow report {day}: no differences",
          flush=True)
    return code


def healthcheck(out: Path) -> int:
    latest = out / "latest.json"
    if latest.exists():
        at = dt.datetime.fromisoformat(json.loads(latest.read_text())["at"])
    elif STARTED.exists():
        at = dt.datetime.fromisoformat(STARTED.read_text().strip())
    else:
        return 1
    return 0 if dt.datetime.now(dt.timezone.utc) - at < dt.timedelta(hours=26) else 1


def next_slot(now: dt.datetime, at: dt.time, tz: zoneinfo.ZoneInfo) -> dt.datetime:
    """The first daily slot after `now`, in UTC.

    A local time that does not exist (spring forward) is read with the offset
    before the jump, and one that happens twice (fall back) is the first
    occurrence, so each local date has one slot. PEP 495, fold=0.
    """
    day = now.astimezone(tz).date() - dt.timedelta(days=1)
    while True:
        slot = dt.datetime.combine(day, at, tzinfo=tz).astimezone(dt.timezone.utc)
        if slot > now:
            return slot
        day += dt.timedelta(days=1)


def main() -> int:
    live, shadow, out = (Path(a) for a in sys.argv[1:4])
    if "--healthcheck" in sys.argv:
        return healthcheck(out)
    if "--once" in sys.argv:
        return report(live, shadow, out)
    STARTED.write_text(dt.datetime.now(dt.timezone.utc).isoformat())
    at = dt.time.fromisoformat(os.environ.get("REPORT_AT") or "03:30")
    tz = zoneinfo.ZoneInfo(os.environ.get("REPORT_TZ") or "America/Vancouver")
    while True:
        nxt = next_slot(dt.datetime.now(dt.timezone.utc), at, tz)
        print(f"next shadow report at {nxt.astimezone(tz):%Y-%m-%d %H:%M %Z} ({nxt:%H:%M} UTC)", flush=True)
        while dt.datetime.now(dt.timezone.utc) < nxt:
            time.sleep(min(60.0, (nxt - dt.datetime.now(dt.timezone.utc)).total_seconds() + 0.5))
        try:
            report(live, shadow, out)
        except Exception as exc:  # noqa: BLE001 - keep reporting tomorrow
            print(f"shadow report failed: {exc!r}", flush=True)


if __name__ == "__main__":
    sys.exit(main())
