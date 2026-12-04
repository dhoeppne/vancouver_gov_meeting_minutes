//! The Vancouver meeting scraper, ported from scripts/scrape.py.

pub mod config;
pub mod html;
pub mod http;
#[macro_use]
pub mod log;
pub mod pdftext;
pub mod places;
pub mod pyfmt;
pub mod pystr;
pub mod pyutil;
pub mod runstate;
pub mod schedule;
pub mod scrape;