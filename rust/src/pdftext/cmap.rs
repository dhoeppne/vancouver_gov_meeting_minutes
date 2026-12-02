//! Character maps: ToUnicode CMaps, encodings and glyph names, as in
//! pdfminer.six's `cmapdb.py` and `encodingdb.py`.

use std::collections::HashMap;
use std::rc::Rc;

use super::ps::{literal_name, KeywordHandler, Obj, StackParser};
use super::tables;

/// Why a glyph name did not map: pdfminer raises KeyError or ValueError.
#[derive(Debug, PartialEq)]
pub enum NameError {
    Key,
    Value,
}

fn glyph(name: &str) -> Option<&'static str> {
    tables::GLYPHLIST.binary_search_by(|(n, _)| (*n).cmp(name)).ok().map(|i| tables::GLYPHLIST[i].1)
}

fn strip_chars<'a>(s: &'a str, set: &[char]) -> &'a str {
    s.trim_matches(|c| set.contains(&c))
}

fn hex_prefix(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_hexdigit())
}

/// Python's `int(s, 16)` on the strings name2unicode passes it.
fn py_hex(s: &str) -> Result<u32, NameError> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u32::from_str_radix(t, 16).map_err(|_| NameError::Value)
}

fn chr(cp: u32) -> Result<char, NameError> {
    if cp > 0x10FFFF {
        return Err(NameError::Value);
    }
    // A lone surrogate is a valid Python str but not a Rust char.
    Ok(char::from_u32(cp).unwrap_or('\u{FFFD}'))
}

/// `name2unicode` of pdfminer, with its quirks.
pub fn name2unicode(name: &str) -> Result<String, NameError> {
    let name = name.split('.').next().unwrap_or("");
    let components: Vec<&str> = name.split('_').collect();
    if components.len() > 1 {
        let mut out = String::new();
        for c in components {
            out.push_str(&name2unicode(c)?);
        }
        return Ok(out);
    }
    if let Some(u) = glyph(name) {
        return Ok(u.to_string());
    }
    if name.starts_with("uni") {
        let rest = strip_chars(name, &['u', 'n', 'i']);
        if hex_prefix(rest) && rest.chars().count() % 4 == 0 {
            let chars: Vec<char> = rest.chars().collect();
            let mut digits = Vec::new();
            for chunk in chars.chunks(4) {
                let s: String = chunk.iter().collect();
                digits.push(py_hex(&s)?);
            }
            for d in &digits {
                if 55295 < *d && *d < 57344 {
                    return Err(NameError::Key);
                }
            }
            let mut out = String::new();
            for d in digits {
                out.push(chr(d)?);
            }
            return Ok(out);
        }
    } else if name.starts_with('u') {
        let rest = strip_chars(name, &['u']);
        let n = rest.chars().count();
        if hex_prefix(rest) && (4..=6).contains(&n) {
            let d = py_hex(rest)?;
            if 55295 < d && d < 57344 {
                return Err(NameError::Key);
            }
            return Ok(chr(d)?.to_string());
        }
    }
    Err(NameError::Key)
}

pub type Cid2Uni = HashMap<u32, String>;

fn table(rows: &[(u32, &str)]) -> Cid2Uni {
    rows.iter().map(|(k, v)| (*k, v.to_string())).collect()
}

/// `EncodingDB.get_encoding`: a base encoding plus Differences.
pub fn get_encoding(name: &str, diff: &[Obj]) -> Cid2Uni {
    let mut m = match name {
        "MacRomanEncoding" => table(tables::MAC_ROMAN_ENCODING),
        "WinAnsiEncoding" => table(tables::WIN_ANSI_ENCODING),
        "PDFDocEncoding" => table(tables::PDF_DOC_ENCODING),
        _ => table(tables::STANDARD_ENCODING),
    };
    let mut cid: i64 = 0;
    for x in diff {
        match x {
            Obj::Int(i) => cid = *i,
            Obj::Bool(b) => cid = *b as i64,
            Obj::Lit(n) => {
                if let Ok(u) = name2unicode(n) {
                    if cid >= 0 {
                        m.insert(cid as u32, u);
                    }
                }
                cid += 1;
            }
            Obj::LitBytes(_) => cid += 1,
            _ => {}
        }
    }
    m
}

/// Decode UTF-16BE, dropping invalid units: `bytes.decode("UTF-16BE", "ignore")`.
pub fn utf16be_ignore(b: &[u8]) -> String {
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    char::decode_utf16(units.into_iter()).filter_map(|r| r.ok()).collect()
}

pub fn nunpack(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |acc, &c| acc.wrapping_shl(8) | c as u64)
}

/// A unicode map: cid to text.
#[derive(Default, Debug)]
pub struct UnicodeMap {
    pub map: HashMap<u32, String>,
    /// IdentityUnicodeMap: the cid is the code point.
    pub identity: bool,
}

impl UnicodeMap {
    pub fn get(&self, cid: u32) -> Option<String> {
        if self.identity {
            return Some(char::from_u32(cid).unwrap_or('\u{FFFD}').to_string());
        }
        self.map.get(&cid).cloned()
    }

    /// `FileUnicodeMap.add_cid2unichr`.
    pub fn add(&mut self, cid: u64, code: &Obj) -> Result<(), String> {
        let text = match code {
            Obj::Lit(n) => name2unicode(n).map_err(|e| format!("name2unicode {n}: {e:?}"))?,
            Obj::LitBytes(_) => return Err("name2unicode on bytes".into()),
            Obj::Str(b) => utf16be_ignore(b),
            Obj::Int(i) => {
                if *i < 0 || *i > 0x10FFFF {
                    return Err("chr() arg not in range".into());
                }
                char::from_u32(*i as u32).unwrap_or('\u{FFFD}').to_string()
            }
            Obj::Bool(b) => char::from_u32(*b as u32).unwrap().to_string(),
            _ => return Err("PDFTypeError in add_cid2unichr".into()),
        };
        self.insert(cid, text);
        Ok(())
    }

    pub fn insert(&mut self, cid: u64, text: String) {
        let cid = cid as u32;
        if text == "\u{a0}" && self.map.get(&cid).map(|s| s.as_str()) == Some(" ") {
            return;
        }
        self.map.insert(cid, text);
    }
}

struct CMapParser<'m> {
    map: &'m mut UnicodeMap,
    in_cmap: bool,
}

fn bytes_of(o: &Obj) -> Option<&[u8]> {
    match o {
        Obj::Str(b) => Some(b),
        _ => None,
    }
}

/// Python's `struct.pack(">L", v)[-vlen:]`, prefixed.
fn packed(prefix: &[u8], v: u64, vlen: usize) -> Result<Vec<u8>, String> {
    if v > u32::MAX as u64 {
        return Err("struct.error: argument out of range".into());
    }
    let be = (v as u32).to_be_bytes();
    let mut out = prefix.to_vec();
    // `[-0:]` is the whole slice in Python.
    let vlen = if vlen == 0 { 4 } else { vlen.min(4) };
    out.extend_from_slice(&be[4 - vlen..]);
    Ok(out)
}

impl KeywordHandler for CMapParser<'_> {
    fn do_keyword(&mut self, p: &mut StackParser, pos: usize, kwd: &Obj) -> Result<(), String> {
        let Obj::Kwd(k) = kwd else { return Ok(()) };
        match &k[..] {
            b"begincmap" => {
                self.in_cmap = true;
                p.popall();
                return Ok(());
            }
            b"endcmap" => {
                self.in_cmap = false;
                return Ok(());
            }
            _ => {}
        }
        if !self.in_cmap {
            return Ok(());
        }
        match &k[..] {
            b"def" => {
                let v = p.pop(2);
                if v.len() != 2 {
                    return Err("ValueError: not enough values to unpack (def)".into());
                }
                // set_attr: only WMode matters, and not for a unicode map.
            }
            b"usecmap" => {
                let v = p.pop(1);
                if v.len() != 1 {
                    return Err("ValueError: not enough values to unpack (usecmap)".into());
                }
            }
            b"begincodespacerange" | b"endcodespacerange" | b"begincidrange" | b"begincidchar" | b"beginbfrange"
            | b"beginbfchar" | b"beginnotdefrange" | b"endnotdefrange" => {
                p.popall();
            }
            b"endcidrange" => {
                let objs: Vec<Obj> = p.popall().into_iter().map(|(_, o)| o).collect();
                for t in objs.chunks_exact(3) {
                    let (Some(sb), Some(eb), Obj::Int(cid)) = (bytes_of(&t[0]), bytes_of(&t[1]), &t[2]) else {
                        continue;
                    };
                    if sb.len() != eb.len() {
                        continue;
                    }
                    let sp = &sb[..sb.len().saturating_sub(4)];
                    let ep = &eb[..eb.len().saturating_sub(4)];
                    if sp != ep {
                        continue;
                    }
                    let svar = &sb[sb.len().saturating_sub(4)..];
                    let evar = &eb[eb.len().saturating_sub(4)..];
                    let (start, end) = (nunpack(svar), nunpack(evar));
                    if end >= start {
                        for i in 0..=(end - start) {
                            let x = packed(sp, start + i, svar.len())?;
                            self.map.add((*cid as u64).wrapping_add(i), &Obj::Str(Rc::from(x)))?;
                        }
                    }
                }
            }
            b"endcidchar" => {
                let objs: Vec<Obj> = p.popall().into_iter().map(|(_, o)| o).collect();
                for t in objs.chunks_exact(2) {
                    if let (Obj::Int(cid), Obj::Str(_)) = (&t[0], &t[1]) {
                        self.map.add(*cid as u64, &t[1])?;
                    }
                }
            }
            b"endbfrange" => {
                let objs: Vec<Obj> = p.popall().into_iter().map(|(_, o)| o).collect();
                for t in objs.chunks_exact(3) {
                    let (Some(sb), Some(eb)) = (bytes_of(&t[0]), bytes_of(&t[1])) else { continue };
                    if sb.len() != eb.len() {
                        continue;
                    }
                    let (start, end) = (nunpack(sb), nunpack(eb));
                    match &t[2] {
                        Obj::Array(codes) => {
                            if end >= start {
                                for (cid, v) in (start..=end).zip(codes.iter()) {
                                    self.map.add(cid, v)?;
                                }
                            }
                        }
                        Obj::Str(code) => {
                            let var = &code[code.len().saturating_sub(4)..];
                            let base = nunpack(var);
                            let prefix = &code[..code.len().saturating_sub(4)];
                            if end >= start {
                                for i in 0..=(end - start) {
                                    let x = packed(prefix, base + i, var.len())?;
                                    self.map.add(start + i, &Obj::Str(Rc::from(x)))?;
                                }
                            }
                        }
                        _ => return Err("AssertionError in endbfrange".into()),
                    }
                }
            }
            b"endbfchar" => {
                let objs: Vec<Obj> = p.popall().into_iter().map(|(_, o)| o).collect();
                for t in objs.chunks_exact(2) {
                    if let (Obj::Str(cid), Obj::Str(_)) = (&t[0], &t[1]) {
                        self.map.add(nunpack(cid), &t[1])?;
                    }
                }
            }
            _ => p.push((pos, kwd.clone())),
        }
        Ok(())
    }
}

/// Parse a ToUnicode CMap stream into a unicode map.
pub fn parse_tounicode(data: &[u8]) -> Result<UnicodeMap, String> {
    let mut map = UnicodeMap::default();
    let mut parser = StackParser::new(data);
    let mut h = CMapParser { map: &mut map, in_cmap: true };
    // run(): nextobject until PSEOF; results never fill for this parser.
    while parser.next_object(&mut h)?.is_some() {}
    Ok(map)
}

/// The code-to-cid map of a CID font.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CMap {
    /// Two bytes per code (Identity-H / Identity-V).
    Identity { vertical: bool },
    /// One byte per code (OneByteIdentityH / V).
    IdentityByte { vertical: bool },
    /// A CMap pdfminer cannot find: it decodes to nothing.
    Empty,
}

impl CMap {
    pub fn by_name(name: &str) -> CMap {
        match name {
            "Identity-H" | "DLIdent-H" => CMap::Identity { vertical: false },
            "Identity-V" | "DLIdent-V" => CMap::Identity { vertical: true },
            "OneByteIdentityH" => CMap::IdentityByte { vertical: false },
            "OneByteIdentityV" => CMap::IdentityByte { vertical: true },
            // Predefined CJK CMaps ship as data in pdfminer; none occur in
            // the archive. They decode to nothing here.
            _ => CMap::Empty,
        }
    }

    pub fn is_vertical(&self) -> bool {
        matches!(self, CMap::Identity { vertical: true } | CMap::IdentityByte { vertical: true })
    }

    pub fn decode(&self, code: &[u8]) -> Vec<u32> {
        match self {
            CMap::Identity { .. } => code.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).collect(),
            CMap::IdentityByte { .. } => code.iter().map(|&c| c as u32).collect(),
            CMap::Empty => Vec::new(),
        }
    }
}

pub fn lit_name(o: &Obj) -> String {
    literal_name(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_names() {
        assert_eq!(name2unicode("A").unwrap(), "A");
        assert_eq!(name2unicode("uni00410042").unwrap(), "AB");
        assert_eq!(name2unicode("u1F600").unwrap(), "😀");
        assert_eq!(name2unicode("f_i").unwrap(), "fi");
        assert_eq!(name2unicode("space.alt").unwrap(), " ");
        assert_eq!(name2unicode("glyph12"), Err(NameError::Key));
        assert_eq!(name2unicode("uniD800"), Err(NameError::Key));
    }

    #[test]
    fn tounicode_ranges() {
        let src = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
            /CMapName /Adobe-Identity-UCS def
            1 begincodespacerange <0000> <FFFF> endcodespacerange
            2 beginbfchar <0003> <0020> <0011> <00660069> endbfchar
            1 beginbfrange <0024> <0026> <0041> endbfrange
            1 beginbfrange <0030> <0031> [<0061> <0062>] endbfrange
            endcmap CMapName currentdict /CMap defineresource pop end end";
        let m = parse_tounicode(src).unwrap();
        assert_eq!(m.get(3).as_deref(), Some(" "));
        assert_eq!(m.get(0x11).as_deref(), Some("fi"));
        assert_eq!(m.get(0x25).as_deref(), Some("B"));
        assert_eq!(m.get(0x31).as_deref(), Some("b"));
    }
}
