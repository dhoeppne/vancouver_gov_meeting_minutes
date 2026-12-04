//! Probe the parsers on saved inputs, for differential tests against the
//! Python implementation (see rust/tools/parity_probe.py).
//!
//! `probe html FILE...` prints one JSON line per file: the html_to_text
//! output, every `<a href>` with its text, and every table row's cell texts.

use serde_json::json;
use vancouver_scrape::html::{html_to_text, Soup};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("html") => {
            for path in &args[2..] {
                let raw = std::fs::read(path).expect("read");
                let text = String::from_utf8_lossy(&raw).into_owned();
                let soup = Soup::parse(&text);
                let links: Vec<_> = soup
                    .find_all_with(0, "a", "href")
                    .into_iter()
                    .map(|a| json!([soup.attr(a, "href"), soup.get_text(a, " ", true)]))
                    .collect();
                let rows: Vec<_> = soup
                    .find_all(0, "tr")
                    .into_iter()
                    .map(|tr| {
                        let cells: Vec<String> =
                            soup.find_all(tr, "td").into_iter().map(|td| soup.get_text(td, " ", true)).collect();
                        json!([cells, soup.get_text(tr, " ", true)])
                    })
                    .collect();
                let out = json!({"path": path, "text": html_to_text(&text), "links": links, "rows": rows});
                println!("{out}");
            }
        }
        _ => eprintln!("usage: probe html FILE..."),
    }
}
