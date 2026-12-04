//! The polite HTTP client of scrape.py: Chrome impersonation, jittered
//! pauses before every request, and retries on 429 and 5xx.

use std::time::Duration;

use rand::Rng;

pub const RETRY_STATUSES: [u16; 5] = [429, 500, 502, 503, 504];

/// `curl_cffi`'s RequestException: a network error or a bad status.
#[derive(Debug, Clone)]
pub struct RequestError(pub String);

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RequestError {}

#[derive(Debug, Clone)]
pub struct Resp {
    pub status: u16,
    pub content: Vec<u8>,
    pub content_type: Option<String>,
}

impl Resp {
    pub fn new(content: Vec<u8>) -> Resp {
        Resp { status: 200, content, content_type: None }
    }

    /// `Response.text` of curl_cffi: charset from Content-Type, else UTF-8.
    pub fn text(&self) -> String {
        if self.content.is_empty() {
            return String::new();
        }
        let charset = self.content_type.as_deref().and_then(|ct| {
            let at = ct.find("charset=")?;
            let rest = &ct[at + 8..];
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
            Some(rest[..end].to_string())
        });
        decode(&self.content, charset.as_deref().unwrap_or("utf-8"))
    }

    /// `Response.json()`: `json.loads(content)`.
    pub fn json(&self) -> Result<serde_json::Value, String> {
        let mut b: &[u8] = &self.content;
        if b.starts_with(b"\xef\xbb\xbf") {
            b = &b[3..];
        }
        serde_json::from_slice(b).map_err(|e| format!("JSONDecodeError: {e}"))
    }
}

/// `bytes.decode(encoding, errors="replace")` for the codecs web pages use.
pub fn decode(b: &[u8], encoding: &str) -> String {
    let norm = encoding.to_ascii_lowercase().replace('_', "-");
    match norm.as_str() {
        "utf-8" | "utf8" | "u8" | "utf" | "cp65001" => String::from_utf8_lossy(b).into_owned(),
        "iso-8859-1" | "latin-1" | "latin1" | "l1" | "iso8859-1" | "8859" | "cp819" | "iso-ir-100" => {
            b.iter().map(|&c| c as char).collect()
        }
        "windows-1252" | "cp1252" => b
            .iter()
            .map(|&c| match c {
                // Python's cp1252 leaves these five bytes undefined.
                0x81 | 0x8d | 0x8f | 0x90 | 0x9d => '\u{fffd}',
                _ => {
                    let (s, _, _) = encoding_rs::WINDOWS_1252.decode(std::slice::from_ref(&c));
                    s.chars().next().unwrap_or('\u{fffd}')
                }
            })
            .collect(),
        "us-ascii" | "ascii" => b.iter().map(|&c| if c < 0x80 { c as char } else { '\u{fffd}' }).collect(),
        other => match encoding_rs::Encoding::for_label(other.as_bytes()) {
            Some(enc) => enc.decode_without_bom_handling(b).0.into_owned(),
            // LookupError: curl_cffi falls back to utf-8-sig.
            None => {
                let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
                String::from_utf8_lossy(b).into_owned()
            }
        },
    }
}

/// What the scraper needs from HTTP; tests swap in fakes.
pub trait Http {
    /// GET a URL. Ok(None) on 404 when allowed.
    fn get_opts(&mut self, url: &str, allow_404: bool, light: bool, timeout: u64, retries: u32)
        -> Result<Option<Resp>, RequestError>;
    fn post_form(&mut self, url: &str, data: &[(&str, &str)]) -> Result<Resp, RequestError>;
    /// The Content-Length via HEAD, or None.
    fn content_length(&mut self, url: &str) -> Option<u64>;
    /// Whether date folders can be listed (council fallback discovery).
    fn council_dir_listing_ok(&mut self) -> &mut bool;

    fn get(&mut self, url: &str, allow_404: bool) -> Result<Option<Resp>, RequestError> {
        self.get_opts(url, allow_404, false, 30, 3)
    }
}

/// Python's `urlencode` of a list of pairs (quote_plus).
pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v))).collect::<Vec<_>>().join("&")
}

pub fn quote_plus(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub struct Fetcher {
    rt: tokio::runtime::Runtime,
    client: wreq::Client,
    listing_ok: bool,
}

const ACCEPT_LANGUAGE: &str = "en-CA,en;q=0.9";

impl Fetcher {
    pub fn new() -> anyhow::Result<Fetcher> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let emulation = wreq_util::Emulation::builder()
            .profile(wreq_util::Profile::Chrome146)
            .platform(wreq_util::Platform::MacOS)
            .build();
        let client = rt.block_on(async {
            wreq::Client::builder()
                .emulation(emulation)
                .cookie_store(true)
                .redirect(wreq::redirect::Policy::limited(30))
                .build()
        })?;
        Ok(Fetcher { rt, client, listing_ok: true })
    }

    fn pause(light: bool) {
        let mut r = rand::rng();
        let s = if light { r.random_range(0.25..0.6) } else { r.random_range(0.8..1.8) };
        std::thread::sleep(Duration::from_secs_f64(s));
    }

    fn send(&self, method: &str, url: &str, body: Option<String>, timeout: u64) -> Result<Resp, RequestError> {
        let client = self.client.clone();
        let url = url.to_string();
        let method = method.to_string();
        self.rt.block_on(async move {
            let mut req = match method.as_str() {
                "POST" => client.post(&url),
                "HEAD" => client.head(&url),
                _ => client.get(&url),
            };
            req = req.header("Accept-Language", ACCEPT_LANGUAGE).timeout(Duration::from_secs(timeout));
            if let Some(b) = body {
                req = req.header("Content-Type", "application/x-www-form-urlencoded").body(b);
            }
            let resp = req.send().await.map_err(|e| RequestError(format!("{e}")))?;
            let status = resp.status().as_u16();
            let content_type =
                resp.headers().get("content-type").and_then(|v| v.to_str().ok()).map(|s| s.to_string());
            let content_length =
                resp.headers().get("content-length").and_then(|v| v.to_str().ok()).map(|s| s.to_string());
            let content = if method == "HEAD" {
                content_length.unwrap_or_default().into_bytes()
            } else {
                resp.bytes().await.map_err(|e| RequestError(format!("{e}")))?.to_vec()
            };
            Ok(Resp { status, content, content_type })
        })
    }

    fn request(
        &mut self,
        method: &str,
        url: &str,
        body: Option<String>,
        allow_404: bool,
        light: bool,
        timeout: u64,
        retries: u32,
    ) -> Result<Option<Resp>, RequestError> {
        let mut last = RequestError(format!("unreachable: {url}"));
        for attempt in 0..retries {
            Self::pause(light);
            let resp = match self.send(method, url, body.clone(), timeout) {
                Ok(r) => r,
                Err(e) => {
                    last = e;
                    std::thread::sleep(Duration::from_secs(2 * (attempt as u64 + 1)));
                    continue;
                }
            };
            if resp.status == 404 && allow_404 {
                return Ok(None);
            }
            if RETRY_STATUSES.contains(&resp.status) {
                last = RequestError(format!("HTTP {} for {url}", resp.status));
                std::thread::sleep(Duration::from_secs(2 * (attempt as u64 + 1)));
                continue;
            }
            if resp.status >= 400 {
                return Err(RequestError(format!("HTTP Error {}: {url}", resp.status)));
            }
            return Ok(Some(resp));
        }
        Err(last)
    }
}

impl Http for Fetcher {
    fn get_opts(&mut self, url: &str, allow_404: bool, light: bool, timeout: u64, retries: u32)
        -> Result<Option<Resp>, RequestError> {
        self.request("GET", url, None, allow_404, light, timeout, retries)
    }

    fn post_form(&mut self, url: &str, data: &[(&str, &str)]) -> Result<Resp, RequestError> {
        let body = urlencode(data);
        self.request("POST", url, Some(body), false, false, 30, 3)?.ok_or_else(|| RequestError("404".into()))
    }

    fn content_length(&mut self, url: &str) -> Option<u64> {
        let r = self.send("HEAD", url, None, 30).ok()?;
        let raw = String::from_utf8(r.content).ok()?;
        if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
            raw.parse().ok()
        } else {
            None
        }
    }

    fn council_dir_listing_ok(&mut self) -> &mut bool {
        &mut self.listing_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_like_python() {
        assert_eq!(decode(b"caf\xe9", "iso-8859-1"), "café");
        assert_eq!(decode(b"\x93q\x94\x81", "windows-1252"), "\u{201c}q\u{201d}\u{fffd}");
        assert_eq!(decode(b"ok\xff", "utf-8"), "ok\u{fffd}");
    }

    #[test]
    fn urlencode_like_python() {
        assert_eq!(
            urlencode(&[("where", "(a=\"1 2\")"), ("limit", "100")]),
            "where=%28a%3D%221+2%22%29&limit=100"
        );
    }

    #[test]
    fn charset_from_content_type() {
        let r = Resp { status: 200, content: b"\xe9".to_vec(), content_type: Some("text/html; charset=ISO-8859-1".into()) };
        assert_eq!(r.text(), "é");
    }
}
