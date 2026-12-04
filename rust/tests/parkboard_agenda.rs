//! Park Board agendas revised under a new file name.
//! A port of tests/test_parkboard_agenda.py.

mod common;

use std::path::PathBuf;

use common::{tiny_pdf, FakeFetcher};
use serde_json::{Map, Value};
use vancouver_scrape::config::Config;
use vancouver_scrape::places::LocalAreas;
use vancouver_scrape::scrape::{parkboard_classify, parkboard_latest_agenda, parkboard_store_agenda, Ctx};

const FOLDER: &str = "https://parkboardmeetings.vancouver.ca/2024/20240527/";

fn f(name: &str) -> String {
    format!("{FOLDER}{name}")
}

/// The PDF links of the real 2024-05-27 folder page, in page order.
fn real_links() -> Vec<String> {
    vec![
        "https://parkboardmeetings.vancouver.ca/2023/20230626/MINUTES_PB-20230626-Board.pdf".into(),
        f("AGENDA_PB20240527-REVISED_000.pdf"),
        f("HIGHLIGHTS-20240527.pdf"),
        f("MINUTES_pb_20240527-Board.pdf"),
        "https://parkboardmeetings.vancouver.ca/2024/20240506/MINUTES_pb_20240506-Board.pdf".into(),
        f("PRESENTATION-ChairsReport-20240527.pdf"),
        f("REPORT-GeneralManagersReport-20240527.pdf"),
    ]
}

#[test]
fn test_single_link() {
    let agendas: Vec<String> =
        real_links().into_iter().filter(|u| parkboard_classify(u.rsplit('/').next().unwrap()) == "agenda").collect();
    assert_eq!(parkboard_latest_agenda(&agendas), f("AGENDA_PB20240527-REVISED_000.pdf"));
}

#[test]
fn test_revised_beats_original() {
    let urls = vec![f("AGENDA_PB20240527-REVISED_000.pdf"), f("AGENDA_PB20240527.pdf")];
    assert_eq!(parkboard_latest_agenda(&urls), urls[0]);
}

#[test]
fn test_higher_revision_wins() {
    let urls = vec![
        f("AGENDA_PB20240527-REVISED_001.pdf"),
        f("AGENDA_PB20240527-REVISED_000.pdf"),
        f("AGENDA_PB20240527-REVISED.pdf"),
    ];
    assert_eq!(parkboard_latest_agenda(&urls), urls[0]);
}

#[test]
fn test_last_link_without_revision_mark() {
    let urls = vec![f("AGENDA_PB20240527.pdf"), f("AGENDA_PB20240527s.pdf")];
    assert_eq!(parkboard_latest_agenda(&urls), urls[1]);
}

struct Store {
    _tmp: tempfile::TempDir,
    mdir: PathBuf,
    old: String,
    new: String,
    areas: LocalAreas,
}

const KEY: &str = "2024-05-27_regular";

impl Store {
    fn new() -> Store {
        let tmp = tempfile::tempdir().unwrap();
        let mdir = tmp.path().join("meetings").join(KEY);
        std::fs::create_dir_all(&mdir).unwrap();
        Store {
            mdir,
            old: f("AGENDA_PB20240527.pdf"),
            new: f("AGENDA_PB20240527-REVISED_000.pdf"),
            areas: LocalAreas::shipped(),
            _tmp: tmp,
        }
    }

    fn store(&self, fetcher: &mut FakeFetcher, m: &mut Map<String, Value>, url: &str) -> Vec<String> {
        let mut ctx = Ctx {
            http: fetcher,
            data_dir: self._tmp.path().to_path_buf(),
            cfg: Config::default(),
            dry_run: false,
            window_start: None,
            areas: &self.areas,
        };
        let (r, logs) = vancouver_scrape::log::capture(|| parkboard_store_agenda(&mut ctx, &self.mdir, KEY, m, url));
        r.unwrap();
        logs
    }

    fn agenda_txt(&self) -> String {
        std::fs::read_to_string(self.mdir.join("agenda.txt")).unwrap()
    }

    fn hold_old(&self, m: &mut Map<String, Value>) {
        let mut fetcher = FakeFetcher::new(&[(&self.old, tiny_pdf("Original agenda"))]);
        self.store(&mut fetcher, m, &self.old.clone());
        assert!(self.agenda_txt().contains("Original agenda"));
    }
}

fn agenda_url(m: &Map<String, Value>) -> &str {
    m["agenda"]["url"].as_str().unwrap()
}

#[test]
fn test_first_download() {
    let s = Store::new();
    let mut m = Map::new();
    s.hold_old(&mut m);
    assert_eq!(agenda_url(&m), s.old);
    assert_eq!(m["agenda"]["txt"], "meetings/2024-05-27_regular/agenda.txt");
}

#[test]
fn test_same_name_is_not_fetched_again() {
    let s = Store::new();
    let mut m = Map::new();
    s.hold_old(&mut m);
    let mut fetcher = FakeFetcher::new(&[]);
    s.store(&mut fetcher, &mut m, &s.old);
    assert!(fetcher.got.is_empty());
    assert_eq!(agenda_url(&m), s.old);
}

#[test]
fn test_new_name_replaces_the_agenda() {
    let s = Store::new();
    let mut m = Map::new();
    s.hold_old(&mut m);
    let mut fetcher = FakeFetcher::new(&[(&s.new, tiny_pdf("Revised agenda"))]);
    let logs = s.store(&mut fetcher, &mut m, &s.new);
    assert!(logs.join("\n").contains("the agenda was revised"), "{logs:?}");
    assert_eq!(agenda_url(&m), s.new);
    let text = s.agenda_txt();
    assert!(text.contains("Revised agenda"));
    assert!(!text.contains("Original agenda"));
    assert!(!s.mdir.join("agenda.new.pdf").exists());
}

#[test]
fn test_failed_download_keeps_the_held_agenda() {
    let s = Store::new();
    let mut m = Map::new();
    s.hold_old(&mut m);
    let mut fetcher = FakeFetcher::new(&[]); // the new file 404s
    s.store(&mut fetcher, &mut m, &s.new);
    assert_eq!(agenda_url(&m), s.old);
    assert!(s.agenda_txt().contains("Original agenda"));
    assert!(!s.mdir.join("agenda.new.pdf").exists());
}
