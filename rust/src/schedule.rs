//! The daily schedule: a local time of day in a named time zone, like the
//! systemd timer's `OnCalendar=*-*-* 02:30:00 America/Vancouver`.
//!
//! Each local calendar date has exactly one slot, so a day is never run
//! twice or skipped:
//!
//! - A time that does not exist (spring forward, 02:30 on a day that jumps
//!   from 02:00 to 03:00) runs once, at the pre-jump offset: 03:30.
//! - A time that happens twice (fall back, 01:30 on a day that repeats the
//!   01:00 hour) runs once, at its first occurrence.
//!
//! The zone rules come from the zoneinfo directory in `TZDIR`, which compose
//! mounts read-only from the host. Without it, or when it lacks the zone,
//! they come from the copy of the tz database compiled into the binary.
//! The bundled copy is frozen at build time; the host's follows its updates.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, TimeZone as _, Utc};
use jiff::civil::{Date, Time};
use jiff::tz::{TimeZone, TimeZoneDatabase};
use jiff::Timestamp;

pub const DEFAULT_AT: &str = "02:30";
pub const DEFAULT_TZ: &str = "America/Vancouver";

/// Where the zone rules come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TzSource {
    /// A zoneinfo directory, normally the host's, from `TZDIR`.
    System { dir: PathBuf, version: String },
    /// The tz database compiled into the binary (jiff-tzdb).
    Bundled { version: String },
}

/// A tz database, with where it came from and why.
#[derive(Debug, Clone)]
pub struct Tzdb {
    db: TimeZoneDatabase,
    source: TzSource,
    /// Why a system directory was not used, or what is odd about it.
    note: Option<String>,
}

/// The release of the tz database in a zoneinfo directory: the first line of
/// `tzdata.zi` (`# version 2026f`), else `+VERSION`, else "unknown".
fn zoneinfo_version(dir: &Path) -> String {
    let zi = std::fs::read_to_string(dir.join("tzdata.zi")).ok();
    let from_zi = zi.as_deref().and_then(|t| t.lines().next()).and_then(|l| l.strip_prefix("# version ")).map(str::trim);
    let from_file = || std::fs::read_to_string(dir.join("+VERSION")).ok().map(|v| v.trim().to_string());
    from_zi.map(str::to_string).or_else(from_file).filter(|v| !v.is_empty()).unwrap_or_else(|| "unknown".into())
}

/// `a` is an older tzdata release than `b` (both like `2026f`).
fn older_release(a: &str, b: &str) -> bool {
    let well_formed = |v: &str| v.len() >= 5 && v[..4].bytes().all(|c| c.is_ascii_digit());
    well_formed(a) && well_formed(b) && (a.len(), a) < (b.len(), b)
}

impl Tzdb {
    /// The copy compiled into the binary.
    pub fn bundled() -> Self {
        Self { db: TimeZoneDatabase::bundled(), source: TzSource::Bundled { version: jiff_tzdb::VERSION.into() }, note: None }
    }

    /// The zoneinfo directory `dir` when it has the zone `zone`, else the
    /// bundled copy, with a note saying why.
    pub fn open(dir: Option<&Path>, zone: &str) -> Self {
        let Some(dir) = dir else { return Self::bundled() };
        let fallback = |why: String| Self { note: Some(why), ..Self::bundled() };
        if !dir.is_dir() {
            return fallback(format!("TZDIR={} is not a directory", dir.display()));
        }
        let db = match TimeZoneDatabase::from_dir(dir) {
            Ok(db) if !db.is_definitively_empty() => db,
            Ok(_) => return fallback(format!("TZDIR={} holds no zoneinfo files", dir.display())),
            Err(e) => return fallback(format!("TZDIR={} cannot be read ({e})", dir.display())),
        };
        if let Err(e) = db.get(zone.trim()) {
            return fallback(format!("TZDIR={} has no usable {zone} ({e})", dir.display()));
        }
        let version = zoneinfo_version(dir);
        let note = older_release(&version, jiff_tzdb::VERSION)
            .then(|| format!("its tzdata {version} is older than the bundled {}", jiff_tzdb::VERSION));
        Self { db, source: TzSource::System { dir: dir.to_path_buf(), version }, note }
    }

    /// `open` with `$TZDIR`, when set and not blank.
    pub fn from_env(zone: &str) -> Self {
        let dir = std::env::var_os("TZDIR").filter(|v| !v.to_string_lossy().trim().is_empty()).map(PathBuf::from);
        Self::open(dir.as_deref(), zone)
    }

    pub fn source(&self) -> &TzSource {
        &self.source
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// `system /usr/share/zoneinfo (tzdata 2026f)` or `bundled (tzdata 2026f)`.
    pub fn describe(&self) -> String {
        match &self.source {
            TzSource::System { dir, version } => format!("system {} (tzdata {version})", dir.display()),
            TzSource::Bundled { version } => format!("bundled (tzdata {version})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Schedule {
    at: Time,
    tz: TimeZone,
    tz_name: String,
}

fn to_jiff(t: DateTime<Utc>) -> Timestamp {
    Timestamp::new(t.timestamp(), t.timestamp_subsec_nanos() as i32).expect("a chrono time is in jiff's range")
}

fn to_chrono(t: Timestamp) -> DateTime<Utc> {
    Utc.timestamp_opt(t.as_second(), t.subsec_nanosecond() as u32).single().expect("a jiff time is in chrono's range")
}

impl Schedule {
    /// `at` is `HH:MM` local time; `tz` is an IANA name such as
    /// `America/Vancouver`. The rules come from the bundled tz database.
    pub fn parse(at: &str, tz: &str) -> Result<Self> {
        Self::parse_in(at, tz, &Tzdb::bundled())
    }

    /// `parse`, with the zone's rules read from `db`.
    pub fn parse_in(at: &str, tz: &str, db: &Tzdb) -> Result<Self> {
        let at = Time::strptime("%H:%M", at.trim()).with_context(|| format!("SCRAPE_AT={at:?} is not HH:MM"))?;
        let tz_name = tz.trim().to_string();
        let tz = db.db.get(&tz_name).map_err(|e| anyhow!("SCRAPE_TZ={tz:?} is not an IANA time zone name ({e})"))?;
        Ok(Self { at, tz, tz_name })
    }

    /// The time zone's name, as set.
    pub fn tz_name(&self) -> &str {
        &self.tz_name
    }

    /// The local time of day, `HH:MM`.
    pub fn at_hhmm(&self) -> String {
        format!("{:02}:{:02}", self.at.hour(), self.at.minute())
    }

    /// The instant the slot of local date `date` starts.
    ///
    /// A local time in a gap (spring forward) is moved ahead by the length of
    /// the gap, so 02:30 becomes 03:30. One in an overlap (fall back) is its
    /// first occurrence. This is jiff's `compatible` rule, like glibc's.
    pub fn slot(&self, date: Date) -> DateTime<Utc> {
        let zdt = date.to_datetime(self.at).to_zoned_datetime(self.tz.clone()).expect("a slot is within range");
        to_chrono(zdt.timestamp())
    }

    fn local_date(&self, t: DateTime<Utc>) -> Date {
        to_jiff(t).to_zoned_datetime(self.tz.clone()).date()
    }

    /// The first slot strictly after `now`.
    pub fn next_after(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let mut date = self.local_date(now).yesterday().expect("date in range");
        loop {
            let s = self.slot(date);
            if s > now {
                return s;
            }
            date = date.tomorrow().expect("date in range");
        }
    }

    /// The last slot at or before `now`.
    pub fn last_at_or_before(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let mut date = self.local_date(now).tomorrow().expect("date in range");
        loop {
            let s = self.slot(date);
            if s <= now {
                return s;
            }
            date = date.yesterday().expect("date in range");
        }
    }

    /// The slot a scheduler starting at `now` missed, if the last run began
    /// before the latest slot (like the timer's `Persistent=true`).
    /// With no previous run there is nothing to catch up on.
    pub fn missed_slot(&self, last_run_start: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let slot = self.last_at_or_before(now);
        last_run_start.filter(|t| *t < slot).map(|_| slot)
    }

    /// `2026-12-05 02:30 MST` for a log line.
    pub fn show(&self, t: DateTime<Utc>) -> String {
        to_jiff(t).to_zoned_datetime(self.tz.clone()).strftime("%Y-%m-%d %H:%M %Z").to_string()
    }

    /// `2026-12-05T02:30:00-07:00`.
    pub fn local_rfc3339(&self, t: DateTime<Utc>) -> String {
        to_jiff(t).to_zoned_datetime(self.tz.clone()).strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    // The tests read the bundled tz database (tzdata 2026f), the same one the
    // image runs on. In it, Vancouver last changed its clocks on 2026-03-08 and
    // keeps UTC-7 from 2026-11-01. America/Los_Angeles still has both changes.

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn sched(at: &str, tz: &str) -> Schedule {
        Schedule::parse(at, tz).unwrap()
    }

    fn van(at: &str) -> Schedule {
        sched(at, "America/Vancouver")
    }

    /// The next `n` slots after `from`, each found from the one before.
    fn chain(s: &Schedule, from: &str, n: usize) -> Vec<String> {
        let mut t = utc(from);
        (0..n)
            .map(|_| {
                t = s.next_after(t);
                t.to_rfc3339()
            })
            .collect()
    }

    #[test]
    fn parses_the_settings() {
        let s = sched(" 02:30 ", " America/Vancouver ");
        assert_eq!(s.at_hhmm(), "02:30");
        assert_eq!(s.tz_name(), "America/Vancouver");
        let d = Schedule::parse(DEFAULT_AT, DEFAULT_TZ).unwrap();
        assert_eq!((d.at_hhmm(), d.tz_name()), ("02:30".into(), "America/Vancouver"));
    }

    #[test]
    fn rejects_bad_settings() {
        for bad in ["25:00", "0230", "2:3x", "", "02:30:00", "noon"] {
            let e = Schedule::parse(bad, "America/Vancouver").unwrap_err();
            assert!(format!("{e:#}").contains("SCRAPE_AT"), "{bad}: {e:#}");
        }
        for bad in ["Mars/Olympus", "", "PST8PDX"] {
            let e = Schedule::parse("02:30", bad).unwrap_err();
            assert!(format!("{e:#}").contains("SCRAPE_TZ"), "{bad}: {e:#}");
        }
    }

    #[test]
    fn follows_the_zone_offset() {
        let s = van("02:30");
        // PST, UTC-8: 10:30 UTC.
        assert_eq!(s.slot(date(2026, 1, 15)), utc("2026-01-15T10:30:00Z"));
        // PDT, UTC-7: 09:30 UTC.
        assert_eq!(s.slot(date(2026, 7, 15)), utc("2026-07-15T09:30:00Z"));
        // Since 2026-11-01 Vancouver keeps UTC-7 all year, so the timer runs at 09:30 UTC.
        assert_eq!(s.slot(date(2026, 12, 5)), utc("2026-12-05T09:30:00Z"));
        assert_eq!(s.slot(date(2027, 3, 14)), utc("2027-03-14T09:30:00Z"));
        assert_eq!(s.show(s.slot(date(2026, 12, 5))), "2026-12-05 02:30 MST");
        assert_eq!(s.local_rfc3339(s.slot(date(2026, 12, 5))), "2026-12-05T02:30:00-07:00");
    }

    #[test]
    fn next_slot_rolls_to_tomorrow() {
        let s = van("02:30");
        assert_eq!(s.next_after(utc("2026-12-02T08:00:00Z")), utc("2026-12-02T09:30:00Z"));
        // Exactly at the slot, the next one is tomorrow's.
        assert_eq!(s.next_after(utc("2026-12-02T09:30:00Z")), utc("2026-12-03T09:30:00Z"));
        assert_eq!(s.next_after(utc("2026-12-02T09:30:01Z")), utc("2026-12-03T09:30:00Z"));
    }

    #[test]
    fn next_slot_uses_the_local_date_near_midnight_utc() {
        // 2026-12-05 23:00 MST is already 12-06 in UTC; the next slot is still 12-06 02:30 MST.
        let s = van("02:30");
        assert_eq!(s.next_after(utc("2026-12-06T06:00:00Z")), utc("2026-12-06T09:30:00Z"));
        assert_eq!(s.next_after(utc("2026-12-06T10:00:00Z")), utc("2026-12-07T09:30:00Z"));
    }

    #[test]
    fn spring_forward_runs_once_after_the_jump() {
        // 2026-03-08: clocks go 02:00 PST -> 03:00 PDT, so 02:30 never happens.
        let s = van("02:30");
        assert_eq!(s.slot(date(2026, 3, 8)), utc("2026-03-08T10:30:00Z")); // 03:30 PDT
        assert_eq!(
            chain(&s, "2026-03-06T12:00:00Z", 4),
            [
                "2026-03-07T10:30:00+00:00", // 02:30 PST
                "2026-03-08T10:30:00+00:00", // 03:30 PDT, once
                "2026-03-09T09:30:00+00:00", // 02:30 PDT
                "2026-03-10T09:30:00+00:00",
            ]
        );
        assert_eq!(s.show(s.slot(date(2026, 3, 8))), "2026-03-08 03:30 PDT");
        // Asked in the middle of that day, the answer is the same single run.
        assert_eq!(s.next_after(utc("2026-03-08T09:00:00Z")), utc("2026-03-08T10:30:00Z"));
        assert_eq!(s.next_after(utc("2026-03-08T11:00:00Z")), utc("2026-03-09T09:30:00Z"));
        // A scheduler that starts after the shifted run does not run it again.
        assert_eq!(s.missed_slot(Some(utc("2026-03-08T10:30:03Z")), utc("2026-03-08T12:00:00Z")), None);
    }

    #[test]
    fn spring_forward_edges_of_the_gap() {
        // 02:00 is the first nonexistent minute; 03:00 is the first one after the jump.
        assert_eq!(van("02:00").slot(date(2026, 3, 8)), utc("2026-03-08T10:00:00Z")); // 03:00 PDT
        assert_eq!(van("03:00").slot(date(2026, 3, 8)), utc("2026-03-08T10:00:00Z")); // 03:00 PDT
        // 01:59 still exists, in PST.
        assert_eq!(van("01:59").slot(date(2026, 3, 8)), utc("2026-03-08T09:59:00Z"));
    }

    #[test]
    fn fall_back_runs_once_at_the_first_occurrence() {
        // 2025-11-02: clocks go 02:00 PDT -> 01:00 PST, so 01:30 happens twice.
        let s = van("01:30");
        assert_eq!(s.slot(date(2025, 11, 2)), utc("2025-11-02T08:30:00Z")); // 01:30 PDT, not 09:30Z
        assert_eq!(
            chain(&s, "2025-10-31T12:00:00Z", 4),
            [
                "2025-11-01T08:30:00+00:00", // 01:30 PDT
                "2025-11-02T08:30:00+00:00", // the first 01:30, PDT
                "2025-11-03T09:30:00+00:00", // 01:30 PST; the repeat at 09:30Z on 11-02 is skipped
                "2025-11-04T09:30:00+00:00",
            ]
        );
        assert_eq!(s.show(s.slot(date(2025, 11, 2))), "2025-11-02 01:30 PDT");
        // The repeated 01:30 (PST) is not a slot: after the first run, the next is tomorrow's.
        assert_eq!(s.next_after(utc("2025-11-02T08:30:00Z")), utc("2025-11-03T09:30:00Z"));
        assert_eq!(s.next_after(utc("2025-11-02T09:00:00Z")), utc("2025-11-03T09:30:00Z"));
        // A scheduler that starts during the repeated hour, after the run, does not run it again.
        assert_eq!(s.missed_slot(Some(utc("2025-11-02T08:30:02Z")), utc("2025-11-02T09:40:00Z")), None);
    }

    #[test]
    fn fall_back_does_not_disturb_02_30() {
        // 02:30 is after the repeated hour, so it exists once; the day is 25 h long.
        let s = van("02:30");
        assert_eq!(
            chain(&s, "2025-10-31T12:00:00Z", 3),
            [
                "2025-11-01T09:30:00+00:00", // 02:30 PDT
                "2025-11-02T10:30:00+00:00", // 02:30 PST, 25 h later
                "2025-11-03T10:30:00+00:00",
            ]
        );
    }

    #[test]
    fn vancouver_2026_fall_back_changes_no_clock() {
        // tzdata 2026f: on 2026-11-01 PDT becomes MST, both UTC-7. 01:30 and 02:30 exist once.
        assert_eq!(
            chain(&van("02:30"), "2026-10-30T12:00:00Z", 3),
            ["2026-10-31T09:30:00+00:00", "2026-11-01T09:30:00+00:00", "2026-11-02T09:30:00+00:00"]
        );
        assert_eq!(
            chain(&van("01:30"), "2026-10-30T12:00:00Z", 3),
            ["2026-10-31T08:30:00+00:00", "2026-11-01T08:30:00+00:00", "2026-11-02T08:30:00+00:00"]
        );
    }

    #[test]
    fn los_angeles_still_changes_its_clocks() {
        // The same rules for a zone that keeps both changes after 2026.
        let fall = sched("01:30", "America/Los_Angeles");
        assert_eq!(
            chain(&fall, "2026-10-31T12:00:00Z", 3),
            ["2026-11-01T08:30:00+00:00", "2026-11-02T09:30:00+00:00", "2026-11-03T09:30:00+00:00"]
        );
        let spring = sched("02:30", "America/Los_Angeles");
        assert_eq!(
            chain(&spring, "2027-03-12T12:00:00Z", 3),
            [
                "2027-03-13T10:30:00+00:00", // 02:30 PST
                "2027-03-14T10:30:00+00:00", // 03:30 PDT, once
                "2027-03-15T09:30:00+00:00", // 02:30 PDT
            ]
        );
    }

    #[test]
    fn every_local_date_has_one_slot_over_three_years() {
        // For times before, in and after both gaps and overlaps, walk 2025-2027 slot by slot.
        for tz in ["America/Vancouver", "America/Los_Angeles"] {
            for at in ["00:00", "01:00", "01:30", "01:59", "02:00", "02:30", "02:59", "03:00", "03:30", "23:59"] {
                let s = sched(at, tz);
                let want = s.at;
                let mut t = utc("2024-12-31T00:00:00Z");
                let mut last_day: Option<Date> = None;
                let (mut count, mut shifted) = (0, 0);
                while t < utc("2028-01-02T00:00:00Z") {
                    let next = s.next_after(t);
                    assert!(next > t, "{tz} {at}: {next} not after {t}");
                    let zdt = to_jiff(next).to_zoned_datetime(s.tz.clone());
                    let day = zdt.date();
                    if let Some(prev) = last_day {
                        assert_eq!(day, prev.tomorrow().unwrap(), "{tz} {at}: skipped or repeated a day at {next}");
                    }
                    if zdt.time() != want {
                        // Only a spring-forward gap moves a slot, and always to the first minutes after it.
                        assert!(zdt.time() > want && zdt.time().hour() == 3, "{tz} {at}: {next} reads {}", zdt.time());
                        shifted += 1;
                    }
                    assert_eq!(s.last_at_or_before(next), next);
                    last_day = Some(day);
                    count += 1;
                    t = next;
                }
                assert_eq!(count, 1098, "{tz} {at}"); // 2024-12-31 ..= 2028-01-02
                let gap_days = match (tz, at) {
                    ("America/Vancouver", "02:00" | "02:30" | "02:59") => 2, // 2025-03-09, 2026-03-08
                    ("America/Los_Angeles", "02:00" | "02:30" | "02:59") => 3, // and 2027-03-14
                    _ => 0,
                };
                assert_eq!(shifted, gap_days, "{tz} {at}");
            }
        }
    }

    #[test]
    fn last_slot_at_or_before() {
        let s = van("02:30");
        assert_eq!(s.last_at_or_before(utc("2026-12-02T09:30:00Z")), utc("2026-12-02T09:30:00Z"));
        assert_eq!(s.last_at_or_before(utc("2026-12-02T09:29:59Z")), utc("2026-12-01T09:30:00Z"));
        // Across the spring-forward day.
        assert_eq!(s.last_at_or_before(utc("2026-03-09T09:29:00Z")), utc("2026-03-08T10:30:00Z"));
        // Across the fall-back day (01:30): the repeat does not count as a slot.
        let f = van("01:30");
        assert_eq!(f.last_at_or_before(utc("2025-11-02T09:45:00Z")), utc("2025-11-02T08:30:00Z"));
    }

    #[test]
    fn catches_up_a_missed_slot_only() {
        let s = van("02:30");
        let now = utc("2026-12-05T15:00:00Z"); // after today's slot, 09:30Z
        // Last run was yesterday's slot: missed today's.
        assert_eq!(s.missed_slot(Some(utc("2026-12-04T09:30:05Z")), now), Some(utc("2026-12-05T09:30:00Z")));
        // Last run was today's: nothing missed.
        assert_eq!(s.missed_slot(Some(utc("2026-12-05T09:30:05Z")), now), None);
        // A manual run since the slot also counts.
        assert_eq!(s.missed_slot(Some(utc("2026-12-05T12:00:00Z")), now), None);
        // No previous run: no catch-up.
        assert_eq!(s.missed_slot(None, now), None);
        // Before today's slot, yesterday's is the one that counts.
        let early = utc("2026-12-05T08:00:00Z");
        assert_eq!(s.missed_slot(Some(utc("2026-12-04T09:30:05Z")), early), None);
        assert_eq!(s.missed_slot(Some(utc("2026-12-03T09:30:05Z")), early), Some(utc("2026-12-04T09:30:00Z")));
    }

    /// A zoneinfo directory holding `files`, each `(name, TZif bytes of zone)`.
    fn zoneinfo(files: &[(&str, &str)], version: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, zone) in files {
            let p = dir.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, jiff_tzdb::get(zone).unwrap().1).unwrap();
        }
        if let Some(v) = version {
            std::fs::write(dir.path().join("tzdata.zi"), format!("# version {v}\n# Rule ...\n")).unwrap();
        }
        dir
    }

    #[test]
    fn prefers_the_system_tz_database() {
        // A zoneinfo dir whose America/Vancouver holds Tokyo's rules: if the
        // scheduler reads it, the slot moves to 02:30 JST.
        let dir = zoneinfo(&[("America/Vancouver", "Asia/Tokyo")], Some("2099a"));
        let db = Tzdb::open(Some(dir.path()), "America/Vancouver");
        assert_eq!(db.source(), &TzSource::System { dir: dir.path().to_path_buf(), version: "2099a".into() });
        assert_eq!(db.note(), None);
        assert_eq!(db.describe(), format!("system {} (tzdata 2099a)", dir.path().display()));
        let s = Schedule::parse_in("02:30", "America/Vancouver", &db).unwrap();
        assert_eq!(s.slot(date(2026, 12, 5)), utc("2026-12-04T17:30:00Z"));
        // The bundled copy keeps the real rules.
        assert_eq!(van("02:30").slot(date(2026, 12, 5)), utc("2026-12-05T09:30:00Z"));
    }

    #[test]
    fn reads_the_system_version_from_plus_version() {
        let dir = zoneinfo(&[("America/Vancouver", "America/Vancouver")], None);
        std::fs::write(dir.path().join("+VERSION"), "2026f\n").unwrap();
        let db = Tzdb::open(Some(dir.path()), "America/Vancouver");
        assert!(matches!(db.source(), TzSource::System { version, .. } if version == "2026f"));
        std::fs::remove_file(dir.path().join("+VERSION")).unwrap();
        let db = Tzdb::open(Some(dir.path()), "America/Vancouver");
        assert!(matches!(db.source(), TzSource::System { version, .. } if version == "unknown"));
    }

    #[test]
    fn notes_a_system_copy_older_than_the_bundled_one() {
        let dir = zoneinfo(&[("America/Vancouver", "America/Vancouver")], Some("2025b"));
        let db = Tzdb::open(Some(dir.path()), "America/Vancouver");
        assert!(matches!(db.source(), TzSource::System { .. }));
        assert_eq!(db.note(), Some(format!("its tzdata 2025b is older than the bundled {}", jiff_tzdb::VERSION).as_str()));
        assert!(older_release("2026e", "2026f") && !older_release("2026f", "2026f") && !older_release("unknown", "2026f"));
    }

    #[test]
    fn falls_back_to_the_bundled_tz_database() {
        let bundled = TzSource::Bundled { version: jiff_tzdb::VERSION.into() };
        // No TZDIR.
        let db = Tzdb::open(None, "America/Vancouver");
        assert_eq!((db.source(), db.note()), (&bundled, None));
        assert_eq!(db.describe(), format!("bundled (tzdata {})", jiff_tzdb::VERSION));
        // TZDIR set but not mounted.
        let gone = Tzdb::open(Some(Path::new("/nonexistent/zoneinfo")), "America/Vancouver");
        assert_eq!(gone.source(), &bundled);
        assert_eq!(gone.note(), Some("TZDIR=/nonexistent/zoneinfo is not a directory"));
        // An empty directory, as Docker leaves when the host path is missing.
        let empty = tempfile::tempdir().unwrap();
        let db = Tzdb::open(Some(empty.path()), "America/Vancouver");
        assert_eq!(db.source(), &bundled);
        assert!(db.note().unwrap().contains("cannot be read (did not find any TZif files"), "{:?}", db.note());
        // A directory without the zone asked for.
        let other = zoneinfo(&[("Europe/London", "Europe/London")], Some("2026f"));
        let db = Tzdb::open(Some(other.path()), "America/Vancouver");
        assert_eq!(db.source(), &bundled);
        assert!(db.note().unwrap().contains("has no usable America/Vancouver"), "{:?}", db.note());
        // Each fallback schedules by the bundled rules.
        let s = Schedule::parse_in("02:30", "America/Vancouver", &db).unwrap();
        assert_eq!(s.slot(date(2026, 12, 5)), utc("2026-12-05T09:30:00Z"));
    }

    #[test]
    fn another_zone_works() {
        let s = sched("09:00", "Europe/London");
        assert_eq!(s.slot(date(2026, 7, 1)), utc("2026-07-01T08:00:00Z"));
        assert_eq!(s.slot(date(2026, 12, 1)), utc("2026-12-01T09:00:00Z"));
    }
}