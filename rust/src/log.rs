//! Logging as scrape.py sets it up: `%(asctime)s %(levelname)s %(message)s`
//! to stderr, and to a rotating `scrape.log` when a log dir is given
//! (2,000,000 bytes, five backups, like RotatingFileHandler).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 2_000_000;
const BACKUPS: u32 = 5;

struct FileSink {
    path: PathBuf,
    file: File,
    size: u64,
}

static SINK: Mutex<Option<FileSink>> = Mutex::new(None);

/// Also write the log to `<dir>/scrape.log`.
pub fn init_file(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("scrape.log");
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let size = file.metadata()?.len();
    *SINK.lock().unwrap() = Some(FileSink { path, file, size });
    Ok(())
}

fn rollover(s: &mut FileSink) {
    let name = |i: u32| PathBuf::from(format!("{}.{i}", s.path.display()));
    for i in (1..BACKUPS).rev() {
        if name(i).exists() {
            let _ = std::fs::rename(name(i), name(i + 1));
        }
    }
    let _ = std::fs::rename(&s.path, name(1));
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(&s.path) {
        s.file = f;
        s.size = 0;
    }
}

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Run `f` and return what it logged on this thread, as `LEVEL:message`
/// lines (the form of unittest's assertLogs).
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    CAPTURE.with(|c| *c.borrow_mut() = Some(Vec::new()));
    let r = f();
    let lines = CAPTURE.with(|c| c.borrow_mut().take().unwrap_or_default());
    (r, lines)
}

pub fn emit(level: &str, msg: &str) {
    let captured = CAPTURE.with(|c| {
        if let Some(v) = c.borrow_mut().as_mut() {
            v.push(format!("{level}:scrape:{msg}"));
            true
        } else {
            false
        }
    });
    if captured {
        return;
    }
    let now = chrono::Local::now();
    let line = format!("{},{:03} {level} {msg}\n", now.format("%Y-%m-%d %H:%M:%S"), now.timestamp_subsec_millis());
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(s) = SINK.lock().unwrap().as_mut() {
        if s.size + line.chars().count() as u64 >= MAX_BYTES {
            rollover(s);
        }
        if s.file.write_all(line.as_bytes()).is_ok() {
            s.size += line.len() as u64;
        }
    }
}

#[macro_export]
macro_rules! info {
    ($($t:tt)*) => { $crate::log::emit("INFO", &format!($($t)*)) };
}

#[macro_export]
macro_rules! warning {
    ($($t:tt)*) => { $crate::log::emit("WARNING", &format!($($t)*)) };
}

#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::log::emit("ERROR", &format!($($t)*)) };
}
