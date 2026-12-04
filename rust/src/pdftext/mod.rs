//! PDF text extraction with pdfplumber's output, byte for byte.
//!
//! scrape.py ran `page.extract_text(x_tolerance=1.5)` from pdfplumber
//! 0.11.9 on pdfminer.six 20251230, and joined pages with form feeds.
//! Downstream parsers read that layout, so this module reproduces it:
//! `interp` is pdfminer's content interpreter, `layout` is pdfplumber's
//! word and line clustering.

pub mod cmap;
pub mod font;
pub mod interp;
pub mod layout;
pub mod pdfobj;
pub mod ps;
pub mod stream;
pub mod tables;

use std::collections::HashSet;

use lopdf::{Dictionary, Document, Object, ObjectId};

use interp::{FontCache, Interp, Matrix};
use pdfobj as po;

const INHERITABLE: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];

/// The pages of a document in pdfminer's order, with inherited attributes.
fn pages(doc: &Document) -> Result<Vec<(ObjectId, Dictionary)>, String> {
    let mut out = Vec::new();
    let catalog = doc.catalog().map_err(|e| format!("catalog: {e}"))?;
    if let Ok(root) = catalog.get(b"Pages") {
        let mut visited = HashSet::new();
        walk(doc, root, catalog, &mut visited, &mut out)?;
    }
    if out.is_empty() {
        for (id, obj) in doc.objects.iter() {
            if let Object::Dictionary(d) = obj {
                if d.get(b"Type").ok().is_some_and(|t| matches!(t, Object::Name(n) if n == b"Page")) {
                    out.push((*id, d.clone()));
                }
            }
        }
    }
    Ok(out)
}

fn walk(
    doc: &Document,
    obj: &Object,
    parent: &Dictionary,
    visited: &mut HashSet<ObjectId>,
    out: &mut Vec<(ObjectId, Dictionary)>,
) -> Result<(), String> {
    let Object::Reference(id) = obj else {
        return Err("AttributeError: page tree node is not a reference".into());
    };
    let mut props = po::dict(doc, obj).cloned().unwrap_or_default();
    if !visited.insert(*id) {
        return Ok(());
    }
    for k in INHERITABLE {
        if props.get(k.as_bytes()).is_err() {
            if let Ok(v) = parent.get(k.as_bytes()) {
                props.set(k, v.clone());
            }
        }
    }
    let typ = props.get(b"Type").ok().or_else(|| props.get(b"type").ok()).cloned();
    let is = |n: &[u8]| matches!(&typ, Some(Object::Name(x)) if x == n);
    if is(b"Pages") && props.get(b"Kids").is_ok() {
        let kids = po::list(doc, props.get(b"Kids").unwrap()).to_vec();
        for kid in &kids {
            walk(doc, kid, &props, visited, out)?;
        }
    } else if is(b"Page") {
        out.push((*id, props));
    }
    Ok(())
}

/// pdfplumber's `_normalize_box`: sorted corners, swapped when rotated.
fn normalize_box(doc: &Document, o: Option<&Object>, rotation: i64) -> Result<[f64; 4], String> {
    let Some(o) = o else { return Err("TypeError: MediaBox is None".into()) };
    let items = po::list(doc, o);
    if items.len() != 4 {
        return Err("bad box".into());
    }
    let mut v = [0.0; 4];
    for (i, x) in items.iter().enumerate() {
        v[i] = match po::resolve(doc, x) {
            Object::Integer(n) => *n as f64,
            Object::Real(r) => po::real(*r),
            _ => return Err("MalformedPDFException: box".into()),
        };
    }
    let (x0, x1) = if v[0] <= v[2] { (v[0], v[2]) } else { (v[2], v[0]) };
    let (y0, y1) = if v[1] <= v[3] { (v[1], v[3]) } else { (v[3], v[1]) };
    Ok(if rotation == 90 || rotation == 270 { [y0, x0, y1, x1] } else { [x0, y0, x1, y1] })
}

fn page_text(doc: &Document, cache: &mut FontCache, attrs: &Dictionary) -> Result<String, String> {
    // pdfplumber's page geometry.
    let rot_obj = attrs.get(b"Rotate").ok().map(|r| po::resolve(doc, r));
    let rotation = match rot_obj {
        Some(Object::Integer(r)) => r.rem_euclid(360),
        Some(Object::Real(r)) => (po::real(*r).rem_euclid(360.0)) as i64,
        _ => 0,
    };
    let mb_raw = normalize_box(doc, attrs.get(b"MediaBox").ok(), rotation)?;
    let mb_height = mb_raw[3] - mb_raw[1];
    let mediabox = [mb_raw[0], mb_height - mb_raw[3], mb_raw[2], mb_height - mb_raw[1]];
    for b in ["CropBox", "TrimBox", "BleedBox", "ArtBox"] {
        if let Ok(o) = attrs.get(b.as_bytes()) {
            normalize_box(doc, Some(o), rotation)?;
        }
    }
    let height = mediabox[3] - mediabox[1];
    let (mb_x0, mb_top) = (mediabox[0], mediabox[1]);

    // pdfminer's page: raw MediaBox, Rotate, Resources, Contents.
    let mb = po::rect(doc, attrs.get(b"MediaBox").ok()).unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let rotate = (po::int_value(doc, attrs.get(b"Rotate").ok()) + 360).rem_euclid(360);
    let (x0, y0, x1, y1) = (mb[0], mb[1], mb[2], mb[3]);
    let ctm: Matrix = match rotate {
        90 => (0.0, -1.0, 1.0, 0.0, -y0, x1),
        180 => (-1.0, 0.0, 0.0, -1.0, x1, y1),
        270 => (0.0, 1.0, -1.0, 0.0, y1, -x0),
        _ => (1.0, 0.0, 0.0, 1.0, -x0, -y0),
    };
    let resources = attrs.get(b"Resources").ok().and_then(|r| po::dict(doc, r)).cloned();
    let contents: Vec<Object> = match attrs.get(b"Contents").ok() {
        None => Vec::new(),
        Some(c) => match po::resolve(doc, c) {
            Object::Array(a) => a.clone(),
            _ => vec![c.clone()],
        },
    };
    let mut it = Interp::new(doc, cache);
    let mut parents = Vec::new();
    it.render_contents(resources.as_ref(), &contents, ctm, &mut parents)?;
    let chars: Vec<layout::Char> = it
        .chars
        .into_iter()
        .map(|c| {
            let (mut cx0, mut cx1) = (c.x0, c.x1);
            if mb_x0 != 0.0 {
                cx0 += mb_x0;
                cx1 += mb_x0;
            }
            layout::Char {
                text: c.text,
                x0: cx0,
                x1: cx1,
                top: (height - c.y1) + mb_top,
                bottom: (height - c.y0) + mb_top,
                upright: c.upright,
            }
        })
        .collect();
    Ok(layout::extract_text(&chars))
}

/// The text of each page, or an error where pdfplumber would raise.
pub fn extract_pages(data: &[u8]) -> Result<Vec<String>, String> {
    let doc = Document::load_mem(data).map_err(|e| format!("load: {e}"))?;
    let pages = pages(&doc)?;
    let mut cache = FontCache::default();
    let mut out = Vec::with_capacity(pages.len());
    for (_, attrs) in &pages {
        out.push(page_text(&doc, &mut cache, attrs)?);
    }
    Ok(out)
}

/// The sidecar text: pages joined by form feeds.
pub fn extract_text(data: &[u8]) -> Result<(String, usize), String> {
    let pages = std::panic::catch_unwind(|| extract_pages(data)).map_err(|_| "panic in text extraction".to_string())??;
    Ok((pages.join("\u{c}"), pages.len()))
}
