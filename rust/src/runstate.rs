//! `last_run.json`, the record of the last scrape, as the scheduler's
//! catch-up and the healthcheck read it.
//!
//! A run writes `"state": "running"` when it starts and `"finished"` when it
//! ends. A run killed in between (container stopped, OOM, timeout) leaves
//! `"running"` behind. Such a run is stale when no process holds the run lock,
//! which the kernel releases when its holder dies. The scheduler then records
//! it as `"interrupted"`: it does not satisfy its slot, and it is unhealthy.

use std::fs::{File, TryLockError};
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

use crate::pyfmt;
use crate::schedule::Schedule;

/// Write `v` as indented JSON, atomically (a temp file, then a rename).
pub fn write_json(path: &Path, v: &Value) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, pyfmt::dumps(v, 2, false) + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The RFC 3339 time at `v[k]`, in UTC.
pub fn ts(v: &Value, k: &str) -> Option<DateTime<Utc>> {
    v[k].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc))
}

/// Whether a live process holds the run lock at `lock`. A free lock is taken
/// and released at once. A lock file that cannot be opened counts as free.
pub fn lock_is_held(lock: &Path) -> bool {
    let Ok(f) = File::options().read(true).write(true).create(true).truncate(false).open(lock) else {
        return false;
    };
    matches!(f.try_lock(), Err(TryLockError::WouldBlock))
}

/// The last run, as the scheduler sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastRun {
    /// No run is recorded.
    Never,
    /// A run started then, and finished or is still running in a live process.
    Started(DateTime<Utc>),
    /// A run started then (if known) and died before it finished.
    Interrupted(Option<DateTime<Utc>>),
}

impl LastRun {
    /// The slot to run at once, like the timer's `Persistent=true`. An
    /// interrupted run does not count, so its slot runs again.
    pub fn missed_slot(&self, s: &Schedule, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            LastRun::Never => None,
            LastRun::Started(t) => s.missed_slot(Some(*t), now),
            LastRun::Interrupted(_) => Some(s.last_at_or_before(now)),
        }
    }
}

/// Read the last run from `status`. A `"running"` record whose run lock no
/// process holds is rewritten as `"interrupted"`, at `now`.
pub fn recover(status: &Path, lock: &Path, now: DateTime<Utc>) -> LastRun {
    let Some(v) = read_json(status) else { return LastRun::Never };
    let started = ts(&v, "started_at");
    match v["state"].as_str() {
        Some("interrupted") => LastRun::Interrupted(started),
        Some("running") if !lock_is_held(lock) => {
            write_json(
                status,
                &json!({
                    "state": "interrupted",
                    "started_at": v["started_at"],
                    "detected_at": now.to_rfc3339(),
                    "exit_code": null,
                    "summary": "the run stopped before it finished; no process held the run lock",
                }),
            );
            LastRun::Interrupted(started)
        }
        _ => started.map_or(LastRun::Never, LastRun::Started),
    }
}

/// How old a run may be, and how long one may take, before it is unhealthy.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// HEALTH_MAX_AGE_HOURS: the last good run started less than this ago.
    pub max_age: Duration,
    /// SCRAPE_TIMEOUT_HOURS plus a margin: a run in progress may take this long.
    pub run_limit: Duration,
}

/// Healthy: the last run exited 0 and started less than `max_age` ago, or a
/// run is in progress for less than `run_limit`. Before any run, the
/// scheduler (`beat`, scheduler.json) is younger than `max_age`.
pub fn health(status: Option<&Value>, beat: Option<&Value>, now: DateTime<Utc>, lim: Limits) -> Result<(), String> {
    let Some(status) = status else {
        let beat = beat.ok_or("no run and no scheduler heartbeat yet")?;
        let up = ts(beat, "started_at").ok_or("bad scheduler heartbeat")?;
        return if now - up < lim.max_age { Ok(()) } else { Err("no scrape has run since the scheduler started".into()) };
    };
    if status["state"] == "interrupted" {
        let when = status["started_at"].as_str().unwrap_or("?");
        return Err(format!("the run started at {when} was interrupted before it finished"));
    }
    let started = ts(status, "started_at").ok_or("bad status file")?;
    if status["state"] == "running" {
        return if now - started < lim.run_limit {
            Ok(())
        } else {
            Err(format!("a run started at {started} is still running"))
        };
    }
    if status["exit_code"] != json!(0) {
        return Err(format!("the last run failed: {}", status["summary"].as_str().unwrap_or("?")));
    }
    if now - started > lim.max_age {
        return Err(format!("the last run started at {started}, too long ago"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const LIM: Limits = Limits { max_age: Duration::hours(26), run_limit: Duration::minutes(70) };

    struct Dir {
        _tmp: tempfile::TempDir,
        status: std::path::PathBuf,
        lock: std::path::PathBuf,
    }

    fn dir_with(status: Option<Value>) -> Dir {
        let tmp = tempfile::tempdir().unwrap();
        let (status_p, lock) = (tmp.path().join("last_run.json"), tmp.path().join("scrape.lock"));
        if let Some(v) = status {
            write_json(&status_p, &v);
        }
        Dir { _tmp: tmp, status: status_p, lock }
    }

    /// What a run killed mid-scrape leaves: "running", plus the fields of
    /// the run before it, which exited 0.
    fn killed_run(started: &str) -> Value {
        json!({"state": "running", "started_at": started, "finished_at": "2026-12-04T09:34:00+00:00",
               "exit_code": 0, "summary": "scrape: 2026-12-04 — council +0/+0"})
    }

    #[test]
    fn a_killed_run_is_interrupted_and_unhealthy() {
        let d = dir_with(Some(killed_run("2026-12-05T09:30:02+00:00")));
        let now = utc("2026-12-05T09:40:00Z");
        // Before the scheduler looks, a fresh "running" record passes for a run in progress.
        assert_eq!(health(read_json(&d.status).as_ref(), None, now, LIM), Ok(()));
        let last = recover(&d.status, &d.lock, now);
        assert_eq!(last, LastRun::Interrupted(Some(utc("2026-12-05T09:30:02Z"))));
        let v = read_json(&d.status).unwrap();
        assert_eq!(v["state"], "interrupted");
        assert_eq!(v["started_at"], "2026-12-05T09:30:02+00:00");
        assert_eq!(v["exit_code"], Value::Null);
        assert_eq!(v["detected_at"], now.to_rfc3339());
        let e = health(Some(&v), None, now, LIM).unwrap_err();
        assert!(e.contains("2026-12-05T09:30:02+00:00 was interrupted"), "{e}");
        // Read again (a second restart), it is still interrupted.
        assert_eq!(recover(&d.status, &d.lock, now), last);
    }

    #[test]
    fn a_run_holding_the_lock_is_live() {
        let d = dir_with(Some(killed_run("2026-12-05T09:30:02+00:00")));
        let holder = File::create(&d.lock).unwrap();
        holder.lock().unwrap();
        assert!(lock_is_held(&d.lock));
        let last = recover(&d.status, &d.lock, utc("2026-12-05T09:40:00Z"));
        assert_eq!(last, LastRun::Started(utc("2026-12-05T09:30:02Z")));
        assert_eq!(read_json(&d.status).unwrap()["state"], "running");
        drop(holder);
        assert!(!lock_is_held(&d.lock));
    }

    #[test]
    fn finished_and_missing_runs() {
        let d = dir_with(Some(json!({"state": "finished", "started_at": "2026-12-04T09:30:02+00:00", "exit_code": 0})));
        assert_eq!(recover(&d.status, &d.lock, utc("2026-12-05T12:00:00Z")), LastRun::Started(utc("2026-12-04T09:30:02Z")));
        assert_eq!(read_json(&d.status).unwrap()["state"], "finished");
        let none = dir_with(None);
        assert_eq!(recover(&none.status, &none.lock, utc("2026-12-05T12:00:00Z")), LastRun::Never);
        assert!(!none.status.exists());
    }

    #[test]
    fn an_interrupted_run_does_not_satisfy_its_slot() {
        let s = Schedule::parse("02:30", "America/Vancouver").unwrap();
        let now = utc("2026-12-05T15:00:00Z"); // after today's 09:30Z slot
        let today = Some(utc("2026-12-05T09:30:00Z"));
        // Today's run started on time. Finished, it covers the slot; killed, it does not.
        let t = utc("2026-12-05T09:30:02Z");
        assert_eq!(LastRun::Started(t).missed_slot(&s, now), None);
        assert_eq!(LastRun::Interrupted(Some(t)).missed_slot(&s, now), today);
        // The same through the file: killed at 09:35Z, the container is back at 15:00Z.
        let d = dir_with(Some(killed_run("2026-12-05T09:30:02+00:00")));
        assert_eq!(recover(&d.status, &d.lock, now).missed_slot(&s, now), today);
        // Before today's slot, the slot to redo is yesterday's.
        let early = utc("2026-12-05T08:00:00Z");
        let y = utc("2026-12-04T09:30:02Z");
        assert_eq!(LastRun::Interrupted(Some(y)).missed_slot(&s, early), Some(utc("2026-12-04T09:30:00Z")));
        assert_eq!(LastRun::Interrupted(None).missed_slot(&s, early), Some(utc("2026-12-04T09:30:00Z")));
        assert_eq!(LastRun::Never.missed_slot(&s, now), None);
    }

    #[test]
    fn health_of_each_state() {
        let now = utc("2026-12-05T15:00:00Z");
        let run = |state: &str, started: &str, code: Value| {
            json!({"state": state, "started_at": started, "exit_code": code, "summary": "s"})
        };
        let ok = |v: Value| health(Some(&v), None, now, LIM);
        assert_eq!(ok(run("finished", "2026-12-05T12:00:00+00:00", json!(0))), Ok(()));
        assert!(ok(run("finished", "2026-12-04T09:00:00+00:00", json!(0))).unwrap_err().contains("too long ago"));
        assert!(ok(run("finished", "2026-12-05T12:00:00+00:00", json!(1))).unwrap_err().contains("failed"));
        assert_eq!(ok(run("running", "2026-12-05T14:30:00+00:00", json!(0))), Ok(()));
        assert!(ok(run("running", "2026-12-05T13:00:00+00:00", json!(0))).unwrap_err().contains("still running"));
        assert!(ok(run("interrupted", "2026-12-05T14:59:00+00:00", Value::Null)).unwrap_err().contains("interrupted"));
        let beat = |up: &str| json!({"started_at": up});
        assert_eq!(health(None, Some(&beat("2026-12-05T14:00:00+00:00")), now, LIM), Ok(()));
        assert!(health(None, Some(&beat("2026-12-03T14:00:00+00:00")), now, LIM).is_err());
        assert!(health(None, None, now, LIM).is_err());
    }
}
