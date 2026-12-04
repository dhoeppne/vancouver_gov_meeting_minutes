//! Access to PDF objects with pdfminer.six's lenient value rules.
//!
//! pdfminer resolves references lazily and, outside strict mode, turns a
//! value of the wrong type into an empty one. These helpers do the same
//! over lopdf objects.

use lopdf::{Document, Object, ObjectId};

pub fn resolve<'a>(doc: &'a Document, mut o: &'a Object) -> &'a Object {
    for _ in 0..32 {
        match o {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(t) => o = t,
                Err(_) => return &Object::Null,
            },
            _ => return o,
        }
    }
    &Object::Null
}

pub fn ref_id(o: &Object) -> Option<ObjectId> {
    match o {
        Object::Reference(id) => Some(*id),
        _ => None,
    }
}

/// The dictionary of a dict or a stream; pdfminer's `dict_value`.
pub fn dict<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a lopdf::Dictionary> {
    match resolve(doc, o) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

/// Only a real dictionary: `isinstance(x, dict)`.
pub fn plain_dict<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a lopdf::Dictionary> {
    match resolve(doc, o) {
        Object::Dictionary(d) => Some(d),
        _ => None,
    }
}

pub fn get<'a>(d: &'a lopdf::Dictionary, key: &str) -> Option<&'a Object> {
    d.get(key.as_bytes()).ok()
}

pub fn get_r<'a>(doc: &'a Document, d: &'a lopdf::Dictionary, key: &str) -> Option<&'a Object> {
    get(d, key).map(|o| resolve(doc, o)).filter(|o| !matches!(o, Object::Null))
}

pub fn list<'a>(doc: &'a Document, o: &'a Object) -> &'a [Object] {
    match resolve(doc, o) {
        Object::Array(a) => a,
        _ => &[],
    }
}

/// An f32 PDF real, widened as Python would have parsed its decimal text.
pub fn real(r: f32) -> f64 {
    let s = format!("{r}");
    s.parse::<f64>().unwrap_or(r as f64)
}

/// A number, or None: `isinstance(x, (int, float))` after resolving.
pub fn number(doc: &Document, o: &Object) -> Option<f64> {
    match resolve(doc, o) {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(real(*r)),
        Object::Boolean(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// pdfminer's `num_value`: a number, else 0.
pub fn num_value(doc: &Document, o: Option<&Object>) -> f64 {
    o.and_then(|o| number(doc, o)).unwrap_or(0.0)
}

/// pdfminer's `int_value`: an int, else 0.
pub fn int_value(doc: &Document, o: Option<&Object>) -> i64 {
    match o.map(|o| resolve(doc, o)) {
        Some(Object::Integer(i)) => *i,
        Some(Object::Boolean(b)) => *b as i64,
        _ => 0,
    }
}

/// `literal_name` of a PDF object: a name's text, else Python's `str()`.
pub fn name(doc: &Document, o: &Object) -> String {
    match resolve(doc, o) {
        Object::Name(n) => match std::str::from_utf8(n) {
            Ok(s) => s.to_string(),
            Err(_) => crate::pdftext::ps::py_bytes_repr(n),
        },
        Object::Null => "None".to_string(),
        Object::Integer(i) => i.to_string(),
        Object::String(s, _) => crate::pdftext::ps::py_bytes_repr(s),
        _ => String::from("?"),
    }
}

pub fn is_name(doc: &Document, o: &Object, n: &str) -> bool {
    matches!(resolve(doc, o), Object::Name(x) if x == n.as_bytes())
}

/// The decoded data of a stream; empty when it is not a stream.
pub fn stream_data(doc: &Document, o: &Object) -> Result<Vec<u8>, String> {
    match resolve(doc, o) {
        Object::Stream(s) => {
            if s.dict.get(b"Filter").is_err() {
                return Ok(s.content.clone());
            }
            s.decompressed_content().map_err(|e| format!("stream decode: {e}"))
        }
        _ => Ok(Vec::new()),
    }
}

pub fn is_stream(doc: &Document, o: &Object) -> bool {
    matches!(resolve(doc, o), Object::Stream(_))
}

/// A rect of four numbers, as `parse_rect`/`safe_rect_list` read it.
pub fn rect(doc: &Document, o: Option<&Object>) -> Option<[f64; 4]> {
    let o = o?;
    let a = list(doc, o);
    if a.len() < 4 {
        return None;
    }
    let mut r = [0.0; 4];
    for (i, v) in a.iter().take(4).enumerate() {
        r[i] = number(doc, v)?;
    }
    Some(r)
}
