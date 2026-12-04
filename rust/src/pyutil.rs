//! Python library behaviour the scraper relies on: pathlib text I/O,
//! suffix rules, `rglob` order, `str.title`, `strptime("%Y%m%d")` and
//! `urllib.parse.urljoin`. Each one decides a file name or a byte on disk.

use std::io;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use serde_json::Value;

/// `Path.read_text(encoding="utf-8")`: strict UTF-8, universal newlines.
pub fn read_text(path: &Path) -> io::Result<String> {
    let raw = std::fs::read(path)?;
    let s = String::from_utf8(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(universal_newlines(&s))
}

/// The newline translation of Python's text mode on read.
pub fn universal_newlines(s: &str) -> String {
    if !s.contains('\r') {
        return s.to_string();
    }
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// `Path.write_text(s, encoding="utf-8")` on POSIX: bytes as they are.
pub fn write_text(path: &Path, s: &str) -> io::Result<()> {
    std::fs::write(path, s.as_bytes())
}

/// `Path.unlink(missing_ok=True)`.
pub fn unlink_missing_ok(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// `Path.with_suffix(suffix)` of Python 3.14.
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => &name[..],
    };
    path.with_file_name(format!("{stem}{suffix}"))
}

/// `dest.with_suffix(dest.suffix + ".part")`, as download_file names it.
pub fn part_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!("{name}.part"))
}

/// `sorted(dir.rglob("*.txt"))`: every path whose name ends in `.txt`,
/// symlinked directories not followed, in pathlib's component order.
pub fn rglob_txt(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".txt") {
                out.push(p.clone());
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    // Path's Ord compares components, as PurePath.__lt__ does.
    out.sort();
    out
}

/// `str.title()`.
pub fn title(s: &str) -> String {
    let mut out = String::new();
    let mut prev_cased = false;
    for c in s.chars() {
        if prev_cased {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        prev_cased = c.is_lowercase() || c.is_uppercase();
    }
    out
}

/// `datetime.strptime(s, "%Y%m%d").date()`, or None on ValueError.
pub fn strptime_ymd(s: &str) -> Option<NaiveDate> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    // The regex strptime builds, matched at the start; leftovers are errors.
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^(\d\d\d\d)(1[0-2]|0[1-9]|[1-9])(3[01]|[12]\d|0[1-9]|[1-9]| [1-9])").unwrap()
    });
    let m = re.captures(s)?;
    if m.get(0)?.end() != s.len() {
        return None;
    }
    let y = crate::pystr::int_of_digits(&m[1])? as i32;
    let mo = crate::pystr::int_of_digits(&m[2])? as u32;
    let d = crate::pystr::int_of_digits(m[3].trim_start())? as u32;
    NaiveDate::from_ymd_opt(y, mo, d)
}

/// Python truthiness of an optional JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(x)` of a JSON value, as an f-string prints it.
pub fn py_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::Bool(b)) => (if *b { "True" } else { "False" }).into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            if n.is_f64() {
                crate::pyfmt::float_repr(n.as_f64().unwrap())
            } else {
                n.to_string()
            }
        }
        Some(other) => other.to_string(),
    }
}

/// Python `==` of two JSON values: dicts ignore order, 1 == 1.0.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_f64() || y.is_f64() {
                x.as_f64() == y.as_f64()
            } else {
                x == y
            }
        }
        (Value::Bool(x), Value::Number(_)) | (Value::Number(_), Value::Bool(x)) => {
            let n = if let Value::Number(n) = if matches!(a, Value::Number(_)) { a } else { b } { n.as_f64() } else { None };
            n == Some(if *x { 1.0 } else { 0.0 })
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => a == b,
    }
}

// ---------------------------------------------------------------------------
// urllib.parse.urljoin
// ---------------------------------------------------------------------------

const USES_RELATIVE: &[&str] = &[
    "", "ftp", "http", "gopher", "nntp", "imap", "wais", "file", "https", "shttp", "mms", "prospero", "rtsp",
    "rtsps", "rtspu", "sftp", "svn", "svn+ssh", "ws", "wss",
];
const USES_NETLOC: &[&str] = &[
    "", "ftp", "http", "gopher", "nntp", "telnet", "imap", "wais", "file", "mms", "https", "shttp", "snews",
    "prospero", "rtsp", "rtsps", "rtspu", "rsync", "svn", "svn+ssh", "sftp", "nfs", "git", "git+ssh", "ws", "wss",
    "itms-services",
];
const USES_PARAMS: &[&str] =
    &["", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu", "sip", "sips", "mms", "sftp", "tel"];

fn is_c0_or_space(c: char) -> bool {
    (c as u32) <= 0x20
}

struct Parsed {
    scheme: String,
    netloc: String,
    path: String,
    params: String,
    query: String,
    fragment: String,
}

fn urlparse(url: &str, default_scheme: &str) -> Parsed {
    let mut url: String = url.trim_start_matches(is_c0_or_space).chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut scheme: String = default_scheme
        .trim_matches(is_c0_or_space)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut netloc = None;
    if let Some(i) = url.find(':') {
        let first = url.chars().next().unwrap();
        if i > 0 && first.is_ascii_alphabetic() && url[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            scheme = url[..i].to_lowercase();
            url = url[i + 1..].to_string();
        }
    }
    if url.starts_with("//") {
        let rest = &url[2..];
        let delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        netloc = Some(rest[..delim].to_string());
        url = rest[delim..].to_string();
    }
    let mut fragment = String::new();
    if let Some(i) = url.find('#') {
        fragment = url[i + 1..].to_string();
        url.truncate(i);
    }
    let mut query = String::new();
    if let Some(i) = url.find('?') {
        query = url[i + 1..].to_string();
        url.truncate(i);
    }
    let mut params = String::new();
    if USES_PARAMS.contains(&scheme.as_str()) && url.contains(';') {
        let i = if let Some(slash) = url.rfind('/') { url[slash..].find(';').map(|j| slash + j) } else { url.find(';') };
        if let Some(i) = i {
            params = url[i + 1..].to_string();
            url.truncate(i);
        }
    }
    Parsed { scheme, netloc: netloc.unwrap_or_default(), path: url, params, query, fragment }
}

fn urlunparse(p: &Parsed) -> String {
    let mut url = p.path.clone();
    let netloc: Option<&str> = if p.netloc.is_empty() {
        if !p.scheme.is_empty() && USES_NETLOC.contains(&p.scheme.as_str()) && (url.is_empty() || url.starts_with('/')) {
            Some("")
        } else {
            None
        }
    } else {
        Some(&p.netloc)
    };
    if !p.params.is_empty() {
        url = format!("{url};{}", p.params);
    }
    if let Some(n) = netloc {
        if !url.is_empty() && !url.starts_with('/') {
            url = format!("/{url}");
        }
        url = format!("//{n}{url}");
    } else if url.starts_with("//") {
        url = format!("//{url}");
    }
    if !p.scheme.is_empty() {
        url = format!("{}:{url}", p.scheme);
    }
    if !p.query.is_empty() {
        url = format!("{url}?{}", p.query);
    }
    if !p.fragment.is_empty() {
        url = format!("{url}#{}", p.fragment);
    }
    url
}

/// `urllib.parse.urljoin(base, url)`.
pub fn urljoin(base: &str, url: &str) -> String {
    if base.is_empty() {
        return url.to_string();
    }
    if url.is_empty() {
        return base.to_string();
    }
    let b = urlparse(base, "");
    let mut u = urlparse(url, &b.scheme);
    if u.scheme != b.scheme || !USES_RELATIVE.contains(&u.scheme.as_str()) {
        return url.to_string();
    }
    if USES_NETLOC.contains(&u.scheme.as_str()) {
        if !u.netloc.is_empty() {
            return urlunparse(&u);
        }
        u.netloc = b.netloc.clone();
    }
    if u.path.is_empty() && u.params.is_empty() {
        u.path = b.path.clone();
        u.params = b.params.clone();
        if u.query.is_empty() {
            u.query = b.query.clone();
        }
        return urlunparse(&u);
    }
    let mut base_parts: Vec<&str> = b.path.split('/').collect();
    if base_parts.last() != Some(&"") {
        base_parts.pop();
    }
    let segments: Vec<&str> = if u.path.starts_with('/') {
        u.path.split('/').collect()
    } else {
        let mut s: Vec<&str> = base_parts;
        s.extend(u.path.split('/'));
        if s.len() > 2 {
            let last = s.len() - 1;
            let mid: Vec<&str> = s[1..last].iter().copied().filter(|x| !x.is_empty()).collect();
            let mut t = vec![s[0]];
            t.extend(mid);
            t.push(s[last]);
            s = t;
        }
        s
    };
    let mut resolved: Vec<&str> = Vec::new();
    for seg in &segments {
        match *seg {
            ".." => {
                resolved.pop();
            }
            "." => {}
            s => resolved.push(s),
        }
    }
    if matches!(segments.last(), Some(&".") | Some(&"..")) {
        resolved.push("");
    }
    let joined = resolved.join("/");
    u.path = if joined.is_empty() { "/".into() } else { joined };
    urlunparse(&u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urljoin_like_python() {
        let base = "https://parkboardmeetings.vancouver.ca/2026/20260713/index.htm";
        assert_eq!(urljoin(base, "AGENDA_x.pdf"), "https://parkboardmeetings.vancouver.ca/2026/20260713/AGENDA_x.pdf");
        assert_eq!(urljoin(base, "../a b.pdf"), "https://parkboardmeetings.vancouver.ca/2026/a b.pdf");
        assert_eq!(urljoin(base, "/files/x.pdf"), "https://parkboardmeetings.vancouver.ca/files/x.pdf");
        assert_eq!(urljoin(base, "//other.ca/y"), "https://other.ca/y");
        assert_eq!(urljoin(base, "mailto:a@b.c"), "mailto:a@b.c");
        assert_eq!(urljoin(base, "#top"), "https://parkboardmeetings.vancouver.ca/2026/20260713/index.htm#top");
        assert_eq!(urljoin(base, "?q=1"), "https://parkboardmeetings.vancouver.ca/2026/20260713/index.htm?q=1");
        assert_eq!(urljoin("https://a.ca/x/", "./../../../y/./z/.."), "https://a.ca/y/");
        assert_eq!(urljoin("https://a.ca/x//y", "z"), "https://a.ca/x/z");
        assert_eq!(urljoin("https://a.ca", "doc.pdf"), "https://a.ca/doc.pdf");
    }

    #[test]
    fn strptime_like_python() {
        assert_eq!(strptime_ymd("20260603"), NaiveDate::from_ymd_opt(2026, 6, 3));
        assert_eq!(strptime_ymd("20261301"), None);
        assert_eq!(strptime_ymd("20260230"), None);
    }

    #[test]
    fn suffixes_and_title() {
        assert_eq!(with_suffix(Path::new("a/REPORT.x.PDF"), ".txt"), PathBuf::from("a/REPORT.x.txt"));
        assert_eq!(with_suffix(Path::new("a/.hidden"), ".txt"), PathBuf::from("a/.hidden.txt"));
        assert_eq!(part_path(Path::new("a/agenda.pdf")), PathBuf::from("a/agenda.pdf.part"));
        assert_eq!(title("food-policy_2nd"), "Food-Policy_2Nd");
    }
}
