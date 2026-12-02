//! Council discovery from the RSS feed, on a hand-made feed
//! (tests/council_rss.xml). The expected meetings are what scrape.py's
//! discover_council_rss returns for the same bytes and window.

mod common;

use chrono::NaiveDate;
use common::FakeFetcher;
use vancouver_scrape::config::Config;
use vancouver_scrape::places::LocalAreas;
use vancouver_scrape::scrape::{process_council, Ctx};

#[test]
fn rss_discovery_matches_python() {
    let rss = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/council_rss.xml")).unwrap();
    let url = "https://covapp.vancouver.ca/councilMeetingPublic/rss.aspx?ChangedInLastXDays=9";
    let mut http = FakeFetcher::new(&[(url, rss)]);
    let tmp = tempfile::tempdir().unwrap();
    let areas = LocalAreas::shipped();
    let mut ctx = Ctx {
        http: &mut http,
        data_dir: tmp.path().to_path_buf(),
        cfg: Config::default(),
        dry_run: true,
        window_start: Some(NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()),
        areas: &areas,
    };
    let today = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let (r, logs) = vancouver_scrape::log::capture(|| process_council(&mut ctx, &tmp.path().join("council"), today));
    r.unwrap();
    assert_eq!(http.got, vec![url.to_string()]);
    let listed: Vec<&str> = logs.iter().filter_map(|l| l.strip_prefix("INFO:scrape:dry-run: ")).collect();
    assert_eq!(
        listed,
        vec![
            "2026-12-01_regu (Regular Council)",
            "2026-12-02_pspc (Standing Committee on Policy and Strategic Priorities)",
            "2026-12-08_blhe (Special Council (Business Licence Hearing))",
            "2026-12-09_inau (Inaugural Council)",
            "2026-12-10_regu (Regular Council & Hearing)",
        ]
    );
    assert!(logs.contains(&"INFO:scrape:council: RSS listed 5 meeting(s) in window".to_string()));
}
