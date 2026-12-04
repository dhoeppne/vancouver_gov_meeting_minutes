//! Settings. Defaults are scrape.py's and places.py's constants; each can
//! be overridden by an environment variable, so the Arcane `.env` holds
//! every tunable.

use chrono::NaiveDate;

#[derive(Debug, Clone)]
pub struct Config {
    /// First date of the initial backfill (VANCOUVER_BACKFILL_START).
    pub backfill_start: NaiveDate,
    /// Steady-state discovery window into the past.
    pub lookback_days: i64,
    /// Agendas are posted ahead of meetings.
    pub lookahead_days: i64,
    /// Minutes still unpublished after this many days: status "stale".
    pub stale_after_days: i64,
    /// Stop re-checking for minutes after this many days.
    pub give_up_after_days: i64,
    /// Past dates that probed empty stay empty after this many days.
    pub empty_probe_final_days: i64,
    pub max_bylaw_attempts: i64,
    pub max_download_bytes: u64,
    pub places_max_lookups: u32,
    pub places_max_seconds: u64,
    pub places_max_failures: u32,
    pub places_miss_ttl_days: i64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            backfill_start: NaiveDate::from_ymd_opt(2026, 3, 12).unwrap(),
            lookback_days: 60,
            lookahead_days: 14,
            stale_after_days: 45,
            give_up_after_days: 90,
            empty_probe_final_days: 14,
            max_bylaw_attempts: 5,
            max_download_bytes: 90 * 1024 * 1024,
            places_max_lookups: 150,
            places_max_seconds: 300,
            places_max_failures: 3,
            places_miss_ttl_days: 30,
        }
    }
}

fn var<T: std::str::FromStr>(name: &str, default: T) -> anyhow::Result<T> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => {
            v.trim().parse().map_err(|_| anyhow::anyhow!("{name}={v:?} is not a valid value"))
        }
        _ => Ok(default),
    }
}

impl Config {
    /// The defaults, overridden by any VANCOUVER_* variable that is set.
    pub fn from_env() -> anyhow::Result<Config> {
        let d = Config::default();
        Ok(Config {
            backfill_start: var("VANCOUVER_BACKFILL_START", d.backfill_start)?,
            lookback_days: var("VANCOUVER_LOOKBACK_DAYS", d.lookback_days)?,
            lookahead_days: var("VANCOUVER_LOOKAHEAD_DAYS", d.lookahead_days)?,
            stale_after_days: var("VANCOUVER_STALE_AFTER_DAYS", d.stale_after_days)?,
            give_up_after_days: var("VANCOUVER_GIVE_UP_AFTER_DAYS", d.give_up_after_days)?,
            empty_probe_final_days: var("VANCOUVER_EMPTY_PROBE_FINAL_DAYS", d.empty_probe_final_days)?,
            max_bylaw_attempts: var("VANCOUVER_MAX_BYLAW_ATTEMPTS", d.max_bylaw_attempts)?,
            max_download_bytes: var::<u64>("VANCOUVER_MAX_DOWNLOAD_MB", 90)? * 1024 * 1024,
            places_max_lookups: var("VANCOUVER_PLACES_MAX_LOOKUPS", d.places_max_lookups)?,
            places_max_seconds: var("VANCOUVER_PLACES_MAX_SECONDS", d.places_max_seconds)?,
            places_max_failures: var("VANCOUVER_PLACES_MAX_FAILURES", d.places_max_failures)?,
            places_miss_ttl_days: var("VANCOUVER_PLACES_MISS_TTL_DAYS", d.places_miss_ttl_days)?,
        })
    }
}
