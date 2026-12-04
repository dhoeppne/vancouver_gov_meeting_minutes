//! Parser tests on saved pages: each body scrapes recorded answers of the
//! real sites (tests/fixtures, made by rust/tools/record_fixtures.py), and
//! must write what the Python scraper wrote from the same answers
//! (tests/fixtures/expected, made by rust/tools/replay_expect.py).

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use chrono::NaiveDate;
use serde_json::Value;
use sha2::{Digest, Sha256};
use vancouver_scrape::config::Config;
use vancouver_scrape::places::LocalAreas;
use vancouver_scrape::scrape::{body_dir_name, process_body, Ctx};

fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, d: &Path, out: &mut BTreeMap<String, String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, format!("{:x}", Sha256::digest(std::fs::read(&p).unwrap())));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn replay(body: &str) {
    let (mut http, index) = common::Replayer::load();
    let run = index["runs"].as_array().unwrap().iter().find(|r| r["body"] == body).unwrap().clone();
    let expected: Value = serde_json::from_str(
        &std::fs::read_to_string(common::fixtures().join("expected").join(format!("{body}.json"))).unwrap(),
    )
    .unwrap();
    let date = |k: &str| NaiveDate::parse_from_str(run[k].as_str().unwrap(), "%Y-%m-%d").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let areas = LocalAreas::shipped();
    let mut ctx = Ctx {
        http: &mut http,
        data_dir: tmp.path().to_path_buf(),
        cfg: Config::default(),
        dry_run: false,
        window_start: Some(date("window_start")),
        areas: &areas,
    };
    let body_dir = tmp.path().join(body_dir_name(body));
    let (counters, _logs) = vancouver_scrape::log::capture(|| process_body(&mut ctx, body, &body_dir, date("today")));
    let counters = counters.unwrap();
    assert_eq!(counters.new_meetings as u64, expected["counters"]["new_meetings"].as_u64().unwrap(), "{body} new meetings");
    assert_eq!(counters.new_minutes as u64, expected["counters"]["new_minutes"].as_u64().unwrap(), "{body} new minutes");

    let manifest: String = std::fs::read_to_string(body_dir.join("manifest.json"))
        .unwrap()
        .split_inclusive('\n')
        .filter(|l| !l.starts_with("  \"last_run\": "))
        .collect();
    assert_eq!(manifest, expected["manifest"].as_str().unwrap(), "{body} manifest");

    let mut files = tree(tmp.path());
    files.remove(&format!("{}/manifest.json", body_dir_name(body)));
    let unresolved = format!("{}/bylaws/_unresolved.json", body_dir_name(body));
    if files.contains_key(&unresolved) {
        files.insert(unresolved, "(varies)".into());
    }
    let want: BTreeMap<String, String> =
        expected["files"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
    assert_eq!(files, want, "{body} files");
}

#[test]
fn council_from_saved_pages() {
    replay("council");
}

#[test]
fn parkboard_from_saved_pages() {
    replay("parkboard");
}

#[test]
fn vsb_from_saved_pages() {
    replay("vsb");
}

#[test]
fn metro_from_saved_pages() {
    replay("metro");
}

#[test]
fn translink_from_saved_pages() {
    replay("translink");
}
