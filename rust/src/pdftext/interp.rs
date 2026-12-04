//! The content-stream interpreter of pdfminer.six (`pdfinterp.py`,
//! `pdfdevice.py`, `layout.LTChar`), reduced to what makes characters.
//!
//! The arithmetic follows pdfminer step by step, in the same order, so
//! that each character gets the same float coordinates. pdfplumber's line
//! and word clustering compares those floats with tolerances, so a
//! difference in the last bit could move a character to another line.

use std::collections::HashMap;
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object, ObjectId};

use super::font::{load_font, Font};
use super::pdfobj as po;
use super::ps::{literal_name, KeywordHandler, Obj, StackParser};

pub type Matrix = (f64, f64, f64, f64, f64, f64);
pub const IDENTITY: Matrix = (1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

pub fn mult_matrix(m1: Matrix, m0: Matrix) -> Matrix {
    let (a1, b1, c1, d1, e1, f1) = m1;
    let (a0, b0, c0, d0, e0, f0) = m0;
    (
        a0 * a1 + c0 * b1,
        b0 * a1 + d0 * b1,
        a0 * c1 + c0 * d1,
        b0 * c1 + d0 * d1,
        a0 * e1 + c0 * f1 + e0,
        b0 * e1 + d0 * f1 + f0,
    )
}

fn translate_matrix(m: Matrix, v: (f64, f64)) -> Matrix {
    let (a, b, c, d, e, f) = m;
    let (x, y) = v;
    (a, b, c, d, x * a + y * c + e, x * b + y * d + f)
}

fn apply_matrix_pt(m: Matrix, v: (f64, f64)) -> (f64, f64) {
    let (a, b, c, d, e, f) = m;
    let (x, y) = v;
    (a * x + c * y + e, b * x + d * y + f)
}

/// `apply_matrix_rect`: the box around the four transformed corners.
fn apply_matrix_rect(m: Matrix, r: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let (x0, y0, x1, y1) = r;
    let (left1, bottom1) = apply_matrix_pt(m, (x0, y0));
    let (right1, bottom2) = apply_matrix_pt(m, (x1, y0));
    let (right2, top1) = apply_matrix_pt(m, (x1, y1));
    let (left2, top2) = apply_matrix_pt(m, (x0, y1));
    (
        py_min(&[left1, left2, right1, right2]),
        py_min(&[bottom1, bottom2, top1, top2]),
        py_max(&[left1, left2, right1, right2]),
        py_max(&[bottom1, bottom2, top1, top2]),
    )
}

/// Python's min(): the first of equal values, NaN-unaware like `<`.
fn py_min(v: &[f64]) -> f64 {
    let mut m = v[0];
    for &x in &v[1..] {
        if x < m {
            m = x;
        }
    }
    m
}

fn py_max(v: &[f64]) -> f64 {
    let mut m = v[0];
    for &x in &v[1..] {
        if x > m {
            m = x;
        }
    }
    m
}

/// One character, with pdfminer's coordinates (y up, page-relative).
#[derive(Debug, Clone)]
pub struct RawChar {
    pub text: String,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub upright: bool,
}

#[derive(Clone)]
struct TextState {
    font: Option<Rc<Font>>,
    fontsize: f64,
    charspace: f64,
    wordspace: f64,
    scaling: f64,
    leading: f64,
    rise: f64,
    matrix: Matrix,
    linematrix: (f64, f64),
}

impl TextState {
    fn new() -> Self {
        TextState {
            font: None,
            fontsize: 0.0,
            charspace: 0.0,
            wordspace: 0.0,
            scaling: 100.0,
            leading: 0.0,
            rise: 0.0,
            matrix: IDENTITY,
            linematrix: (0.0, 0.0),
        }
    }
}

/// Fonts shared by every page of a document, by object id.
#[derive(Default)]
pub struct FontCache {
    fonts: HashMap<ObjectId, Rc<Font>>,
}

/// `safe_float`.
fn safe_float(o: &Obj) -> Option<f64> {
    match o {
        Obj::Int(i) => Some(*i as f64),
        Obj::Real(r) => Some(*r),
        Obj::Bool(b) => Some(*b as i64 as f64),
        Obj::Str(b) => std::str::from_utf8(b).ok().and_then(|s| s.trim().parse::<f64>().ok()),
        _ => None,
    }
}

fn safe_int(o: &Obj) -> Option<i64> {
    match o {
        Obj::Int(i) => Some(*i),
        Obj::Bool(b) => Some(*b as i64),
        Obj::Real(r) => Some(r.trunc() as i64),
        Obj::Str(b) => std::str::from_utf8(b).ok().and_then(|s| s.trim().parse::<i64>().ok()),
        _ => None,
    }
}

/// The number of operands each operator takes, from the `do_*` signatures.
fn nargs(op: &[u8]) -> Option<usize> {
    Some(match op {
        b"q" | b"Q" | b"h" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" | b"W"
        | b"W*" | b"SCN" | b"scn" | b"SC" | b"sc" | b"BT" | b"ET" | b"BX" | b"EX" | b"EMC" | b"T*" | b"BI"
        | b"ID" => 0,
        b"w" | b"J" | b"j" | b"M" | b"ri" | b"i" | b"gs" | b"CS" | b"cs" | b"G" | b"g" | b"sh" | b"MP" | b"BMC"
        | b"Tc" | b"Tw" | b"Tz" | b"TL" | b"Tr" | b"Ts" | b"TJ" | b"Tj" | b"'" | b"EI" | b"Do" => 1,
        b"d" | b"m" | b"l" | b"DP" | b"BDC" | b"Tf" | b"Td" | b"TD" => 2,
        b"RG" | b"rg" | b"\"" => 3,
        b"v" | b"y" | b"re" | b"K" | b"k" => 4,
        b"cm" | b"c" | b"Tm" => 6,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct ColorSpace {
    pattern: bool,
    n: usize,
}

fn predefined_cs(name: &str) -> Option<ColorSpace> {
    let n = match name {
        "DeviceGray" | "CalGray" | "Separation" | "Indexed" | "Pattern" => 1,
        "CalRGB" | "Lab" | "DeviceRGB" => 3,
        "DeviceCMYK" => 4,
        _ => return None,
    };
    Some(ColorSpace { pattern: name == "Pattern", n })
}

/// The content parser's inline-image handling (`PDFContentParser.do_keyword`).
struct ContentKeywords;

impl KeywordHandler for ContentKeywords {
    fn do_keyword(&mut self, p: &mut StackParser, pos: usize, kwd: &Obj) -> Result<(), String> {
        if kwd.is_kwd(b"BI") {
            p.start_type(pos, b'i');
        } else if kwd.is_kwd(b"ID") {
            let Ok((_, objs)) = p.end_type(b'i') else { return Ok(()) };
            if objs.len() % 2 != 0 {
                return Ok(());
            }
            let mut eos: &[u8] = b"EI";
            for pair in objs.chunks(2) {
                if literal_name(&pair[0]) == "F" {
                    let first = match &pair[1] {
                        Obj::Array(a) => a.first().cloned(),
                        o @ (Obj::Lit(_) | Obj::LitBytes(_)) => Some(o.clone()),
                        o => Some(o.clone()),
                    };
                    if let Some(Obj::Lit(n)) = first {
                        if &*n == "A85" || &*n == "ASCII85Decode" {
                            eos = b"~>";
                        }
                    }
                }
            }
            match inline_data_end(p.lex.buf, pos + 3, eos) {
                Some(end) => {
                    p.lex.seek(end);
                    p.push((pos, Obj::Inline));
                    if eos == b"EI" {
                        p.push((pos, Obj::Kwd(Rc::from(&b"EI"[..]))));
                    }
                }
                None => {
                    // PSEOF inside the image data ends the content.
                    p.lex.seek(p.lex.buf.len());
                }
            }
        } else {
            p.push((pos, kwd.clone()));
        }
        Ok(())
    }
}

/// `get_inline_data`: where parsing resumes after an inline image.
fn inline_data_end(buf: &[u8], start: usize, target: &[u8]) -> Option<usize> {
    let mut pos = start.min(buf.len());
    let mut i = 0usize;
    while i <= target.len() {
        if pos >= buf.len() {
            return None;
        }
        if i > 0 {
            let c = buf[pos];
            pos += 1;
            let space = matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
            if (target.len() <= i && space) || (i < target.len() && c == target[i]) {
                i += 1;
            } else {
                i = 0;
            }
        } else {
            match buf[pos..].iter().position(|&c| c == target[0]) {
                Some(j) => {
                    pos += j + 1;
                    i = 1;
                }
                None => pos = buf.len(),
            }
        }
    }
    Some(pos)
}

pub struct Interp<'d> {
    doc: &'d Document,
    cache: &'d mut FontCache,
    pub chars: Vec<RawChar>,
}

struct Frame {
    ctm: Matrix,
    ts: TextState,
    ncs: ColorSpace,
    scs: ColorSpace,
    gstack: Vec<(Matrix, TextState, ColorSpace, ColorSpace)>,
    args: Vec<Obj>,
    fontmap: HashMap<String, Rc<Font>>,
    xobjmap: HashMap<String, Object>,
    csmap: HashMap<String, ColorSpace>,
    resources: Option<Dictionary>,
}

impl<'d> Interp<'d> {
    pub fn new(doc: &'d Document, cache: &'d mut FontCache) -> Self {
        Interp { doc, cache, chars: Vec::new() }
    }

    fn get_font(&mut self, spec_obj: &Object) -> Result<Rc<Font>, String> {
        let id = po::ref_id(spec_obj);
        if let Some(id) = id {
            if let Some(f) = self.cache.fonts.get(&id) {
                return Ok(f.clone());
            }
        }
        let spec = po::dict(self.doc, spec_obj).cloned().unwrap_or_default();
        let f = Rc::new(load_font(self.doc, &spec)?);
        if let Some(id) = id {
            self.cache.fonts.insert(id, f.clone());
        }
        Ok(f)
    }

    fn init_resources(&mut self, resources: Option<&Dictionary>) -> Result<Frame, String> {
        let doc = self.doc;
        let mut fr = Frame {
            ctm: IDENTITY,
            ts: TextState::new(),
            ncs: predefined_cs("DeviceGray").unwrap(),
            scs: predefined_cs("DeviceGray").unwrap(),
            gstack: Vec::new(),
            args: Vec::new(),
            fontmap: HashMap::new(),
            xobjmap: HashMap::new(),
            csmap: HashMap::new(),
            resources: resources.cloned(),
        };
        for n in ["DeviceGray", "CalRGB", "CalGray", "Lab", "DeviceRGB", "DeviceCMYK", "Separation", "Indexed", "Pattern"] {
            fr.csmap.insert(n.into(), predefined_cs(n).unwrap());
        }
        let Some(res) = resources else { return Ok(fr) };
        if res.is_empty() {
            return Ok(fr);
        }
        for (k, v) in res.iter() {
            match &k[..] {
                b"Font" => {
                    if let Some(d) = po::dict(doc, v) {
                        for (fid, spec) in d.iter() {
                            let font = self.get_font(spec)?;
                            fr.fontmap.insert(String::from_utf8_lossy(fid).into_owned(), font);
                        }
                    }
                }
                b"ColorSpace" => {
                    if let Some(d) = po::dict(doc, v) {
                        for (csid, spec) in d.iter() {
                            let spec = po::resolve(doc, spec);
                            let (name, arr) = match spec {
                                Object::Array(a) if !a.is_empty() => (po::name(doc, &a[0]), Some(a)),
                                Object::Array(_) => return Err("IndexError: empty colorspace".into()),
                                o => (po::name(doc, o), None),
                            };
                            let cs = if name == "ICCBased" && arr.is_some_and(|a| a.len() >= 2) {
                                let s = po::dict(doc, &arr.unwrap()[1]);
                                match s.and_then(|s| po::get(s, "N")) {
                                    Some(n) => Some(ColorSpace { pattern: false, n: po::int_value(doc, Some(n)).max(0) as usize }),
                                    None => return Err("KeyError: N".into()),
                                }
                            } else if name == "DeviceN" && arr.is_some_and(|a| a.len() >= 2) {
                                Some(ColorSpace { pattern: false, n: po::list(doc, &arr.unwrap()[1]).len() })
                            } else {
                                predefined_cs(&name)
                            };
                            if let Some(cs) = cs {
                                fr.csmap.insert(String::from_utf8_lossy(csid).into_owned(), cs);
                            }
                        }
                    }
                }
                b"XObject" => {
                    if let Some(d) = po::dict(doc, v) {
                        for (xid, x) in d.iter() {
                            fr.xobjmap.insert(String::from_utf8_lossy(xid).into_owned(), x.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(fr)
    }

    /// `render_contents`: run content streams with resources and a ctm.
    pub fn render_contents(
        &mut self,
        resources: Option<&Dictionary>,
        streams: &[Object],
        ctm: Matrix,
        parents: &mut Vec<ObjectId>,
    ) -> Result<(), String> {
        let mut fr = self.init_resources(resources)?;
        fr.ctm = ctm;
        let mut data: Vec<u8> = Vec::new();
        let mut ids = Vec::new();
        let mut first = true;
        for s in streams {
            let Some(id) = po::ref_id(s) else { continue };
            if !po::is_stream(self.doc, s) {
                continue;
            }
            if parents.contains(&id) {
                continue;
            }
            ids.push(id);
            let bytes = super::stream::data(self.doc, s)?;
            if !first {
                // pdfminer ends a token at a stream boundary.
                data.push(b'\n');
            }
            first = false;
            data.extend_from_slice(&bytes);
        }
        if ids.is_empty() {
            return Ok(());
        }
        let n = ids.len();
        parents.extend(ids);
        let r = self.execute(&mut fr, &data, parents);
        parents.truncate(parents.len() - n);
        r
    }

    fn execute(&mut self, fr: &mut Frame, data: &[u8], parents: &mut Vec<ObjectId>) -> Result<(), String> {
        let mut p = StackParser::new(data);
        p.flush_at_top = true;
        let mut kw = ContentKeywords;
        while let Some((_, obj)) = p.next_object(&mut kw)? {
            match &obj {
                Obj::Kwd(k) => {
                    let Some(n) = nargs(k) else { continue };
                    if n == 0 {
                        self.op(fr, k, Vec::new(), parents)?;
                    } else {
                        let at = fr.args.len().saturating_sub(n);
                        let args = fr.args.split_off(at);
                        if args.len() == n {
                            self.op(fr, k, args, parents)?;
                        }
                    }
                }
                _ => fr.args.push(obj),
            }
        }
        Ok(())
    }

    fn pop(fr: &mut Frame, n: usize) -> Vec<Obj> {
        if n == 0 {
            return Vec::new();
        }
        let at = fr.args.len().saturating_sub(n);
        fr.args.split_off(at)
    }

    fn op(&mut self, fr: &mut Frame, k: &[u8], a: Vec<Obj>, parents: &mut Vec<ObjectId>) -> Result<(), String> {
        let f = |i: usize| safe_float(&a[i]);
        match k {
            b"q" => fr.gstack.push((fr.ctm, fr.ts.clone(), fr.ncs, fr.scs)),
            b"Q" => {
                if let Some((ctm, ts, ncs, scs)) = fr.gstack.pop() {
                    fr.ctm = ctm;
                    fr.ts = ts;
                    fr.ncs = ncs;
                    fr.scs = scs;
                }
            }
            b"cm" => {
                if let (Some(a1), Some(b1), Some(c1), Some(d1), Some(e1), Some(f1)) = (f(0), f(1), f(2), f(3), f(4), f(5)) {
                    fr.ctm = mult_matrix((a1, b1, c1, d1, e1, f1), fr.ctm);
                }
            }
            b"CS" => {
                if let Some(cs) = fr.csmap.get(&literal_name(&a[0])) {
                    fr.scs = *cs;
                }
            }
            b"cs" => {
                if let Some(cs) = fr.csmap.get(&literal_name(&a[0])) {
                    fr.ncs = *cs;
                }
            }
            b"G" => {
                if f(0).is_some() {
                    fr.scs = fr.csmap["DeviceGray"];
                }
            }
            b"g" => {
                if f(0).is_some() {
                    fr.ncs = fr.csmap["DeviceGray"];
                }
            }
            b"RG" | b"rg" => {
                if f(0).is_some() && f(1).is_some() && f(2).is_some() {
                    let cs = fr.csmap["DeviceRGB"];
                    if k == b"RG" { fr.scs = cs } else { fr.ncs = cs }
                }
            }
            b"K" | b"k" => {
                if f(0).is_some() && f(1).is_some() && f(2).is_some() && f(3).is_some() {
                    let cs = fr.csmap["DeviceCMYK"];
                    if k == b"K" { fr.scs = cs } else { fr.ncs = cs }
                }
            }
            b"SCN" | b"scn" => {
                let cs = if k == b"SCN" { fr.scs } else { fr.ncs };
                let _ = cs.pattern;
                Self::pop(fr, cs.n);
            }
            b"SC" | b"sc" => {
                // do_SC calls do_SCN / do_sc calls do_scn.
                let cs = if k == b"SC" { fr.scs } else { fr.ncs };
                Self::pop(fr, cs.n);
            }
            b"BT" => {
                fr.ts.matrix = IDENTITY;
                fr.ts.linematrix = (0.0, 0.0);
            }
            b"Tc" => {
                if let Some(v) = f(0) {
                    fr.ts.charspace = v;
                }
            }
            b"Tw" => {
                if let Some(v) = f(0) {
                    fr.ts.wordspace = v;
                }
            }
            b"Tz" => {
                if let Some(v) = f(0) {
                    fr.ts.scaling = v;
                }
            }
            b"TL" => {
                if let Some(v) = f(0) {
                    fr.ts.leading = -v;
                }
            }
            b"Tf" => {
                let name = literal_name(&a[0]);
                fr.ts.font = Some(match fr.fontmap.get(&name) {
                    Some(font) => font.clone(),
                    None => Rc::new(Font::unknown(self.doc)),
                });
                if let Some(v) = f(1) {
                    fr.ts.fontsize = v;
                }
            }
            b"Tr" => {
                let _ = safe_int(&a[0]);
            }
            b"Ts" => {
                if let Some(v) = f(0) {
                    fr.ts.rise = v;
                }
            }
            b"Td" | b"TD" => {
                let (tx, ty) = (f(0), f(1));
                if let (Some(tx), Some(ty)) = (tx, ty) {
                    let (a_, b_, c_, d_, e_, f_) = fr.ts.matrix;
                    let e_new = tx * a_ + ty * c_ + e_;
                    let f_new = tx * b_ + ty * d_ + f_;
                    fr.ts.matrix = (a_, b_, c_, d_, e_new, f_new);
                }
                if k == b"TD" {
                    if let Some(ty) = ty {
                        fr.ts.leading = ty;
                    }
                }
                fr.ts.linematrix = (0.0, 0.0);
            }
            b"Tm" => {
                if let (Some(a1), Some(b1), Some(c1), Some(d1), Some(e1), Some(f1)) = (f(0), f(1), f(2), f(3), f(4), f(5)) {
                    fr.ts.matrix = (a1, b1, c1, d1, e1, f1);
                    fr.ts.linematrix = (0.0, 0.0);
                }
            }
            b"T*" => self.next_line(fr),
            b"TJ" => self.show(fr, &a[0])?,
            b"Tj" => self.show(fr, &Obj::Array(Rc::new(vec![a[0].clone()])))?,
            b"'" => {
                self.next_line(fr);
                self.show(fr, &Obj::Array(Rc::new(vec![a[0].clone()])))?;
            }
            b"\"" => {
                if let Some(v) = safe_float(&a[0]) {
                    fr.ts.wordspace = v;
                }
                if let Some(v) = safe_float(&a[1]) {
                    fr.ts.charspace = v;
                }
                self.show(fr, &Obj::Array(Rc::new(vec![a[2].clone()])))?;
            }
            b"Do" => self.do_xobject(fr, &a[0], parents)?,
            _ => {}
        }
        Ok(())
    }

    fn next_line(&mut self, fr: &mut Frame) {
        let (a, b, c, d, e, f) = fr.ts.matrix;
        fr.ts.matrix = (a, b, c, d, fr.ts.leading * c + e, fr.ts.leading * d + f);
        fr.ts.linematrix = (0.0, 0.0);
    }

    fn do_xobject(&mut self, fr: &mut Frame, name: &Obj, parents: &mut Vec<ObjectId>) -> Result<(), String> {
        let doc = self.doc;
        let id = literal_name(name);
        let Some(xref) = fr.xobjmap.get(&id).cloned() else { return Ok(()) };
        let Object::Stream(xobj) = po::resolve(doc, &xref) else { return Ok(()) };
        let is_form = po::get(&xobj.dict, "Subtype").is_some_and(|s| matches!(s, Object::Name(n) if n == b"Form"));
        if !is_form || po::get(&xobj.dict, "BBox").is_none() {
            return Ok(());
        }
        let matrix: Matrix = match po::get(&xobj.dict, "Matrix") {
            None => IDENTITY,
            Some(m) => {
                let v: Vec<f64> = po::list(doc, m).iter().map(|x| match x {
                    Object::Integer(i) => Ok(*i as f64),
                    Object::Real(r) => Ok(po::real(*r)),
                    _ => Err(()),
                }).collect::<Result<_, _>>().map_err(|_| "TypeError: Form Matrix".to_string())?;
                if v.len() != 6 {
                    return Err("ValueError: Form Matrix".into());
                }
                (v[0], v[1], v[2], v[3], v[4], v[5])
            }
        };
        let own = po::get(&xobj.dict, "Resources");
        // `dict_value(xobjres) if xobjres else self.resources.copy()`:
        // a reference is truthy even when it points to an empty dict.
        let own_res = match own {
            None => None,
            Some(r @ Object::Reference(_)) => Some(po::dict(doc, r).cloned().unwrap_or_default()),
            Some(Object::Dictionary(d)) if d.is_empty() => None,
            Some(Object::Null) => None,
            Some(r) => Some(po::dict(doc, r).cloned().unwrap_or_default()),
        };
        let resources = match own_res {
            Some(r) => Some(r),
            None => fr.resources.clone(),
        };
        let ctm = mult_matrix(matrix, fr.ctm);
        self.render_contents(resources.as_ref(), &[xref], ctm, parents)
    }

    fn show(&mut self, fr: &mut Frame, seq: &Obj) -> Result<(), String> {
        let Some(font) = fr.ts.font.clone() else { return Ok(()) };
        let items: Vec<Obj> = match seq {
            Obj::Array(a) => a.as_ref().clone(),
            Obj::Str(b) => b.iter().map(|&c| Obj::Int(c as i64)).collect(),
            Obj::Dict(_) => Vec::new(),
            _ => return Err("TypeError: TJ operand is not iterable".into()),
        };
        let ts = &fr.ts;
        let matrix = mult_matrix(ts.matrix, fr.ctm);
        let fontsize = ts.fontsize;
        let scaling = ts.scaling * 0.01;
        let charspace = ts.charspace * scaling;
        let mut wordspace = ts.wordspace * scaling;
        let rise = ts.rise;
        if font.multibyte {
            wordspace = 0.0;
        }
        let dxscale = 0.001 * fontsize * scaling;
        let (mut x, mut y) = ts.linematrix;
        let mut needcharspace = false;
        for obj in &items {
            match obj {
                Obj::Int(_) | Obj::Real(_) | Obj::Bool(_) => {
                    let v = safe_float(obj).unwrap();
                    if font.vertical {
                        y -= v * dxscale;
                    } else {
                        x -= v * dxscale;
                    }
                    needcharspace = true;
                }
                Obj::Str(b) => {
                    for cid in font.decode(b) {
                        if needcharspace {
                            if font.vertical { y += charspace } else { x += charspace }
                        }
                        let m = translate_matrix(matrix, (x, y));
                        let adv = self.render_char(m, &font, fontsize, scaling, rise, cid);
                        if font.vertical { y += adv } else { x += adv }
                        if cid == 32 && wordspace != 0.0 {
                            if font.vertical { y += wordspace } else { x += wordspace }
                        }
                        needcharspace = true;
                    }
                }
                _ => {}
            }
        }
        fr.ts.linematrix = (x, y);
        Ok(())
    }

    fn render_char(&mut self, matrix: Matrix, font: &Font, fontsize: f64, scaling: f64, rise: f64, cid: u32) -> f64 {
        let text = font.to_unichr(cid).unwrap_or_else(|| format!("(cid:{cid})"));
        let textwidth = font.char_width(cid);
        let adv = textwidth * fontsize * scaling;
        let bbox = if font.vertical {
            let (vx, vy) = font.char_disp(cid);
            let vx = match vx {
                None => fontsize * 0.5,
                Some(v) => v * fontsize * 0.001,
            };
            let vy = (1000.0 - vy) * fontsize * 0.001;
            (-vx, vy + rise + adv, -vx + fontsize, vy + rise)
        } else {
            let descent = font.get_descent() * fontsize;
            (0.0, descent + rise, adv, descent + rise + fontsize)
        };
        let (a, b, c, d, _, _) = matrix;
        let upright = a * d * scaling > 0.0 && b * c <= 0.0;
        let (mut x0, mut y0, mut x1, mut y1) = apply_matrix_rect(matrix, bbox);
        if x1 < x0 {
            std::mem::swap(&mut x0, &mut x1);
        }
        if y1 < y0 {
            std::mem::swap(&mut y0, &mut y1);
        }
        self.chars.push(RawChar { text, x0, y0, x1, y1, upright });
        adv
    }
}
