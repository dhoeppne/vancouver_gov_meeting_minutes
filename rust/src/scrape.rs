//! The body scrapers of scripts/scrape.py, ported line for line.
//!
//! The manifest stays a `serde_json::Value` with ordered maps, so unknown
//! keys survive and every key keeps the position Python gives it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, Context as _, Result};
use chrono::{Datelike, Duration, NaiveDate};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::html::{html_to_text, Soup};
use crate::http::Http;
use crate::places::{self, LocalAreas, PYWS};
use crate::pyutil::{self, read_text, truthy, urljoin, write_text};
use crate::{pdftext, pyfmt, pystr};

pub const BODIES: [&str; 5] = ["council", "parkboard", "vsb", "metro", "translink"];

pub fn body_dir_name(body: &str) -> &'static str {
    match body {
        "council" => "vancouver_city_council",
        "parkboard" => "vancouver_park_board",
        "vsb" => "vancouver_school_board",
        "metro" => "metro_vancouver_board",
        _ => "translink_mayors_council",
    }
}

pub const DEFAULT_DATA_DIR: &str = "/mnt/hyperion_share_fast/vancouver_meeting_reports";

const COUNCIL_BASE: &str = "https://council.vancouver.ca";
const COUNCIL_RSS: &str = "https://covapp.vancouver.ca/councilMeetingPublic/rss.aspx?ChangedInLastXDays=";
/// Labels for the date-probe fallback, in scrape.py's order.
pub const COUNCIL_TYPES: [(&str, &str); 7] = [
    ("regu", "Regular Council"),
    ("pspc", "Standing Committee on Policy and Strategic Priorities"),
    ("cfsc", "Standing Committee on City Finance and Services"),
    ("phea", "Public Hearing"),
    ("spec", "Special Council"),
    ("blhe", "Special Council (Business Licence Hearing)"),
    ("inau", "Inaugural Council"),
];
const COUNCIL_BYLAW_URLS: [&str; 4] = [
    "https://bylaws.vancouver.ca/consolidated/{n}.pdf",
    "https://bylaws.vancouver.ca/{n}c.PDF",
    "https://bylaws.vancouver.ca/{n}c.pdf",
    "https://bylaws.vancouver.ca/{n}.pdf",
];
const PARKBOARD_BASE: &str = "https://parkboardmeetings.vancouver.ca";
const PARK_CONSOLIDATED_BYLAWS: &str = "https://parkboardmeetings.vancouver.ca/files/BYLAW-ALLParkBylaws-2024.pdf";
const PARK_ATTACHMENT_PREFIXES: [&str; 6] = ["REPORT", "DECISION", "MOTION", "MEMO", "HIGHLIGHTS", "PRESENTATION"];
const METRO_BASE: &str = "https://metrovancouver.org/boards/GVRD";
const TRANSLINK_PAGE: &str =
    "https://www.translink.ca/about-us/about-translink/mayors-council-on-regional-transportation";
const VSB_BASE: &str = "https://www.vsb.bc.ca";
const VSB_API_FALLBACK: &str = "https://cicmsapi.azurewebsites.net/vsb";

fn vsb_listing_page() -> String {
    format!("{VSB_BASE}/meeting-agendas-and-minutes")
}

fn vsb_policy_page() -> String {
    format!("{VSB_BASE}/board-policies-and-bylaws")
}

/// The month table of scrape.py.
pub fn month(name: &str) -> Option<u32> {
    Some(match name {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" => 8,
        "sep" | "sept" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    })
}

/// A regex with Python's `\s` (scrape.py's patterns are written with `\s`).
fn re(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\s", PYWS)).unwrap()
}

macro_rules! regex {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| re($pat))
        }
    };
}

regex!(council_link_re, r"(?i)([a-z]{3,5})(\d{8})ag\.(?:htm|pdf)");
regex!(council_probe_re, r"(?i)(regu|pspc|cfsc|phea|spec|blhe)(\d{8})ag\.(?:htm|pdf)");
regex!(bylaw_num_re, r"[Bb]y-?law\s+No\.?\s*(\d{3,5})");
regex!(council_skip_doc_re, r"^[a-z]{3,5}\d{8}(?:ag|min)\.pdf\n?\z");
regex!(council_direct_bylaw_re, r"(?i)(\d{3,5})[a-zA-Z]*\.pdf");
regex!(rss_stamp_re, r"\s*\([^()]*\b\d{4}\b[^()]*\)\s*\n?\z");
regex!(park_doc_date_re, r"(\d{8})");
regex!(park_revised_re, r"REVISED(?:[_-]?(\d+))?");
regex!(park_folder_re, r"(\d{8})/index\.htm\n?\z");
regex!(translink_date_re, r"Date:\s*([A-Za-z]+)\.?\s+(\d{1,2}),\s*(\d{4})");
regex!(translink_head_re, r"DRAFT\s+PUBLIC\s+MEETING\s+MINUTES");
regex!(translink_held_re, r"(?s)Minutes of the Public Meeting of the Mayors.{0,160}?held\s+([A-Za-z]+)\.?\s+(\d{1,2}),\s*(\d{4})");
regex!(translink_adjourned_re, r"was\s+adjourned");
regex!(vsb_tree_re, r"(?s)<!--(\[\{.*?\}\])-->");
regex!(vsb_api_re, r"_ci\.api\s*=\s*'([^']+)'");
regex!(
    vsb_name_re,
    r"(?i)^((?:Special\s+)?(?:Open\s+)?(?:Special\s+)?(?:Public\s+Delegation\s+)?Board)\s+(?:Meeting\s+)?(Agenda|Minutes)\s+(\d{4})\s+([A-Za-z]{3,4})\s+(\d{1,2})"
);
regex!(vsb_policy_file_re, r"(?i)/\d{2}-policy[-_]?(\d{1,2})[-_]([a-z0-9_-]+)\.[0-9a-f]+\.pdf");
regex!(vsb_policy_ref_re, r"(?i)\bPolicy\s+(\d{1,2})\b");
regex!(year_pair_re, r"^(\d{4})-(\d{4})\z");

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct Counters {
    pub new_meetings: u32,
    pub new_minutes: u32,
}

/// What every body function needs: the network, the data dir and options.
pub struct Ctx<'a> {
    pub http: &'a mut dyn Http,
    pub data_dir: PathBuf,
    pub cfg: Config,
    pub dry_run: bool,
    pub window_start: Option<NaiveDate>,
    pub areas: &'a LocalAreas,
}

fn rsplit_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn parse_iso(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").with_context(|| format!("Invalid isoformat string: {s:?}"))
}

fn system_today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

fn obj(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = Value::Object(Map::new());
    }
    v.as_object_mut().unwrap()
}

fn sget<'v>(m: &'v Map<String, Value>, k: &str) -> &'v str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

/// `(m.get(field) or {}).get("url")`.
fn held_url(m: &Map<String, Value>, field: &str) -> Option<Value> {
    m.get(field).filter(|v| truthy(Some(v))).and_then(|v| v.get("url")).cloned()
}

// ---------------------------------------------------------------------------
// Downloads and text
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub enum Dl {
    Present,
    Failed,
    Oversize,
}

pub fn download_file(ctx: &mut Ctx, url: &str, dest: &Path, expect_pdf: bool) -> Result<Dl> {
    if dest.exists() {
        return Ok(Dl::Present);
    }
    let max = ctx.cfg.max_download_bytes;
    if let Some(size) = ctx.http.content_length(url) {
        if size > max {
            warning!("oversized ({} MB), skipping: {url}", size / 1_048_576);
            return Ok(Dl::Oversize);
        }
    }
    let resp = match ctx.http.get(url, true) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(Dl::Failed),
        Err(e) => {
            warning!("download failed {url}: {e}");
            return Ok(Dl::Failed);
        }
    };
    if resp.content.len() as u64 > max {
        warning!("oversized body, skipping: {url}");
        return Ok(Dl::Oversize);
    }
    if expect_pdf && !resp.content.starts_with(b"%PDF-") {
        warning!("not a PDF (skipping): {url}");
        return Ok(Dl::Failed);
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    let tmp = pyutil::part_path(dest);
    std::fs::write(&tmp, &resp.content)?;
    std::fs::rename(&tmp, dest)?;
    let rel = dest.strip_prefix(&ctx.data_dir).unwrap_or(dest);
    info!("downloaded {}", rel.display());
    Ok(Dl::Present)
}

/// Extract text into a sidecar .txt; returns "ok" or "poor_or_scanned".
pub fn extract_pdf_text(pdf_path: &Path, txt_path: &Path) -> Result<&'static str> {
    if txt_path.exists() {
        return Ok("ok");
    }
    let name = pdf_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let extracted = std::fs::read(pdf_path).map_err(|e| e.to_string()).and_then(|d| pdftext::extract_text(&d));
    let (text, pages) = match extracted {
        Ok(x) => x,
        Err(e) => {
            warning!("text extraction failed for {name}: {e}");
            return Ok("poor_or_scanned");
        }
    };
    write_text(txt_path, &text)?;
    if pages > 1 && pystr::len(pystr::strip(&text)) < 200 {
        return Ok("poor_or_scanned");
    }
    Ok("ok")
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

pub fn load_manifest(body_dir: &Path, body_name: &str) -> Result<Value> {
    let path = body_dir.join("manifest.json");
    if path.exists() {
        return Ok(serde_json::from_str(&read_text(&path)?)?);
    }
    Ok(json!({
        "body": body_name,
        "schema_version": 1,
        "last_run": null,
        "backfill_complete": false,
        "probed_empty": {},
        "meetings": {},
    }))
}

pub fn save_manifest(body_dir: &Path, manifest: &mut Value) -> Result<()> {
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string();
    obj(manifest).insert("last_run".into(), json!(now));
    let path = body_dir.join("manifest.json");
    let tmp = path.with_extension("json.tmp");
    write_text(&tmp, &(pyfmt::dumps(manifest, 2, false) + "\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn meetings(manifest: &mut Value) -> &mut Map<String, Value> {
    obj(obj(manifest).entry("meetings").or_insert(json!({})))
}

fn probed_empty(manifest: &mut Value) -> &mut Map<String, Value> {
    obj(obj(manifest).entry("probed_empty").or_insert(json!({})))
}

fn sorted_keys(manifest: &mut Value) -> Vec<String> {
    let mut k: Vec<String> = meetings(manifest).keys().cloned().collect();
    k.sort();
    k
}

#[allow(clippy::too_many_arguments)]
fn meeting_entry<'m>(
    manifest: &'m mut Value,
    key: &str,
    date_iso: &str,
    mtype: &str,
    label: &str,
    source_url: &str,
    today: NaiveDate,
    counters: &mut Counters,
) -> &'m mut Map<String, Value> {
    let ms = meetings(manifest);
    if !ms.contains_key(key) {
        ms.insert(
            key.to_string(),
            json!({
                "date": date_iso,
                "type": mtype,
                "type_label": label,
                "status": "discovered",
                "source_url": source_url,
                "agenda": null,
                "minutes": null,
                "attachments": [],
                "bylaws": [],
                "first_seen": iso(today),
                "last_checked": iso(today),
            }),
        );
        counters.new_meetings += 1;
        info!("discovered meeting {key}");
    }
    obj(ms.get_mut(key).unwrap())
}

fn scrape_window(ctx: &Ctx, manifest: &Value, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let start = if let Some(s) = ctx.window_start {
        s
    } else if !truthy(manifest.get("backfill_complete")) {
        ctx.cfg.backfill_start
    } else {
        today - Duration::days(ctx.cfg.lookback_days)
    };
    (start, today + Duration::days(ctx.cfg.lookahead_days))
}

fn update_status(cfg: &Config, m: &mut Map<String, Value>, mdir: &Path, today: NaiveDate) -> Result<()> {
    m.insert("last_checked".into(), json!(iso(today)));
    let date = parse_iso(sget(m, "date"))?;
    if mdir.join("minutes.txt").exists() {
        m.insert("status".into(), json!("complete"));
    } else if (today - date).num_days() > cfg.stale_after_days {
        m.insert("status".into(), json!("stale"));
    } else if truthy(m.get("agenda")) {
        m.insert("status".into(), json!("agenda_only"));
    }
    Ok(())
}

fn should_check_minutes(cfg: &Config, m: &Map<String, Value>, today: NaiveDate) -> Result<bool> {
    let date = parse_iso(sget(m, "date"))?;
    Ok((today - date).num_days() <= cfg.give_up_after_days)
}

fn status_is(m: &Map<String, Value>, states: &[&str]) -> bool {
    m.get("status").and_then(Value::as_str).is_some_and(|s| states.contains(&s))
}

// ---------------------------------------------------------------------------
// Bylaw resolution (shared)
// ---------------------------------------------------------------------------

fn load_unresolved(body_dir: &Path) -> Result<Map<String, Value>> {
    let path = body_dir.join("bylaws").join("_unresolved.json");
    if path.exists() {
        if let Value::Object(m) = serde_json::from_str(&read_text(&path)?)? {
            return Ok(m);
        }
        return Err(anyhow!("_unresolved.json is not an object"));
    }
    Ok(Map::new())
}

fn save_unresolved(body_dir: &Path, unresolved: &Map<String, Value>) -> Result<()> {
    let path = body_dir.join("bylaws").join("_unresolved.json");
    std::fs::create_dir_all(path.parent().unwrap())?;
    write_text(&path, &(pyfmt::dumps(&Value::Object(unresolved.clone()), 2, false) + "\n"))?;
    Ok(())
}

fn resolve_council_bylaw(
    ctx: &mut Ctx,
    body_dir: &Path,
    number: &str,
    unresolved: &mut Map<String, Value>,
    direct_url: Option<&str>,
    cited_by: &str,
) -> Result<bool> {
    let pdf_path = body_dir.join("bylaws").join(format!("{number}.pdf"));
    let txt_path = body_dir.join("bylaws").join(format!("{number}.txt"));
    if pdf_path.exists() {
        if !txt_path.exists() {
            extract_pdf_text(&pdf_path, &txt_path)?;
        }
        return Ok(true);
    }
    let mut entry = unresolved.get(number).cloned().unwrap_or(json!({"attempts": 0, "cited_by": []}));
    let e = obj(&mut entry);
    if !cited_by.is_empty() {
        let list = e.get_mut("cited_by").and_then(Value::as_array_mut).ok_or_else(|| anyhow!("KeyError: 'cited_by'"))?;
        if !list.iter().any(|v| v.as_str() == Some(cited_by)) {
            list.push(json!(cited_by));
        }
    }
    let attempts = e.get("attempts").and_then(Value::as_i64).ok_or_else(|| anyhow!("KeyError: 'attempts'"))?;
    if attempts >= ctx.cfg.max_bylaw_attempts || truthy(e.get("oversize")) {
        unresolved.insert(number.into(), entry);
        return Ok(false);
    }
    let mut candidates: Vec<String> = direct_url.filter(|u| !u.is_empty()).map(String::from).into_iter().collect();
    candidates.extend(COUNCIL_BYLAW_URLS.iter().map(|u| u.replace("{n}", number)));
    for url in &candidates {
        match download_file(ctx, url, &pdf_path, true)? {
            Dl::Present => {
                extract_pdf_text(&pdf_path, &txt_path)?;
                unresolved.shift_remove(number);
                return Ok(true);
            }
            Dl::Oversize => {
                let e = obj(&mut entry);
                e.insert("oversize".into(), json!(true));
                e.insert("url".into(), json!(url));
                e.insert("last_attempt".into(), json!(iso(system_today())));
                unresolved.insert(number.into(), entry);
                info!("bylaw {number} recorded as oversized reference");
                return Ok(false);
            }
            Dl::Failed => {}
        }
    }
    let e = obj(&mut entry);
    e.insert("attempts".into(), json!(attempts + 1));
    e.insert("last_attempt".into(), json!(iso(system_today())));
    unresolved.insert(number.into(), entry);
    warning!("unresolved bylaw {number} (attempt {})", attempts + 1);
    Ok(false)
}

fn record_bylaw(
    m: &mut Map<String, Value>,
    reference: &str,
    number: Option<&str>,
    pdf_rel: Option<String>,
    txt_rel: Option<String>,
    resolved: bool,
) {
    let list = m.entry("bylaws").or_insert(json!([]));
    let Some(list) = list.as_array_mut() else { return };
    let number_v = number.map(|n| json!(n)).unwrap_or(Value::Null);
    for b in list.iter_mut() {
        let Some(b) = b.as_object_mut() else { continue };
        let same_number = b.get("number").unwrap_or(&Value::Null) == &number_v;
        let same_ref = b.get("ref").and_then(Value::as_str) == Some(reference);
        if same_number || same_ref {
            b.insert("pdf".into(), json!(pdf_rel));
            b.insert("txt".into(), json!(txt_rel));
            b.insert("resolved".into(), json!(resolved));
            return;
        }
    }
    list.push(json!({"ref": reference, "number": number, "pdf": pdf_rel, "txt": txt_rel, "resolved": resolved}));
}

fn meeting_texts(mdir: &Path) -> Result<String> {
    let mut chunks = Vec::new();
    for txt in pyutil::rglob_txt(mdir) {
        match read_text(&txt) {
            Ok(t) => chunks.push(t),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return Err(anyhow!("UnicodeDecodeError in {}: {e}", txt.display()))
            }
            Err(_) => {}
        }
    }
    Ok(chunks.join("\n"))
}

fn findall(re: &Regex, text: &str) -> BTreeSet<String> {
    re.captures_iter(text).map(|c| c[1].to_string()).collect()
}

fn council_bylaw_numbers_record(
    ctx: &mut Ctx,
    body_dir: &Path,
    key: &str,
    m: &mut Map<String, Value>,
    unresolved: &mut Map<String, Value>,
    numbers: BTreeSet<String>,
    direct: &BTreeMap<String, String>,
) -> Result<()> {
    for n in numbers {
        let resolved = resolve_council_bylaw(ctx, body_dir, &n, unresolved, direct.get(&n).map(String::as_str), key)?;
        record_bylaw(
            m,
            &format!("By-law No. {n}"),
            Some(&n),
            resolved.then(|| format!("bylaws/{n}.pdf")),
            resolved.then(|| format!("bylaws/{n}.txt")),
            resolved,
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// City Council
// ---------------------------------------------------------------------------

fn probe_council_date(ctx: &mut Ctx, dstr: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    if *ctx.http.council_dir_listing_ok() {
        let resp = match ctx.http.get_opts(&format!("{COUNCIL_BASE}/{dstr}/"), true, true, 30, 3) {
            Ok(r) => r,
            Err(_) => {
                *ctx.http.council_dir_listing_ok() = false;
                None
            }
        };
        if let Some(resp) = resp {
            for c in council_probe_re().captures_iter(&resp.text()) {
                if &c[2] == dstr {
                    found.insert(c[1].to_lowercase());
                }
            }
            if !found.is_empty() {
                return found;
            }
        }
    }
    for (code, _) in COUNCIL_TYPES {
        let url = format!("{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm");
        let Ok(resp) = ctx.http.get_opts(&url, true, true, 30, 3) else { continue };
        if let Some(resp) = resp {
            let head: Vec<u8> = resp.content.iter().take(2000).map(|b| b.to_ascii_lowercase()).collect();
            if head.windows(5).any(|w| w == b"<html") {
                found.insert(code.to_string());
            }
        }
    }
    found
}

fn council_download_docs(
    ctx: &mut Ctx,
    body_dir: &Path,
    key: &str,
    m: &mut Map<String, Value>,
    today: NaiveDate,
    counters: &mut Counters,
) -> Result<()> {
    let date = sget(m, "date").to_string();
    let dstr = date.replace('-', "");
    let code = sget(m, "type").to_string();
    let mdir = body_dir.join("meetings").join(key);
    std::fs::create_dir_all(&mdir)?;

    let htm_path = mdir.join("agenda.htm");
    let pdf_path = mdir.join("agenda.pdf");
    let txt_path = mdir.join("agenda.txt");
    let page = format!("{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm");
    let upcoming = parse_iso(&date)? >= today;
    if upcoming || !htm_path.exists() {
        match ctx.http.get(&page, true) {
            Ok(Some(resp)) => council_store_agenda(key, &resp.text(), &htm_path, &pdf_path, &txt_path)?,
            Ok(None) => {}
            Err(e) => warning!("agenda fetch failed for {key}: {e}"),
        }
    }
    for url in [
        format!("{COUNCIL_BASE}/{dstr}/documents/{code}{dstr}ag.pdf"),
        format!("{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.pdf"),
    ] {
        if download_file(ctx, &url, &pdf_path, true)? == Dl::Present {
            break;
        }
    }
    if !txt_path.exists() {
        if htm_path.exists() {
            write_text(&txt_path, &html_to_text(&read_text(&htm_path)?))?;
        } else if pdf_path.exists() {
            extract_pdf_text(&pdf_path, &txt_path)?;
        }
    }
    if txt_path.exists() {
        m.insert(
            "agenda".into(),
            json!({
                "url": page,
                "pdf": pdf_path.exists().then(|| format!("meetings/{key}/agenda.pdf")),
                "txt": format!("meetings/{key}/agenda.txt"),
            }),
        );
    }
    council_attachments(ctx, key, m, &mdir, &dstr, &code)?;

    let min_path = mdir.join("minutes.pdf");
    let min_url = format!("{COUNCIL_BASE}/{dstr}/documents/{code}{dstr}min.pdf");
    if !min_path.exists()
        && should_check_minutes(&ctx.cfg, m, today)?
        && download_file(ctx, &min_url, &min_path, true)? == Dl::Present
    {
        counters.new_minutes += 1;
    }
    if min_path.exists() {
        let quality = extract_pdf_text(&min_path, &mdir.join("minutes.txt"))?;
        m.insert("minutes".into(), minutes_entry(&json!(min_url), key, quality));
    } else if !truthy(m.get("minutes")) {
        m.insert("minutes".into(), json!({"url": min_url, "published": false}));
    }
    Ok(())
}

fn minutes_entry(url: &Value, key: &str, quality: &str) -> Value {
    json!({
        "url": url,
        "published": true,
        "pdf": format!("meetings/{key}/minutes.pdf"),
        "txt": format!("meetings/{key}/minutes.txt"),
        "text_quality": quality,
    })
}

/// Write a fetched agenda page, and drop the stale PDF and text on change.
/// The text, not the HTML, decides: Cloudflare rewrites e-mail links.
pub fn council_store_agenda(key: &str, html: &str, htm_path: &Path, pdf_path: &Path, txt_path: &Path) -> Result<()> {
    let text = html_to_text(html);
    if htm_path.exists() && txt_path.exists() {
        if read_text(txt_path)? == text {
            return Ok(());
        }
        info!("council {key}: the agenda changed; replacing it");
        pyutil::unlink_missing_ok(pdf_path)?;
    }
    write_text(htm_path, html)?;
    write_text(txt_path, &text)?;
    Ok(())
}

/// Download the reports, memos and motions the agenda page links.
fn council_attachments(ctx: &mut Ctx, key: &str, m: &mut Map<String, Value>, mdir: &Path, dstr: &str, code: &str) -> Result<()> {
    let htm_path = mdir.join("agenda.htm");
    if !htm_path.exists() {
        return Ok(());
    }
    let page = format!("{COUNCIL_BASE}/{dstr}/{code}{dstr}ag.htm");
    let prefix = format!("{COUNCIL_BASE}/{dstr}/documents/");
    let soup = Soup::parse(&read_text(&htm_path)?);
    let mut seen = BTreeSet::new();
    for a in soup.find_all_with(0, "a", "href") {
        let joined = urljoin(&page, soup.attr(a, "href").unwrap());
        let url = joined.split('#').next().unwrap().to_string();
        let name = rsplit_name(&url).to_string();
        if !url.starts_with(&prefix) || !name.to_lowercase().ends_with(".pdf") {
            continue;
        }
        let lower = name.to_lowercase();
        if seen.contains(&lower) || council_skip_doc_re().is_match(&lower) {
            continue;
        }
        seen.insert(lower);
        parkboard_attach(ctx, mdir, key, m, &url)?;
    }
    Ok(())
}

fn council_bylaws(ctx: &mut Ctx, body_dir: &Path, key: &str, m: &mut Map<String, Value>, unresolved: &mut Map<String, Value>) -> Result<()> {
    let mdir = body_dir.join("meetings").join(key);
    let mut direct: BTreeMap<String, String> = BTreeMap::new();
    let htm_path = mdir.join("agenda.htm");
    if htm_path.exists() {
        let soup = Soup::parse(&read_text(&htm_path)?);
        for a in soup.find_all_with(0, "a", "href") {
            let href = soup.attr(a, "href").unwrap();
            if !href.contains("bylaws.vancouver.ca") {
                continue;
            }
            if let Some(c) = council_direct_bylaw_re().captures(href) {
                direct.insert(c[1].to_string(), href.to_string());
            }
        }
    }
    let mut numbers = findall(bylaw_num_re(), &meeting_texts(&mdir)?);
    numbers.extend(direct.keys().cloned());
    council_bylaw_numbers_record(ctx, body_dir, key, m, unresolved, numbers, &direct)
}

/// Discover council meetings from the official RSS feed: key -> (iso, code, label).
fn discover_council_rss(
    ctx: &mut Ctx,
    start: NaiveDate,
    end: NaiveDate,
    today: NaiveDate,
) -> Option<BTreeMap<String, (String, String, String)>> {
    let days = ((today - start).num_days() + 2).clamp(7, 120);
    let resp = match ctx.http.get_opts(&format!("{COUNCIL_RSS}{days}"), true, false, 45, 2) {
        Ok(Some(r)) => r,
        Ok(None) => return None,
        Err(e) => {
            warning!("council RSS fetch failed: {e}");
            return None;
        }
    };
    let xml = match decode_xml(&resp.content) {
        Ok(x) => x,
        Err(e) => {
            warning!("council RSS parse failed: {e}");
            return None;
        }
    };
    let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    let doc = match roxmltree::Document::parse_with_options(&xml, opts) {
        Ok(d) => d,
        Err(e) => {
            warning!("council RSS parse failed: {e}");
            return None;
        }
    };
    let findtext = |item: roxmltree::Node, tag: &str| -> String {
        item.children()
            .find(|c| c.is_element() && c.tag_name().name() == tag && c.tag_name().namespace().is_none())
            .map(|c| c.first_child().filter(|t| t.is_text()).and_then(|t| t.text()).unwrap_or("").to_string())
            .unwrap_or_default()
    };
    let mut found = BTreeMap::new();
    for item in doc.root_element().descendants() {
        if !(item.is_element() && item.tag_name().name() == "item" && item.tag_name().namespace().is_none()) {
            continue;
        }
        let title = pystr::strip(&findtext(item, "title")).to_string();
        let link = pystr::strip(&findtext(item, "link")).to_string();
        if title.to_uppercase().contains("CANCELLED") {
            continue;
        }
        let Some(c) = council_link_re().captures(&link) else { continue };
        let (code, dstr) = (c[1].to_lowercase(), c[2].to_string());
        if code == "icre" {
            continue;
        }
        let Some(date) = pyutil::strptime_ymd(&dstr) else { continue };
        if !(start <= date && date <= end) {
            continue;
        }
        let d = iso(date);
        let stripped = rss_stamp_re().replace(&title, "").into_owned();
        let label = if stripped.is_empty() {
            COUNCIL_TYPES.iter().find(|(k, _)| *k == code).map(|(_, v)| v.to_string()).unwrap_or("Council".into())
        } else {
            stripped
        };
        found.entry(format!("{d}_{code}")).or_insert((d, code, label));
    }
    Some(found)
}

/// Bytes to text as expat reads them: the declared encoding, else UTF-8.
fn decode_xml(b: &[u8]) -> Result<String> {
    let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
    let head = String::from_utf8_lossy(&b[..b.len().min(200)]).to_string();
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"^<\?xml[^>]*encoding\s*=\s*["']([A-Za-z0-9._-]+)["']"#).unwrap());
    let enc = re.captures(&head).map(|c| c[1].to_ascii_lowercase()).unwrap_or("utf-8".into());
    if enc == "utf-8" || enc == "utf8" {
        return Ok(String::from_utf8(b.to_vec())?);
    }
    let e = encoding_rs::Encoding::for_label(enc.as_bytes()).ok_or_else(|| anyhow!("unknown encoding: {enc}"))?;
    let (s, _, bad) = e.decode(b);
    if bad {
        return Err(anyhow!("not well-formed (invalid token)"));
    }
    // roxmltree reads the declaration; it must not contradict the text.
    Ok(s.replacen(&format!("encoding=\"{}\"", &re.captures(&head).unwrap()[1]), "encoding=\"UTF-8\"", 1)
        .replacen(&format!("encoding='{}'", &re.captures(&head).unwrap()[1]), "encoding='UTF-8'", 1))
}

pub fn process_council(ctx: &mut Ctx, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    let mut manifest = load_manifest(body_dir, "vancouver_city_council")?;
    let mut counters = Counters::default();
    let (start, end) = scrape_window(ctx, &manifest, today);
    info!("council: window {start}..{end}");

    if let Some(rss) = discover_council_rss(ctx, start, end, today) {
        info!("council: RSS listed {} meeting(s) in window", rss.len());
        if ctx.dry_run {
            for (key, (_, _, label)) in &rss {
                info!("dry-run: {key} ({label})");
            }
            return Ok(counters);
        }
        for (key, (d, code, label)) in &rss {
            let dstr = d.replace('-', "");
            meeting_entry(&mut manifest, key, d, code, label, &format!("{COUNCIL_BASE}/{dstr}/"), today, &mut counters);
        }
    } else {
        warning!("council: RSS unavailable; falling back to date probing");
        let mut date = start;
        while date <= end {
            let d = iso(date);
            let dstr = date.format("%Y%m%d").to_string();
            let known = meetings(&mut manifest).values().any(|m| m.get("date").and_then(Value::as_str) == Some(&d));
            let was_empty = probed_empty(&mut manifest).contains_key(&d);
            let final_empty = was_empty && (today - date).num_days() > ctx.cfg.empty_probe_final_days;
            if !known && !final_empty {
                let types = probe_council_date(ctx, &dstr);
                if ctx.dry_run {
                    if !types.is_empty() {
                        info!("dry-run: {d} -> {:?}", types.iter().collect::<Vec<_>>());
                    }
                } else if !types.is_empty() {
                    probed_empty(&mut manifest).shift_remove(&d);
                    for code in &types {
                        let label = COUNCIL_TYPES.iter().find(|(k, _)| k == code).map(|(_, v)| *v).unwrap_or("Council");
                        meeting_entry(
                            &mut manifest,
                            &format!("{d}_{code}"),
                            &d,
                            code,
                            label,
                            &format!("{COUNCIL_BASE}/{dstr}/"),
                            today,
                            &mut counters,
                        );
                    }
                } else {
                    probed_empty(&mut manifest).insert(d.clone(), json!(iso(today)));
                }
            }
            date += Duration::days(1);
        }
        if ctx.dry_run {
            return Ok(counters);
        }
        prune_probed_empty(&mut manifest, today);
    }

    let mut unresolved = load_unresolved(body_dir)?;
    for key in sorted_keys(&mut manifest) {
        let mut m = meetings(&mut manifest)[&key].as_object().cloned().unwrap_or_default();
        if !status_is(&m, &["complete", "stale"]) {
            council_download_docs(ctx, body_dir, &key, &mut m, today, &mut counters)?;
            council_bylaws(ctx, body_dir, &key, &mut m, &mut unresolved)?;
            update_status(&ctx.cfg, &mut m, &body_dir.join("meetings").join(&key), today)?;
            meetings(&mut manifest).insert(key, Value::Object(m));
        }
    }
    save_unresolved(body_dir, &unresolved)?;
    obj(&mut manifest).insert("backfill_complete".into(), json!(true));
    save_manifest(body_dir, &mut manifest)?;
    tag_places(ctx, body_dir, &manifest, today);
    Ok(counters)
}

fn prune_probed_empty(manifest: &mut Value, today: NaiveDate) {
    let cutoff = iso(today - Duration::days(90));
    let kept: Map<String, Value> =
        probed_empty(manifest).iter().filter(|(d, _)| d.as_str() >= cutoff.as_str()).map(|(k, v)| (k.clone(), v.clone())).collect();
    obj(manifest).insert("probed_empty".into(), Value::Object(kept));
}

fn tag_places(ctx: &mut Ctx, body_dir: &Path, manifest: &Value, today: NaiveDate) {
    if let Err(e) = places::tag_meetings(ctx.http, body_dir, manifest, today, &ctx.data_dir, &ctx.cfg, ctx.areas) {
        let name = body_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        error!("places: tagging failed for {name}\n{e:?}");
    }
}

// ---------------------------------------------------------------------------
// Park Board
// ---------------------------------------------------------------------------

pub fn parkboard_classify(name: &str) -> &'static str {
    let upper = name.to_uppercase();
    if upper.starts_with("AGENDA") {
        "agenda"
    } else if upper.starts_with("MINUTES") {
        "minutes"
    } else if PARK_ATTACHMENT_PREFIXES.iter().any(|p| upper.starts_with(p)) {
        "attachment"
    } else if upper.starts_with("BYLAW") {
        "bylaw"
    } else {
        "other"
    }
}

pub fn parkboard_slug(link_text: &str) -> &'static str {
    let text = link_text.to_lowercase();
    if text.contains("committee") {
        "committee"
    } else if text.contains("special") {
        "special"
    } else {
        "regular"
    }
}

pub fn process_parkboard(ctx: &mut Ctx, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    let mut manifest = load_manifest(body_dir, "vancouver_park_board")?;
    let mut counters = Counters::default();
    let (start, end) = scrape_window(ctx, &manifest, today);
    info!("parkboard: window {start}..{end}");

    for year in start.year()..=end.year() {
        let index_url = format!("{PARKBOARD_BASE}/{year}/index.htm");
        let Some(resp) = ctx.http.get(&index_url, true)? else { continue };
        let soup = Soup::parse(&resp.text());
        for a in soup.find_all_with(0, "a", "href") {
            let href = soup.attr(a, "href").unwrap();
            let Some(c) = park_folder_re().captures(href) else { continue };
            let Some(date) = pyutil::strptime_ymd(&c[1]) else { continue };
            if !(start <= date && date <= end) {
                continue;
            }
            let slug = parkboard_slug(&soup.get_text(a, " ", true));
            let key = format!("{}_{slug}", iso(date));
            if ctx.dry_run {
                info!("dry-run: parkboard {key}");
                continue;
            }
            meeting_entry(
                &mut manifest,
                &key,
                &iso(date),
                slug,
                &format!("Park Board ({})", pyutil::title(slug)),
                &urljoin(&index_url, href),
                today,
                &mut counters,
            );
        }
    }
    if ctx.dry_run {
        return Ok(counters);
    }

    let consolidated = body_dir.join("bylaws").join("all-park-bylaws-2024.pdf");
    if download_file(ctx, PARK_CONSOLIDATED_BYLAWS, &consolidated, true)? == Dl::Present {
        extract_pdf_text(&consolidated, &pyutil::with_suffix(&consolidated, ".txt"))?;
    }
    let mut unresolved = load_unresolved(body_dir)?;

    // Read the folder of every meeting in the window, and of every meeting
    // not done yet. Minutes match meetings by the date in their file name.
    let mut folders: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for key in sorted_keys(&mut manifest) {
        let m = meetings(&mut manifest)[&key].as_object().cloned().unwrap_or_default();
        let in_window = parse_iso(sget(&m, "date"))? >= start;
        if !in_window && status_is(&m, &["complete", "stale"]) {
            continue;
        }
        let source = sget(&m, "source_url").to_string();
        let resp = match ctx.http.get(&source, true) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                warning!("parkboard folder fetch failed {key}: {e}");
                continue;
            }
        };
        let soup = Soup::parse(&resp.text());
        let urls = soup
            .find_all_with(0, "a", "href")
            .into_iter()
            .map(|a| soup.attr(a, "href").unwrap())
            .filter(|h| h.to_lowercase().ends_with(".pdf"))
            .map(|h| urljoin(&source, h))
            .collect();
        folders.insert(key, urls);
    }
    let mut minutes_by_date: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for urls in folders.values() {
        for url in urls {
            let name = rsplit_name(url);
            let when = parkboard_doc_date(name);
            if parkboard_classify(name) != "minutes" || when.is_none() {
                continue;
            }
            let found = minutes_by_date.entry(when.unwrap()).or_default();
            if !found.iter().any(|u| rsplit_name(u).to_lowercase() == name.to_lowercase()) {
                found.push(url.clone());
            }
        }
    }

    for key in sorted_keys(&mut manifest) {
        let mut m = meetings(&mut manifest)[&key].as_object().cloned().unwrap_or_default();
        let mdir = body_dir.join("meetings").join(&key);
        let own = minutes_by_date.get(&sget(&m, "date").replace('-', "")).cloned().unwrap_or_default();
        let committee_meeting = m.get("type").and_then(Value::as_str) == Some("committee");
        let best = parkboard_best_minutes(&own, committee_meeting);
        let mut repaired = parkboard_drop_wrong_minutes(&mut m, &mdir, &key)?;
        if !repaired {
            if let Some(b) = &best {
                repaired = parkboard_upgrade_minutes(&mut m, &mdir, &key, b)?;
            }
        }
        if !repaired && status_is(&m, &["complete"]) {
            continue;
        }
        if !repaired && status_is(&m, &["stale"]) && !folders.contains_key(&key) {
            continue;
        }
        std::fs::create_dir_all(&mdir)?;
        let folder = folders.get(&key).cloned().unwrap_or_default();
        let agenda_urls: Vec<String> = folder.iter().filter(|u| parkboard_classify(rsplit_name(u)) == "agenda").cloned().collect();
        if !agenda_urls.is_empty() {
            parkboard_store_agenda(ctx, &mdir, &key, &mut m, &parkboard_latest_agenda(&agenda_urls))?;
        }
        for url in &folder {
            let name = rsplit_name(url).to_string();
            match parkboard_classify(&name) {
                "attachment" => parkboard_attach(ctx, &mdir, &key, &mut m, url)?,
                "bylaw" => {
                    let dest = body_dir.join("bylaws").join(&name);
                    if download_file(ctx, url, &dest, true)? == Dl::Present {
                        extract_pdf_text(&dest, &pyutil::with_suffix(&dest, ".txt"))?;
                        let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(&name);
                        record_bylaw(&mut m, &name, None, Some(format!("bylaws/{name}")), Some(format!("bylaws/{stem}.txt")), true);
                    }
                }
                _ => {}
            }
        }

        let committee: Vec<&String> =
            own.iter().filter(|u| Some(*u) != best.as_ref() && u.to_lowercase().contains("committee")).collect();
        if let Some(url) = &best {
            let min_pdf = mdir.join("minutes.pdf");
            if !min_pdf.exists() && download_file(ctx, url, &min_pdf, true)? == Dl::Present {
                counters.new_minutes += 1;
            }
            if min_pdf.exists() {
                let quality = extract_pdf_text(&min_pdf, &mdir.join("minutes.txt"))?;
                m.insert("minutes".into(), minutes_entry(&json!(url), &key, quality));
            }
        }
        for url in committee {
            parkboard_attach(ctx, &mdir, &key, &mut m, url)?;
        }
        if !truthy(m.get("minutes")) {
            m.insert("minutes".into(), json!({"url": null, "published": false}));
        }

        let numbers = findall(bylaw_num_re(), &meeting_texts(&mdir)?);
        council_bylaw_numbers_record(ctx, body_dir, &key, &mut m, &mut unresolved, numbers, &BTreeMap::new())?;
        update_status(&ctx.cfg, &mut m, &mdir, today)?;
        meetings(&mut manifest).insert(key, Value::Object(m));
    }
    save_unresolved(body_dir, &unresolved)?;
    obj(&mut manifest).insert("backfill_complete".into(), json!(true));
    save_manifest(body_dir, &mut manifest)?;
    tag_places(ctx, body_dir, &manifest, today);
    Ok(counters)
}

/// `int(digits)` compared without overflow: by length, then text.
fn big_int_key(digits: &str) -> (usize, String) {
    let t = digits.trim_start_matches('0');
    (t.len(), t.to_string())
}

/// The newest revision among the agenda files a folder links: a REVISED
/// name wins, then the highest revision number, then the last link.
pub fn parkboard_latest_agenda(urls: &[String]) -> String {
    let rank = |pos: usize, url: &str| -> (u8, (usize, String), usize) {
        let name = rsplit_name(url).to_uppercase();
        match park_revised_re().captures(&name) {
            None => (0, (0, String::new()), pos),
            Some(c) => (1, c.get(1).map(|d| big_int_key(d.as_str())).unwrap_or((0, String::new())), pos),
        }
    };
    let mut best = 0;
    for i in 1..urls.len() {
        if rank(i, &urls[i]) > rank(best, &urls[best]) {
            best = i;
        }
    }
    urls[best].clone()
}

/// Download the agenda of a meeting, and replace it when it is revised.
pub fn parkboard_store_agenda(ctx: &mut Ctx, mdir: &Path, key: &str, m: &mut Map<String, Value>, url: &str) -> Result<()> {
    let pdf_path = mdir.join("agenda.pdf");
    let txt_path = mdir.join("agenda.txt");
    let held = held_url(m, "agenda");
    let name = rsplit_name(url);
    let held_s = held.as_ref().filter(|v| truthy(Some(v))).map(|v| pyutil::py_str(Some(v)));
    if let Some(h) = held_s.as_ref().filter(|h| pdf_path.exists() && rsplit_name(h).to_lowercase() != name.to_lowercase()) {
        let new_pdf = mdir.join("agenda.new.pdf");
        if download_file(ctx, url, &new_pdf, true)? != Dl::Present {
            pyutil::unlink_missing_ok(&new_pdf)?;
            return Ok(());
        }
        info!("parkboard {key}: the agenda was revised ({} -> {name}); replacing it", rsplit_name(h));
        std::fs::rename(&new_pdf, &pdf_path)?;
        pyutil::unlink_missing_ok(&txt_path)?;
    } else if download_file(ctx, url, &pdf_path, true)? != Dl::Present {
        return Ok(());
    }
    extract_pdf_text(&pdf_path, &txt_path)?;
    m.insert(
        "agenda".into(),
        json!({"url": url, "pdf": format!("meetings/{key}/agenda.pdf"), "txt": format!("meetings/{key}/agenda.txt")}),
    );
    Ok(())
}

/// The YYYYMMDD date in a Park Board file name, or None.
pub fn parkboard_doc_date(name: &str) -> Option<String> {
    let c = park_doc_date_re().captures(name)?;
    pyutil::strptime_ymd(&c[1])?;
    Some(c[1].to_string())
}

/// The minutes file of one date that holds the whole meeting.
pub fn parkboard_best_minutes(urls: &[String], committee_meeting: bool) -> Option<String> {
    let rank = |url: &str| -> u8 {
        let name = rsplit_name(url).to_lowercase();
        if committee_meeting {
            return if name.contains("-committee") {
                0
            } else if !name.contains("-board") {
                1
            } else {
                2
            };
        }
        if name.contains("-board") {
            0
        } else if name.contains("committee") {
            2
        } else {
            1
        }
    };
    let mut candidates: Vec<&String> = urls.iter().collect();
    candidates.sort_by_key(|u| rank(u));
    let first = candidates.first()?;
    if !committee_meeting && rank(first) == 2 {
        return None;
    }
    Some(first.to_string())
}

fn drop_minutes(m: &mut Map<String, Value>, mdir: &Path) -> Result<()> {
    for name in ["minutes.pdf", "minutes.txt"] {
        pyutil::unlink_missing_ok(&mdir.join(name))?;
    }
    m.insert("minutes".into(), Value::Null);
    m.insert("status".into(), json!("discovered"));
    Ok(())
}

/// Replace held minutes with a better file of the same date.
pub fn parkboard_upgrade_minutes(m: &mut Map<String, Value>, mdir: &Path, key: &str, best: &str) -> Result<bool> {
    let current = held_url(m, "minutes");
    if !truthy(current.as_ref()) || current.as_ref().and_then(Value::as_str) == Some(best) {
        return Ok(false);
    }
    let current = pyutil::py_str(current.as_ref());
    drop_minutes(m, mdir)?;
    warning!("parkboard {key}: replaced {} with {}", rsplit_name(&current), rsplit_name(best));
    Ok(true)
}

/// Remove minutes whose file name carries another meeting's date.
pub fn parkboard_drop_wrong_minutes(m: &mut Map<String, Value>, mdir: &Path, key: &str) -> Result<bool> {
    let url = held_url(m, "minutes");
    if !truthy(url.as_ref()) {
        return Ok(false);
    }
    let url = pyutil::py_str(url.as_ref());
    let Some(when) = parkboard_doc_date(rsplit_name(&url)) else { return Ok(false) };
    if when == sget(m, "date").replace('-', "") {
        return Ok(false);
    }
    drop_minutes(m, mdir)?;
    warning!("parkboard {key}: dropped the minutes of {when} (wrong meeting)");
    Ok(true)
}

fn add_attachment(m: &mut Map<String, Value>, key: &str, name: &str) {
    let rel = format!("meetings/{key}/attachments/{name}");
    let stem = rel.rsplit_once('.').map(|(s, _)| s).unwrap_or(&rel).to_string();
    let list = m.entry("attachments").or_insert(json!([]));
    if let Some(list) = list.as_array_mut() {
        if !list.iter().any(|a| a.get("name").and_then(Value::as_str) == Some(name)) {
            list.push(json!({"name": name, "pdf": rel, "txt": format!("{stem}.txt")}));
        }
    }
}

pub fn parkboard_attach(ctx: &mut Ctx, mdir: &Path, key: &str, m: &mut Map<String, Value>, url: &str) -> Result<()> {
    let name = rsplit_name(url).to_string();
    let dest = mdir.join("attachments").join(&name);
    if download_file(ctx, url, &dest, true)? == Dl::Present {
        extract_pdf_text(&dest, &pyutil::with_suffix(&dest, ".txt"))?;
        add_attachment(m, key, &name);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// School Board
// ---------------------------------------------------------------------------

fn vsb_api_list(ctx: &mut Ctx, api: &str, folder_path: &str) -> Result<Vec<Value>> {
    let args = pyfmt::dumps_compact(&json!({"Path": folder_path, "Deep": 1}));
    let resp = ctx.http.post_form(&format!("{api}/_ci/ps"), &[("Path", "MediaLib/BrandingSearch"), ("Args", &args)])?;
    let payload = resp.json().map_err(|e| anyhow!(e))?;
    if !truthy(payload.get("IsSuccess")) {
        warning!("vsb api listing failed for {folder_path}");
        return Ok(vec![]);
    }
    Ok(payload.get("Result").and_then(Value::as_array).cloned().unwrap_or_default())
}

pub fn vsb_meeting_type(prefix: &str) -> &'static str {
    let p = prefix.to_lowercase();
    if p.contains("delegation") {
        "delegation"
    } else if p.contains("special") {
        "special"
    } else {
        "board"
    }
}

type VsbDocs = BTreeMap<(NaiveDate, String), Map<String, Value>>;

fn vsb_discover_documents(ctx: &mut Ctx, start: NaiveDate, end: NaiveDate) -> Result<VsbDocs> {
    let resp = ctx.http.get(&vsb_listing_page(), false)?.ok_or_else(|| anyhow!("404"))?;
    let html = resp.text();
    let api = vsb_api_re().captures(&html).map(|c| c[1].to_string()).unwrap_or(VSB_API_FALLBACK.into());
    let tree = vsb_tree_re().captures(&html).ok_or_else(|| {
        anyhow!("VSB meetings page no longer embeds the media-library tree — page structure may have changed")
    })?;
    let tree: Value = serde_json::from_str(&tree[1])?;
    let mut docs: VsbDocs = BTreeMap::new();
    for item in tree.as_array().into_iter().flatten() {
        if !truthy(item.get("IsFolder")) {
            continue;
        }
        let caption = item.get("Caption").and_then(Value::as_str).unwrap_or("");
        let Some(y) = year_pair_re().captures(caption) else { continue };
        let display = item.get("FolderPathDisplay").and_then(Value::as_str).unwrap_or("");
        let parts: Vec<&str> = display.split('/').filter(|p| !pystr::strip(p).is_empty()).collect();
        if parts.len() < 2 || !["Agendas", "Minutes"].contains(&parts[parts.len() - 2]) {
            continue;
        }
        let y1 = pystr::int_of_digits(&y[1]).unwrap_or(0) as i32;
        let y2 = pystr::int_of_digits(&y[2]).unwrap_or(0) as i32;
        let (Some(sy0), Some(sy1)) = (NaiveDate::from_ymd_opt(y1, 9, 1), NaiveDate::from_ymd_opt(y2, 8, 31)) else {
            continue;
        };
        if sy1 < start || sy0 > end {
            continue;
        }
        let folder_path = format!("{}{}/", pyutil::py_str(item.get("FolderPath")), pyutil::py_str(item.get("Id")));
        for sub in vsb_api_list(ctx, &api, &folder_path)? {
            if !truthy(sub.get("IsFolder")) || sub.get("Caption").and_then(Value::as_str) != Some("Board") {
                continue;
            }
            let sub_path = format!("{}{}/", pyutil::py_str(sub.get("FolderPath")), pyutil::py_str(sub.get("Id")));
            for f in vsb_api_list(ctx, &api, &sub_path)? {
                if truthy(f.get("IsFolder")) {
                    continue;
                }
                let fname = f.get("Name").and_then(Value::as_str).unwrap_or("");
                let Some(c) = vsb_name_re().captures(pystr::strip(fname)) else { continue };
                let Some(mon) = month(&c[4].to_lowercase()) else { continue };
                let (Some(yy), Some(dd)) = (pystr::int_of_digits(&c[3]), pystr::int_of_digits(&c[5])) else { continue };
                let Some(date) = NaiveDate::from_ymd_opt(yy as i32, mon, dd as u32) else { continue };
                let mtype = vsb_meeting_type(&c[1]).to_string();
                let url = f.get("Url").cloned().ok_or_else(|| anyhow!("KeyError: 'Url'"))?;
                docs.entry((date, mtype)).or_default().insert(c[2].to_lowercase(), url);
            }
        }
    }
    if docs.is_empty() {
        return Err(anyhow!("VSB media-library API yielded zero meeting documents — page structure may have changed"));
    }
    Ok(docs)
}

fn vsb_policy_index(ctx: &mut Ctx, body_dir: &Path) -> Result<Map<String, Value>> {
    let mut index = Map::new();
    let page = vsb_policy_page();
    let resp = match ctx.http.get(&page, true) {
        Ok(r) => r,
        Err(e) => {
            warning!("vsb policy page fetch failed: {e}");
            None
        }
    };
    if let Some(resp) = resp {
        let soup = Soup::parse(&resp.text());
        for a in soup.find_all_with(0, "a", "href") {
            let href = soup.attr(a, "href").unwrap();
            let Some(c) = vsb_policy_file_re().captures(href) else { continue };
            let (num, slug) = (c[1].to_string(), c[2].to_string());
            let text = soup.get_text(a, " ", true);
            let title = if text.is_empty() { pyutil::title(&slug.replace('-', " ")) } else { text };
            index.insert(num, json!({"title": title, "slug": slug, "url": urljoin(&page, href)}));
        }
    }
    if !index.is_empty() {
        let path = body_dir.join("bylaws").join("policy_index.json");
        std::fs::create_dir_all(path.parent().unwrap())?;
        write_text(&path, &(pyfmt::dumps(&Value::Object(index.clone()), 2, false) + "\n"))?;
    } else {
        error!("VSB policy index scrape yielded nothing");
    }
    Ok(index)
}

pub fn process_vsb(ctx: &mut Ctx, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    let mut manifest = load_manifest(body_dir, "vancouver_school_board")?;
    let mut counters = Counters::default();
    let (start, end) = scrape_window(ctx, &manifest, today);
    info!("vsb: window {start}..{end}");

    let docs = vsb_discover_documents(ctx, start, end)?;
    if ctx.dry_run {
        for ((date, mtype), urls) in &docs {
            if start <= *date && *date <= end {
                let mut k: Vec<&String> = urls.keys().collect();
                k.sort();
                info!("dry-run: vsb {date}_{mtype} -> {k:?}");
            }
        }
        return Ok(counters);
    }
    let policy_index = vsb_policy_index(ctx, body_dir)?;

    for ((date, mtype), urls) in &docs {
        if !(start <= *date && *date <= end) {
            continue;
        }
        let key = format!("{}_{mtype}", iso(*date));
        let label = match mtype.as_str() {
            "special" => "Special Board Meeting",
            "delegation" => "Public Delegation Board Meeting",
            _ => "Board Meeting",
        };
        let mut m =
            meeting_entry(&mut manifest, &key, &iso(*date), mtype, label, &vsb_listing_page(), today, &mut counters).clone();
        if status_is(&m, &["complete", "stale"]) {
            continue;
        }
        let mdir = body_dir.join("meetings").join(&key);
        std::fs::create_dir_all(&mdir)?;
        if let Some(agenda) = urls.get("agenda") {
            let u = pyutil::py_str(Some(agenda));
            if download_file(ctx, &u, &mdir.join("agenda.pdf"), true)? == Dl::Present {
                extract_pdf_text(&mdir.join("agenda.pdf"), &mdir.join("agenda.txt"))?;
                m.insert(
                    "agenda".into(),
                    json!({"url": agenda, "pdf": format!("meetings/{key}/agenda.pdf"), "txt": format!("meetings/{key}/agenda.txt")}),
                );
            }
        }
        if let Some(minutes) = urls.get("minutes") {
            let u = pyutil::py_str(Some(minutes));
            let min_pdf = mdir.join("minutes.pdf");
            if !min_pdf.exists() && download_file(ctx, &u, &min_pdf, true)? == Dl::Present {
                counters.new_minutes += 1;
            }
            if min_pdf.exists() {
                let quality = extract_pdf_text(&min_pdf, &mdir.join("minutes.txt"))?;
                m.insert("minutes".into(), minutes_entry(minutes, &key, quality));
            }
        }
        if !truthy(m.get("minutes")) {
            m.insert("minutes".into(), json!({"url": null, "published": false}));
        }

        let refs = findall(vsb_policy_ref_re(), &meeting_texts(&mdir)?);
        let mut refs: Vec<String> = refs.into_iter().collect();
        refs.sort_by_key(|r| (pystr::int_of_digits(r).unwrap_or(0), r.clone()));
        for num in refs {
            let n = pystr::int_of_digits(&num).unwrap_or(0);
            let info = policy_index
                .get(&num)
                .filter(|v| truthy(Some(v)))
                .or_else(|| policy_index.get(&n.to_string()))
                .filter(|v| truthy(Some(v)))
                .cloned();
            let Some(info) = info else { continue };
            let name = format!("policy-{n:02}-{}.pdf", pyutil::py_str(info.get("slug")));
            let dest = body_dir.join("bylaws").join(&name);
            if download_file(ctx, &pyutil::py_str(info.get("url")), &dest, true)? == Dl::Present {
                extract_pdf_text(&dest, &pyutil::with_suffix(&dest, ".txt"))?;
                let stem: String = name.chars().take(name.chars().count() - 4).collect();
                record_bylaw(&mut m, &format!("Policy {num}"), Some(&num), Some(format!("bylaws/{name}")), Some(format!("bylaws/{stem}.txt")), true);
            }
        }
        update_status(&ctx.cfg, &mut m, &mdir, today)?;
        meetings(&mut manifest).insert(key, Value::Object(m));
    }
    obj(&mut manifest).insert("backfill_complete".into(), json!(true));
    save_manifest(body_dir, &mut manifest)?;
    Ok(counters)
}

// ---------------------------------------------------------------------------
// Metro Vancouver Regional District Board
// ---------------------------------------------------------------------------

pub fn process_metro(ctx: &mut Ctx, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    let mut manifest = load_manifest(body_dir, "metro_vancouver_board")?;
    let mut counters = Counters::default();
    let (start, end) = scrape_window(ctx, &manifest, today);
    info!("metro: window {start}..{end}");

    let mut date = start;
    while date <= end {
        let d = iso(date);
        let key = format!("{d}_board");
        let seen = probed_empty(&mut manifest).get(&d).cloned();
        let final_empty = seen.is_some_and(|v| !v.is_null()) && (today - date).num_days() > ctx.cfg.empty_probe_final_days;
        let known = meetings(&mut manifest).contains_key(&key);
        if date.weekday().num_days_from_monday() < 5 && !known && !final_empty {
            let url = format!("{METRO_BASE}/RD-{d}-AGE.pdf");
            if ctx.dry_run {
                info!("dry-run: metro probe {url}");
            } else {
                let mdir = body_dir.join("meetings").join(&key);
                if download_file(ctx, &url, &mdir.join("agenda.pdf"), true)? == Dl::Present {
                    probed_empty(&mut manifest).shift_remove(&d);
                    meeting_entry(&mut manifest, &key, &d, "board", "MVRD Board", &url, today, &mut counters);
                    extract_pdf_text(&mdir.join("agenda.pdf"), &mdir.join("agenda.txt"))?;
                    meetings(&mut manifest)[&key]["agenda"] = json!({
                        "url": url,
                        "pdf": format!("meetings/{key}/agenda.pdf"),
                        "txt": format!("meetings/{key}/agenda.txt"),
                    });
                } else {
                    probed_empty(&mut manifest).insert(d.clone(), json!(iso(today)));
                }
            }
        }
        date += Duration::days(1);
    }
    if ctx.dry_run {
        return Ok(counters);
    }
    prune_probed_empty(&mut manifest, today);

    for key in sorted_keys(&mut manifest) {
        let mut m = meetings(&mut manifest)[&key].as_object().cloned().unwrap_or_default();
        if status_is(&m, &["complete", "stale"]) {
            continue;
        }
        let mdir = body_dir.join("meetings").join(&key);
        let url = format!("{METRO_BASE}/RD-{}-MIN.pdf", sget(&m, "date"));
        let first_look = status_is(&m, &["discovered"]);
        let min_pdf = mdir.join("minutes.pdf");
        if !min_pdf.exists()
            && (first_look || should_check_minutes(&ctx.cfg, &m, today)?)
            && download_file(ctx, &url, &min_pdf, true)? == Dl::Present
        {
            counters.new_minutes += 1;
        }
        if min_pdf.exists() {
            let quality = extract_pdf_text(&min_pdf, &mdir.join("minutes.txt"))?;
            m.insert("minutes".into(), minutes_entry(&json!(url), &key, quality));
        } else if !truthy(m.get("minutes")) {
            m.insert("minutes".into(), json!({"url": url, "published": false}));
        }
        update_status(&ctx.cfg, &mut m, &mdir, today)?;
        meetings(&mut manifest).insert(key, Value::Object(m));
    }
    obj(&mut manifest).insert("backfill_complete".into(), json!(true));
    save_manifest(body_dir, &mut manifest)?;
    Ok(counters)
}

// ---------------------------------------------------------------------------
// TransLink Mayors' Council
// ---------------------------------------------------------------------------

pub fn month_number(name: &str) -> Option<u32> {
    let low = name.to_lowercase();
    let low = low.trim_end_matches('.');
    let prefix = |n: usize| low.chars().take(n).collect::<String>();
    month(low).or_else(|| month(&prefix(4))).or_else(|| month(&prefix(3)))
}

/// (iso date, text) for each set of draft minutes in an agenda package.
/// A set runs from its heading to the page that records the adjournment.
pub fn translink_minutes_sections(text: &str) -> Vec<(String, String)> {
    let heads: Vec<usize> = translink_head_re().find_iter(text).map(|m| m.start()).collect();
    let mut out = Vec::new();
    for (i, &head) in heads.iter().enumerate() {
        let stop = heads.get(i + 1).copied().unwrap_or(text.len());
        let part = &text[head..stop];
        let first: String = part.chars().take(1500).collect();
        let held = translink_held_re().captures(&first);
        let adjourned = translink_adjourned_re().find(part);
        let (Some(held), Some(adjourned)) = (held, adjourned) else { continue };
        let Some(mon) = month_number(&held[1]) else { continue };
        let (Some(y), Some(d)) = (pystr::int_of_digits(&held[3]), pystr::int_of_digits(&held[2])) else { continue };
        let Some(when) = NaiveDate::from_ymd_opt(y as i32, mon, d as u32) else { continue };
        let page_end = part[adjourned.end()..].find('\u{c}').map(|p| p + adjourned.end());
        out.push((iso(when), part[..page_end.unwrap_or(part.len())].to_string()));
    }
    out
}

pub fn process_translink(ctx: &mut Ctx, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    let mut manifest = load_manifest(body_dir, "translink_mayors_council")?;
    let mut counters = Counters::default();
    let (start, end) = scrape_window(ctx, &manifest, today);
    info!("translink: window {start}..{end}");

    let resp = ctx.http.get(TRANSLINK_PAGE, false)?.ok_or_else(|| anyhow!("404"))?;
    let soup = Soup::parse(&resp.text());
    for tr in soup.find_all(0, "tr") {
        let cells = soup.find_all(tr, "td");
        if cells.is_empty() {
            continue;
        }
        let when_text = soup.get_text(cells[0], " ", true);
        let Some(c) = translink_date_re().captures(&when_text) else { continue };
        if when_text.to_lowercase().contains("cancelled") {
            continue;
        }
        let Some(mon) = month_number(&c[1]) else { continue };
        let (Some(y), Some(d)) = (pystr::int_of_digits(&c[3]), pystr::int_of_digits(&c[2])) else { continue };
        let Some(date) = NaiveDate::from_ymd_opt(y as i32, mon, d as u32) else { continue };
        if !(start <= date && date <= end) {
            continue;
        }
        let pdfs: Vec<String> = soup
            .find_all_with(tr, "a", "href")
            .into_iter()
            .map(|a| soup.attr(a, "href").unwrap())
            .filter(|h| h.to_lowercase().split('?').next().unwrap().ends_with(".pdf"))
            .map(|h| urljoin(TRANSLINK_PAGE, h))
            .collect();
        if pdfs.is_empty() {
            continue;
        }
        let row_text = soup.get_text(tr, " ", true).to_lowercase();
        let label = if row_text.contains("inaugural") { "Mayors' Council (Inaugural)" } else { "Mayors' Council" };
        let key = format!("{}_public", iso(date));
        if ctx.dry_run {
            info!("dry-run: translink {key} {pdfs:?}");
            continue;
        }
        let mut m = meeting_entry(&mut manifest, &key, &iso(date), "public", label, TRANSLINK_PAGE, today, &mut counters).clone();
        let mdir = body_dir.join("meetings").join(&key);
        let agendas: Vec<&String> = pdfs.iter().filter(|u| u.to_lowercase().contains("agenda")).collect();
        if !agendas.is_empty()
            && !mdir.join("agenda.pdf").exists()
            && download_file(ctx, agendas[0], &mdir.join("agenda.pdf"), true)? == Dl::Present
        {
            extract_pdf_text(&mdir.join("agenda.pdf"), &mdir.join("agenda.txt"))?;
        }
        if mdir.join("agenda.txt").exists() {
            m.insert(
                "agenda".into(),
                json!({
                    "url": agendas.first(),
                    "pdf": format!("meetings/{key}/agenda.pdf"),
                    "txt": format!("meetings/{key}/agenda.txt"),
                }),
            );
        }
        for url in &pdfs {
            if agendas.contains(&url) {
                continue;
            }
            let name = rsplit_name(url.split('?').next().unwrap()).to_string();
            let dest = mdir.join("attachments").join(&name);
            if download_file(ctx, url, &dest, true)? == Dl::Present {
                extract_pdf_text(&dest, &pyutil::with_suffix(&dest, ".txt"))?;
                add_attachment(&mut m, &key, &name);
            }
        }
        meetings(&mut manifest).insert(key, Value::Object(m));
    }
    if ctx.dry_run {
        return Ok(counters);
    }

    for key in sorted_keys(&mut manifest) {
        let agenda_txt = body_dir.join("meetings").join(&key).join("agenda.txt");
        if !agenda_txt.exists() {
            continue;
        }
        let source = meetings(&mut manifest)[&key].clone();
        let text = read_text(&agenda_txt)?;
        for (d, minutes) in translink_minutes_sections(&text) {
            let target_key = format!("{d}_public");
            if !meetings(&mut manifest).contains_key(&target_key) || target_key == key {
                continue;
            }
            let tdir = body_dir.join("meetings").join(&target_key);
            let out = tdir.join("minutes.txt");
            if out.exists() {
                continue;
            }
            std::fs::create_dir_all(&tdir)?;
            write_text(
                &out,
                &format!(
                    "Draft minutes of {d}, as circulated in the agenda package of the {} meeting.\n\n{minutes}",
                    pyutil::py_str(source.get("date"))
                ),
            )?;
            let src_url = source.as_object().and_then(|s| held_url(s, "agenda")).unwrap_or(Value::Null);
            meetings(&mut manifest)[&target_key]["minutes"] = json!({
                "url": src_url,
                "published": true,
                "pdf": null,
                "txt": format!("meetings/{target_key}/minutes.txt"),
                "text_quality": "ok",
                "draft_from": key,
            });
            counters.new_minutes += 1;
            info!("translink: draft minutes of {d} found in {key}");
        }
    }

    for key in sorted_keys(&mut manifest) {
        let mut m = meetings(&mut manifest)[&key].as_object().cloned().unwrap_or_default();
        if !truthy(m.get("minutes")) {
            m.insert("minutes".into(), json!({"url": null, "published": false}));
        }
        update_status(&ctx.cfg, &mut m, &body_dir.join("meetings").join(&key), today)?;
        meetings(&mut manifest).insert(key, Value::Object(m));
    }
    obj(&mut manifest).insert("backfill_complete".into(), json!(true));
    save_manifest(body_dir, &mut manifest)?;
    Ok(counters)
}

pub fn process_body(ctx: &mut Ctx, body: &str, body_dir: &Path, today: NaiveDate) -> Result<Counters> {
    match body {
        "council" => process_council(ctx, body_dir, today),
        "parkboard" => process_parkboard(ctx, body_dir, today),
        "vsb" => process_vsb(ctx, body_dir, today),
        "metro" => process_metro(ctx, body_dir, today),
        "translink" => process_translink(ctx, body_dir, today),
        other => Err(anyhow!("unknown body {other}")),
    }
}
