"""Tag the street addresses of upcoming agendas with their local area.

The council-mcp runner splits an agenda into items, and lists the street
addresses of each item. It has no network by design. So the scraper looks
the addresses up, and writes one sidecar per meeting:

    meetings/<key>/places.json
    {"source": ..., "places": {"2111 Main Street": {"local_area": ...}}}

A place holds `local_area`, `lat`, `lon` and the matched City address, or
`local_area: null` when no address point was found.

Both sources are City of Vancouver open data, under the Open Government
Licence - Vancouver. Addresses resolve through the `property-addresses`
dataset, a keyless API. The point then falls in one polygon of the
`local-area-boundary` dataset, shipped in scripts/data/.

Lookups are cached in <data dir>/places_cache.json, paced, and capped per
run. A failure only logs: the scrape never waits on this step.
"""

from __future__ import annotations

import datetime as dt
import json
import logging
import os
import re
import time
from pathlib import Path
from urllib.parse import urlencode

log = logging.getLogger("scrape")

ADDRESSES_API = (
    "https://opendata.vancouver.ca/api/explore/v2.1/catalog/datasets/"
    "property-addresses/records"
)
BOUNDARY_FILE = Path(__file__).resolve().parent / "data" / \
    "local-area-boundary.geojson"
SOURCE = ("City of Vancouver open data: property-addresses and "
          "local-area-boundary (Open Government Licence - Vancouver)")

#: Network lookups per run. One address costs one to three.
MAX_LOOKUPS = 150
#: Stop the step after this many seconds.
MAX_SECONDS = 300
#: Stop after this many lookups fail in a row: the API is down.
MAX_FAILURES = 3
#: Look a missed address up again after this many days.
MISS_TTL_DAYS = 30
#: How far along the street a nearby address may be.
NEAR_SPAN = 100
#: Text read from the start of each attachment. council-mcp takes an item's
#: excerpt from within the first 4,600 characters of its first attachment.
ATTACHMENT_CHARS = 6000

# The address pattern of council-mcp (agent_mcp/council/agenda.py), with
# groups. The two must find the same strings, or a place is never matched.
_STREET = (
    r"(?:Street|St|Avenue|Ave|Drive|Dr|Road|Rd|Place|Way|Boulevard|Blvd|"
    r"Crescent|Lane|Mews)"
)
ADDRESS_RE = re.compile(
    r"\b(\d{2,5})(?:\s*[-–]\s*(\d{2,5}))?\s+(?:(East|West|E\.|W\.)\s+)?"
    r"(?:(\d{1,2}(?:st|nd|rd|th))\s+Avenue"
    r"|([A-Z][a-zA-Z]+(?:\s+[A-Z][a-zA-Z]+)?)\s+(" + _STREET + r")"
    r"|((?:East|West)\s+Broadway|Broadway|Kingsway))\b"
)

# The City writes ST and AV short and spells other suffixes out. A few
# streets use another form, so every spelling is tried.
_SUFFIXES = {
    "street": ("ST", "STREET"), "st": ("ST", "STREET"),
    "avenue": ("AV", "AVE", "AVENUE"), "ave": ("AV", "AVE", "AVENUE"),
    "drive": ("DRIVE", "DR"), "dr": ("DRIVE", "DR"),
    "road": ("ROAD", "RD"), "rd": ("ROAD", "RD"),
    "place": ("PLACE", "PL"), "way": ("WAY",),
    "boulevard": ("BOULEVARD", "BLVD"), "blvd": ("BOULEVARD", "BLVD"),
    "crescent": ("CRESCENT", "CRES"), "lane": ("LANE",), "mews": ("MEWS",),
}
_DIRECTIONS = {"east": "E", "west": "W", "e.": "E", "w.": "W"}


def clean(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def canonical(address: str) -> str:
    """The form both sides compare: dashes and case evened out."""
    return re.sub(r"\s*[-–]\s*", "-", clean(address)).casefold()


def find_addresses(text: str) -> list[str]:
    """The addresses in a text, as council-mcp writes them."""
    found = {clean(m.group(0)) for m in ADDRESS_RE.finditer(clean(text))}
    return sorted(found)


def parse(address: str) -> tuple[list[str], list[str]] | None:
    """The civic numbers and the City street names one address may have."""
    m = ADDRESS_RE.search(address)
    if not m:
        return None
    n1, n2, direction, ordinal, name, suffix, named = m.groups()
    prefix = _DIRECTIONS.get((direction or "").lower())
    if ordinal:
        core, suffixes = ordinal.upper(), _SUFFIXES["avenue"]
    elif name:
        core, suffixes = name.upper(), _SUFFIXES[suffix.lower()]
    else:
        words = named.split()
        if len(words) == 2:
            prefix = words[0][0].upper()
        core, suffixes = words[-1].upper(), ("",)
    lead = f"{prefix} " if prefix else ""
    streets = [f"{lead}{core} {s}".strip() for s in suffixes]
    return [n for n in (n1, n2) if n], streets


class LocalAreas:
    """The 22 local areas, as polygons, and a point-in-polygon test."""

    def __init__(self, path: Path = BOUNDARY_FILE):
        data = json.loads(path.read_text(encoding="utf-8"))
        self.areas: list[tuple[str, list[list[list[float]]]]] = []
        for feat in data["features"]:
            geom = feat["geometry"]
            polys = ([geom["coordinates"]] if geom["type"] == "Polygon"
                     else geom["coordinates"])
            for rings in polys:
                self.areas.append((feat["properties"]["name"], rings))

    def find(self, lon: float, lat: float) -> str | None:
        for name, rings in self.areas:
            inside = _in_ring(lon, lat, rings[0]) and not any(
                _in_ring(lon, lat, hole) for hole in rings[1:])
            if inside:
                return name
        return None


def _in_ring(x: float, y: float, ring: list[list[float]]) -> bool:
    inside = False
    j = len(ring) - 1
    for i in range(len(ring)):
        xi, yi = ring[i][0], ring[i][1]
        xj, yj = ring[j][0], ring[j][1]
        if (yi > y) != (yj > y) and x < (xj - xi) * (y - yi) / (yj - yi) + xi:
            inside = not inside
        j = i
    return inside


class Geocoder:
    """Address lookups against the City's property-addresses API."""

    def __init__(self, fetcher, cache_path: Path, areas: LocalAreas,
                 today: dt.date):
        self.fetcher = fetcher
        self.cache_path = cache_path
        self.areas = areas
        self.today = today
        self.lookups = 0
        self.failures = 0
        self.started = time.monotonic()
        self.cache: dict[str, dict] = {}
        if cache_path.exists():
            try:
                self.cache = json.loads(cache_path.read_text(encoding="utf-8"))
            except (OSError, ValueError) as exc:
                log.warning("places: cache unreadable, starting empty: %s", exc)

    @property
    def stopped(self) -> bool:
        return (self.lookups >= MAX_LOOKUPS
                or self.failures >= MAX_FAILURES
                or time.monotonic() - self.started > MAX_SECONDS)

    def save(self) -> None:
        tmp = self.cache_path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(self.cache, indent=1, sort_keys=True) + "\n",
                       encoding="utf-8")
        os.replace(tmp, self.cache_path)

    def place(self, address: str) -> dict | None:
        """The place of one address, or None when it is not known yet."""
        key = canonical(address)
        hit = self.cache.get(key)
        if hit is not None and not self._expired(hit):
            return _public(hit)
        parsed = parse(address)
        if parsed is None or self.stopped:
            return _public(hit) if hit else None
        numbers, streets = parsed
        try:
            row = self._exact(numbers, streets)
            exact = row is not None
            for n in numbers:
                if row is not None:
                    break
                row = self._near(n, streets)
        except LookupFailed:
            return _public(hit) if hit else None
        entry = {"checked": self.today.isoformat(), "local_area": None}
        if row is not None:
            point = row.get("geo_point_2d") or {}
            lat, lon = point.get("lat"), point.get("lon")
            area = None
            if lat is not None and lon is not None:
                area = self.areas.find(lon, lat)
            entry.update(
                local_area=area or row.get("geo_local_area"),
                lat=lat, lon=lon, exact=exact,
                match=f"{row.get('civic_number')} {row.get('std_street')}",
            )
        self.cache[key] = entry
        return _public(entry)

    def _expired(self, entry: dict) -> bool:
        if entry.get("local_area"):
            return False
        try:
            checked = dt.date.fromisoformat(entry.get("checked", ""))
        except ValueError:
            return True
        return (self.today - checked).days > MISS_TTL_DAYS

    def _exact(self, numbers: list[str], streets: list[str]) -> dict | None:
        rows = self._query(_any("std_street", streets) + " and "
                           + _any("civic_number", numbers))
        return rows[0] if rows else None

    def _near(self, number: str, streets: list[str]) -> dict | None:
        """The closest address on the same street, same side first."""
        n = int(number)
        span = [str(x) for x in range(max(1, n - NEAR_SPAN), n + NEAR_SPAN + 1)]
        rows = [r for r in self._query(_any("std_street", streets) + " and "
                                       + _any("civic_number", span))
                if str(r.get("civic_number", "")).isdigit()]
        if not rows:
            return None
        return min(rows, key=lambda r: (int(r["civic_number"]) % 2 != n % 2,
                                        abs(int(r["civic_number"]) - n)))

    def _query(self, where: str) -> list[dict]:
        if self.stopped:
            raise LookupFailed("stopped")
        self.lookups += 1
        url = ADDRESSES_API + "?" + urlencode({
            "where": where, "limit": 100,
            "select": "civic_number,std_street,geo_local_area,geo_point_2d",
        })
        try:
            resp = self.fetcher.get(url, light=True, timeout=20, retries=2)
            rows = resp.json().get("results") or []
        except Exception as exc:  # noqa: BLE001 - never stop the scrape
            self.failures += 1
            log.warning("places: lookup failed: %s", exc)
            raise LookupFailed(str(exc)) from exc
        self.failures = 0
        return rows


class LookupFailed(Exception):
    pass


def _any(field: str, values: list[str]) -> str:
    return "(" + " or ".join(f'{field}="{v}"' for v in values) + ")"


def _public(entry: dict) -> dict:
    return {k: entry[k] for k in ("local_area", "lat", "lon", "match", "exact")
            if k in entry}


def meeting_text(mdir: Path, m: dict, body_dir: Path) -> str:
    """The agenda text and the opening of each attachment."""
    parts = []
    agenda = mdir / "agenda.txt"
    if agenda.exists():
        parts.append(agenda.read_text(encoding="utf-8", errors="replace"))
    for att in m.get("attachments") or []:
        txt = body_dir / str(att.get("txt") or "")
        if att.get("txt") and txt.is_file():
            with txt.open(encoding="utf-8", errors="replace") as fh:
                parts.append(fh.read(ATTACHMENT_CHARS))
    return "\n".join(parts)


def tag_meetings(fetcher, body_dir: Path, manifest: dict, today: dt.date,
                 data_dir: Path, areas: LocalAreas | None = None) -> int:
    """Write places.json for each upcoming meeting with an agenda.

    Returns the number of sidecars written. Never raises on network errors.
    """
    areas = areas or LocalAreas()
    geo = Geocoder(fetcher, data_dir / "places_cache.json", areas, today)
    written = 0
    try:
        for key in sorted(manifest.get("meetings", {})):
            m = manifest["meetings"][key]
            if dt.date.fromisoformat(m["date"]) < today:
                continue
            mdir = body_dir / "meetings" / key
            if not (mdir / "agenda.txt").exists():
                continue
            places = {a: geo.place(a)
                      for a in find_addresses(meeting_text(mdir, m, body_dir))}
            places = {a: p for a, p in places.items() if p is not None}
            if write_sidecar(mdir / "places.json", places):
                written += 1
    finally:
        geo.save()
    if geo.stopped:
        log.warning("places: stopped after %d lookups (%d failing); the next "
                    "run continues", geo.lookups, geo.failures)
    log.info("places: %s: %d sidecar(s) written, %d lookup(s)",
             body_dir.name, written, geo.lookups)
    return written


def write_sidecar(path: Path, places: dict) -> bool:
    """Write places.json when its places changed. True when written."""
    if path.exists():
        try:
            old = json.loads(path.read_text(encoding="utf-8"))
            if old.get("places") == places:
                return False
        except (OSError, ValueError):
            pass
    body = {"source": SOURCE, "places": places}
    tmp = path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(body, indent=1, sort_keys=True) + "\n",
                   encoding="utf-8")
    os.replace(tmp, path)
    return True
