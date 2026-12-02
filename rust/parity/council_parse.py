"""Run council-mcp's archive and agenda readers over one archive tree.

    PYTHONPATH=<chaperone-runners>/images/agent-mcp/src \
        python council_parse.py DATA_DIR TODAY OUT.json

Calls what the agents call: `unreported` and `meeting` (every page) of
Archive, and `unbriefed` and `agenda` (every page, items included) of
Agendas, for every meeting of every body. Two trees whose OUT.json files
are equal look the same to council-mcp.
"""

from __future__ import annotations

import datetime as dt
import json
import sys
from pathlib import Path

from agent_mcp.council.agenda import Agendas
from agent_mcp.council.archive import BODIES, Archive


def call(fn, *args):
    try:
        return fn(*args)
    except Exception as exc:  # noqa: BLE001 - refusals are results too
        return {"error": f"{type(exc).__name__}: {exc}"}


def pages(fn, body: str, key: str) -> list:
    out = [call(fn, body, key, 1)]
    for page in range(2, int(out[0].get("pages", 1)) + 1):
        out.append(call(fn, body, key, page))
    return out


def main() -> None:
    data_dir, today, out = Path(sys.argv[1]), dt.date.fromisoformat(sys.argv[2]), Path(sys.argv[3])
    archive = Archive(data_dir, today=lambda: today)
    agendas = Agendas(data_dir, today=lambda: today)
    result: dict = {}
    for name, body in BODIES.items():
        manifest = data_dir / body.dir_name / "manifest.json"
        keys = sorted(json.loads(manifest.read_text())["meetings"]) if manifest.exists() else []
        result[name] = {
            "unreported": call(archive.unreported, name),
            "unbriefed": call(agendas.unbriefed, name),
            "meetings": {k: pages(archive.meeting, name, k) for k in keys},
            "agendas": {k: pages(agendas.agenda, name, k) for k in keys},
        }
    out.write_text(json.dumps(result, indent=1, sort_keys=True) + "\n")
    n = sum(len(b["meetings"]) for b in result.values())
    print(f"{out}: {n} meetings read")


if __name__ == "__main__":
    main()
