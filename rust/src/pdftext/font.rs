//! Fonts as pdfminer.six's `pdffont.py` builds them: widths, descent,
//! code-to-cid decoding and cid-to-text mapping. Glyph outlines are never
//! read; pdfminer does not read them either.

use std::collections::HashMap;
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object};

use super::cmap::{self, CMap, Cid2Uni, NameError, UnicodeMap};
use super::pdfobj as po;
use super::ps::{KeywordHandler, Obj, StackParser};
use super::tables;

#[derive(Debug)]
pub struct Font {
    /// Widths keyed by cid; None when the entry is not a number.
    widths: HashMap<i64, Option<f64>>,
    /// Core-font widths, keyed by the glyph's text.
    str_widths: HashMap<String, f64>,
    default_width: f64,
    pub descent: f64,
    pub hscale: f64,
    pub vscale: f64,
    pub multibyte: bool,
    pub vertical: bool,
    cid2unicode: Option<Cid2Uni>,
    unicode_map: Option<UnicodeMap>,
    cmap: CMap,
    disps: HashMap<i64, (Option<f64>, f64)>,
    default_disp: (Option<f64>, f64),
}

impl Font {
    fn base(descriptor: Option<&Dictionary>, doc: &Document) -> Font {
        let mut descent = descriptor.map(|d| po::num_value(doc, po::get(d, "Descent"))).unwrap_or(0.0);
        if descent > 0.0 {
            descent = -descent;
        }
        let default_width = descriptor.map(|d| po::num_value(doc, po::get(d, "MissingWidth"))).unwrap_or(0.0);
        Font {
            widths: HashMap::new(),
            str_widths: HashMap::new(),
            default_width,
            descent,
            hscale: 0.001,
            vscale: 0.001,
            multibyte: false,
            vertical: false,
            cid2unicode: None,
            unicode_map: None,
            cmap: CMap::Empty,
            disps: HashMap::new(),
            default_disp: (None, 0.0),
        }
    }

    /// The font pdfminer uses for an unknown font id: `get_font(None, {})`.
    pub fn unknown(doc: &Document) -> Font {
        let mut f = Font::base(None, doc);
        f.cid2unicode = Some(cmap::get_encoding("StandardEncoding", &[]));
        for i in 0..256 {
            f.widths.insert(i, Some(0.0));
        }
        f
    }

    pub fn get_descent(&self) -> f64 {
        self.descent * self.vscale
    }

    pub fn decode(&self, s: &[u8]) -> Vec<u32> {
        if self.multibyte {
            self.cmap.decode(s)
        } else {
            s.iter().map(|&b| b as u32).collect()
        }
    }

    pub fn to_unichr(&self, cid: u32) -> Option<String> {
        if self.multibyte {
            return self.unicode_map.as_ref()?.get(cid);
        }
        if let Some(m) = &self.unicode_map {
            if let Some(t) = m.get(cid) {
                return Some(t);
            }
        }
        self.cid2unicode.as_ref()?.get(&cid).cloned()
    }

    pub fn char_width(&self, cid: u32) -> f64 {
        if let Some(Some(w)) = self.widths.get(&(cid as i64)) {
            return w * self.hscale;
        }
        if !self.str_widths.is_empty() {
            if let Some(t) = self.to_unichr(cid) {
                if let Some(w) = self.str_widths.get(&t) {
                    return w * self.hscale;
                }
            }
        }
        self.default_width * self.hscale
    }

    pub fn char_disp(&self, cid: u32) -> (Option<f64>, f64) {
        *self.disps.get(&(cid as i64)).unwrap_or(&self.default_disp)
    }
}

fn obj_to_ps(doc: &Document, o: &Object) -> Obj {
    match po::resolve(doc, o) {
        Object::Integer(i) => Obj::Int(*i),
        Object::Real(r) => Obj::Real(po::real(*r)),
        Object::Boolean(b) => Obj::Bool(*b),
        Object::Name(n) => match std::str::from_utf8(n) {
            Ok(s) => Obj::Lit(Rc::from(s)),
            Err(_) => Obj::LitBytes(Rc::from(&n[..])),
        },
        Object::String(s, _) => Obj::Str(Rc::from(&s[..])),
        _ => Obj::Null,
    }
}

/// `safe_float` of a width value.
fn width_value(doc: &Document, o: &Object) -> Option<f64> {
    match po::resolve(doc, o) {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(po::real(*r)),
        Object::Boolean(b) => Some(*b as i64 as f64),
        Object::String(s, _) => std::str::from_utf8(s).ok().and_then(|t| t.trim().parse().ok()),
        _ => None,
    }
}

fn simple_encoding(doc: &Document, spec: &Dictionary) -> Cid2Uni {
    let truetype = po::get(spec, "Subtype").map(|s| po::name(doc, s)) == Some("TrueType".into());
    let default = if truetype { "WinAnsiEncoding" } else { "StandardEncoding" };
    match po::get(spec, "Encoding").map(|e| po::resolve(doc, e)) {
        None => cmap::get_encoding(default, &[]),
        Some(Object::Dictionary(d)) => {
            let name = po::get(d, "BaseEncoding").map(|b| po::name(doc, b)).unwrap_or_else(|| default.into());
            let diff: Vec<Obj> =
                po::get(d, "Differences").map(|x| po::list(doc, x).iter().map(|v| obj_to_ps(doc, v)).collect()).unwrap_or_default();
            cmap::get_encoding(&name, &diff)
        }
        Some(Object::Stream(s)) => {
            // A stream is a dict to pdfminer too.
            let d = &s.dict;
            let name = po::get(d, "BaseEncoding").map(|b| po::name(doc, b)).unwrap_or_else(|| default.into());
            let diff: Vec<Obj> =
                po::get(d, "Differences").map(|x| po::list(doc, x).iter().map(|v| obj_to_ps(doc, v)).collect()).unwrap_or_default();
            cmap::get_encoding(&name, &diff)
        }
        Some(other) => cmap::get_encoding(&po::name(doc, other), &[]),
    }
}

fn simple_tounicode(doc: &Document, spec: &Dictionary) -> Result<Option<UnicodeMap>, String> {
    match po::get(spec, "ToUnicode") {
        None => Ok(None),
        Some(t) => {
            let data = po::stream_data(doc, t)?;
            Ok(Some(cmap::parse_tounicode(&data)?))
        }
    }
}

struct Type1Header {
    map: HashMap<u32, String>,
}

impl KeywordHandler for Type1Header {
    fn do_keyword(&mut self, p: &mut StackParser, _pos: usize, kwd: &Obj) -> Result<(), String> {
        if kwd.is_kwd(b"put") {
            let v = p.pop(2);
            if v.len() != 2 {
                return Err("ValueError: Type1 header put".into());
            }
            let key = match &v[0].1 {
                Obj::Int(i) => Some(*i),
                Obj::Bool(b) => Some(*b as i64),
                _ => None,
            };
            if let (Some(key), Obj::Lit(name)) = (key, &v[1].1) {
                p.results.push_back((0, Obj::Array(Rc::new(vec![Obj::Int(key), Obj::Lit(name.clone())]))));
            }
        }
        Ok(())
    }
}

/// `Type1FontHeaderParser.get_encoding` on the cleartext of a font file.
fn type1_header_encoding(data: &[u8]) -> Result<Cid2Uni, String> {
    let mut h = Type1Header { map: HashMap::new() };
    let mut p = StackParser::new(data);
    while let Some((_, o)) = p.next_object(&mut h)? {
        if let Obj::Array(a) = o {
            if let (Obj::Int(cid), Obj::Lit(name)) = (&a[0], &a[1]) {
                match cmap::name2unicode(name) {
                    Ok(u) => {
                        h.map.insert(*cid as u32, u);
                    }
                    Err(NameError::Key) => {}
                    Err(NameError::Value) => return Err("ValueError in Type1 header".into()),
                }
            }
        }
    }
    Ok(h.map)
}

fn type1(doc: &Document, spec: &Dictionary) -> Result<Font, String> {
    let basefont = po::get(spec, "BaseFont").map(|b| po::name(doc, b)).unwrap_or_else(|| "unknown".into());
    let core = tables::CORE_FONTS.iter().find(|c| c.name == basefont);
    let descriptor = po::get(spec, "FontDescriptor").and_then(|d| po::dict(doc, d));
    let mut f;
    if let Some(core) = core {
        f = Font::base(None, doc);
        let mut descent = core.descent.unwrap_or(0.0);
        if descent > 0.0 {
            descent = -descent;
        }
        f.descent = descent;
        f.str_widths = core.widths.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    } else {
        f = Font::base(descriptor, doc);
        let firstchar = po::int_value(doc, po::get(spec, "FirstChar"));
        match po::get(spec, "Widths") {
            Some(w) => {
                for (i, v) in po::list(doc, w).iter().enumerate() {
                    f.widths.insert(i as i64 + firstchar, width_value(doc, v));
                }
            }
            None => {
                for i in 0..256 {
                    f.widths.insert(i + firstchar, Some(0.0));
                }
            }
        }
    }
    f.cid2unicode = Some(simple_encoding(doc, spec));
    f.unicode_map = simple_tounicode(doc, spec)?;
    if core.is_none() && po::get(spec, "Encoding").is_none() {
        if let Some(desc) = descriptor {
            if let Some(ff) = po::get(desc, "FontFile") {
                let length1 = match po::resolve(doc, ff) {
                    Object::Stream(s) => match s.dict.get(b"Length1") {
                        Ok(l) => po::int_value(doc, Some(l)),
                        Err(_) => return Err("KeyError: Length1".into()),
                    },
                    _ => return Err("KeyError: Length1".into()),
                };
                let data = po::stream_data(doc, ff)?;
                let n = (length1.max(0) as usize).min(data.len());
                f.cid2unicode = Some(type1_header_encoding(&data[..n])?);
            }
        }
    }
    Ok(f)
}

fn type3(doc: &Document, spec: &Dictionary) -> Result<Font, String> {
    let descriptor = po::get(spec, "FontDescriptor").and_then(|d| po::dict(doc, d));
    let mut f = Font::base(descriptor, doc);
    let firstchar = po::int_value(doc, po::get(spec, "FirstChar"));
    match po::get(spec, "Widths") {
        Some(w) => {
            for (i, v) in po::list(doc, w).iter().enumerate() {
                f.widths.insert(i as i64 + firstchar, width_value(doc, v));
            }
        }
        None => {
            for i in 0..256 {
                f.widths.insert(i + firstchar, Some(0.0));
            }
        }
    }
    f.cid2unicode = Some(simple_encoding(doc, spec));
    f.unicode_map = simple_tounicode(doc, spec)?;
    let bbox = match descriptor {
        Some(d) if po::get(spec, "FontDescriptor").is_some() => po::rect(doc, po::get(d, "FontBBox")),
        _ => {
            if po::get(spec, "FontBBox").is_none() {
                return Err("KeyError: FontBBox".into());
            }
            po::rect(doc, po::get(spec, "FontBBox"))
        }
    }
    .unwrap_or([0.0; 4]);
    let m: Vec<f64> = po::get(spec, "FontMatrix").map(|x| po::list(doc, x).iter().filter_map(|v| po::number(doc, v)).collect()).unwrap_or_default();
    if m.len() != 6 {
        return Err("ValueError: FontMatrix".into());
    }
    f.descent = bbox[1];
    f.hscale = m[0] * 1.0 + m[2] * 1.0;
    f.vscale = m[1] * 1.0 + m[3] * 1.0;
    Ok(f)
}

/// The cmap of a TrueType font program, inverted to glyph id -> text.
fn truetype_unicode_map(data: &[u8]) -> Result<Option<UnicodeMap>, String> {
    let rd16 = |p: usize| -> Option<u16> { data.get(p..p + 2).map(|b| u16::from_be_bytes([b[0], b[1]])) };
    let rd32 = |p: usize| -> Option<u32> { data.get(p..p + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) };
    let err = || "struct.error in TrueType cmap".to_string();
    // Table directory; a short read leaves the tables found so far.
    let mut tables: HashMap<[u8; 4], (usize, usize)> = HashMap::new();
    if let Some(ntables) = rd16(4) {
        if data.len() >= 12 {
            for i in 0..ntables as usize {
                let at = 12 + 16 * i;
                let Some(rec) = data.get(at..at + 16) else { break };
                let name = [rec[0], rec[1], rec[2], rec[3]];
                let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
                let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
                tables.insert(name, (off, len));
            }
        }
    }
    let Some(&(base, _)) = tables.get(b"cmap") else { return Ok(None) };
    let nsub = rd16(base + 2).ok_or_else(err)? as usize;
    rd16(base).ok_or_else(err)?;
    let mut subtables = Vec::new();
    for i in 0..nsub {
        let at = base + 4 + 8 * i;
        subtables.push((rd16(at).ok_or_else(err)?, rd16(at + 2).ok_or_else(err)?, rd32(at + 4).ok_or_else(err)? as usize));
    }
    let mut order: Vec<u32> = Vec::new();
    let mut char2gid: HashMap<u32, u32> = HashMap::new();
    let mut set = |c: u32, g: u32, order: &mut Vec<u32>| {
        if char2gid.insert(c, g).is_none() {
            order.push(c);
        }
    };
    for (pid, eid, off) in subtables {
        if !(pid == 0 || (pid == 3 && (eid == 1 || eid == 10))) {
            continue;
        }
        let p = base + off;
        let fmt = rd16(p).ok_or_else(err)?;
        rd16(p + 4).ok_or_else(err)?;
        let mut q = p + 6;
        match fmt {
            0 => {
                let b = data.get(q..q + 256).ok_or_else(err)?;
                for (i, g) in b.iter().enumerate() {
                    set(i as u32, *g as u32, &mut order);
                }
            }
            2 => {
                let mut keys = Vec::with_capacity(256);
                for i in 0..256 {
                    keys.push(rd16(q + 2 * i).ok_or_else(err)? as usize);
                }
                q += 512;
                let mut firstbytes = vec![0usize; 8192];
                for (i, k) in keys.iter().enumerate() {
                    firstbytes[k / 8] = i;
                }
                let nhdrs = keys.iter().max().copied().unwrap_or(0) / 8 + 1;
                let mut hdrs = Vec::new();
                for i in 0..nhdrs {
                    let firstcode = rd16(q).ok_or_else(err)? as u32;
                    let entcount = rd16(q + 2).ok_or_else(err)? as u32;
                    let delta = rd16(q + 4).ok_or_else(err)? as i16 as i64;
                    let offset = rd16(q + 6).ok_or_else(err)? as usize;
                    q += 8;
                    hdrs.push((i, firstcode, entcount, delta, q - 2 + offset));
                }
                for (i, firstcode, entcount, delta, pos) in hdrs {
                    if entcount == 0 {
                        continue;
                    }
                    let first = firstcode + ((firstbytes[i] as u32) << 8);
                    for c in 0..entcount {
                        let mut gid = rd16(pos + 2 * c as usize).ok_or_else(err)? as i64;
                        if gid != 0 {
                            gid += delta;
                        }
                        set(first + c, gid as u32, &mut order);
                    }
                }
            }
            4 => {
                let segcount = (rd16(q).ok_or_else(err)? / 2) as usize;
                rd16(q + 6).ok_or_else(err)?;
                q += 8;
                let mut ecs = Vec::new();
                for i in 0..segcount {
                    ecs.push(rd16(q + 2 * i).ok_or_else(err)? as u32);
                }
                q += 2 * segcount + 2;
                let mut scs = Vec::new();
                for i in 0..segcount {
                    scs.push(rd16(q + 2 * i).ok_or_else(err)? as u32);
                }
                q += 2 * segcount;
                let mut idds = Vec::new();
                for i in 0..segcount {
                    idds.push(rd16(q + 2 * i).ok_or_else(err)? as i16 as i64);
                }
                q += 2 * segcount;
                let pos = q;
                let mut idrs = Vec::new();
                for i in 0..segcount {
                    idrs.push(rd16(q + 2 * i).ok_or_else(err)? as usize);
                }
                for k in 0..segcount {
                    let (ec, sc, idd, idr) = (ecs[k], scs[k], idds[k], idrs[k]);
                    if idr != 0 {
                        let mut at = pos + idr;
                        if ec >= sc {
                            for c in sc..=ec {
                                let b = rd16(at).ok_or_else(err)? as i64;
                                at += 2;
                                set(c, ((b + idd) & 0xFFFF) as u32, &mut order);
                            }
                        }
                    } else if ec >= sc {
                        for c in sc..=ec {
                            set(c, ((c as i64 + idd) & 0xFFFF) as u32, &mut order);
                        }
                    }
                }
            }
            _ => return Err(format!("AssertionError: Unhandled cmap format {fmt}")),
        }
    }
    if char2gid.is_empty() {
        return Ok(None);
    }
    let mut m = UnicodeMap::default();
    for c in order {
        let g = char2gid[&c];
        m.insert(g as u64, char::from_u32(c).unwrap_or('\u{FFFD}').to_string());
    }
    Ok(Some(m))
}

fn get_widths(doc: &Document, seq: &[Object]) -> HashMap<i64, Option<f64>> {
    let mut widths = HashMap::new();
    let mut r: Vec<Object> = Vec::new();
    for v in seq {
        let v = po::resolve(doc, v);
        match v {
            Object::Array(a) => {
                if let Some(char1) = r.last() {
                    if let Some(c1) = po::number(doc, char1) {
                        for (i, w) in a.iter().enumerate() {
                            let key = c1 + i as f64;
                            if key.fract() == 0.0 {
                                widths.insert(key as i64, width_value(doc, w));
                            }
                        }
                    }
                    r.clear();
                }
            }
            Object::Integer(_) | Object::Real(_) | Object::Boolean(_) => {
                r.push(v.clone());
                if r.len() == 3 {
                    if let (Object::Integer(a), Object::Integer(b)) = (&r[0], &r[1]) {
                        let w = width_value(doc, &r[2]);
                        for i in *a..=*b {
                            widths.insert(i, w);
                        }
                    }
                    r.clear();
                }
            }
            _ => {}
        }
    }
    widths
}

fn cid_font(doc: &Document, spec: &Dictionary) -> Result<Font, String> {
    let info = po::get(spec, "CIDSystemInfo").and_then(|d| po::dict(doc, d));
    let field = |k: &str| -> Result<String, String> {
        match info.and_then(|d| po::get_r(doc, d, k)) {
            None => Ok("unknown".into()),
            Some(Object::String(s, _)) => Ok(s.iter().map(|&b| b as char).collect()),
            Some(_) => Err(format!("AttributeError: {k} has no decode")),
        }
    };
    let registry = field("Registry")?;
    let ordering = field("Ordering")?;
    let cidcoding = format!("{}-{}", crate::pystr::strip(&registry), crate::pystr::strip(&ordering));
    let cmap_name = match po::get(spec, "Encoding").map(|e| po::resolve(doc, e)) {
        None => "unknown".to_string(),
        Some(Object::Name(_)) => po::name(doc, po::get(spec, "Encoding").unwrap()),
        Some(Object::Dictionary(d)) => match po::get(d, "CMapName") {
            Some(n) => po::name(doc, n),
            None => "unknown".into(),
        },
        Some(Object::Stream(s)) => match s.dict.get(b"CMapName") {
            Ok(n) => po::name(doc, n),
            Err(_) => "unknown".into(),
        },
        Some(other) => po::name(doc, other),
    };
    let cmap = CMap::by_name(&cmap_name);
    let descriptor = po::get(spec, "FontDescriptor").and_then(|d| po::dict(doc, d));
    let ttf = descriptor.and_then(|d| po::get(d, "FontFile2"));
    let mut unicode_map = None;
    if let Some(tu) = po::get(spec, "ToUnicode") {
        if po::is_stream(doc, tu) {
            unicode_map = Some(cmap::parse_tounicode(&po::stream_data(doc, tu)?)?);
        } else {
            let tu_name = po::name(doc, tu);
            let enc = match po::get(spec, "Encoding") {
                Some(e) => po::name(doc, e),
                None => return Err("KeyError: Encoding".into()),
            };
            if ordering.contains("Identity") || tu_name.contains("Identity") || enc.contains("Identity") {
                unicode_map = Some(UnicodeMap { identity: true, ..Default::default() });
            }
        }
    } else if cidcoding == "Adobe-Identity" || cidcoding == "Adobe-UCS" {
        if let Some(ff) = ttf {
            unicode_map = truetype_unicode_map(&po::stream_data(doc, ff)?)?;
        }
    }
    // Predefined to-unicode maps of CJK orderings are not shipped; see CMap::by_name.
    let mut f = Font::base(descriptor, doc);
    f.multibyte = true;
    f.cmap = cmap;
    f.unicode_map = unicode_map;
    f.vertical = cmap.is_vertical();
    if f.vertical {
        let seq = po::get(spec, "W2").map(|x| po::list(doc, x)).unwrap_or(&[]);
        let mut r: Vec<f64> = Vec::new();
        for v in seq {
            match po::resolve(doc, v) {
                Object::Array(a) => {
                    if let Some(&c1) = r.last() {
                        let nums: Vec<f64> = a.iter().map(|x| po::number(doc, x).unwrap_or(0.0)).collect();
                        for (i, t) in nums.chunks_exact(3).enumerate() {
                            let key = c1 as i64 + i as i64;
                            f.widths.insert(key, Some(t[0]));
                            f.disps.insert(key, (Some(t[1]), t[2]));
                        }
                        r.clear();
                    }
                }
                o => {
                    if let Some(n) = po::number(doc, o) {
                        r.push(n);
                        if r.len() == 5 {
                            for i in (r[0] as i64)..=(r[1] as i64) {
                                f.widths.insert(i, Some(r[2]));
                                f.disps.insert(i, (Some(r[3]), r[4]));
                            }
                            r.clear();
                        }
                    }
                }
            }
        }
        let dw2: Vec<f64> = po::get(spec, "DW2").map(|x| po::list(doc, x).iter().filter_map(|v| po::number(doc, v)).collect()).unwrap_or_else(|| vec![880.0, -1000.0]);
        if dw2.len() != 2 {
            return Err("ValueError: DW2".into());
        }
        f.default_disp = (None, dw2[0]);
        f.default_width = dw2[1];
    } else {
        f.widths = po::get(spec, "W").map(|w| get_widths(doc, po::list(doc, w))).unwrap_or_default();
        f.default_width = match po::get(spec, "DW") {
            None => 1000.0,
            Some(d) => po::number(doc, d).unwrap_or(0.0),
        };
    }
    Ok(f)
}

/// `PDFResourceManager.get_font`.
pub fn load_font(doc: &Document, spec: &Dictionary) -> Result<Font, String> {
    let subtype = po::get(spec, "Subtype").map(|s| po::name(doc, s)).unwrap_or_else(|| "Type1".into());
    match subtype.as_str() {
        "Type1" | "MMType1" | "TrueType" => type1(doc, spec),
        "Type3" => type3(doc, spec),
        "CIDFontType0" | "CIDFontType2" => cid_font(doc, spec),
        "Type0" => {
            let Some(d) = po::get(spec, "DescendantFonts") else {
                return Err("KeyError: DescendantFonts".into());
            };
            let dfonts = po::list(doc, d);
            if dfonts.is_empty() {
                return Err("AssertionError: no DescendantFonts".into());
            }
            let mut sub = po::dict(doc, &dfonts[0]).cloned().unwrap_or_default();
            for k in ["Encoding", "ToUnicode"] {
                if let Some(v) = po::get(spec, k) {
                    sub.set(k, po::resolve(doc, v).clone());
                }
            }
            load_font(doc, &sub)
        }
        _ => type1(doc, spec),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_font_widths_by_text() {
        let doc = Document::with_version("1.4");
        let mut spec = Dictionary::new();
        spec.set("Subtype", Object::Name(b"Type1".to_vec()));
        spec.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        let f = load_font(&doc, &spec).unwrap();
        assert_eq!(f.char_width(b'A' as u32), 667.0 * 0.001);
        assert_eq!(f.get_descent(), -207.0 * 0.001);
        assert_eq!(f.to_unichr(0xAE).as_deref(), Some("ﬁ"));
    }
}
