"""Record HTTP fixtures for the Rust parser tests, from the live sites.

    python rust/tools/record_fixtures.py rust/tests/fixtures [--only BODY,...]

Runs the Python scraper's body functions against the real sites through a
recording fetcher. HTML, JSON and XML answers are saved whole. PDFs are
never downloaded: a HEAD request tells whether one exists, and the replay
serves a one-line stand-in PDF that names the file. Each body runs with a
fixed `today` and a short window, so the recording stays small and polite.

replay_expect.py then replays the recording through the Python scraper to
write the expected archives that the Rust tests compare against.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import traceback
import json
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import scrape  # noqa: E402
from curl_cffi.requests.exceptions import RequestException  # noqa: E402

#: (body, today, window start) of each recording.
RUNS = [
    ("council", "2026-12-02", "2026-11-25"),
    ("parkboard", "2026-12-02", "2026-11-01"),
    ("vsb", "2026-12-02", "2026-11-01"),
    ("metro", "2026-12-02", "2026-11-17"),
    ("translink", "2026-12-02", "2026-09-01"),
]


def is_pdf_url(url: str) -> bool:
    return url.lower().split("?")[0].endswith(".pdf")


class Recorder:
    def __init__(self, out: Path):
        self.real = scrape.Fetcher()
        self.out = out
        self.entries: dict[str, dict] = {}
        self.council_dir_listing_ok = True

    def _save_body(self, content: bytes) -> str:
        name = hashlib.sha256(content).hexdigest()[:16] + ".bin"
        (self.out / "bodies" / name).write_bytes(content)
        return name

    def _record(self, key: str, fn) -> dict:
        if key in self.entries:
            return self.entries[key]
        try:
            resp = fn()
        except RequestException as exc:
            entry = {"error": str(exc).split("\n")[0][:200]}
        else:
            if resp is None:
                entry = {"status": 404}
            else:
                entry = {"status": resp.status_code, "content_type": resp.headers.get("Content-Type"),
                         "body": self._save_body(resp.content)}
        self.entries[key] = entry
        return entry

    def _pdf(self, url: str) -> dict:
        key = "GET " + url
        if key in self.entries:
            return self.entries[key]
        time.sleep(0.5)
        try:
            head = self.real.session.head(url, timeout=30, allow_redirects=True)
            ctype = head.headers.get("Content-Type") or ""
            if head.status_code in (403, 405):
                # Some servers refuse HEAD; read the first bytes instead.
                time.sleep(0.5)
                head = self.real.session.get(url, timeout=30, headers={"Range": "bytes=0-7"})
                ctype = "application/pdf" if head.content.startswith(b"%PDF-") else head.headers.get("Content-Type") or ""
            if head.status_code == 404:
                entry = {"status": 404}
            elif head.status_code >= 400:
                entry = {"error": f"HTTP Error {head.status_code}: {url}"}
            elif "pdf" in ctype.lower() or "octet-stream" in ctype.lower():
                entry = {"status": 200, "content_type": ctype, "stand_in_pdf": True}
            else:
                entry = {"status": 200, "content_type": ctype, "body": self._save_body(b"<html>not a pdf</html>")}
        except RequestException as exc:
            entry = {"error": str(exc).split("\n")[0][:200]}
        self.entries[key] = entry
        return entry

    # The fetcher interface of scrape.py.
    def content_length(self, url):
        return None

    def get(self, url, allow_404=False, light=False, timeout=30, retries=3):
        entry = self._pdf(url) if is_pdf_url(url) else self._record(
            "GET " + url, lambda: self.real.get(url, allow_404=True, light=light, timeout=timeout, retries=retries))
        return replay_response(entry, url, allow_404)

    def post(self, url, data):
        key = "POST " + url + " " + json.dumps(data, sort_keys=True)
        return replay_response(self._record(key, lambda: self.real.post(url, data)), url, False)


class Resp:
    def __init__(self, entry: dict, content: bytes):
        self.status_code = entry["status"]
        self.content = content
        self.headers = {"Content-Type": entry.get("content_type")} if entry.get("content_type") else {}

    @property
    def text(self) -> str:
        from curl_cffi.requests.models import CHARSET_RE
        m = CHARSET_RE.search(self.headers.get("Content-Type") or "")
        enc = m.group(1) if m else "utf-8"
        if not self.content:
            return ""
        try:
            return self.content.decode(enc, errors="replace")
        except LookupError:
            return self.content.decode("utf-8-sig")

    def json(self):
        return json.loads(self.content)


FIXTURES: Path | None = None


def stand_in_pdf(url: str) -> bytes:
    name = url.split("?")[0].rsplit("/", 1)[-1]
    text = "".join(c for c in name if c.isalnum() or c in " .-_")
    stream = f"BT /F1 12 Tf 72 720 Td (Stand-in for {text}) Tj ET".encode()
    objs = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream),
    ]
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for i, body in enumerate(objs, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n%s\nendobj\n" % (i, body)
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1)
    for off in offsets:
        out += b"%010d 00000 n \n" % off
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    return bytes(out)


def replay_response(entry: dict, url: str, allow_404: bool):
    if "error" in entry:
        raise RequestException(entry["error"])
    if entry["status"] == 404:
        if allow_404:
            return None
        raise RequestException(f"HTTP Error 404: {url}")
    if entry.get("stand_in_pdf"):
        return Resp(entry, stand_in_pdf(url))
    return Resp(entry, (FIXTURES / "bodies" / entry["body"]).read_bytes())


def main() -> None:
    global FIXTURES
    out = Path(sys.argv[1]).resolve()
    FIXTURES = out
    (out / "bodies").mkdir(parents=True, exist_ok=True)
    rec = Recorder(out)
    only = sys.argv[sys.argv.index("--only") + 1].split(",") if "--only" in sys.argv else None
    if only and (out / "index.json").exists():
        rec.entries = json.loads((out / "index.json").read_text())["entries"]
        # Record the chosen bodies' failed requests again.
        hosts = {"council": "vancouver.ca", "parkboard": "parkboardmeetings", "vsb": "vsb",
                 "metro": "metrovancouver", "translink": "translink.ca"}
        rec.entries = {k: v for k, v in rec.entries.items()
                       if "error" not in v or not any(hosts[b] in k for b in only)}
    for body, today, start in RUNS:
        if only and body not in only:
            continue
        with tempfile.TemporaryDirectory() as tmp:
            scrape.DATA_DIR = Path(tmp)
            args = SimpleNamespace(dry_run=False, window_start=dt.date.fromisoformat(start))
            print(f"recording {body}...", flush=True)
            try:
                scrape.BODY_FUNCS[body](rec, Path(tmp) / scrape.BODY_DIRS[body], dt.date.fromisoformat(today), args)
            except Exception as exc:  # noqa: BLE001
                print(f"  {body} raised {exc!r}")
                traceback.print_exc()
    index = {"runs": [{"body": b, "today": t, "window_start": s} for b, t, s in RUNS], "entries": rec.entries}
    (out / "index.json").write_text(json.dumps(index, indent=1, sort_keys=True) + "\n")
    print(f"{len(rec.entries)} requests recorded")


if __name__ == "__main__":
    main()
