//! Test doubles shared by the integration tests: a one-line PDF, a fake
//! fetcher that serves files by URL, and a replayer of recorded fixtures.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use vancouver_scrape::http::{Http, RequestError, Resp};

/// A one-page PDF that holds one line of text (tiny_pdf of the Python tests).
pub fn tiny_pdf(text: &str) -> Vec<u8> {
    let stream = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for off in offsets {
        out.extend(format!("{off:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
    out
}

/// Serves files by URL; any other URL is a 404.
#[derive(Default)]
pub struct FakeFetcher {
    pub files: HashMap<String, Vec<u8>>,
    pub got: Vec<String>,
    listing_ok: bool,
}

impl FakeFetcher {
    pub fn new(files: &[(&str, Vec<u8>)]) -> Self {
        FakeFetcher { files: files.iter().map(|(u, b)| (u.to_string(), b.clone())).collect(), got: vec![], listing_ok: true }
    }
}

impl Http for FakeFetcher {
    fn get_opts(&mut self, url: &str, _allow_404: bool, _light: bool, _t: u64, _r: u32) -> Result<Option<Resp>, RequestError> {
        self.got.push(url.to_string());
        Ok(self.files.get(url).map(|b| Resp::new(b.clone())))
    }
    fn post_form(&mut self, url: &str, _data: &[(&str, &str)]) -> Result<Resp, RequestError> {
        Err(RequestError(format!("HTTP Error 404: {url}")))
    }
    fn content_length(&mut self, _url: &str) -> Option<u64> {
        None
    }
    fn council_dir_listing_ok(&mut self) -> &mut bool {
        &mut self.listing_ok
    }
}

/// Decode one `application/x-www-form-urlencoded` value.
pub fn unquote_plus(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

/// The value of one query parameter of a URL.
pub fn query_param(url: &str, name: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| unquote_plus(v))
    })
}

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
}

/// Answers from fixtures/index.json, as replay_expect.py's Replayer does.
pub struct Replayer {
    entries: serde_json::Map<String, Value>,
    listing_ok: bool,
}

impl Replayer {
    pub fn load() -> (Replayer, Value) {
        let index: Value = serde_json::from_str(&std::fs::read_to_string(fixtures().join("index.json")).unwrap()).unwrap();
        let entries = index["entries"].as_object().unwrap().clone();
        (Replayer { entries, listing_ok: true }, index)
    }

    fn answer(&self, key: &str, url: &str, allow_404: bool) -> Result<Option<Resp>, RequestError> {
        let entry = self.entries.get(key).cloned().unwrap_or(serde_json::json!({"status": 404}));
        if let Some(e) = entry.get("error") {
            return Err(RequestError(e.as_str().unwrap().to_string()));
        }
        if entry["status"] == 404 {
            return if allow_404 { Ok(None) } else { Err(RequestError(format!("HTTP Error 404: {url}"))) };
        }
        let content_type = entry.get("content_type").and_then(Value::as_str).map(String::from);
        let content = if entry.get("stand_in_pdf").is_some() {
            stand_in_pdf(url)
        } else {
            std::fs::read(fixtures().join("bodies").join(entry["body"].as_str().unwrap())).unwrap()
        };
        Ok(Some(Resp { status: entry["status"].as_u64().unwrap() as u16, content, content_type }))
    }
}

/// record_fixtures.stand_in_pdf: a one-line PDF that names the file.
pub fn stand_in_pdf(url: &str) -> Vec<u8> {
    let name = url.split('?').next().unwrap().rsplit('/').next().unwrap();
    let text: String = name.chars().filter(|c| c.is_alphanumeric() || " .-_".contains(*c)).collect();
    tiny_pdf(&format!("Stand-in for {text}"))
}

/// Python's `json.dumps(data, sort_keys=True)` of a flat dict of strings.
fn sorted_form_json(data: &[(&str, &str)]) -> String {
    let mut pairs: Vec<&(&str, &str)> = data.iter().collect();
    pairs.sort();
    let m: serde_json::Map<String, Value> = pairs.iter().map(|(k, v)| (k.to_string(), Value::from(*v))).collect();
    vancouver_scrape::pyfmt::dumps_compact(&Value::Object(m))
}

impl Http for Replayer {
    fn get_opts(&mut self, url: &str, allow_404: bool, _light: bool, _t: u64, _r: u32) -> Result<Option<Resp>, RequestError> {
        self.answer(&format!("GET {url}"), url, allow_404)
    }
    fn post_form(&mut self, url: &str, data: &[(&str, &str)]) -> Result<Resp, RequestError> {
        let key = format!("POST {url} {}", sorted_form_json(data));
        self.answer(&key, url, false)?.ok_or_else(|| RequestError("404".into()))
    }
    fn content_length(&mut self, _url: &str) -> Option<u64> {
        None
    }
    fn council_dir_listing_ok(&mut self) -> &mut bool {
        &mut self.listing_ok
    }
}
