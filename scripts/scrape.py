#!/usr/bin/env python3
"""Nightly scraper for Vancouver civic meeting documents.

Downloads meeting agendas, minutes, and attachments for Vancouver City
Council, the Vancouver Park Board, the Vancouver School Board, the Metro
Vancouver Regional District Board and TransLink's Mayors' Council, plus
every bylaw/policy those documents reference. Extracts text from each PDF
into a .txt sidecar and maintains a per-body manifest.json so the report
routines can do pure synthesis without touching the network.

All output is written under the data directory (VANCOUVER_DATA_DIR or
--data-dir; default /mnt/hyperion_share_fast/vancouver_meeting_reports), which
lives outside the git repo — the repo holds only the scripts. Run nightly by
a systemd user timer on Hyperion.

Each body is scraped independently; one body failing does not stop the others.
"""

import argparse
import datetime as dt
import fcntl
import json
import logging
import os
import random
import re
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from logging.handlers import RotatingFileHandler
from pathlib import Path
from urllib.parse import urljoin

import pdfplumber
from bs4 import BeautifulSoup
# curl_cffi impersonates a real Chrome TLS fingerprint; vancouver.ca sits
# behind Cloudflare bot protection that 403s plain requests/curl clients.
from curl_cffi import requests
from curl_cffi.requests.exceptions import HTTPError, RequestException

from _env import load_env
import places

BODY_DIRS = {
    "council": "vancouver_city_council",
    "parkboard": "vancouver_park_board",
    "vsb": "vancouver_school_board",
    "metro": "metro_vancouver_board",
    "translink": "translink_mayors_council",
}

# Scraped data (meetings, bylaws, reports, manifests) lives here — outside the
# git repo, which holds only the scripts. Override with VANCOUVER_DATA_DIR or
# the --data-dir flag; main() may reassign DATA_DIR from those.
DEFAULT_DATA_DIR = "/mnt/hyperion_share_fast/vancouver_meeting_reports"
DATA_DIR = Path(os.environ.get("VANCOUVER_DATA_DIR", DEFAULT_DATA_DIR))

BACKFILL_START = dt.date(2026, 3, 12)
LOOKBACK_DAYS = 60        # steady-state discovery window into the past
LOOKAHEAD_DAYS = 14       # agendas are posted ahead of meetings
STALE_AFTER_DAYS = 45     # minutes still unpublished -> status "stale"
GIVE_UP_AFTER_DAYS = 90   # stop re-checking for minutes entirely
EMPTY_PROBE_FINAL_DAYS = 14  # past dates that probed empty stay empty
MAX_BYLAW_ATTEMPTS = 5
# GitHub hard-rejects files >100 MB; skip oversized PDFs (e.g. the Zoning and
# Development By-law is ~170 MB) and record them as references instead.
MAX_DOWNLOAD_BYTES = 90 * 1024 * 1024

HEADERS = {
    "Accept-Language": "en-CA,en;q=0.9",
}

COUNCIL_BASE = "https://council.vancouver.ca"
# Official feed of council meeting events (agendas/minutes). Primary discovery
# source — one request lists every meeting changed in the last N days, vs.
# guessing date folders. ?ChangedInLastXDays=N controls the window.
COUNCIL_RSS = "https://covapp.vancouver.ca/councilMeetingPublic/rss.aspx?ChangedInLastXDays={days}"
# Agenda links look like .../20260603/pspc20260603ag.htm — capture code + date.
COUNCIL_LINK_RE = re.compile(r"([a-z]{3,5})(\d{8})ag\.(?:htm|pdf)", re.IGNORECASE)
# Labels for the date-probe fallback; the RSS feed supplies its own titles.
COUNCIL_TYPES = {
    "regu": "Regular Council",
    "pspc": "Standing Committee on Policy and Strategic Priorities",
    "cfsc": "Standing Committee on City Finance and Services",
    "phea": "Public Hearing",
    "spec": "Special Council",
    "blhe": "Special Council (Business Licence Hearing)",
    # Held once a term, after the local election.
    "inau": "Inaugural Council",
}
COUNCIL_BYLAW_URLS = [
    "https://bylaws.vancouver.ca/consolidated/{n}.pdf",
    "https://bylaws.vancouver.ca/{n}c.PDF",
    "https://bylaws.vancouver.ca/{n}c.pdf",
    "https://bylaws.vancouver.ca/{n}.pdf",
]
BYLAW_NUM_RE = re.compile(r"[Bb]y-?law\s+No\.?\s*(\d{3,5})")
# Documents an agenda page links that are not agenda attachments: the agenda
# PDF itself (<type><date>ag.pdf) and minutes (<type><date>min.pdf).
COUNCIL_SKIP_DOC_RE = re.compile(r"^[a-z]{3,5}\d{8}(?:ag|min)\.pdf$")

PARKBOARD_BASE = "https://parkboardmeetings.vancouver.ca"
PARK_CONSOLIDATED_BYLAWS = (
    f"{PARKBOARD_BASE}/files/BYLAW-ALLParkBylaws-2024.pdf"
)
PARK_ATTACHMENT_PREFIXES = (
    "REPORT", "DECISION", "MOTION", "MEMO", "HIGHLIGHTS", "PRESENTATION",
)

# A Park Board folder also posts the minutes of earlier meetings, for adoption.
# The date in a file name (MINUTES_pb_20261026-Board.pdf) names its meeting.
PARK_DOC_DATE_RE = re.compile(r"(\d{8})")
# A revised agenda gets a new name: AGENDA_PB20240527-REVISED_000.pdf.
PARK_REVISED_RE = re.compile(r"REVISED(?:[_-]?(\d+))?")

# Metro Vancouver Regional District (MVRD) Board. The agenda page is rendered
# client-side, but the files follow one name pattern, so dates are probed:
# RD-2026-09-25-AGE.pdf (agenda package) and RD-2026-09-25-MIN.pdf (minutes).
METRO_BASE = "https://metrovancouver.org/boards/GVRD"

# TransLink's Mayors' Council on Regional Transportation. The page lists each
# meeting with its agenda package. There is no separate minutes file: the
# draft minutes of a meeting travel in the agenda package of a later meeting.
TRANSLINK_PAGE = (
    "https://www.translink.ca/about-us/about-translink/"
    "mayors-council-on-regional-transportation"
)
TRANSLINK_DATE_RE = re.compile(r"Date:\s*([A-Za-z]+)\.?\s+(\d{1,2}),\s*(\d{4})")
TRANSLINK_MINUTES_HEAD_RE = re.compile(r"DRAFT\s+PUBLIC\s+MEETING\s+MINUTES")
TRANSLINK_MINUTES_HELD_RE = re.compile(
    r"Minutes of the Public Meeting of the Mayors.{0,160}?held\s+"
    r"([A-Za-z]+)\.?\s+(\d{1,2}),\s*(\d{4})",
    re.S,
)
TRANSLINK_ADJOURNED_RE = re.compile(r"was\s+adjourned")

VSB_BASE = "https://www.vsb.bc.ca"
VSB_LISTING_PAGE = f"{VSB_BASE}/meeting-agendas-and-minutes"
VSB_POLICY_PAGE = f"{VSB_BASE}/board-policies-and-bylaws"
VSB_API_FALLBACK = "https://cicmsapi.azurewebsites.net/vsb"
# The meeting library is rendered client-side, but the page embeds the CMS
# media-library folder tree as JSON and the files are listed via a POST API.
VSB_TREE_RE = re.compile(r"<!--(\[\{.*?\}\])-->", re.S)
VSB_API_RE = re.compile(r"_ci\.api\s*=\s*'([^']+)'")
# Names vary: "Open Board Meeting Agenda 2026 Apr 29", "Special Open Board
# Meeting Minutes 2025 Dec 17", "Public Delegation Board Minutes 2025 Oct 27"
# ("Meeting" sometimes omitted), "Open Special Board Meeting Agenda ...".
VSB_NAME_RE = re.compile(
    r"^((?:Special\s+)?(?:Open\s+)?(?:Special\s+)?"
    r"(?:Public\s+Delegation\s+)?Board)\s+"
    r"(?:Meeting\s+)?(Agenda|Minutes)\s+(\d{4})\s+([A-Za-z]{3,4})\s+(\d{1,2})",
    re.IGNORECASE,
)
VSB_POLICY_FILE_RE = re.compile(
    r"/\d{2}-policy[-_]?(\d{1,2})[-_]([a-z0-9_-]+)\.[0-9a-f]+\.pdf",
    re.IGNORECASE,
)
VSB_POLICY_REF_RE = re.compile(r"\bPolicy\s+(\d{1,2})\b", re.IGNORECASE)
MONTHS = {
    "jan": 1, "feb": 2, "mar": 3, "apr": 4, "may": 5, "jun": 6, "june": 6,
    "jul": 7, "july": 7, "aug": 8, "sep": 9, "sept": 9, "oct": 10,
    "nov": 11, "dec": 12,
}

log = logging.getLogger("scrape")


# --------------------------------------------------------------------------
# HTTP
# --------------------------------------------------------------------------

class Fetcher:
    """Polite HTTP client: Chrome impersonation, jittered delays, retries."""

    RETRY_STATUSES = (429, 500, 502, 503, 504)

    def __init__(self, dry_run: bool = False):
        self.dry_run = dry_run
        self.session = requests.Session(impersonate="chrome")
        self.session.headers.update(HEADERS)
        self.council_dir_listing_ok = True

    def _pause(self, light: bool = False) -> None:
        if light:
            time.sleep(random.uniform(0.25, 0.6))
        else:
            time.sleep(random.uniform(0.8, 1.8))

    def _request(self, method: str, url: str, allow_404: bool = False,
                 light: bool = False, timeout: int = 30, retries: int = 3,
                 **kwargs):
        last_exc: Exception = RequestException(f"unreachable: {url}")
        for attempt in range(retries):
            self._pause(light)
            try:
                resp = self.session.request(method, url, timeout=timeout, **kwargs)
            except RequestException as exc:
                last_exc = exc
                time.sleep(2 * (attempt + 1))
                continue
            if resp.status_code == 404 and allow_404:
                return None
            if resp.status_code in self.RETRY_STATUSES:
                last_exc = HTTPError(f"HTTP {resp.status_code} for {url}")
                time.sleep(2 * (attempt + 1))
                continue
            resp.raise_for_status()
            return resp
        raise last_exc

    def get(self, url: str, allow_404: bool = False, light: bool = False,
            timeout: int = 30, retries: int = 3):
        """GET a URL. Returns the response, or None on 404 when allowed."""
        return self._request("GET", url, allow_404=allow_404, light=light,
                             timeout=timeout, retries=retries)

    def post(self, url: str, data: dict):
        return self._request("POST", url, data=data)

    def content_length(self, url: str):
        """Return the Content-Length via HEAD, or None if unavailable."""
        try:
            resp = self.session.head(url, timeout=30, allow_redirects=True)
        except RequestException:
            return None
        raw = resp.headers.get("Content-Length")
        return int(raw) if raw and raw.isdigit() else None


# Sentinel: download skipped because the file exceeds MAX_DOWNLOAD_BYTES.
OVERSIZE = "oversize"


def download_file(fetcher, url, dest: Path, expect_pdf: bool = True):
    """Download url to dest atomically.

    Returns True if the file is present, False on failure/404, or the
    OVERSIZE sentinel if the file exceeds the size cap (so callers can record
    it as a reference rather than re-attempting it forever).
    """
    if dest.exists():
        return True
    size = fetcher.content_length(url)
    if size is not None and size > MAX_DOWNLOAD_BYTES:
        log.warning("oversized (%d MB), skipping: %s", size // 1_048_576, url)
        return OVERSIZE
    try:
        resp = fetcher.get(url, allow_404=True)
    except RequestException as exc:
        log.warning("download failed %s: %s", url, exc)
        return False
    if resp is None:
        return False
    if len(resp.content) > MAX_DOWNLOAD_BYTES:
        log.warning("oversized body, skipping: %s", url)
        return OVERSIZE
    if expect_pdf and not resp.content.startswith(b"%PDF-"):
        log.warning("not a PDF (skipping): %s", url)
        return False
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".part")
    tmp.write_bytes(resp.content)
    os.replace(tmp, dest)
    try:
        rel = dest.relative_to(DATA_DIR)
    except ValueError:
        rel = dest
    log.info("downloaded %s", rel)
    return True


# --------------------------------------------------------------------------
# Text extraction
# --------------------------------------------------------------------------

def extract_pdf_text(pdf_path: Path, txt_path: Path) -> str:
    """Extract text into a sidecar .txt; returns 'ok' or 'poor_or_scanned'."""
    if txt_path.exists():
        return "ok"
    pages = []
    try:
        with pdfplumber.open(pdf_path) as pdf:
            for page in pdf.pages:
                pages.append(page.extract_text(x_tolerance=1.5) or "")
    except Exception as exc:  # noqa: BLE001 - corrupt PDFs shouldn't kill a run
        log.warning("text extraction failed for %s: %s", pdf_path.name, exc)
        return "poor_or_scanned"
    text = "\f".join(pages)
    txt_path.write_text(text, encoding="utf-8")
    if len(pages) > 1 and len(text.strip()) < 200:
        return "poor_or_scanned"
    return "ok"


def html_to_text(html: str) -> str:
    soup = BeautifulSoup(html, "html.parser")
    for tag in soup(["script", "style"]):
        tag.decompose()
    lines = [ln.strip() for ln in soup.get_text("\n").splitlines()]
    out, blank = [], False
    for ln in lines:
        if ln:
            out.append(ln)
            blank = False
        elif not blank:
            out.append("")
            blank = True
    return "\n".join(out)


# --------------------------------------------------------------------------
# Manifest
# --------------------------------------------------------------------------

def load_manifest(body_dir: Path, body_name: str) -> dict:
    path = body_dir / "manifest.json"
    if path.exists():
        return json.loads(path.read_text(encoding="utf-8"))
    return {
        "body": body_name,
        "schema_version": 1,
        "last_run": None,
        "backfill_complete": False,
        "probed_empty": {},
        "meetings": {},
    }


def save_manifest(body_dir: Path, manifest: dict) -> None:
    manifest["last_run"] = dt.datetime.now().astimezone().isoformat(
        timespec="seconds"
    )
    path = body_dir / "manifest.json"
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    os.replace(tmp, path)


def meeting_entry(manifest, key, date_iso, mtype, label, source_url, today,
                  counters) -> dict:
    m = manifest["meetings"].get(key)
    if m is None:
        m = {
            "date": date_iso,
            "type": mtype,
            "type_label": label,
            "status": "discovered",
            "source_url": source_url,
            "agenda": None,
            "minutes": None,
            "attachments": [],
            "bylaws": [],
            "first_seen": today.isoformat(),
            "last_checked": today.isoformat(),
        }
        manifest["meetings"][key] = m
        counters["new_meetings"] += 1
        log.info("discovered meeting %s", key)
    return m


def scrape_window(manifest, today, override_start=None):
    if override_start:
        start = override_start
    elif not manifest.get("backfill_complete"):
        start = BACKFILL_START
    else:
        start = today - dt.timedelta(days=LOOKBACK_DAYS)
    return start, today + dt.timedelta(days=LOOKAHEAD_DAYS)


def update_status(m, mdir: Path, today: dt.date) -> None:
    m["last_checked"] = today.isoformat()
    meeting_date = dt.date.fromisoformat(m["date"])
    has_minutes_txt = (mdir / "minutes.txt").exists()
    if has_minutes_txt:
        m["status"] = "complete"
    elif (today - meeting_date).days > STALE_AFTER_DAYS:
        m["status"] = "stale"
    elif m.get("agenda"):
        m["status"] = "agenda_only"


def should_check_minutes(m, today: dt.date) -> bool:
    meeting_date = dt.date.fromisoformat(m["date"])
    return (today - meeting_date).days <= GIVE_UP_AFTER_DAYS


# --------------------------------------------------------------------------
# Bylaw resolution (shared)
# --------------------------------------------------------------------------

def load_unresolved(body_dir: Path) -> dict:
    path = body_dir / "bylaws" / "_unresolved.json"
    if path.exists():
        return json.loads(path.read_text(encoding="utf-8"))
    return {}


def save_unresolved(body_dir: Path, unresolved: dict) -> None:
    path = body_dir / "bylaws" / "_unresolved.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(unresolved, indent=2) + "\n", encoding="utf-8")


def resolve_council_bylaw(fetcher, body_dir: Path, number: str,
                          unresolved: dict, direct_url: str | None = None,
                          cited_by: str = "") -> bool:
    """Ensure bylaws/{number}.pdf and .txt exist. True when resolved."""
    pdf_path = body_dir / "bylaws" / f"{number}.pdf"
    txt_path = body_dir / "bylaws" / f"{number}.txt"
    if pdf_path.exists():
        if not txt_path.exists():
            extract_pdf_text(pdf_path, txt_path)
        return True
    entry = unresolved.get(number, {"attempts": 0, "cited_by": []})
    if cited_by and cited_by not in entry["cited_by"]:
        entry["cited_by"].append(cited_by)
    if entry["attempts"] >= MAX_BYLAW_ATTEMPTS or entry.get("oversize"):
        unresolved[number] = entry
        return False
    candidates = ([direct_url] if direct_url else []) + [
        u.format(n=number) for u in COUNCIL_BYLAW_URLS
    ]
    for url in candidates:
        result = download_file(fetcher, url, pdf_path)
        if result is True:
            extract_pdf_text(pdf_path, txt_path)
            unresolved.pop(number, None)
            return True
        if result == OVERSIZE:
            # Terminal: the bylaw exists but is too large to commit.
            entry["oversize"] = True
            entry["url"] = url
            entry["last_attempt"] = dt.date.today().isoformat()
            unresolved[number] = entry
            log.info("bylaw %s recorded as oversized reference", number)
            return False
    entry["attempts"] += 1
    entry["last_attempt"] = dt.date.today().isoformat()
    unresolved[number] = entry
    log.warning("unresolved bylaw %s (attempt %d)", number, entry["attempts"])
    return False


def record_bylaw(m, ref, number, pdf_rel, txt_rel, resolved) -> None:
    for b in m["bylaws"]:
        if b.get("number") == number or b.get("ref") == ref:
            b.update(pdf=pdf_rel, txt=txt_rel, resolved=resolved)
            return
    m["bylaws"].append(
        {"ref": ref, "number": number, "pdf": pdf_rel, "txt": txt_rel,
         "resolved": resolved}
    )


def meeting_texts(mdir: Path) -> str:
    chunks = []
    for txt in sorted(mdir.rglob("*.txt")):
        try:
            chunks.append(txt.read_text(encoding="utf-8"))
        except OSError:
            pass
    return "\n".join(chunks)


# --------------------------------------------------------------------------
# City Council
# --------------------------------------------------------------------------

def probe_council_date(fetcher, dstr: str) -> set[str]:
    """Return the set of meeting type codes that exist for a date folder."""
    pattern = re.compile(
        r"(regu|pspc|cfsc|phea|spec|blhe)(\d{8})ag\.(?:htm|pdf)", re.IGNORECASE
    )
    found: set[str] = set()
    # Directory listings are disabled (403) on the live server; remember the
    # first failure so later dates skip straight to the per-type probes.
    if fetcher.council_dir_listing_ok:
        try:
            resp = fetcher.get(f"{COUNCIL_BASE}/{dstr}/", allow_404=True,
                               light=True)
        except RequestException:
            fetcher.council_dir_listing_ok = False
            resp = None
        if resp is not None:
            for mm in pattern.finditer(resp.text):
                if mm.group(2) == dstr:
                    found.add(mm.group(1).lower())
            if found:
                return found
    # Fallback: probe each type's agenda page directly.
    for code in COUNCIL_TYPES:
        url = f"{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm"
        try:
            resp = fetcher.get(url, allow_404=True, light=True)
        except RequestException:
            continue
        if resp is not None and b"<html" in resp.content[:2000].lower():
            found.add(code)
    return found


def council_download_docs(fetcher, body_dir, key, m, today, counters):
    dstr = m["date"].replace("-", "")
    code = m["type"]
    mdir = body_dir / "meetings" / key
    mdir.mkdir(parents=True, exist_ok=True)

    # Agenda: HTML (best source for bylaw links) + PDF + extracted text.
    # The clerk revises the agenda of an upcoming meeting: items and reports
    # are added up to the day before. Until the meeting is over, fetch the
    # page every run and replace the agenda when its text changes.
    htm_path = mdir / "agenda.htm"
    pdf_path = mdir / "agenda.pdf"
    txt_path = mdir / "agenda.txt"
    upcoming = dt.date.fromisoformat(m["date"]) >= today
    if upcoming or not htm_path.exists():
        try:
            resp = fetcher.get(
                f"{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm", allow_404=True
            )
        except RequestException as exc:
            log.warning("agenda fetch failed for %s: %s", key, exc)
            resp = None
        if resp is not None:
            council_store_agenda(key, resp.text, htm_path, pdf_path, txt_path)
    for url in (
        f"{COUNCIL_BASE}/{dstr}/documents/{code}{dstr}ag.pdf",
        f"{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.pdf",
    ):
        if download_file(fetcher, url, pdf_path) is True:
            break
    if not txt_path.exists():
        if htm_path.exists():
            txt_path.write_text(
                html_to_text(htm_path.read_text(encoding="utf-8")),
                encoding="utf-8",
            )
        elif pdf_path.exists():
            extract_pdf_text(pdf_path, txt_path)
    if txt_path.exists():
        m["agenda"] = {
            "url": f"{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm",
            "pdf": f"meetings/{key}/agenda.pdf" if pdf_path.exists() else None,
            "txt": f"meetings/{key}/agenda.txt",
        }
    council_attachments(fetcher, key, m, mdir, dstr, code)

    # Minutes (published ~2 weeks after the meeting).
    min_path = mdir / "minutes.pdf"
    min_url = f"{COUNCIL_BASE}/{dstr}/documents/{code}{dstr}min.pdf"
    if not min_path.exists() and should_check_minutes(m, today):
        if download_file(fetcher, min_url, min_path) is True:
            counters["new_minutes"] += 1
    if min_path.exists():
        quality = extract_pdf_text(min_path, mdir / "minutes.txt")
        m["minutes"] = {
            "url": min_url,
            "published": True,
            "pdf": f"meetings/{key}/minutes.pdf",
            "txt": f"meetings/{key}/minutes.txt",
            "text_quality": quality,
        }
    elif not m.get("minutes"):
        m["minutes"] = {"url": min_url, "published": False}


def council_store_agenda(key, html: str, htm_path: Path, pdf_path: Path,
                         txt_path: Path) -> None:
    """Write a fetched agenda page, and drop the stale PDF and text on change.

    The text, not the HTML, decides: Cloudflare rewrites the obfuscated
    e-mail links of the page on every request.
    """
    text = html_to_text(html)
    if htm_path.exists() and txt_path.exists():
        if txt_path.read_text(encoding="utf-8") == text:
            return
        log.info("council %s: the agenda changed; replacing it", key)
        pdf_path.unlink(missing_ok=True)
    htm_path.write_text(html, encoding="utf-8")
    txt_path.write_text(text, encoding="utf-8")


def council_attachments(fetcher, key, m, mdir: Path, dstr: str,
                        code: str) -> None:
    """Download the reports, memos and motions the agenda page links.

    They sit next to the agenda, in council.vancouver.ca/<date>/documents/.
    The agenda PDF itself, and minutes of any meeting, are left out.
    """
    htm_path = mdir / "agenda.htm"
    if not htm_path.exists():
        return
    page = f"{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm"
    prefix = f"{COUNCIL_BASE}/{dstr}/documents/"
    soup = BeautifulSoup(htm_path.read_text(encoding="utf-8"), "html.parser")
    seen: set[str] = set()
    for a in soup.find_all("a", href=True):
        url = urljoin(page, a["href"]).split("#", 1)[0]
        name = url.rsplit("/", 1)[-1]
        if not url.startswith(prefix) or not name.lower().endswith(".pdf"):
            continue
        lower = name.lower()
        if lower in seen or COUNCIL_SKIP_DOC_RE.search(lower):
            continue
        seen.add(lower)
        parkboard_attach(fetcher, mdir, key, m, url)


def council_bylaws(fetcher, body_dir, key, m, unresolved):
    mdir = body_dir / "meetings" / key
    direct: dict[str, str] = {}
    htm_path = mdir / "agenda.htm"
    if htm_path.exists():
        soup = BeautifulSoup(htm_path.read_text(encoding="utf-8"),
                             "html.parser")
        for a in soup.find_all("a", href=True):
            href = a["href"]
            if "bylaws.vancouver.ca" not in href:
                continue
            mm = re.search(r"(\d{3,5})[a-zA-Z]*\.pdf", href, re.IGNORECASE)
            if mm:
                direct[mm.group(1)] = href
    numbers = set(BYLAW_NUM_RE.findall(meeting_texts(mdir))) | set(direct)
    for n in sorted(numbers):
        resolved = resolve_council_bylaw(
            fetcher, body_dir, n, unresolved, direct.get(n), cited_by=key
        )
        record_bylaw(
            m, f"By-law No. {n}", n,
            f"bylaws/{n}.pdf" if resolved else None,
            f"bylaws/{n}.txt" if resolved else None,
            resolved,
        )


def discover_council_rss(fetcher, start, end, today):
    """Discover council meetings from the official RSS feed.

    Returns {key: (iso_date, code, label)} for meetings within [start, end],
    or None if the feed could not be fetched/parsed (caller falls back to
    date-folder probing). Cancelled and in-camera meetings are excluded.
    """
    days = min(max((today - start).days + 2, 7), 120)
    # The covapp RSS endpoint is intermittently slow / 500s; bound the attempt
    # (2 tries) so a flaky feed falls back to date probing quickly.
    try:
        resp = fetcher.get(COUNCIL_RSS.format(days=days), allow_404=True,
                           timeout=45, retries=2)
    except RequestException as exc:
        log.warning("council RSS fetch failed: %s", exc)
        return None
    if resp is None:
        return None
    try:
        root = ET.fromstring(resp.content)
    except ET.ParseError as exc:
        log.warning("council RSS parse failed: %s", exc)
        return None
    found: dict[str, tuple] = {}
    for item in root.iter("item"):
        title = (item.findtext("title") or "").strip()
        link = (item.findtext("link") or "").strip()
        if "CANCELLED" in title.upper():
            continue
        mm = COUNCIL_LINK_RE.search(link)
        if not mm:
            continue
        code, dstr = mm.group(1).lower(), mm.group(2)
        if code == "icre":  # in-camera: no public documents
            continue
        try:
            date = dt.datetime.strptime(dstr, "%Y%m%d").date()
        except ValueError:
            continue
        if not start <= date <= end:
            continue
        iso = date.isoformat()
        # Strip the trailing "(Mon D, YYYY HH:MM AM)" timestamp from the title.
        label = re.sub(r"\s*\([^()]*\b\d{4}\b[^()]*\)\s*$", "", title) \
            or COUNCIL_TYPES.get(code, "Council")
        found.setdefault(f"{iso}_{code}", (iso, code, label))
    return found


def process_council(fetcher, body_dir, today, args):
    manifest = load_manifest(body_dir, "vancouver_city_council")
    counters = {"new_meetings": 0, "new_minutes": 0}
    start, end = scrape_window(manifest, today, args.window_start)
    log.info("council: window %s..%s", start, end)

    # Discovery: prefer the official RSS feed; fall back to date probing.
    rss = discover_council_rss(fetcher, start, end, today)
    if rss is not None:
        log.info("council: RSS listed %d meeting(s) in window", len(rss))
        if args.dry_run:
            for key, (_iso, _code, label) in sorted(rss.items()):
                log.info("dry-run: %s (%s)", key, label)
            return counters
        for key, (iso, code, label) in sorted(rss.items()):
            dstr = iso.replace("-", "")
            meeting_entry(manifest, key, iso, code, label,
                          f"{COUNCIL_BASE}/{dstr}/", today, counters)
    else:
        log.warning("council: RSS unavailable; falling back to date probing")
        date = start
        while date <= end:
            iso = date.isoformat()
            dstr = date.strftime("%Y%m%d")
            known = [m for m in manifest["meetings"].values()
                     if m["date"] == iso]
            probed_empty = iso in manifest["probed_empty"]
            final_empty = probed_empty and (
                (today - date).days > EMPTY_PROBE_FINAL_DAYS
            )
            if not known and not final_empty:
                types_found = probe_council_date(fetcher, dstr)
                if args.dry_run:
                    if types_found:
                        log.info("dry-run: %s -> %s", iso, sorted(types_found))
                elif types_found:
                    manifest["probed_empty"].pop(iso, None)
                    for code in sorted(types_found):
                        meeting_entry(
                            manifest, f"{iso}_{code}", iso, code,
                            COUNCIL_TYPES.get(code, "Council"),
                            f"{COUNCIL_BASE}/{dstr}/", today, counters,
                        )
                else:
                    manifest["probed_empty"][iso] = today.isoformat()
            date += dt.timedelta(days=1)
        if args.dry_run:
            return counters
        # Prune ancient negative-cache entries (loop never revisits them).
        cutoff = (today - dt.timedelta(days=90)).isoformat()
        manifest["probed_empty"] = {
            d: seen for d, seen in manifest["probed_empty"].items()
            if d >= cutoff
        }

    # Document + bylaw phase for every incomplete meeting.
    unresolved = load_unresolved(body_dir)
    for key in sorted(manifest["meetings"]):
        m = manifest["meetings"][key]
        if m["status"] in ("complete", "stale"):
            continue
        council_download_docs(fetcher, body_dir, key, m, today, counters)
        council_bylaws(fetcher, body_dir, key, m, unresolved)
        update_status(m, body_dir / "meetings" / key, today)
    save_unresolved(body_dir, unresolved)

    manifest["backfill_complete"] = True
    save_manifest(body_dir, manifest)
    tag_places(fetcher, body_dir, manifest, today)
    return counters


def tag_places(fetcher, body_dir: Path, manifest: dict, today) -> None:
    """Write places.json for upcoming agendas. A failure only logs."""
    try:
        places.tag_meetings(fetcher, body_dir, manifest, today, DATA_DIR)
    except Exception:  # noqa: BLE001 - never fail the body on this step
        log.exception("places: tagging failed for %s", body_dir.name)


# --------------------------------------------------------------------------
# Park Board
# --------------------------------------------------------------------------

def parkboard_classify(name: str) -> str:
    upper = name.upper()
    if upper.startswith("AGENDA"):
        return "agenda"
    if upper.startswith("MINUTES"):
        return "minutes"
    if upper.startswith(PARK_ATTACHMENT_PREFIXES):
        return "attachment"
    if upper.startswith("BYLAW"):
        return "bylaw"
    return "other"


def parkboard_slug(link_text: str) -> str:
    text = link_text.lower()
    if "committee" in text:
        return "committee"
    if "special" in text:
        return "special"
    return "regular"


def process_parkboard(fetcher, body_dir, today, args):
    manifest = load_manifest(body_dir, "vancouver_park_board")
    counters = {"new_meetings": 0, "new_minutes": 0}
    start, end = scrape_window(manifest, today, args.window_start)
    log.info("parkboard: window %s..%s", start, end)

    for year in range(start.year, end.year + 1):
        index_url = f"{PARKBOARD_BASE}/{year}/index.htm"
        resp = fetcher.get(index_url, allow_404=True)
        if resp is None:
            continue
        soup = BeautifulSoup(resp.text, "html.parser")
        for a in soup.find_all("a", href=True):
            mm = re.search(r"(\d{8})/index\.htm$", a["href"])
            if not mm:
                continue
            try:
                date = dt.datetime.strptime(mm.group(1), "%Y%m%d").date()
            except ValueError:
                continue
            if not start <= date <= end:
                continue
            slug = parkboard_slug(a.get_text(" ", strip=True))
            key = f"{date.isoformat()}_{slug}"
            if args.dry_run:
                log.info("dry-run: parkboard %s", key)
                continue
            meeting_entry(
                manifest, key, date.isoformat(), slug,
                f"Park Board ({slug.title()})",
                urljoin(index_url, a["href"]), today, counters,
            )

    if args.dry_run:
        return counters

    # Consolidated park bylaws: fetch once.
    consolidated = body_dir / "bylaws" / "all-park-bylaws-2024.pdf"
    if download_file(fetcher, PARK_CONSOLIDATED_BYLAWS, consolidated) is True:
        extract_pdf_text(consolidated, consolidated.with_suffix(".txt"))

    unresolved = load_unresolved(body_dir)

    # Read the folder of every meeting in the window, and of every meeting
    # that is not done yet. A folder also posts the minutes of earlier
    # meetings, so minutes are matched to meetings by the date in their file
    # name, across all folders, and never by the folder they sit in.
    folders: dict[str, list[str]] = {}
    for key in sorted(manifest["meetings"]):
        m = manifest["meetings"][key]
        in_window = dt.date.fromisoformat(m["date"]) >= start
        if not in_window and m["status"] in ("complete", "stale"):
            continue
        try:
            resp = fetcher.get(m["source_url"], allow_404=True)
        except RequestException as exc:
            log.warning("parkboard folder fetch failed %s: %s", key, exc)
            continue
        if resp is None:
            continue
        soup = BeautifulSoup(resp.text, "html.parser")
        folders[key] = [
            urljoin(m["source_url"], a["href"])
            for a in soup.find_all("a", href=True)
            if a["href"].lower().endswith(".pdf")
        ]
    minutes_by_date: dict[str, list[str]] = {}
    for urls in folders.values():
        for url in urls:
            name = url.rsplit("/", 1)[-1]
            when = parkboard_doc_date(name)
            if parkboard_classify(name) != "minutes" or when is None:
                continue
            found = minutes_by_date.setdefault(when, [])
            if not any(u.rsplit("/", 1)[-1].lower() == name.lower()
                       for u in found):
                found.append(url)

    for key in sorted(manifest["meetings"]):
        m = manifest["meetings"][key]
        mdir = body_dir / "meetings" / key
        own = minutes_by_date.get(m["date"].replace("-", ""), [])
        best = parkboard_best_minutes(own, m.get("type") == "committee")
        repaired = parkboard_drop_wrong_minutes(m, mdir, key)
        if not repaired and best is not None:
            repaired = parkboard_upgrade_minutes(m, mdir, key, best)
        if not repaired and m["status"] == "complete":
            continue
        if not repaired and m["status"] == "stale" and key not in folders:
            continue
        mdir.mkdir(parents=True, exist_ok=True)
        agenda_urls = [u for u in folders.get(key, [])
                       if parkboard_classify(u.rsplit("/", 1)[-1]) == "agenda"]
        if agenda_urls:
            parkboard_store_agenda(fetcher, mdir, key, m,
                                   parkboard_latest_agenda(agenda_urls))
        for url in folders.get(key, []):
            name = url.rsplit("/", 1)[-1]
            kind = parkboard_classify(name)
            if kind == "attachment":
                parkboard_attach(fetcher, mdir, key, m, url)
            elif kind == "bylaw":
                dest = body_dir / "bylaws" / name
                if download_file(fetcher, url, dest) is True:
                    extract_pdf_text(dest, dest.with_suffix(".txt"))
                    record_bylaw(
                        m, name, None, f"bylaws/{name}",
                        f"bylaws/{name.rsplit('.', 1)[0]}.txt", True,
                    )

        # Minutes: the board minutes of this date. Committee minutes of the
        # same date go in as an attachment, or as the minutes of a committee
        # meeting.
        committee = [u for u in own if u != best and "committee" in u.lower()]
        if best is not None:
            url = best
            if not (mdir / "minutes.pdf").exists():
                if download_file(fetcher, url, mdir / "minutes.pdf") is True:
                    counters["new_minutes"] += 1
            if (mdir / "minutes.pdf").exists():
                quality = extract_pdf_text(mdir / "minutes.pdf",
                                           mdir / "minutes.txt")
                m["minutes"] = {
                    "url": url,
                    "published": True,
                    "pdf": f"meetings/{key}/minutes.pdf",
                    "txt": f"meetings/{key}/minutes.txt",
                    "text_quality": quality,
                }
        for url in committee:
            parkboard_attach(fetcher, mdir, key, m, url)
        if not m.get("minutes"):
            m["minutes"] = {"url": None, "published": False}

        # Council-numbered bylaws cited in park board documents.
        numbers = set(BYLAW_NUM_RE.findall(meeting_texts(mdir)))
        for n in sorted(numbers):
            resolved = resolve_council_bylaw(
                fetcher, body_dir, n, unresolved, cited_by=key
            )
            record_bylaw(
                m, f"By-law No. {n}", n,
                f"bylaws/{n}.pdf" if resolved else None,
                f"bylaws/{n}.txt" if resolved else None,
                resolved,
            )
        update_status(m, mdir, today)
    save_unresolved(body_dir, unresolved)

    manifest["backfill_complete"] = True
    save_manifest(body_dir, manifest)
    tag_places(fetcher, body_dir, manifest, today)
    return counters


def parkboard_latest_agenda(urls: list[str]) -> str:
    """The newest revision among the agenda files a folder links.

    A revised agenda gets a new file name, such as
    AGENDA_PB20240527-REVISED_000.pdf. The folder usually links only the new
    file. When it links several, a REVISED name wins, then the highest
    revision number, then the last link on the page.
    """
    def rank(pair: tuple[int, str]) -> tuple[int, int, int]:
        pos, url = pair
        name = url.rsplit("/", 1)[-1].upper()
        mm = PARK_REVISED_RE.search(name)
        if not mm:
            return (0, -1, pos)
        return (1, int(mm.group(1) or 0), pos)

    return max(enumerate(urls), key=rank)[1]


def parkboard_store_agenda(fetcher, mdir: Path, key: str, m, url: str) -> None:
    """Download the agenda of a meeting, and replace it when it is revised.

    A revision is a new file name in the folder. The new PDF is downloaded
    first, and only then replaces agenda.pdf and agenda.txt, as Council does.
    A failed download keeps the agenda already held.
    """
    pdf_path = mdir / "agenda.pdf"
    txt_path = mdir / "agenda.txt"
    held = (m.get("agenda") or {}).get("url")
    name = url.rsplit("/", 1)[-1]
    if held and pdf_path.exists() \
            and held.rsplit("/", 1)[-1].lower() != name.lower():
        new_pdf = mdir / "agenda.new.pdf"
        if download_file(fetcher, url, new_pdf) is not True:
            new_pdf.unlink(missing_ok=True)
            return
        log.info("parkboard %s: the agenda was revised (%s -> %s); "
                 "replacing it", key, held.rsplit("/", 1)[-1], name)
        os.replace(new_pdf, pdf_path)
        txt_path.unlink(missing_ok=True)
    elif download_file(fetcher, url, pdf_path) is not True:
        return
    extract_pdf_text(pdf_path, txt_path)
    m["agenda"] = {
        "url": url,
        "pdf": f"meetings/{key}/agenda.pdf",
        "txt": f"meetings/{key}/agenda.txt",
    }


def parkboard_doc_date(name: str) -> str | None:
    """The YYYYMMDD date in a Park Board file name, or None."""
    mm = PARK_DOC_DATE_RE.search(name)
    if not mm:
        return None
    try:
        dt.datetime.strptime(mm.group(1), "%Y%m%d")
    except ValueError:
        return None
    return mm.group(1)


def parkboard_best_minutes(urls: list[str], committee_meeting: bool) -> str | None:
    """The minutes file of one date that holds the whole meeting.

    A folder posts MINUTES_pb_<date>.pdf on the night, which holds only the
    committee part. The next folder posts MINUTES_pb_<date>-Board.pdf with the
    board meeting, and -Committee.pdf. Prefer -Board, then the plain file.
    """
    def rank(url: str) -> int:
        name = url.rsplit("/", 1)[-1].lower()
        if committee_meeting:
            return 0 if "-committee" in name else (1 if "-board" not in name else 2)
        if "-board" in name:
            return 0
        return 2 if "committee" in name else 1

    candidates = sorted(urls, key=rank)
    if not candidates:
        return None
    if not committee_meeting and rank(candidates[0]) == 2:
        return None
    return candidates[0]


def parkboard_upgrade_minutes(m, mdir: Path, key: str, best: str) -> bool:
    """Replace held minutes with a better file of the same date. True when replaced."""
    current = (m.get("minutes") or {}).get("url")
    if not current or current == best:
        return False
    for name in ("minutes.pdf", "minutes.txt"):
        (mdir / name).unlink(missing_ok=True)
    m["minutes"] = None
    m["status"] = "discovered"
    log.warning("parkboard %s: replaced %s with %s", key,
                current.rsplit("/", 1)[-1], best.rsplit("/", 1)[-1])
    return True


def parkboard_drop_wrong_minutes(m, mdir: Path, key: str) -> bool:
    """Remove minutes whose file name carries another meeting's date.

    Older runs took the first MINUTES_*.pdf in a folder, which is usually the
    previous meeting's. Returns True when it removed them.
    """
    url = (m.get("minutes") or {}).get("url")
    if not url:
        return False
    when = parkboard_doc_date(url.rsplit("/", 1)[-1])
    if when is None or when == m["date"].replace("-", ""):
        return False
    for name in ("minutes.pdf", "minutes.txt"):
        (mdir / name).unlink(missing_ok=True)
    m["minutes"] = None
    m["status"] = "discovered"
    log.warning("parkboard %s: dropped the minutes of %s (wrong meeting)",
                key, when)
    return True


def parkboard_attach(fetcher, mdir: Path, key: str, m, url: str) -> None:
    name = url.rsplit("/", 1)[-1]
    dest = mdir / "attachments" / name
    if download_file(fetcher, url, dest) is True:
        extract_pdf_text(dest, dest.with_suffix(".txt"))
        rel = f"meetings/{key}/attachments/{name}"
        if not any(att["name"] == name for att in m["attachments"]):
            m["attachments"].append({
                "name": name,
                "pdf": rel,
                "txt": rel.rsplit(".", 1)[0] + ".txt",
            })


# --------------------------------------------------------------------------
# School Board
# --------------------------------------------------------------------------

def vsb_api_list(fetcher, api: str, folder_path: str) -> list:
    """List one media-library folder via the CMS BrandingSearch API."""
    resp = fetcher.post(
        f"{api}/_ci/ps",
        data={
            "Path": "MediaLib/BrandingSearch",
            "Args": json.dumps({"Path": folder_path, "Deep": 1}),
        },
    )
    payload = resp.json()
    if not payload.get("IsSuccess"):
        log.warning("vsb api listing failed for %s", folder_path)
        return []
    return payload.get("Result") or []


def vsb_meeting_type(prefix: str) -> str:
    prefix = prefix.lower()
    if "delegation" in prefix:
        return "delegation"
    if "special" in prefix:
        return "special"
    return "board"


def vsb_discover_documents(fetcher, start: dt.date, end: dt.date) -> dict:
    """Discover VSB board meeting documents via the CMS media-library API.

    The media URLs contain unpredictable hashes, so they can never be
    constructed — only discovered. The meetings page embeds the library
    folder tree as JSON; files are then listed per folder via a POST API.
    Returns {(date, mtype): {"agenda": url, "minutes": url}}.
    """
    resp = fetcher.get(VSB_LISTING_PAGE)
    html = resp.text
    api_match = VSB_API_RE.search(html)
    api = api_match.group(1) if api_match else VSB_API_FALLBACK
    tree_match = VSB_TREE_RE.search(html)
    if not tree_match:
        raise RuntimeError(
            "VSB meetings page no longer embeds the media-library tree — "
            "page structure may have changed"
        )
    tree = json.loads(tree_match.group(1))

    docs: dict = {}
    for item in tree:
        if not item.get("IsFolder"):
            continue
        year_match = re.fullmatch(r"(\d{4})-(\d{4})", item.get("Caption", ""))
        if not year_match:
            continue
        parts = [p for p in item["FolderPathDisplay"].split("/") if p.strip()]
        if len(parts) < 2 or parts[-2] not in ("Agendas", "Minutes"):
            continue
        school_year = (
            dt.date(int(year_match.group(1)), 9, 1),
            dt.date(int(year_match.group(2)), 8, 31),
        )
        if school_year[1] < start or school_year[0] > end:
            continue
        folder_path = f"{item['FolderPath']}{item['Id']}/"
        for sub in vsb_api_list(fetcher, api, folder_path):
            if not sub.get("IsFolder") or sub.get("Caption") != "Board":
                continue
            sub_path = f"{sub['FolderPath']}{sub['Id']}/"
            for f in vsb_api_list(fetcher, api, sub_path):
                if f.get("IsFolder"):
                    continue
                mm = VSB_NAME_RE.match(f.get("Name", "").strip())
                if not mm:
                    continue
                prefix, doctype, year, mon, day = mm.groups()
                month = MONTHS.get(mon.lower())
                if month is None:
                    continue
                try:
                    date = dt.date(int(year), month, int(day))
                except ValueError:
                    continue
                mtype = vsb_meeting_type(prefix)
                docs.setdefault((date, mtype), {})[doctype.lower()] = (
                    f["Url"]
                )
    if not docs:
        raise RuntimeError(
            "VSB media-library API yielded zero meeting documents — "
            "page structure may have changed"
        )
    return docs


def vsb_policy_index(fetcher, body_dir: Path) -> dict:
    index: dict = {}
    try:
        resp = fetcher.get(VSB_POLICY_PAGE, allow_404=True)
    except RequestException as exc:
        log.warning("vsb policy page fetch failed: %s", exc)
        resp = None
    if resp is not None:
        soup = BeautifulSoup(resp.text, "html.parser")
        for a in soup.find_all("a", href=True):
            mm = VSB_POLICY_FILE_RE.search(a["href"])
            if not mm:
                continue
            num, slug = mm.group(1), mm.group(2)
            index[num] = {
                "title": a.get_text(" ", strip=True)
                or slug.replace("-", " ").title(),
                "slug": slug,
                "url": urljoin(VSB_POLICY_PAGE, a["href"]),
            }
    if index:
        path = body_dir / "bylaws" / "policy_index.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(index, indent=2) + "\n", encoding="utf-8")
    else:
        log.error("VSB policy index scrape yielded nothing")
    return index


def process_vsb(fetcher, body_dir, today, args):
    manifest = load_manifest(body_dir, "vancouver_school_board")
    counters = {"new_meetings": 0, "new_minutes": 0}
    start, end = scrape_window(manifest, today, args.window_start)
    log.info("vsb: window %s..%s", start, end)

    docs = vsb_discover_documents(fetcher, start, end)
    if args.dry_run:
        for (date, mtype), urls in sorted(docs.items()):
            if start <= date <= end:
                log.info("dry-run: vsb %s_%s -> %s", date, mtype,
                         sorted(urls))
        return counters

    policy_index = vsb_policy_index(fetcher, body_dir)

    for (date, mtype), urls in sorted(docs.items()):
        if not start <= date <= end:
            continue
        key = f"{date.isoformat()}_{mtype}"
        label = {
            "special": "Special Board Meeting",
            "delegation": "Public Delegation Board Meeting",
        }.get(mtype, "Board Meeting")
        m = meeting_entry(
            manifest, key, date.isoformat(), mtype, label,
            VSB_LISTING_PAGE, today, counters,
        )
        if m["status"] in ("complete", "stale"):
            continue
        mdir = body_dir / "meetings" / key
        mdir.mkdir(parents=True, exist_ok=True)
        if "agenda" in urls:
            if download_file(fetcher, urls["agenda"], mdir / "agenda.pdf") is True:
                extract_pdf_text(mdir / "agenda.pdf", mdir / "agenda.txt")
                m["agenda"] = {
                    "url": urls["agenda"],
                    "pdf": f"meetings/{key}/agenda.pdf",
                    "txt": f"meetings/{key}/agenda.txt",
                }
        if "minutes" in urls:
            if not (mdir / "minutes.pdf").exists():
                if download_file(fetcher, urls["minutes"], mdir / "minutes.pdf") is True:
                    counters["new_minutes"] += 1
            if (mdir / "minutes.pdf").exists():
                quality = extract_pdf_text(mdir / "minutes.pdf",
                                           mdir / "minutes.txt")
                m["minutes"] = {
                    "url": urls["minutes"],
                    "published": True,
                    "pdf": f"meetings/{key}/minutes.pdf",
                    "txt": f"meetings/{key}/minutes.txt",
                    "text_quality": quality,
                }
        if not m.get("minutes"):
            m["minutes"] = {"url": None, "published": False}

        # Policies referenced in the meeting documents.
        refs = set(VSB_POLICY_REF_RE.findall(meeting_texts(mdir)))
        for num in sorted(refs, key=int):
            info = policy_index.get(num) or policy_index.get(str(int(num)))
            if not info:
                continue
            name = f"policy-{int(num):02d}-{info['slug']}.pdf"
            dest = body_dir / "bylaws" / name
            if download_file(fetcher, info["url"], dest) is True:
                extract_pdf_text(dest, dest.with_suffix(".txt"))
                record_bylaw(
                    m, f"Policy {num}", num, f"bylaws/{name}",
                    f"bylaws/{name[:-4]}.txt", True,
                )
        update_status(m, mdir, today)

    manifest["backfill_complete"] = True
    save_manifest(body_dir, manifest)
    return counters


# --------------------------------------------------------------------------
# Metro Vancouver Regional District Board
# --------------------------------------------------------------------------

def process_metro(fetcher, body_dir, today, args):
    manifest = load_manifest(body_dir, "metro_vancouver_board")
    counters = {"new_meetings": 0, "new_minutes": 0}
    start, end = scrape_window(manifest, today, args.window_start)
    log.info("metro: window %s..%s", start, end)

    # Discovery: probe the agenda package of each weekday. The board meets on
    # Fridays, special meetings on other days. Past dates that stayed empty
    # for EMPTY_PROBE_FINAL_DAYS are not probed again.
    date = start
    while date <= end:
        iso = date.isoformat()
        key = f"{iso}_board"
        seen = manifest["probed_empty"].get(iso)
        final_empty = seen is not None and (
            (today - date).days > EMPTY_PROBE_FINAL_DAYS
        )
        if date.weekday() < 5 and key not in manifest["meetings"] \
                and not final_empty:
            url = f"{METRO_BASE}/RD-{iso}-AGE.pdf"
            if args.dry_run:
                log.info("dry-run: metro probe %s", url)
            else:
                mdir = body_dir / "meetings" / key
                if download_file(fetcher, url, mdir / "agenda.pdf") is True:
                    manifest["probed_empty"].pop(iso, None)
                    m = meeting_entry(manifest, key, iso, "board",
                                      "MVRD Board", url, today, counters)
                    extract_pdf_text(mdir / "agenda.pdf", mdir / "agenda.txt")
                    m["agenda"] = {
                        "url": url,
                        "pdf": f"meetings/{key}/agenda.pdf",
                        "txt": f"meetings/{key}/agenda.txt",
                    }
                else:
                    manifest["probed_empty"][iso] = today.isoformat()
        date += dt.timedelta(days=1)
    if args.dry_run:
        return counters
    cutoff = (today - dt.timedelta(days=90)).isoformat()
    manifest["probed_empty"] = {
        d: seen for d, seen in manifest["probed_empty"].items() if d >= cutoff
    }

    # Minutes are posted once the board adopts them, at its next meeting.
    for key in sorted(manifest["meetings"]):
        m = manifest["meetings"][key]
        if m["status"] in ("complete", "stale"):
            continue
        mdir = body_dir / "meetings" / key
        url = f"{METRO_BASE}/RD-{m['date']}-MIN.pdf"
        first_look = m["status"] == "discovered"
        if not (mdir / "minutes.pdf").exists() and (first_look or should_check_minutes(m, today)):
            if download_file(fetcher, url, mdir / "minutes.pdf") is True:
                counters["new_minutes"] += 1
        if (mdir / "minutes.pdf").exists():
            quality = extract_pdf_text(mdir / "minutes.pdf",
                                       mdir / "minutes.txt")
            m["minutes"] = {
                "url": url,
                "published": True,
                "pdf": f"meetings/{key}/minutes.pdf",
                "txt": f"meetings/{key}/minutes.txt",
                "text_quality": quality,
            }
        elif not m.get("minutes"):
            m["minutes"] = {"url": url, "published": False}
        update_status(m, mdir, today)

    manifest["backfill_complete"] = True
    save_manifest(body_dir, manifest)
    return counters


# --------------------------------------------------------------------------
# TransLink Mayors' Council
# --------------------------------------------------------------------------

def month_number(name: str) -> int | None:
    low = name.lower().rstrip(".")
    return MONTHS.get(low) or MONTHS.get(low[:4]) or MONTHS.get(low[:3])


def translink_minutes_sections(text: str):
    """Yield (iso_date, text) for each set of draft minutes in an agenda
    package. A set runs from its heading to the page that records the
    adjournment."""
    heads = [mm.start() for mm in TRANSLINK_MINUTES_HEAD_RE.finditer(text)]
    for i, head in enumerate(heads):
        stop = heads[i + 1] if i + 1 < len(heads) else len(text)
        part = text[head:stop]
        held = TRANSLINK_MINUTES_HELD_RE.search(part[:1500])
        adjourned = TRANSLINK_ADJOURNED_RE.search(part)
        if not held or not adjourned:
            continue
        month = month_number(held.group(1))
        if month is None:
            continue
        try:
            when = dt.date(int(held.group(3)), month, int(held.group(2)))
        except ValueError:
            continue
        page_end = part.find("\f", adjourned.end())
        yield when.isoformat(), part[: page_end if page_end != -1 else None]


def process_translink(fetcher, body_dir, today, args):
    manifest = load_manifest(body_dir, "translink_mayors_council")
    counters = {"new_meetings": 0, "new_minutes": 0}
    start, end = scrape_window(manifest, today, args.window_start)
    log.info("translink: window %s..%s", start, end)

    resp = fetcher.get(TRANSLINK_PAGE)
    soup = BeautifulSoup(resp.text, "html.parser")
    for tr in soup.find_all("tr"):
        cells = tr.find_all("td")
        if not cells:
            continue
        when_text = cells[0].get_text(" ", strip=True)
        mm = TRANSLINK_DATE_RE.search(when_text)
        if not mm or "cancelled" in when_text.lower():
            continue
        month = month_number(mm.group(1))
        if month is None:
            continue
        try:
            date = dt.date(int(mm.group(3)), month, int(mm.group(2)))
        except ValueError:
            continue
        if not start <= date <= end:
            continue
        pdfs = [urljoin(TRANSLINK_PAGE, a["href"])
                for a in tr.find_all("a", href=True)
                if a["href"].lower().split("?")[0].endswith(".pdf")]
        if not pdfs:
            continue  # nothing posted yet
        row_text = tr.get_text(" ", strip=True).lower()
        label = ("Mayors' Council (Inaugural)" if "inaugural" in row_text
                 else "Mayors' Council")
        key = f"{date.isoformat()}_public"
        if args.dry_run:
            log.info("dry-run: translink %s %s", key, pdfs)
            continue
        m = meeting_entry(manifest, key, date.isoformat(), "public", label,
                          TRANSLINK_PAGE, today, counters)
        mdir = body_dir / "meetings" / key
        agendas = [u for u in pdfs if "agenda" in u.lower()]
        if agendas and not (mdir / "agenda.pdf").exists():
            if download_file(fetcher, agendas[0], mdir / "agenda.pdf") is True:
                extract_pdf_text(mdir / "agenda.pdf", mdir / "agenda.txt")
        if (mdir / "agenda.txt").exists():
            m["agenda"] = {
                "url": agendas[0] if agendas else None,
                "pdf": f"meetings/{key}/agenda.pdf",
                "txt": f"meetings/{key}/agenda.txt",
            }
        for url in pdfs:
            if url in agendas:
                continue
            name = url.split("?")[0].rsplit("/", 1)[-1]
            dest = mdir / "attachments" / name
            if download_file(fetcher, url, dest) is True:
                extract_pdf_text(dest, dest.with_suffix(".txt"))
                rel = f"meetings/{key}/attachments/{name}"
                if not any(a["name"] == name for a in m["attachments"]):
                    m["attachments"].append({
                        "name": name, "pdf": rel,
                        "txt": rel.rsplit(".", 1)[0] + ".txt",
                    })
    if args.dry_run:
        return counters

    # The draft minutes of a meeting are in a later meeting's agenda package.
    for key in sorted(manifest["meetings"]):
        source = manifest["meetings"][key]
        agenda_txt = body_dir / "meetings" / key / "agenda.txt"
        if not agenda_txt.exists():
            continue
        text = agenda_txt.read_text(encoding="utf-8")
        for iso, minutes in translink_minutes_sections(text):
            target_key = f"{iso}_public"
            target = manifest["meetings"].get(target_key)
            if target is None or target_key == key:
                continue
            tdir = body_dir / "meetings" / target_key
            out = tdir / "minutes.txt"
            if out.exists():
                continue
            tdir.mkdir(parents=True, exist_ok=True)
            out.write_text(
                f"Draft minutes of {iso}, as circulated in the agenda package "
                f"of the {source['date']} meeting.\n\n{minutes}",
                encoding="utf-8",
            )
            target["minutes"] = {
                "url": (source.get("agenda") or {}).get("url"),
                "published": True,
                "pdf": None,
                "txt": f"meetings/{target_key}/minutes.txt",
                "text_quality": "ok",
                "draft_from": key,
            }
            counters["new_minutes"] += 1
            log.info("translink: draft minutes of %s found in %s", iso, key)

    for key in sorted(manifest["meetings"]):
        m = manifest["meetings"][key]
        if not m.get("minutes"):
            m["minutes"] = {"url": None, "published": False}
        update_status(m, body_dir / "meetings" / key, today)

    manifest["backfill_complete"] = True
    save_manifest(body_dir, manifest)
    return counters


# --------------------------------------------------------------------------
# Main
# --------------------------------------------------------------------------

BODY_FUNCS = {
    "council": process_council,
    "parkboard": process_parkboard,
    "vsb": process_vsb,
    "metro": process_metro,
    "translink": process_translink,
}


def main() -> int:
    global DATA_DIR
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--body", choices=[*BODY_FUNCS, "all"], default="all")
    parser.add_argument("--dry-run", action="store_true",
                        help="discovery only: print what would be scraped")
    parser.add_argument("--data-dir", type=Path, default=None,
                        help="where scraped data is written "
                             "(default: $VANCOUVER_DATA_DIR or the built-in)")
    parser.add_argument("--window-start", type=dt.date.fromisoformat,
                        default=None, metavar="YYYY-MM-DD",
                        help="override the discovery window start date")
    parser.add_argument("--log-dir", type=Path, default=None,
                        help="also write a rotating log file here")
    args = parser.parse_args()

    load_env()  # pick up ~/vancouver_scraper/.env when run standalone
    if args.data_dir:
        DATA_DIR = args.data_dir
    else:
        DATA_DIR = Path(os.environ.get("VANCOUVER_DATA_DIR", DEFAULT_DATA_DIR))
    DATA_DIR = DATA_DIR.resolve()

    handlers: list[logging.Handler] = [logging.StreamHandler(sys.stderr)]
    if args.log_dir:
        args.log_dir.mkdir(parents=True, exist_ok=True)
        handlers.append(RotatingFileHandler(
            args.log_dir / "scrape.log", maxBytes=2_000_000, backupCount=5,
        ))
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(message)s",
        handlers=handlers,
    )

    lock_path = Path(tempfile.gettempdir()) / "vancouver_scrape.lock"
    lock_file = open(lock_path, "w")  # noqa: SIM115 - held for process life
    try:
        fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        log.info("another scrape run is in progress; exiting")
        return 0

    if not args.dry_run:
        DATA_DIR.mkdir(parents=True, exist_ok=True)
    log.info("data dir: %s", DATA_DIR)

    today = dt.date.today()
    fetcher = Fetcher(dry_run=args.dry_run)
    bodies = list(BODY_FUNCS) if args.body == "all" else [args.body]
    results: dict[str, dict | None] = {}
    for name in bodies:
        body_dir = DATA_DIR / BODY_DIRS[name]
        try:
            results[name] = BODY_FUNCS[name](fetcher, body_dir, today, args)
        except Exception:
            log.exception("body %s failed", name)
            results[name] = None

    parts = []
    for name in bodies:
        c = results[name]
        parts.append(
            f"{name} failed" if c is None
            else f"{name} +{c['new_meetings']}/+{c['new_minutes']}"
        )
    log.info("scrape: %s — %s", today, ", ".join(parts))

    return 1 if all(c is None for c in results.values()) else 0


if __name__ == "__main__":
    sys.exit(main())
