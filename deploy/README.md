# Deploying the Rust scraper on Hyperion

The Rust scraper (`rust/`) replaces `scripts/scrape.py` and its systemd
timer. It runs as an Arcane compose project with its own daily schedule.
It writes the same archive, byte for byte; `rust/parity/` holds the proof.

| File | What it is |
|---|---|
| `compose.yaml` | The live project: one `scraper` service. |
| `.env.example` | Every setting of the live project. |
| `shadow/compose.yaml` | The shadow project: `scraper` on a copy, plus `report`. |
| `shadow/.env.example` | Every setting of the shadow project. |

## How the service runs

- `vancouver-scrape --schedule` stays up. Each day at `SCRAPE_AT` (local time
  in `SCRAPE_TZ`) it runs one scrape in a fresh child process, like the old
  oneshot unit. The default is `02:30` `America/Vancouver`, the timer's
  `OnCalendar=*-*-* 02:30:00 America/Vancouver`.
- The slot follows the zone's clock. A time skipped by a spring-forward runs
  once, just after the jump. A time repeated by a fall-back runs once, at its
  first occurrence.
- The zone rules come from the host's tz database. Compose mounts
  `HOST_ZONEINFO_DIR` read-only at `/usr/share/zoneinfo` and sets `TZDIR` to it.
  A tzdata update on the host then needs no rebuild, as with the timer.
- Without that mount, or when it lacks the zone, the scheduler uses the copy
  built into the binary. That copy is fixed at build time.
- The scheduler logs its choice at start-up, for example
  `tz database: system /usr/share/zoneinfo (tzdata 2026f)`.
  It warns when it falls back, or when the host's tzdata is older than its own.
- `scheduler.json` in the state dir shows the next run, UTC and local, and
  the tz database in use.
- A slot missed while the container was down runs at start-up
  (`SCRAPE_CATCH_UP`), like the timer's `Persistent=true`.
- A run killed mid-scrape leaves `"state": "running"` behind. At start-up the
  scheduler checks the run lock. When no process holds it, the run is dead.
- The scheduler then records it as `"interrupted"`. An interrupted run does not
  count for its slot, so catch-up runs that slot again.
- A run is killed after `SCRAPE_TIMEOUT_HOURS`, like `TimeoutStartSec=3600`.
  The scheduler records it as `"interrupted"` too.
- Each run writes `last_run.json` in `SCRAPER_STATE_DIR`: start, end, exit
  code, the result per body and the summary line.
  A dry run does not write it, so it never counts as a run.
- The healthcheck fails when the last run exited non-zero, was interrupted,
  or started more than `HEALTH_MAX_AGE_HOURS` ago. Before the first run it
  passes for that long after start-up.
- A run in progress counts as healthy for `SCRAPE_TIMEOUT_HOURS` plus 10 minutes.
- A run lock in the state dir stops a manual run from overlapping the
  scheduled one; the second run logs "in progress" and exits 0.
- The container runs as `SCRAPER_UID:SCRAPER_GID` (1000:1000), so files keep
  today's owner. The archive and logs are mounted at their host paths.
- A missing host path fails the start (`create_host_path: false`), so an
  unmounted share never fills the local disk.
- The container clock is UTC, as on the host today. Logs and `last_run.json` are UTC.
  The zoneinfo mount does not change that; only the schedule reads it.

Run commands from the Arcane project directory,
`/home/david/projects/<project>/` on Hyperion.

| Task | Command |
|---|---|
| Run now | `docker compose run --rm scraper --once` |
| Dry run | `docker compose run --rm scraper --once --dry-run` |
| One body | `docker compose run --rm scraper --once --body parkboard` |
| Last run | `cat "$SCRAPER_STATE_DIR/last_run.json"` |
| Health | `docker inspect --format '{{.State.Health.Status}}' <container>` |
| Log | `tail -f "$VANCOUVER_LOG_DIR/scrape.log"`, or the container log |

## 1. Build the image

Hyperion has Docker but no Rust. Build on the host from its own clone of
`main`, not the checkout the systemd unit runs from:

```bash
git clone https://github.com/dhoeppne/vancouver_gov_meeting_minutes.git /home/david/src/vancouver_gov_meeting_minutes
cd /home/david/src/vancouver_gov_meeting_minutes
rust/build.sh            # prints "built vancouver-scrape:<commit>"
```

Put that tag in `SCRAPER_IMAGE`. There are no secrets to generate.

## 2. Shadow project

The shadow scrapes a private copy at the same time as the live Python run.
`report` diffs the two each day at `REPORT_AT`, local time in `REPORT_TZ`.
The image and `rust/parity` come from the same clone, at the same commit.

| What | Path on Hyperion |
|---|---|
| Project (compose.yaml, .env) | `/home/david/projects/vancouver-scrape-shadow/` |
| Archive copy | `/mnt/hyperion_share_fast/vancouver_meeting_reports_shadow` |
| State, logs, reports | `/srv/agents/state/vancouver-scrape-shadow/{state,logs,reports}` |
| Parity scripts | `/home/david/src/vancouver_gov_meeting_minutes/rust/parity` |

1. Seed the copy between two live runs. Check first that no live run is going:

   ```bash
   systemctl --user is-active vancouver-scrape.service    # expect inactive
   S=/srv/agents/state/vancouver-scrape-shadow
   mkdir -p $S/state $S/logs $S/reports /mnt/hyperion_share_fast/vancouver_meeting_reports_shadow
   rsync -a --exclude=/briefs/ --exclude='/_backup-*' --exclude='/*/reports/' \
       /mnt/hyperion_share_fast/vancouver_meeting_reports/ \
       /mnt/hyperion_share_fast/vancouver_meeting_reports_shadow/
   ```

   The excluded paths belong to the agents, and the report ignores them.
   rsync 3.5 fails with "Stale file handle" when the share's root is stale.
   Then run the same rsync in a container, with the two dirs bind-mounted.

2. Create the project folder. Copy `shadow/compose.yaml` into it, and
   `shadow/.env.example` as `.env`. Set these keys in `.env`:

   | Key | Value on Hyperion |
   |---|---|
   | `SCRAPER_IMAGE` | the tag from step 1 |
   | `VANCOUVER_DATA_DIR` | `/mnt/hyperion_share_fast/vancouver_meeting_reports_shadow` |
   | `VANCOUVER_LOG_DIR` | `/srv/agents/state/vancouver-scrape-shadow/logs` |
   | `SCRAPER_STATE_DIR` | `/srv/agents/state/vancouver-scrape-shadow/state` |
   | `LIVE_DATA_DIR` | `/mnt/hyperion_share_fast/vancouver_meeting_reports` |
   | `REPORT_DIR` | `/srv/agents/state/vancouver-scrape-shadow/reports` |
   | `PARITY_SCRIPTS_DIR` | `/home/david/src/vancouver_gov_meeting_minutes/rust/parity` |

3. Start it from the project folder:

   ```bash
   cd /home/david/projects/vancouver-scrape-shadow
   docker compose -p vancouver-scrape-shadow up -d
   ```

   Arcane scans `/home/david/projects` and lists the folder as a project.
   Both services turn healthy within a minute.
   The scraper logs `next scrape at`, and `report` logs `next shadow report at`.

4. Each morning read `reports/<date>.txt`. A clean day ends with
   `0 difference(s)`. `latest.json` names the last report.
   A file only one side fetched is a site that changed between the two
   requests. It should be gone the next day.

To stop the shadow, run `docker compose -p vancouver-scrape-shadow down` in
the project folder. Then remove the project folder, the archive copy and
`/srv/agents/state/vancouver-scrape-shadow`.

## 3. Cutover

After seven clean reports in a row:

```bash
systemctl --user disable --now vancouver-scrape.timer
systemctl --user is-active vancouver-scrape.service    # expect inactive
```

Then point the project at the live archive. In Arcane, on
`vancouver-scrape-shadow`: stop it, delete it, and Create Project
`vancouver-scrape` from `compose.yaml` with this `.env`:

| Key | Value on Hyperion |
|---|---|
| `VANCOUVER_DATA_DIR` | `/mnt/hyperion_share_fast/vancouver_meeting_reports` |
| `VANCOUVER_LOG_DIR` | `/home/david/vancouver_scraper/logs` |
| `SCRAPER_STATE_DIR` | `/srv/agents/state/vancouver-scrape` |

Create the state dir first: `mkdir -m 700 /srv/agents/state/vancouver-scrape`.
The nightly restic backup covers `/srv/agents`.

Deploy, then run one scrape by hand and check it:

```bash
cd /home/david/projects/vancouver-scrape
docker compose run --rm scraper --once
cat /srv/agents/state/vancouver-scrape/last_run.json   # exit_code 0
```

## 4. Rollback

```bash
# In Arcane: stop the vancouver-scrape project.
systemctl --user enable --now vancouver-scrape.timer
systemctl --user list-timers vancouver-scrape.timer    # next run listed
```

The archive format did not change, so the Python scraper resumes from what
the Rust one wrote.

## 5. Upgrade

`git pull` in the build clone, `rust/build.sh`, set the new tag in
`SCRAPER_IMAGE`, redeploy. Run the
parity harness (`rust/parity/run.sh all`) first when a change touches text
extraction, HTML parsing or the manifest.