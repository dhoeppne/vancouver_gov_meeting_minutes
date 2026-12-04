//! Stream data as pdfminer.six's `PDFStream.get_data` returns it.

use lopdf::{Document, Object};

use super::pdfobj as po;

/// `decompress_corrupted`: inflate byte by byte, keep what came out when
/// only the checksum is broken.
fn inflate_corrupted(data: &[u8]) -> Vec<u8> {
    let mut d = flate2::Decompress::new(true);
    let mut out: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    for (i, b) in data.iter().enumerate() {
        let mut input: &[u8] = std::slice::from_ref(b);
        loop {
            let before_in = d.total_in();
            let before_out = d.total_out();
            match d.decompress(input, &mut buf, flate2::FlushDecompress::None) {
                Ok(status) => {
                    let produced = (d.total_out() - before_out) as usize;
                    out.extend_from_slice(&buf[..produced]);
                    let consumed = (d.total_in() - before_in) as usize;
                    input = &input[consumed..];
                    if matches!(status, flate2::Status::StreamEnd) {
                        // zlib keeps data after the end as unused_data.
                        return out;
                    }
                    if input.is_empty() && produced < buf.len() {
                        break;
                    }
                }
                Err(_) => {
                    if i < data.len().saturating_sub(3) {
                        return Vec::new();
                    }
                    return out;
                }
            }
        }
    }
    out
}

fn first_filter(doc: &Document, s: &lopdf::Stream) -> Option<String> {
    let f = po::get(&s.dict, "Filter")?;
    match po::resolve(doc, f) {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        Object::Array(a) => a.first().map(|x| po::name(doc, x)),
        _ => None,
    }
}

/// The decoded bytes of a stream object (empty when it is not a stream).
pub fn data(doc: &Document, o: &Object) -> Result<Vec<u8>, String> {
    let Object::Stream(s) = po::resolve(doc, o) else { return Ok(Vec::new()) };
    let filter = first_filter(doc, s);
    if filter.is_none() {
        return Ok(s.content.clone());
    }
    match s.decompressed_content() {
        Ok(d) => Ok(d),
        Err(e) => match filter.as_deref() {
            Some("FlateDecode") | Some("Fl") => Ok(inflate_corrupted(&s.content)),
            Some("DCTDecode") | Some("JBIG2Decode") | Some("JPXDecode") => Ok(s.content.clone()),
            _ => Err(format!("stream decode: {e}")),
        },
    }
}
