//! `vancouver-scrape`: scrape.py's command line, plus a built-in daily
//! scheduler for running as a long-lived container.
//!
//! With no mode flag (or `--once`) it runs one scrape, exactly like
//! `scripts/scrape.py`. `--schedule` stays up and starts one scrape a day
//! at SCRAPE_AT_UTC, each in a fresh child process. `--healthcheck` exits
//! 0 when the last run went well, for Docker's HEALTHCHECK.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration as StdDuration, Instant};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use clap::Parser;
use serde_json::{json, Value};

use vancouver_scrape::config::Config;
use vancouver_scrape::http::Fetcher;
use vancouver_scrape::places::LocalAreas;
use vancouver_scrape::scrape::{self, Ctx, BODIES, DEFAULT_DATA_DIR};
use vancouver_scrape::{error, info, pyfmt, warning};

/// Nightly scraper for Vancouver civic meeting documents.
#[derive(Parser, Debug, Clone)]
#[command(name = "vancouver-scrape")]
struct Args {
    #[arg(long, default_value = "all", value_parser = ["council", "parkboard", "vsb", "metro", "translink", "all"])]
    body: String,
    /// discovery only: print what would be scraped
    #[arg(long)]
    dry_run: bool,
    /// where scraped data is written (default: $VANCOUVER_DATA_DIR or the built-in)
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// override the discovery window start date
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_date)]
    window_start: Option<NaiveDate>,
    /// also write a rotating log file here (default: $VANCOUVER_LOG_DIR)
    #[arg(long)]
    log_dir: Option<PathBuf>,
    /// run one scrape now and exit (the default)
    #[arg(long, conflicts_with_all = ["schedule", "healthcheck"])]
    once: bool,
    /// stay up and scrape daily at $SCRAPE_AT_UTC (HH:MM, default 09:30)
    #[arg(long, conflicts_with = "healthcheck")]
    schedule: bool,
    /// exit 0 if the last run succeeded recently, else 1
    #[arg(long)]
    healthcheck: bool,
}

fn parse_date(s: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y%m%d"))
        .map_err(|_| format!("invalid fromisoformat value: '{s}'"))
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// `_env.load_env`: source ~/vancouver_scraper/.env with bash, never
/// overriding variables already set. A no-op without bash or the file.
fn load_env() {
    let target = env_nonempty("VANCOUVER_ENV_FILE").map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("vancouver_scraper").join(".env"))
    });
    let Some(target) = target.filter(|t| t.is_file()) else { return };
    let Ok(out) = std::process::Command::new("bash")
        .args(["-c", "set -a; . \"$1\" >/dev/null 2>&1; env", "_"])
        .arg(&target)
        .output()
    else {
        return;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((k, v)) = line.split_once('=') {
            if !k.is_empty() && std::env::var_os(k).is_none() {
                std::env::set_var(k, v);
            }
        }
    }
}

/// `Path.resolve()` (strict=False): absolute, symlinks of the existing
/// part resolved, the rest appended.
fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut existing = abs.clone();
    let mut rest = Vec::new();
    loop {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                if part == ".." {
                    out.pop();
                } else if part != "." {
                    out.push(part);
                }
            }
            return out;
        }
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent()) {
            (Some(n), Some(parent)) => {
                rest.push(n);
                existing = parent.to_path_buf();
            }
            _ => return abs,
        }
    }
}

fn status_path() -> Option<PathBuf> {
    env_nonempty("VANCOUVER_STATUS_FILE").map(PathBuf::from)
}

fn write_json(path: &Path, v: &Value) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, pyfmt::dumps(v, 2, false) + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// One scrape, as scrape.py's main() does it. Returns the exit code.
fn run_once(args: &Args) -> u8 {
    load_env();
    let data_dir = match &args.data_dir {
        Some(d) => d.clone(),
        None => PathBuf::from(env_nonempty("VANCOUVER_DATA_DIR").unwrap_or(DEFAULT_DATA_DIR.into())),
    };
    let data_dir = resolve(&data_dir);
    let log_dir = args.log_dir.clone().or_else(|| env_nonempty("VANCOUVER_LOG_DIR").map(PathBuf::from));
    if let Some(dir) = &log_dir {
        if let Err(e) = vancouver_scrape::log::init_file(dir) {
            eprintln!("cannot open the log in {}: {e}", dir.display());
            return 1;
        }
    }
    let cfg = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            error!("bad setting: {e}");
            return 2;
        }
    };

    let lock_path = env_nonempty("VANCOUVER_LOCK_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("vancouver_scrape.lock"));
    let lock = match std::fs::File::create(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            error!("cannot open the lock {}: {e}", lock_path.display());
            return 1;
        }
    };
    if lock.try_lock().is_err() {
        info!("another scrape run is in progress; exiting");
        return 0;
    }

    let started = Utc::now();
    if let Some(p) = status_path() {
        let mut prev = read_json(&p).unwrap_or(json!({}));
        prev["state"] = json!("running");
        prev["started_at"] = json!(started.to_rfc3339());
        write_json(&p, &prev);
    }

    if !args.dry_run {
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            error!("cannot create the data dir {}: {e}", data_dir.display());
            return 1;
        }
    }
    info!("data dir: {}", data_dir.display());

    let today = chrono::Local::now().date_naive();
    let mut fetcher = match Fetcher::new() {
        Ok(f) => f,
        Err(e) => {
            error!("cannot build the HTTP client: {e:?}");
            return 1;
        }
    };
    let areas = LocalAreas::shipped();
    let bodies: Vec<&str> = if args.body == "all" { BODIES.to_vec() } else { vec![args.body.as_str()] };
    let mut ctx = Ctx {
        http: &mut fetcher,
        data_dir: data_dir.clone(),
        cfg,
        dry_run: args.dry_run,
        window_start: args.window_start,
        areas: &areas,
    };
    let mut results = Vec::new();
    for name in &bodies {
        let body_dir = data_dir.join(scrape::body_dir_name(name));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scrape::process_body(&mut ctx, name, &body_dir, today)))
            .unwrap_or_else(|p| Err(anyhow!("panic: {}", panic_text(&p))));
        match r {
            Ok(c) => results.push((name.to_string(), Some(c))),
            Err(e) => {
                error!("body {name} failed\n{e:?}");
                results.push((name.to_string(), None));
            }
        }
    }
    let parts: Vec<String> = results
        .iter()
        .map(|(n, c)| match c {
            None => format!("{n} failed"),
            Some(c) => format!("{n} +{}/+{}", c.new_meetings, c.new_minutes),
        })
        .collect();
    let summary = format!("scrape: {today} — {}", parts.join(", "));
    info!("{summary}");
    let code = if results.iter().all(|(_, c)| c.is_none()) { 1 } else { 0 };

    if let Some(p) = status_path() {
        let bodies: serde_json::Map<String, Value> =
            results.iter().map(|(n, c)| (n.clone(), json!(if c.is_some() { "ok" } else { "failed" }))).collect();
        write_json(
            &p,
            &json!({
                "state": "finished",
                "started_at": started.to_rfc3339(),
                "finished_at": Utc::now().to_rfc3339(),
                "exit_code": code,
                "dry_run": args.dry_run,
                "bodies": bodies,
                "summary": summary,
            }),
        );
    }
    code
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
}

fn scrape_at() -> Result<NaiveTime> {
    let raw = env_nonempty("SCRAPE_AT_UTC").unwrap_or("09:30".into());
    NaiveTime::parse_from_str(raw.trim(), "%H:%M").with_context(|| format!("SCRAPE_AT_UTC={raw:?} is not HH:MM"))
}

/// The next time of day `at` (UTC) strictly after `now`.
fn next_slot(now: DateTime<Utc>, at: NaiveTime) -> DateTime<Utc> {
    let today = now.date_naive().and_time(at).and_utc();
    if today > now {
        today
    } else {
        today + chrono::Duration::days(1)
    }
}

fn hours_var(name: &str, default: f64) -> f64 {
    env_nonempty(name).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// Run `self --once` with the same options, killed after the timeout.
fn run_child(args: &Args) -> Result<i32> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--once").arg("--body").arg(&args.body);
    if let Some(d) = &args.data_dir {
        cmd.arg("--data-dir").arg(d);
    }
    if let Some(d) = &args.log_dir {
        cmd.arg("--log-dir").arg(d);
    }
    if let Some(w) = args.window_start {
        cmd.arg("--window-start").arg(w.to_string());
    }
    if args.dry_run {
        cmd.arg("--dry-run");
    }
    let timeout = StdDuration::from_secs_f64(hours_var("SCRAPE_TIMEOUT_HOURS", 1.0) * 3600.0);
    let mut child = cmd.spawn()?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        if started.elapsed() > timeout {
            warning!("scheduler: the scrape ran past {timeout:?}; killing it");
            let _ = child.kill();
            let _ = child.wait();
            return Ok(124);
        }
        std::thread::sleep(StdDuration::from_secs(5));
    }
}

fn schedule(args: &Args) -> Result<()> {
    let at = scrape_at()?;
    let state = status_path().ok_or_else(|| {
        anyhow!("--schedule needs VANCOUVER_STATUS_FILE, so the healthcheck and catch-up can read the last run")
    })?;
    let beat = state.with_file_name("scheduler.json");
    let started = Utc::now();
    let at_s = at.format("%H:%M").to_string();
    write_json(&beat, &json!({"started_at": started.to_rfc3339(), "scrape_at_utc": at_s}));
    // Like the systemd timer's Persistent=true: a missed slot runs at start.
    let last_start = read_json(&state)
        .and_then(|v| v["started_at"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()))
        .map(|d| d.with_timezone(&Utc));
    let previous_slot = next_slot(started, at) - chrono::Duration::days(1);
    let catch_up = env_nonempty("SCRAPE_CATCH_UP").map(|v| v != "false" && v != "0").unwrap_or(true);
    let mut run_now = catch_up && last_start.is_some_and(|t| t < previous_slot);
    loop {
        if run_now {
            info!("scheduler: the {} run was missed; running now", previous_slot.format("%Y-%m-%d %H:%M UTC"));
        } else {
            let next = next_slot(Utc::now(), at);
            info!("scheduler: next scrape at {}", next.format("%Y-%m-%d %H:%M UTC"));
            write_json(
                &beat,
                &json!({"started_at": started.to_rfc3339(), "scrape_at_utc": at_s, "next_run": next.to_rfc3339()}),
            );
            while Utc::now() < next {
                let left = (next - Utc::now()).to_std().unwrap_or_default();
                std::thread::sleep(left.min(StdDuration::from_secs(60)));
            }
        }
        run_now = false;
        match run_child(args) {
            Ok(code) => info!("scheduler: scrape exited with {code}"),
            Err(e) => error!("scheduler: cannot start the scrape: {e:?}"),
        }
    }
}

/// Healthy: the last run exited 0 and started within HEALTH_MAX_AGE_HOURS
/// (default 26); before any run, the scheduler is younger than that.
fn healthcheck() -> Result<(), String> {
    let max_age = chrono::Duration::seconds((hours_var("HEALTH_MAX_AGE_HOURS", 26.0) * 3600.0) as i64);
    let now = Utc::now();
    let path = status_path().ok_or("VANCOUVER_STATUS_FILE is not set")?;
    let ts = |v: &Value, k: &str| v[k].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
    let Some(status) = read_json(&path) else {
        let beat = read_json(&path.with_file_name("scheduler.json")).ok_or("no run and no scheduler heartbeat yet")?;
        let up = ts(&beat, "started_at").ok_or("bad scheduler heartbeat")?;
        return if now - up < max_age { Ok(()) } else { Err("no scrape has run since the scheduler started".into()) };
    };
    let started = ts(&status, "started_at").ok_or("bad status file")?;
    if status["state"] == "running" {
        let limit = chrono::Duration::seconds((hours_var("SCRAPE_TIMEOUT_HOURS", 1.0) * 3600.0) as i64 + 600);
        return if now - started < limit { Ok(()) } else { Err(format!("a run started at {started} is still running")) };
    }
    if status["exit_code"] != json!(0) {
        return Err(format!("the last run failed: {}", status["summary"].as_str().unwrap_or("?")));
    }
    if now - started > max_age {
        return Err(format!("the last run started at {started}, too long ago"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = Args::parse();
    if args.healthcheck {
        return match healthcheck() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("unhealthy: {e}");
                ExitCode::from(1)
            }
        };
    }
    if args.schedule {
        if let Some(dir) = args.log_dir.clone().or_else(|| env_nonempty("VANCOUVER_LOG_DIR").map(PathBuf::from)) {
            let _ = vancouver_scrape::log::init_file(&dir);
        }
        if let Err(e) = schedule(&args) {
            error!("scheduler: {e:?}");
            return ExitCode::from(2);
        }
        return ExitCode::SUCCESS;
    }
    ExitCode::from(run_once(&args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_slot_rolls_to_tomorrow() {
        let at = NaiveTime::from_hms_opt(9, 30, 0).unwrap();
        let before = DateTime::parse_from_rfc3339("2026-12-02T08:00:00Z").unwrap().with_timezone(&Utc);
        let after = DateTime::parse_from_rfc3339("2026-12-02T09:30:00Z").unwrap().with_timezone(&Utc);
        assert_eq!(next_slot(before, at).to_rfc3339(), "2026-12-02T09:30:00+00:00");
        assert_eq!(next_slot(after, at).to_rfc3339(), "2026-12-03T09:30:00+00:00");
    }
}
