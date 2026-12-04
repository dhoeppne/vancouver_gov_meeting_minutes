//! Tag the street addresses of upcoming agendas with their local area.
//! A port of scripts/places.py; see its docstring for the design.
//!
//! Each upcoming meeting with an agenda gets `meetings/<key>/places.json`.
//! Lookups are cached in `<data dir>/places_cache.json`, paced and capped.
//! A failure only logs: the scrape never waits on this step.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use chrono::NaiveDate;
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::http::{urlencode, Http};
use crate::pyutil::{py_eq, py_str, truthy};
use crate::{pyfmt, pystr, pyutil};

pub const ADDRESSES_API: &str =
    "https://opendata.vancouver.ca/api/explore/v2.1/catalog/datasets/property-addresses/records";
pub const SOURCE: &str = "City of Vancouver open data: property-addresses and local-area-boundary (Open Government Licence - Vancouver)";
/// How far along the street a nearby address may be.
const NEAR_SPAN: i64 = 100;
/// Text read from the start of each attachment.
const ATTACHMENT_CHARS: usize = 6000;
const BOUNDARIES: &str = include_str!("../../scripts/data/local-area-boundary.geojson");

/// Python's `\s`: Rust's `\s` plus the four separators U+1C..U+1F.
pub const PYWS: &str = r"[\s\x1C-\x1F]";

fn address_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let s = PYWS;
        let street = "(?:Street|St|Avenue|Ave|Drive|Dr|Road|Rd|Place|Way|Boulevard|Blvd|Crescent|Lane|Mews)";
        Regex::new(&format!(
            r"\b(\d{{2,5}})(?:{s}*[-–]{s}*(\d{{2,5}}))?{s}+(?:(East|West|E\.|W\.){s}+)?(?:(\d{{1,2}}(?:st|nd|rd|th)){s}+Avenue|([A-Z][a-zA-Z]+(?:{s}+[A-Z][a-zA-Z]+)?){s}+({street})|((?:East|West){s}+Broadway|Broadway|Kingsway))\b"
        ))
        .unwrap()
    })
}

fn suffixes(key: &str) -> &'static [&'static str] {
    match key {
        "street" | "st" => &["ST", "STREET"],
        "avenue" | "ave" => &["AV", "AVE", "AVENUE"],
        "drive" | "dr" => &["DRIVE", "DR"],
        "road" | "rd" => &["ROAD", "RD"],
        "place" => &["PLACE", "PL"],
        "way" => &["WAY"],
        "boulevard" | "blvd" => &["BOULEVARD", "BLVD"],
        "crescent" => &["CRESCENT", "CRES"],
        "lane" => &["LANE"],
        "mews" => &["MEWS"],
        _ => &[""],
    }
}

/// `re.sub(r"\s+", " ", text).strip()`.
pub fn clean(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(&format!("{PYWS}+")).unwrap());
    pystr::strip(&re.replace_all(text, " ")).to_string()
}

/// The form both sides compare: dashes and case evened out.
pub fn canonical(address: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(&format!("{PYWS}*[-–]{PYWS}*")).unwrap());
    caseless::default_case_fold_str(&re.replace_all(&clean(address), "-"))
}

/// The addresses in a text, as council-mcp writes them.
pub fn find_addresses(text: &str) -> Vec<String> {
    let found: BTreeSet<String> = address_re().find_iter(&clean(text)).map(|m| clean(m.as_str())).collect();
    found.into_iter().collect()
}

/// The civic numbers and the City street names one address may have.
pub fn parse(address: &str) -> Option<(Vec<String>, Vec<String>)> {
    let m = address_re().captures(address)?;
    let g = |i: usize| m.get(i).map(|x| x.as_str());
    let mut prefix: Option<String> = match g(3).unwrap_or("").to_lowercase().as_str() {
        "east" | "e." => Some("E".into()),
        "west" | "w." => Some("W".into()),
        _ => None,
    };
    let (core, sufs): (String, &[&str]) = if let Some(ordinal) = g(4) {
        (ordinal.to_uppercase(), suffixes("avenue"))
    } else if let Some(name) = g(5) {
        (name.to_uppercase(), suffixes(&g(6).unwrap().to_lowercase()))
    } else {
        let named = g(7).unwrap();
        let words: Vec<&str> = named.split(pystr::is_space).filter(|w| !w.is_empty()).collect();
        if words.len() == 2 {
            prefix = Some(words[0].chars().next().unwrap().to_uppercase().collect());
        }
        (words[words.len() - 1].to_uppercase(), &[""])
    };
    let lead = prefix.map(|p| format!("{p} ")).unwrap_or_default();
    let streets = sufs.iter().map(|s| pystr::strip(&format!("{lead}{core} {s}")).to_string()).collect();
    let numbers = [g(1), g(2)].into_iter().flatten().map(String::from).collect();
    Some((numbers, streets))
}

type Ring = Vec<(f64, f64)>;

/// The 22 local areas, as polygons, and a point-in-polygon test.
pub struct LocalAreas {
    areas: Vec<(String, Vec<Ring>)>,
}

impl LocalAreas {
    pub fn shipped() -> LocalAreas {
        LocalAreas::from_geojson(BOUNDARIES).expect("shipped boundaries parse")
    }

    pub fn from_geojson(text: &str) -> anyhow::Result<LocalAreas> {
        let data: Value = serde_json::from_str(text)?;
        let mut areas = Vec::new();
        let ring = |r: &Value| -> Ring {
            r.as_array()
                .into_iter()
                .flatten()
                .map(|p| (p[0].as_f64().unwrap_or(f64::NAN), p[1].as_f64().unwrap_or(f64::NAN)))
                .collect()
        };
        for feat in data["features"].as_array().into_iter().flatten() {
            let geom = &feat["geometry"];
            let polys: Vec<&Value> = if geom["type"] == "Polygon" {
                vec![&geom["coordinates"]]
            } else {
                geom["coordinates"].as_array().into_iter().flatten().collect()
            };
            let name = feat["properties"]["name"].as_str().unwrap_or_default().to_string();
            for rings in polys {
                areas.push((name.clone(), rings.as_array().into_iter().flatten().map(ring).collect()));
            }
        }
        Ok(LocalAreas { areas })
    }

    /// The distinct area names.
    pub fn names(&self) -> BTreeSet<&str> {
        self.areas.iter().map(|(n, _)| n.as_str()).collect()
    }

    pub fn find(&self, lon: f64, lat: f64) -> Option<&str> {
        for (name, rings) in &self.areas {
            let inside = in_ring(lon, lat, &rings[0]) && !rings[1..].iter().any(|h| in_ring(lon, lat, h));
            if inside {
                return Some(name);
            }
        }
        None
    }
}

fn in_ring(x: f64, y: f64, ring: &Ring) -> bool {
    let mut inside = false;
    let mut j = ring.len().wrapping_sub(1);
    for i in 0..ring.len() {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

struct LookupFailed;

/// Address lookups against the City's property-addresses API.
pub struct Geocoder<'a> {
    http: &'a mut dyn Http,
    cache_path: PathBuf,
    areas: &'a LocalAreas,
    today: NaiveDate,
    cfg: &'a Config,
    pub lookups: u32,
    pub failures: u32,
    started: Instant,
    pub cache: Map<String, Value>,
}

impl<'a> Geocoder<'a> {
    pub fn new(http: &'a mut dyn Http, cache_path: PathBuf, areas: &'a LocalAreas, today: NaiveDate, cfg: &'a Config) -> Self {
        let mut cache = Map::new();
        if cache_path.exists() {
            match pyutil::read_text(&cache_path).map_err(|e| e.to_string()).and_then(|t| {
                serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())
            }) {
                Ok(Value::Object(m)) => cache = m,
                Ok(_) => {}
                Err(e) => warning!("places: cache unreadable, starting empty: {e}"),
            }
        }
        Geocoder { http, cache_path, areas, today, cfg, lookups: 0, failures: 0, started: Instant::now(), cache }
    }

    pub fn stopped(&self) -> bool {
        self.lookups >= self.cfg.places_max_lookups
            || self.failures >= self.cfg.places_max_failures
            || self.started.elapsed().as_secs_f64() > self.cfg.places_max_seconds as f64
    }

    pub fn save(&self) -> std::io::Result<()> {
        let tmp = self.cache_path.with_extension("json.tmp");
        let body = pyfmt::dumps(&Value::Object(self.cache.clone()), 1, true) + "\n";
        pyutil::write_text(&tmp, &body)?;
        std::fs::rename(&tmp, &self.cache_path)
    }

    /// The place of one address, or None when it is not known yet.
    pub fn place(&mut self, address: &str) -> Option<Value> {
        let key = canonical(address);
        let hit = self.cache.get(&key).cloned();
        if let Some(h) = &hit {
            if !self.expired(h) {
                return Some(public(h));
            }
        }
        let fallback = |hit: &Option<Value>| if truthy(hit.as_ref()) { Some(public(hit.as_ref().unwrap())) } else { None };
        let parsed = parse(address);
        let Some((numbers, streets)) = parsed.filter(|_| !self.stopped()) else {
            return fallback(&hit);
        };
        let result = (|| -> Result<(Option<Value>, bool), LookupFailed> {
            let mut row = self.exact(&numbers, &streets)?;
            let exact = row.is_some();
            for n in &numbers {
                if row.is_some() {
                    break;
                }
                row = self.near(n, &streets)?;
            }
            Ok((row, exact))
        })();
        let Ok((row, exact)) = result else { return fallback(&hit) };
        let mut entry = Map::new();
        entry.insert("checked".into(), json!(self.today.to_string()));
        entry.insert("local_area".into(), Value::Null);
        if let Some(row) = row {
            let point = row.get("geo_point_2d").filter(|p| truthy(Some(p))).cloned().unwrap_or(json!({}));
            let lat = point.get("lat").cloned().unwrap_or(Value::Null);
            let lon = point.get("lon").cloned().unwrap_or(Value::Null);
            let mut area: Option<String> = None;
            if !lat.is_null() && !lon.is_null() {
                if let (Some(x), Some(y)) = (lon.as_f64(), lat.as_f64()) {
                    area = self.areas.find(x, y).map(String::from);
                }
            }
            let local = match area {
                Some(a) if !a.is_empty() => json!(a),
                _ => row.get("geo_local_area").cloned().unwrap_or(Value::Null),
            };
            entry.insert("local_area".into(), local);
            entry.insert("lat".into(), lat);
            entry.insert("lon".into(), lon);
            entry.insert("exact".into(), json!(exact));
            entry.insert(
                "match".into(),
                json!(format!("{} {}", py_str(row.get("civic_number")), py_str(row.get("std_street")))),
            );
        }
        let entry = Value::Object(entry);
        self.cache.insert(key, entry.clone());
        Some(public(&entry))
    }

    fn expired(&self, entry: &Value) -> bool {
        if truthy(entry.get("local_area")) {
            return false;
        }
        let checked = entry.get("checked").and_then(Value::as_str).unwrap_or("");
        match NaiveDate::parse_from_str(checked, "%Y-%m-%d") {
            Ok(d) => (self.today - d).num_days() > self.cfg.places_miss_ttl_days,
            Err(_) => true,
        }
    }

    fn exact(&mut self, numbers: &[String], streets: &[String]) -> Result<Option<Value>, LookupFailed> {
        let rows = self.query(&format!("{} and {}", any("std_street", streets), any("civic_number", numbers)))?;
        Ok(rows.into_iter().next())
    }

    /// The closest address on the same street, same side first.
    fn near(&mut self, number: &str, streets: &[String]) -> Result<Option<Value>, LookupFailed> {
        let n = pystr::int_of_digits(number).unwrap_or(0);
        let span: Vec<String> = ((n - NEAR_SPAN).max(1)..=n + NEAR_SPAN).map(|x| x.to_string()).collect();
        let rows: Vec<(i64, Value)> = self
            .query(&format!("{} and {}", any("std_street", streets), any("civic_number", &span)))?
            .into_iter()
            .filter_map(|r| {
                let s = py_str(Some(r.get("civic_number").unwrap_or(&json!(""))));
                pystr::int_of_digits(&s).map(|c| (c, r))
            })
            .collect();
        let mut best: Option<((bool, i64), Value)> = None;
        for (c, r) in rows {
            let k = (c % 2 != n % 2, (c - n).abs());
            if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                best = Some((k, r));
            }
        }
        Ok(best.map(|(_, r)| r))
    }

    fn query(&mut self, where_: &str) -> Result<Vec<Value>, LookupFailed> {
        if self.stopped() {
            return Err(LookupFailed);
        }
        self.lookups += 1;
        let url = format!(
            "{ADDRESSES_API}?{}",
            urlencode(&[
                ("where", where_),
                ("limit", "100"),
                ("select", "civic_number,std_street,geo_local_area,geo_point_2d")
            ])
        );
        let got = self
            .http
            .get_opts(&url, false, true, 20, 2)
            .map_err(|e| e.to_string())
            .and_then(|r| r.ok_or_else(|| "404".to_string()))
            .and_then(|r| r.json())
            .and_then(|v| match v {
                Value::Object(m) => Ok(m.get("results").cloned()),
                other => Err(format!("'{}' object has no attribute 'get'", py_type(&other))),
            });
        match got {
            Ok(results) => {
                self.failures = 0;
                Ok(if truthy(results.as_ref()) { results.unwrap().as_array().cloned().unwrap_or_default() } else { vec![] })
            }
            Err(e) => {
                self.failures += 1;
                warning!("places: lookup failed: {e}");
                Err(LookupFailed)
            }
        }
    }
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Array(_) => "list",
        Value::String(_) => "str",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::Bool(_) => "bool",
        Value::Null => "NoneType",
        Value::Object(_) => "dict",
    }
}

fn any(field: &str, values: &[String]) -> String {
    format!("({})", values.iter().map(|v| format!("{field}=\"{v}\"")).collect::<Vec<_>>().join(" or "))
}

fn public(entry: &Value) -> Value {
    let mut out = Map::new();
    for k in ["local_area", "lat", "lon", "match", "exact"] {
        if let Some(v) = entry.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// `open(errors="replace").read()`, optionally only the first `limit` chars.
fn read_replace(path: &Path, limit: Option<usize>) -> std::io::Result<String> {
    let raw = std::fs::read(path)?;
    let text = pyutil::universal_newlines(&String::from_utf8_lossy(&raw));
    Ok(match limit {
        Some(n) => text.chars().take(n).collect(),
        None => text,
    })
}

/// The agenda text and the opening of each attachment.
pub fn meeting_text(mdir: &Path, m: &Value, body_dir: &Path) -> std::io::Result<String> {
    let mut parts = Vec::new();
    let agenda = mdir.join("agenda.txt");
    if agenda.exists() {
        parts.push(read_replace(&agenda, None)?);
    }
    for att in m.get("attachments").and_then(Value::as_array).into_iter().flatten() {
        let rel = att.get("txt").filter(|v| truthy(Some(v))).map(|v| py_str(Some(v))).unwrap_or_default();
        let txt = body_dir.join(&rel);
        if !rel.is_empty() && txt.is_file() {
            parts.push(read_replace(&txt, Some(ATTACHMENT_CHARS))?);
        }
    }
    Ok(parts.join("\n"))
}

/// Write places.json for each upcoming meeting with an agenda.
pub fn tag_meetings(
    http: &mut dyn Http,
    body_dir: &Path,
    manifest: &Value,
    today: NaiveDate,
    data_dir: &Path,
    cfg: &Config,
    areas: &LocalAreas,
) -> anyhow::Result<usize> {
    let mut geo = Geocoder::new(http, data_dir.join("places_cache.json"), areas, today, cfg);
    let mut written = 0;
    let result = (|| -> anyhow::Result<()> {
        let meetings = manifest.get("meetings").and_then(Value::as_object).cloned().unwrap_or_default();
        let keys: BTreeSet<&String> = meetings.keys().collect();
        for key in keys {
            let m = &meetings[key];
            let date = NaiveDate::parse_from_str(m["date"].as_str().unwrap_or(""), "%Y-%m-%d")?;
            if date < today {
                continue;
            }
            let mdir = body_dir.join("meetings").join(key);
            if !mdir.join("agenda.txt").exists() {
                continue;
            }
            let mut places = BTreeMap::new();
            for a in find_addresses(&meeting_text(&mdir, m, body_dir)?) {
                if let Some(p) = geo.place(&a) {
                    places.insert(a, p);
                }
            }
            let places: Map<String, Value> = places.into_iter().collect();
            if write_sidecar(&mdir.join("places.json"), &Value::Object(places))? {
                written += 1;
            }
        }
        Ok(())
    })();
    geo.save()?;
    result?;
    if geo.stopped() {
        warning!(
            "places: stopped after {} lookups ({} failing); the next run continues",
            geo.lookups,
            geo.failures
        );
    }
    let name = body_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    info!("places: {name}: {written} sidecar(s) written, {} lookup(s)", geo.lookups);
    Ok(written)
}

/// Write places.json when its places changed. True when written.
pub fn write_sidecar(path: &Path, places: &Value) -> std::io::Result<bool> {
    if path.exists() {
        if let Ok(Value::Object(old)) =
            pyutil::read_text(path).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
        {
            if old.get("places").is_some_and(|o| py_eq(o, places)) {
                return Ok(false);
            }
        }
    }
    let body = json!({"source": SOURCE, "places": places});
    let tmp = path.with_extension("json.tmp");
    pyutil::write_text(&tmp, &(pyfmt::dumps(&body, 1, true) + "\n"))?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}
