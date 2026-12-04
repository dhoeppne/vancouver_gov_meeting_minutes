//! Extract PDF text the way scrape.py does, for comparing extractors.
//!
//! `pdftext FILE.pdf` prints the text. `pdftext --batch ROOT OUT LIST`
//! extracts each relative path in LIST under ROOT into OUT/<path>.txt.

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 5 && args[1] == "--batch" {
        let (root, out) = (Path::new(&args[2]), Path::new(&args[3]));
        let list = std::fs::read_to_string(&args[4]).expect("list");
        let rels: Vec<&str> = list.lines().filter(|l| !l.is_empty()).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(rel) = rels.get(i) else { break };
                    let data = std::fs::read(root.join(rel)).expect("read");
                    let dest = out.join(format!("{}.txt", &rel[..rel.len() - 4]));
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    match vancouver_scrape::pdftext::extract_text(&data) {
                        Ok((text, _)) => std::fs::write(&dest, text).unwrap(),
                        Err(e) => {
                            eprintln!("{rel}: {e}");
                            let _ = std::fs::remove_file(&dest);
                        }
                    }
                });
            }
        });
        return;
    }
    let data = std::fs::read(&args[1]).expect("read");
    match vancouver_scrape::pdftext::extract_text(&data) {
        Ok((text, _)) => print!("{text}"),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
