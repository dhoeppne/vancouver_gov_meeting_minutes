//! Local areas of agenda addresses. No network.
//! A port of tests/test_places.py.

mod common;

use std::collections::BTreeSet;

use chrono::NaiveDate;
use common::query_param;
use regex::Regex;
use serde_json::{json, Value};
use vancouver_scrape::config::Config;
use vancouver_scrape::http::{Http, RequestError, Resp};
use vancouver_scrape::places::{self, Geocoder, LocalAreas, PYWS};

/// The pattern of council-mcp (agent_mcp/council/agenda.py `_ADDRESS`),
/// copied word for word. If council-mcp changes it, change places too.
fn council_mcp_address() -> Regex {
    let street = "(?:Street|St|Avenue|Ave|Drive|Dr|Road|Rd|Place|Way|Boulevard|Blvd|Crescent|Lane|Mews)";
    let p = format!(
        r"\b\d{{2,5}}(?:\s*[-–]\s*\d{{2,5}})?\s+(?:(?:East|West|E\.|W\.)\s+)?(?:\d{{1,2}}(?:st|nd|rd|th)\s+Avenue|[A-Z][a-zA-Z]+(?:\s+[A-Z][a-zA-Z]+)?\s+{street}|(?:East|West)\s+Broadway|Broadway|Kingsway)\b"
    );
    Regex::new(&p.replace(r"\s", PYWS)).unwrap()
}

/// Real item titles of Council agendas from October to December 2026.
const TITLES: &str = "CD-1 Rezoning: 2111 Main Street
Rezoning: 1208 – 1575 West 10th Avenue
CD-1 Rezoning: 648-680 East Broadway and 2505 Fraser Street
Heritage Designation: 701 Kingsway
531– 595 West 27th Avenue
1055-1085 Canada Place and 1045 West
Waterfront Road
2010 Harrison Drive
";

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 2).unwrap()
}

/// Answers property-addresses queries from a list of address rows.
struct FakeApi {
    rows: Vec<Value>,
    fail: bool,
    queries: Vec<String>,
    ok: bool,
}

impl FakeApi {
    fn new(rows: Vec<Value>) -> Self {
        FakeApi { rows, fail: false, queries: vec![], ok: true }
    }
}

impl Http for FakeApi {
    fn get_opts(&mut self, url: &str, _a: bool, _l: bool, _t: u64, _r: u32) -> Result<Option<Resp>, RequestError> {
        let where_ = query_param(url, "where").unwrap();
        self.queries.push(where_.clone());
        if self.fail {
            return Err(RequestError("connection refused".into()));
        }
        let field = |name: &str| -> BTreeSet<String> {
            Regex::new(&format!(r#"{name}="([^"]+)""#)).unwrap().captures_iter(&where_).map(|c| c[1].to_string()).collect()
        };
        let (streets, numbers) = (field("std_street"), field("civic_number"));
        let results: Vec<&Value> = self
            .rows
            .iter()
            .filter(|r| {
                streets.contains(r["std_street"].as_str().unwrap()) && numbers.contains(r["civic_number"].as_str().unwrap())
            })
            .collect();
        Ok(Some(Resp::new(serde_json::to_vec(&json!({"results": results})).unwrap())))
    }
    fn post_form(&mut self, _u: &str, _d: &[(&str, &str)]) -> Result<Resp, RequestError> {
        unreachable!()
    }
    fn content_length(&mut self, _u: &str) -> Option<u64> {
        None
    }
    fn council_dir_listing_ok(&mut self) -> &mut bool {
        &mut self.ok
    }
}

fn row(number: &str, street: &str, lon: f64, lat: f64, area: &str) -> Value {
    json!({"civic_number": number, "std_street": street, "geo_local_area": area,
           "geo_point_2d": {"lon": lon, "lat": lat}})
}

// Real points from the property-addresses dataset. 690 Kingsway is made
// up: an address on the other side of the street, nearer than 715.
fn main_2111() -> Value {
    row("2111", "MAIN ST", -123.101316, 49.265968, "Mount Pleasant")
}
fn e_broadway_648() -> Value {
    row("648", "E BROADWAY", -123.089623, 49.262163, "Mount Pleasant")
}
fn kingsway_715() -> Value {
    row("715", "KINGSWAY", -123.088030, 49.256201, "Kensington-Cedar Cottage")
}

#[test]
fn test_same_strings_as_council_mcp() {
    let text = places::clean(TITLES);
    let ours = places::find_addresses(TITLES);
    let theirs: BTreeSet<String> = council_mcp_address().find_iter(&text).map(|m| places::clean(m.as_str())).collect();
    assert_eq!(ours, theirs.into_iter().collect::<Vec<_>>());
    assert!(ours.contains(&"1045 West Waterfront Road".to_string()));
}

#[test]
fn test_parse() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(
        places::parse("1208 – 1575 West 10th Avenue"),
        Some((s(&["1208", "1575"]), s(&["W 10TH AV", "W 10TH AVE", "W 10TH AVENUE"])))
    );
    assert_eq!(places::parse("648-680 East Broadway"), Some((s(&["648", "680"]), s(&["E BROADWAY"]))));
    assert_eq!(places::parse("701 Kingsway"), Some((s(&["701"]), s(&["KINGSWAY"]))));
    assert_eq!(places::parse("2010 Harrison Drive").unwrap().1, s(&["HARRISON DRIVE", "HARRISON DR"]));
}

#[test]
fn test_canonical() {
    assert_eq!(places::canonical("531– 595 West 27th  Avenue"), places::canonical("531-595 west 27th avenue"));
}

#[test]
fn test_shipped_boundaries() {
    let areas = LocalAreas::shipped();
    assert_eq!(areas.names().len(), 22);
    assert_eq!(areas.find(-123.101316, 49.265968), Some("Mount Pleasant"));
    assert_eq!(areas.find(-123.1207, 49.2827), Some("Downtown"));
    assert_eq!(areas.find(-122.9, 49.2), None); // Burnaby
}

struct Env {
    dir: tempfile::TempDir,
    areas: LocalAreas,
    cfg: Config,
}

impl Env {
    fn new() -> Env {
        Env { dir: tempfile::tempdir().unwrap(), areas: LocalAreas::shipped(), cfg: Config::default() }
    }
    fn geocoder<'a>(&'a self, api: &'a mut FakeApi, day: NaiveDate) -> Geocoder<'a> {
        Geocoder::new(api, self.dir.path().join("places_cache.json"), &self.areas, day, &self.cfg)
    }
}

#[test]
fn test_exact() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![main_2111()]);
    let p = env.geocoder(&mut api, today()).place("2111 Main Street").unwrap();
    assert_eq!(p["local_area"], "Mount Pleasant");
    assert_eq!(p["exact"], true);
    assert_eq!(p["match"], "2111 MAIN ST");
}

#[test]
fn test_near_same_side() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![kingsway_715(), row("690", "KINGSWAY", -123.0885, 49.2565, "Dataset Area")]);
    let p = env.geocoder(&mut api, today()).place("701 Kingsway").unwrap();
    assert_eq!(p["match"], "715 KINGSWAY");
    assert_eq!(p["exact"], false);
    assert_eq!(api.queries.len(), 2);
}

#[test]
fn test_range_uses_either_end() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![e_broadway_648()]);
    let p = env.geocoder(&mut api, today()).place("648-680 East Broadway").unwrap();
    assert_eq!(p["local_area"], "Mount Pleasant");
}

#[test]
fn test_miss_is_cached_then_retried_after_ttl() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![]);
    {
        let mut geo = env.geocoder(&mut api, today());
        assert_eq!(geo.place("2915-2925 Willow Street"), Some(json!({"local_area": null})));
        geo.save().unwrap();
    }
    let mut api = FakeApi::new(vec![]);
    env.geocoder(&mut api, today()).place("2915-2925 Willow Street");
    assert!(api.queries.is_empty()); // from the cache
    let later = today() + chrono::Duration::days(env.cfg.places_miss_ttl_days + 1);
    env.geocoder(&mut api, later).place("2915-2925 Willow Street");
    assert!(!api.queries.is_empty());
}

#[test]
fn test_hit_is_cached() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![main_2111()]);
    {
        let mut geo = env.geocoder(&mut api, today());
        geo.place("2111 Main Street");
        geo.save().unwrap();
    }
    let mut api = FakeApi::new(vec![]);
    let p = env.geocoder(&mut api, today()).place("2111  Main Street").unwrap();
    assert_eq!(p["local_area"], "Mount Pleasant");
    assert!(api.queries.is_empty());
}

#[test]
fn test_api_down_stops_after_three_failures() {
    let env = Env::new();
    let mut api = FakeApi::new(vec![]);
    api.fail = true;
    let (stopped, logs) = vancouver_scrape::log::capture(|| {
        let mut geo = env.geocoder(&mut api, today());
        for a in ["2111 Main Street", "701 Kingsway", "11 Main Street", "12 Main Street", "13 Main Street"] {
            assert_eq!(geo.place(a), None);
        }
        geo.save().unwrap();
        geo.stopped()
    });
    assert!(logs.iter().any(|l| l.starts_with("WARNING:")));
    assert_eq!(api.queries.len() as u32, env.cfg.places_max_failures);
    assert!(stopped);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(env.dir.path().join("places_cache.json")).unwrap()).unwrap();
    assert_eq!(saved, json!({}));
}

#[test]
fn test_sidecar_for_upcoming_meetings_only() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path();
    let body = data.join("vancouver_city_council");
    for key in ["2026-12-09_regu", "2026-11-17_regu"] {
        std::fs::create_dir_all(body.join("meetings").join(key).join("attachments")).unwrap();
        std::fs::write(body.join("meetings").join(key).join("agenda.txt"), "1. CD-1 Rezoning: 2111 Main Street\n").unwrap();
    }
    std::fs::write(
        body.join("meetings/2026-12-09_regu/attachments/r1.txt"),
        "SUBJECT: 648-680 East\nBroadway rezoning",
    )
    .unwrap();
    let manifest = json!({"meetings": {
        "2026-12-09_regu": {"date": "2026-12-09", "attachments": [
            {"name": "r1.pdf", "txt": "meetings/2026-12-09_regu/attachments/r1.txt"}]},
        "2026-11-17_regu": {"date": "2026-11-17", "attachments": []},
    }});
    let mut api = FakeApi::new(vec![main_2111(), e_broadway_648()]);
    let (cfg, areas) = (Config::default(), LocalAreas::shipped());
    let (n, logs) =
        vancouver_scrape::log::capture(|| places::tag_meetings(&mut api, &body, &manifest, today(), data, &cfg, &areas));
    assert_eq!(n.unwrap(), 1);
    assert!(logs.iter().any(|l| l.starts_with("INFO:")));
    let side: Value =
        serde_json::from_str(&std::fs::read_to_string(body.join("meetings/2026-12-09_regu/places.json")).unwrap()).unwrap();
    let areas_of: Value =
        side["places"].as_object().unwrap().iter().map(|(a, p)| (a.clone(), p["local_area"].clone())).collect();
    assert_eq!(areas_of, json!({"2111 Main Street": "Mount Pleasant", "648-680 East Broadway": "Mount Pleasant"}));
    assert!(!body.join("meetings/2026-11-17_regu/places.json").exists());
    // Unchanged places are not written again.
    let (n, _) =
        vancouver_scrape::log::capture(|| places::tag_meetings(&mut api, &body, &manifest, today(), data, &cfg, &areas));
    assert_eq!(n.unwrap(), 0);
}
