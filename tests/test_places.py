"""Local areas of agenda addresses (scripts/places.py). No network.

Run: .venv/bin/python -m unittest discover -s tests
"""

import datetime as dt
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

import places  # noqa: E402

# The pattern of council-mcp (agent_mcp/council/agenda.py `_ADDRESS`), copied
# word for word. If council-mcp changes it, change places.ADDRESS_RE too.
_STREET = (
    r"(?:Street|St|Avenue|Ave|Drive|Dr|Road|Rd|Place|Way|Boulevard|Blvd|Crescent|Lane|Mews)"
)
COUNCIL_MCP_ADDRESS = re.compile(
    r"\b\d{2,5}(?:\s*[-–]\s*\d{2,5})?\s+(?:(?:East|West|E\.|W\.)\s+)?"
    r"(?:\d{1,2}(?:st|nd|rd|th)\s+Avenue|[A-Z][a-zA-Z]+(?:\s+[A-Z][a-zA-Z]+)?\s+"
    + _STREET
    + r"|(?:East|West)\s+Broadway|Broadway|Kingsway)\b"
)

# Real item titles of Council agendas from October to December 2026.
TITLES = """\
CD-1 Rezoning: 2111 Main Street
Rezoning: 1208 – 1575 West 10th Avenue
CD-1 Rezoning: 648-680 East Broadway and 2505 Fraser Street
Heritage Designation: 701 Kingsway
531– 595 West 27th Avenue
1055-1085 Canada Place and 1045 West
Waterfront Road
2010 Harrison Drive
"""

TODAY = dt.date(2026, 12, 2)


class Resp:
    def __init__(self, payload):
        self.payload = payload

    def json(self):
        return self.payload


class FakeApi:
    """Answers property-addresses queries from a list of address rows."""

    def __init__(self, rows, fail=False):
        self.rows = rows
        self.fail = fail
        self.queries: list[str] = []

    def get(self, url, **_):
        where = parse_qs(urlsplit(url).query)["where"][0]
        self.queries.append(where)
        if self.fail:
            raise OSError("connection refused")
        streets = set(re.findall(r'std_street="([^"]+)"', where))
        numbers = set(re.findall(r'civic_number="([^"]+)"', where))
        return Resp({"results": [
            r for r in self.rows
            if r["std_street"] in streets and r["civic_number"] in numbers
        ]})


def row(number, street, lon, lat, area="Dataset Area"):
    return {"civic_number": number, "std_street": street,
            "geo_local_area": area,
            "geo_point_2d": {"lon": lon, "lat": lat}}


# Real points from the property-addresses dataset. 690 Kingsway is made
# up: an address on the other side of the street, nearer than 715.
MAIN_2111 = row("2111", "MAIN ST", -123.101316, 49.265968, "Mount Pleasant")
E_BROADWAY_648 = row("648", "E BROADWAY", -123.089623, 49.262163, "Mount Pleasant")
KINGSWAY_715 = row("715", "KINGSWAY", -123.088030, 49.256201,
                   "Kensington-Cedar Cottage")


class FindAddresses(unittest.TestCase):
    def test_same_strings_as_council_mcp(self):
        text = places.clean(TITLES)
        ours = places.find_addresses(TITLES)
        theirs = sorted({places.clean(a) for a in COUNCIL_MCP_ADDRESS.findall(text)})
        self.assertEqual(ours, theirs)
        self.assertIn("1045 West Waterfront Road", ours)

    def test_parse(self):
        self.assertEqual(places.parse("1208 – 1575 West 10th Avenue"),
                         (["1208", "1575"], ["W 10TH AV", "W 10TH AVE", "W 10TH AVENUE"]))
        self.assertEqual(places.parse("648-680 East Broadway"),
                         (["648", "680"], ["E BROADWAY"]))
        self.assertEqual(places.parse("701 Kingsway"), (["701"], ["KINGSWAY"]))
        self.assertEqual(places.parse("2010 Harrison Drive")[1],
                         ["HARRISON DRIVE", "HARRISON DR"])

    def test_canonical(self):
        self.assertEqual(places.canonical("531– 595 West 27th  Avenue"),
                         places.canonical("531-595 west 27th avenue"))


class LocalAreas(unittest.TestCase):
    def test_shipped_boundaries(self):
        areas = places.LocalAreas()
        self.assertEqual(len({n for n, _ in areas.areas}), 22)
        self.assertEqual(areas.find(-123.101316, 49.265968), "Mount Pleasant")
        self.assertEqual(areas.find(-123.1207, 49.2827), "Downtown")
        self.assertIsNone(areas.find(-122.9, 49.2))  # Burnaby


class Geocode(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.areas = places.LocalAreas()

    def geocoder(self, api):
        return places.Geocoder(api, self.dir / "places_cache.json",
                               self.areas, TODAY)

    def test_exact(self):
        geo = self.geocoder(FakeApi([MAIN_2111]))
        p = geo.place("2111 Main Street")
        self.assertEqual(p["local_area"], "Mount Pleasant")
        self.assertTrue(p["exact"])
        self.assertEqual(p["match"], "2111 MAIN ST")

    def test_near_same_side(self):
        api = FakeApi([KINGSWAY_715, row("690", "KINGSWAY", -123.0885, 49.2565)])
        p = self.geocoder(api).place("701 Kingsway")
        self.assertEqual(p["match"], "715 KINGSWAY")
        self.assertFalse(p["exact"])
        self.assertEqual(len(api.queries), 2)

    def test_range_uses_either_end(self):
        p = self.geocoder(FakeApi([E_BROADWAY_648])).place("648-680 East Broadway")
        self.assertEqual(p["local_area"], "Mount Pleasant")

    def test_miss_is_cached_then_retried_after_ttl(self):
        geo = self.geocoder(FakeApi([]))
        self.assertEqual(geo.place("2915-2925 Willow Street"), {"local_area": None})
        geo.save()
        api = FakeApi([])
        again = self.geocoder(api)
        again.place("2915-2925 Willow Street")
        self.assertEqual(api.queries, [])  # from the cache
        later = places.Geocoder(api, self.dir / "places_cache.json", self.areas,
                                TODAY + dt.timedelta(days=places.MISS_TTL_DAYS + 1))
        later.place("2915-2925 Willow Street")
        self.assertTrue(api.queries)

    def test_hit_is_cached(self):
        geo = self.geocoder(FakeApi([MAIN_2111]))
        geo.place("2111 Main Street")
        geo.save()
        api = FakeApi([])
        self.assertEqual(self.geocoder(api).place("2111  Main Street")["local_area"],
                         "Mount Pleasant")
        self.assertEqual(api.queries, [])

    def test_api_down_stops_after_three_failures(self):
        api = FakeApi([], fail=True)
        geo = self.geocoder(api)
        with self.assertLogs("scrape", "WARNING"):
            for a in ("2111 Main Street", "701 Kingsway", "11 Main Street",
                      "12 Main Street", "13 Main Street"):
                self.assertIsNone(geo.place(a))
        self.assertEqual(len(api.queries), places.MAX_FAILURES)
        self.assertTrue(geo.stopped)
        geo.save()
        self.assertEqual(json.loads((self.dir / "places_cache.json").read_text()), {})


class TagMeetings(unittest.TestCase):
    def test_sidecar_for_upcoming_meetings_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            body = data / "vancouver_city_council"
            for key in ("2026-12-09_regu", "2026-11-17_regu"):
                (body / "meetings" / key / "attachments").mkdir(parents=True)
                (body / "meetings" / key / "agenda.txt").write_text(
                    "1. CD-1 Rezoning: 2111 Main Street\n", encoding="utf-8")
            att = body / "meetings" / "2026-12-09_regu" / "attachments" / "r1.txt"
            att.write_text("SUBJECT: 648-680 East\nBroadway rezoning", encoding="utf-8")
            manifest = {"meetings": {
                "2026-12-09_regu": {"date": "2026-12-09", "attachments": [
                    {"name": "r1.pdf",
                     "txt": "meetings/2026-12-09_regu/attachments/r1.txt"}]},
                "2026-11-17_regu": {"date": "2026-11-17", "attachments": []},
            }}
            api = FakeApi([MAIN_2111, E_BROADWAY_648])
            with self.assertLogs("scrape", "INFO"):
                n = places.tag_meetings(api, body, manifest, TODAY, data)
            self.assertEqual(n, 1)
            side = json.loads((body / "meetings" / "2026-12-09_regu" /
                               "places.json").read_text())
            self.assertEqual(
                {a: p["local_area"] for a, p in side["places"].items()},
                {"2111 Main Street": "Mount Pleasant",
                 "648-680 East Broadway": "Mount Pleasant"})
            self.assertFalse((body / "meetings" / "2026-11-17_regu" /
                              "places.json").exists())
            # Unchanged places are not written again.
            with self.assertLogs("scrape", "INFO"):
                self.assertEqual(
                    places.tag_meetings(api, body, manifest, TODAY, data), 0)


if __name__ == "__main__":
    unittest.main()
