# vancouver_gov_meeting_minutes

A nightly scraper of meeting documents for Vancouver's government bodies:
**City Council**, the **Park Board**, the **School Board (VSB)**, the
**Metro Vancouver (MVRD) Board** and **TransLink's Mayors' Council**.

## How it works

```
┌─ Hyperion, nightly 02:30 Vancouver time ──────────────────────────┐
│ scripts/scrape.py                                                 │
│   · discovers + downloads agendas, minutes and attachments        │
│   · downloads every cited bylaw/policy                            │
│   · extracts PDF text to .txt sidecars                            │
│   · updates manifest.json per body, tags agenda addresses         │
└──────────────────────────────────────┬────────────────────────────┘
   writes everything to $VANCOUVER_DATA_DIR (not git)
                                        ▼
        /mnt/hyperion_share_fast/vancouver_meeting_reports/
            vancouver_city_council/{meetings,bylaws}/  …+ 4 more bodies
```

The git repo holds **only the scraper**. All scraped data is written to
`$VANCOUVER_DATA_DIR` on the server (default
`/mnt/hyperion_share_fast/vancouver_meeting_reports`). The scraper does all
information gathering. The Hermes Municipal bot reads the archive through
council-mcp and writes the reports and briefs; this repo no longer does.

## Layout

```
# In $VANCOUVER_DATA_DIR (on the server, not git):
vancouver_city_council/        # same shape for the other four bodies
├── manifest.json              # single source of truth council-mcp reads
├── meetings/<key>/            # agenda.pdf/.txt, minutes.pdf/.txt, attachments/
│                              # + places.json (upcoming Council/Park Board agendas)
├── bylaws/                    # cited bylaw/policy PDFs + .txt (+ _unresolved.json)
└── reports/<key>.md           # written by the Hermes Municipal bot
places_cache.json              # address lookups, shared by all bodies

# In the git repo:
scripts/scrape.py              # nightly scraper → $VANCOUVER_DATA_DIR
scripts/places.py              # tags agenda addresses with their local area
scripts/data/local-area-boundary.geojson  # the 22 City local areas
scripts/migrate_to_data_dir.sh # one-time: move existing data out of the repo
```

Meeting type codes — council: `regu`, `pspc`, `cfsc`, `phea`, `spec`, `blhe`,
`inau` (in-camera `icre` is excluded); park board: `regular`, `committee`,
`special`; VSB: `board`, `special`, `delegation`; Metro: `board`; TransLink:
`public`.

## Data sources

| Body | Source | Notes |
|---|---|---|
| City Council | RSS feed `covapp.vancouver.ca/councilMeetingPublic/rss.aspx?ChangedInLastXDays=N`; docs at `council.vancouver.ca/YYYYMMDD/<type>YYYYMMDD{ag,min}` | RSS is primary discovery (one request, all meeting types incl. business-licence hearings, flags cancellations); falls back to per-type date-folder probing if the (intermittently flaky) feed is down. Minutes lag ~2 weeks. Until a meeting is over, the agenda page is fetched every run and replaced when its text changes. The reports, memos and motions it links (`documents/*.pdf`) go into `attachments/` |
| Park Board | `parkboardmeetings.vancouver.ca/YYYY/index.htm` | Cloudflare-protected → scraper uses curl_cffi Chrome impersonation. A revised agenda gets a new file name (`AGENDA_PB20240527-REVISED_000.pdf`). When the folder links a new agenda name, it replaces `agenda.pdf` and `agenda.txt`, as Council does |
| School Board | CMS media-library API behind `vsb.bc.ca/meeting-agendas-and-minutes` | media URLs contain hashes; never constructed, always discovered |
| Council bylaws | `bylaws.vancouver.ca` (`consolidated/{n}.pdf`, `{n}c.PDF`) | cited as "By-law No. N" in agendas/minutes |
| Park bylaws | `parkboardmeetings.vancouver.ca/files/BYLAW-*.pdf` | plus consolidated 2024 park bylaws |
| VSB policies | `vsb.bc.ca/board-policies-and-bylaws` | cited as "Policy N" in minutes |
| Local areas | City open data: `property-addresses` API, `local-area-boundary` (shipped in `scripts/data/`) | Open Government Licence – Vancouver. See below |

### Local areas of agenda addresses

After the Council and Park Board scrapes, `scripts/places.py` reads each upcoming agenda. It reads the agenda text and the start of each attachment. It finds street addresses with the same pattern as council-mcp's `read_agenda`. Each address is looked up in the City's `property-addresses` dataset, a keyless API. An exact civic number comes first; otherwise the nearest address within 100 numbers on the same street, same side first. The point is then placed in one of the 22 `local-area-boundary` polygons.

The result is `meetings/<key>/places.json`, keyed by the address as the agenda writes it:

```json
{"source": "...", "places": {"2111 Main Street": {"local_area": "Mount Pleasant", "lat": 49.266, "lon": -123.101, "match": "2111 MAIN ST", "exact": true}}}
```

`local_area` is `null` when no address point was found. Lookups are cached in `places_cache.json`; a miss is retried after 30 days. A run makes at most 150 lookups in 5 minutes. It stops after 3 failures in a row. Any failure only logs, so the scrape never waits on it. To refresh the boundaries, download the GeoJSON export of `local-area-boundary` and keep only `name` and the geometry.

## Rust port

`rust/` is a line-for-line Rust port of `scrape.py` and `places.py`. It
writes the same archive, byte for byte, and keeps every flag. It runs as an
Arcane compose project with its own daily schedule; see
[`deploy/README.md`](deploy/README.md) for the shadow run, the cutover and
the rollback. The Python scraper stays the production one until cutover.

| Part | Where | Ported from |
|---|---|---|
| PDF text | `rust/src/pdftext/` | pdfminer.six 20251230 + pdfplumber 0.11.9 `extract_text(x_tolerance=1.5)` |
| HTML | `rust/src/html/` | Python 3.14 `html.parser` + BeautifulSoup 4.15 |
| HTTP | `rust/src/http.rs` | curl_cffi Chrome impersonation, via wreq |
| Bodies | `rust/src/scrape.rs` | `scripts/scrape.py` |
| Places | `rust/src/places.rs` | `scripts/places.py` |

```bash
cd rust
cargo test --release                       # unit, ported and saved-page tests
cargo run --release -- --dry-run --body parkboard
./build.sh                                 # the Docker image, vancouver-scrape:<commit>
```

Every constant of the Python scraper is a default that a `VANCOUVER_*`
variable can override; `deploy/.env.example` lists them.

The built-in schedule matches the systemd timer. `SCRAPE_AT=02:30` and
`SCRAPE_TZ=America/Vancouver` mean 02:30 local time, so the UTC hour follows
the zone's clock changes. A time skipped by a spring-forward runs once, just
after the jump. A time repeated by a fall-back runs once, at its first
occurrence. The binary embeds the tz database, because the image has none.
`rust/parity/run.sh` runs both scrapers side by side on two copies of the
archive and diffs the results.

## Server setup (fresh Ubuntu)

Tested on Ubuntu 22.04/24.04 LTS. Run as the non-root user that will own the
timer. Replace `dhoeppne/...` if you forked.

### 1. System packages

```bash
sudo apt-get update
sudo apt-get install -y git python3 python3-venv python3-pip
```

### 2. Settings

```bash
mkdir -p ~/vancouver_scraper/logs
cat > ~/vancouver_scraper/.env <<'EOF'
# Where all scraped data is written (must exist / be mounted):
export VANCOUVER_DATA_DIR=/mnt/hyperion_share_fast/vancouver_meeting_reports
EOF
```

The scraper auto-loads this file (`~/vancouver_scraper/.env`, or
`$VANCOUVER_ENV_FILE`), so you never have to `source` it by hand.

### 3. Clone + Python venv

```bash
cd ~/vancouver_scraper
git clone https://github.com/dhoeppne/vancouver_gov_meeting_minutes.git repo
cd repo
python3 -m venv .venv && .venv/bin/pip install -r requirements.txt
```

### 4. (One-time) migrate existing data out of the repo

If the repo still tracks previously-scraped data (the `vancouver_*` body dirs),
move it into the data directory once so nothing has to be re-scraped. The
script copies, verifies every file by sha256, then `git rm`s + commits the
removal locally (you push):

```bash
bash scripts/migrate_to_data_dir.sh            # copy → verify → git rm → commit
# (add --dry-run first to copy + verify without touching git)
git push                                        # publish the removal
```

It aborts if `$VANCOUVER_DATA_DIR`'s mount isn't present, so it never deletes
the source after copying to an unmounted path. Skip this step on a fresh repo
that never stored data.

### 5. First run, then the nightly timer

```bash
.venv/bin/python scripts/scrape.py --log-dir ~/vancouver_scraper/logs   # full backfill
tail -f ~/vancouver_scraper/logs/scrape.log                              # watch progress
```

On Hyperion a systemd user timer (`vancouver-scrape.timer`) starts
`vancouver-scrape.service` daily at 02:30 America/Vancouver.

Useful scraper flags: `--body council|parkboard|vsb|metro|translink`,
`--dry-run` (discovery only), `--data-dir DIR`, `--window-start YYYY-MM-DD`,
`--log-dir DIR`.

Tests need no network: `.venv/bin/python -m unittest discover -s tests`.
