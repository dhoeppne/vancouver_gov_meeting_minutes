"""Park Board agendas revised under a new file name.

Run: .venv/bin/python -m unittest discover -s tests
"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

import scrape  # noqa: E402

FOLDER = "https://parkboardmeetings.vancouver.ca/2024/20240527/"

# The PDF links of the real 2024-05-27 folder page, in page order.
REAL_LINKS = [
    "https://parkboardmeetings.vancouver.ca/2023/20230626/MINUTES_PB-20230626-Board.pdf",
    FOLDER + "AGENDA_PB20240527-REVISED_000.pdf",
    FOLDER + "HIGHLIGHTS-20240527.pdf",
    FOLDER + "MINUTES_pb_20240527-Board.pdf",
    "https://parkboardmeetings.vancouver.ca/2024/20240506/MINUTES_pb_20240506-Board.pdf",
    FOLDER + "PRESENTATION-ChairsReport-20240527.pdf",
    FOLDER + "REPORT-GeneralManagersReport-20240527.pdf",
]


def tiny_pdf(text: str) -> bytes:
    """A one-page PDF that holds one line of text."""
    stream = f"BT /F1 12 Tf 72 720 Td ({text}) Tj ET".encode()
    objs = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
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
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (
        len(objs) + 1, xref)
    return bytes(out)


class Resp:
    def __init__(self, content: bytes):
        self.content = content


class FakeFetcher:
    """Serves PDFs by URL; any other URL is a 404."""

    def __init__(self, files: dict[str, bytes]):
        self.files = files
        self.got: list[str] = []

    def content_length(self, url):
        return None

    def get(self, url, allow_404=False, **_):
        self.got.append(url)
        if url in self.files:
            return Resp(self.files[url])
        return None


class LatestAgenda(unittest.TestCase):
    def test_single_link(self):
        agendas = [u for u in REAL_LINKS
                   if scrape.parkboard_classify(u.rsplit("/", 1)[-1]) == "agenda"]
        self.assertEqual(scrape.parkboard_latest_agenda(agendas),
                         FOLDER + "AGENDA_PB20240527-REVISED_000.pdf")

    def test_revised_beats_original(self):
        urls = [FOLDER + "AGENDA_PB20240527-REVISED_000.pdf",
                FOLDER + "AGENDA_PB20240527.pdf"]
        self.assertEqual(scrape.parkboard_latest_agenda(urls), urls[0])

    def test_higher_revision_wins(self):
        urls = [FOLDER + "AGENDA_PB20240527-REVISED_001.pdf",
                FOLDER + "AGENDA_PB20240527-REVISED_000.pdf",
                FOLDER + "AGENDA_PB20240527-REVISED.pdf"]
        self.assertEqual(scrape.parkboard_latest_agenda(urls), urls[0])

    def test_last_link_without_revision_mark(self):
        urls = [FOLDER + "AGENDA_PB20240527.pdf", FOLDER + "AGENDA_PB20240527s.pdf"]
        self.assertEqual(scrape.parkboard_latest_agenda(urls), urls[1])


class StoreAgenda(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.mdir = Path(tmp.name) / "meetings" / "2024-05-27_regular"
        self.mdir.mkdir(parents=True)
        self.old = FOLDER + "AGENDA_PB20240527.pdf"
        self.new = FOLDER + "AGENDA_PB20240527-REVISED_000.pdf"

    def hold_old(self, m):
        fetcher = FakeFetcher({self.old: tiny_pdf("Original agenda")})
        scrape.parkboard_store_agenda(fetcher, self.mdir, "2024-05-27_regular",
                                      m, self.old)
        self.assertIn("Original agenda",
                      (self.mdir / "agenda.txt").read_text(encoding="utf-8"))

    def test_first_download(self):
        m = {}
        self.hold_old(m)
        self.assertEqual(m["agenda"]["url"], self.old)
        self.assertEqual(m["agenda"]["txt"], "meetings/2024-05-27_regular/agenda.txt")

    def test_same_name_is_not_fetched_again(self):
        m = {}
        self.hold_old(m)
        fetcher = FakeFetcher({})
        scrape.parkboard_store_agenda(fetcher, self.mdir, "2024-05-27_regular",
                                      m, self.old)
        self.assertEqual(fetcher.got, [])
        self.assertEqual(m["agenda"]["url"], self.old)

    def test_new_name_replaces_the_agenda(self):
        m = {}
        self.hold_old(m)
        fetcher = FakeFetcher({self.new: tiny_pdf("Revised agenda")})
        with self.assertLogs("scrape", "INFO") as logs:
            scrape.parkboard_store_agenda(fetcher, self.mdir,
                                          "2024-05-27_regular", m, self.new)
        self.assertIn("the agenda was revised", "\n".join(logs.output))
        self.assertEqual(m["agenda"]["url"], self.new)
        text = (self.mdir / "agenda.txt").read_text(encoding="utf-8")
        self.assertIn("Revised agenda", text)
        self.assertNotIn("Original agenda", text)
        self.assertFalse((self.mdir / "agenda.new.pdf").exists())

    def test_failed_download_keeps_the_held_agenda(self):
        m = {}
        self.hold_old(m)
        fetcher = FakeFetcher({})  # the new file 404s
        scrape.parkboard_store_agenda(fetcher, self.mdir, "2024-05-27_regular",
                                      m, self.new)
        self.assertEqual(m["agenda"]["url"], self.old)
        self.assertIn("Original agenda",
                      (self.mdir / "agenda.txt").read_text(encoding="utf-8"))
        self.assertFalse((self.mdir / "agenda.new.pdf").exists())


if __name__ == "__main__":
    unittest.main()
