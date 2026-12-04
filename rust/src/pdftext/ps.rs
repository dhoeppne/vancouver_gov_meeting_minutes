//! A port of pdfminer.six's PostScript tokenizer and stack parser.
//!
//! Content streams, ToUnicode CMaps and Type 1 font headers are all read
//! with it. The token rules follow `pdfminer/psparser.py` closely, because
//! odd input must split into the same tokens as it does there.

use std::rc::Rc;

/// One PostScript object, as pdfminer's stack parser yields it.
#[derive(Clone, Debug, PartialEq)]
pub enum Obj {
    Int(i64),
    Real(f64),
    Bool(bool),
    /// A `/Name`. pdfminer keeps the bytes when they are not UTF-8.
    Lit(Rc<str>),
    LitBytes(Rc<[u8]>),
    Kwd(Rc<[u8]>),
    Str(Rc<[u8]>),
    Array(Rc<Vec<Obj>>),
    /// Keys are literal names, as `literal_name` gives them.
    Dict(Rc<Vec<(String, Obj)>>),
    /// An inline image: its dictionary and data.
    Inline,
    Null,
}

impl Obj {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(i) => Some(*i as f64),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn is_kwd(&self, name: &[u8]) -> bool {
        matches!(self, Obj::Kwd(k) if &k[..] == name)
    }
}

/// `literal_name` of pdfminer: the name of a literal, else its `str()`.
pub fn literal_name(o: &Obj) -> String {
    match o {
        Obj::Lit(s) => s.to_string(),
        Obj::LitBytes(b) => py_bytes_repr(b),
        Obj::Int(i) => i.to_string(),
        Obj::Real(r) => crate::pyfmt::float_repr(*r),
        Obj::Bool(b) => if *b { "True".into() } else { "False".into() },
        Obj::Str(b) => py_bytes_repr(b),
        Obj::Kwd(k) => format!("/{}", py_bytes_repr(k)),
        _ => String::new(),
    }
}

/// Python's `repr()` of a bytes object.
pub fn py_bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') { '"' } else { '\'' };
    let mut s = String::from("b");
    s.push(quote);
    for &c in b {
        match c {
            b'\\' => s.push_str("\\\\"),
            b'\t' => s.push_str("\\t"),
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            c if c as char == quote => {
                s.push('\\');
                s.push(quote);
            }
            0x20..=0x7e => s.push(c as char),
            _ => s.push_str(&format!("\\x{c:02x}")),
        }
    }
    s.push(quote);
    s
}

fn is_space(c: u8) -> bool {
    // Python's bytes regex `\s`: [ \t\n\r\f\v]
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_end_literal(c: u8) -> bool {
    matches!(c, b'#' | b'/' | b'%' | b'[' | b']' | b'(' | b')' | b'<' | b'>' | b'{' | b'}') || is_space(c)
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Main,
    Comment,
    Literal,
    LiteralHex,
    Number,
    Float,
    Keyword,
    Str,
    Str1,
    WOpen,
    WClose,
    HexStr,
}

/// The tokenizer state machine of `PSBaseParser`, over one buffer.
pub struct Lexer<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
    state: State,
    cur: Vec<u8>,
    cur_pos: usize,
    hex: Vec<u8>,
    oct: Vec<u8>,
    paren: i32,
    tokens: std::collections::VecDeque<(usize, Obj)>,
    eof: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Lexer {
            buf,
            pos: 0,
            state: State::Main,
            cur: Vec::new(),
            cur_pos: 0,
            hex: Vec::new(),
            oct: Vec::new(),
            paren: 0,
            tokens: Default::default(),
            eof: false,
        }
    }

    /// `seek` of pdfminer: restart the tokenizer at a position.
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos;
        self.state = State::Main;
        self.cur.clear();
        self.cur_pos = 0;
        self.tokens.clear();
        self.eof = false;
    }

    fn add(&mut self, obj: Obj) {
        self.tokens.push_back((self.cur_pos, obj));
    }

    fn kwd(&mut self, k: &[u8]) {
        self.add(Obj::Kwd(Rc::from(k)));
    }

    /// Run one step of the state machine on `s` from `i`; returns the new index.
    fn step(&mut self, s: &[u8], i: usize, base: usize) -> usize {
        match self.state {
            State::Main => {
                let Some(j) = (i..s.len()).find(|&j| !is_space(s[j])) else {
                    return s.len();
                };
                let c = s[j];
                self.cur_pos = base + j;
                match c {
                    b'%' => {
                        self.cur = vec![b'%'];
                        self.state = State::Comment;
                    }
                    b'/' => {
                        self.cur.clear();
                        self.state = State::Literal;
                    }
                    b'-' | b'+' | b'0'..=b'9' => {
                        self.cur = vec![c];
                        self.state = State::Number;
                    }
                    b'.' => {
                        self.cur = vec![c];
                        self.state = State::Float;
                    }
                    c if c.is_ascii_alphabetic() => {
                        self.cur = vec![c];
                        self.state = State::Keyword;
                    }
                    b'(' => {
                        self.cur.clear();
                        self.paren = 1;
                        self.state = State::Str;
                    }
                    b'<' => {
                        self.cur.clear();
                        self.state = State::WOpen;
                    }
                    b'>' => {
                        self.cur.clear();
                        self.state = State::WClose;
                    }
                    0 => {}
                    _ => self.kwd(&[c]),
                }
                j + 1
            }
            State::Comment => match (i..s.len()).find(|&j| s[j] == b'\r' || s[j] == b'\n') {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    self.state = State::Main;
                    j
                }
            },
            State::Literal => match (i..s.len()).find(|&j| is_end_literal(s[j])) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    if s[j] == b'#' {
                        self.hex.clear();
                        self.state = State::LiteralHex;
                        return j + 1;
                    }
                    let obj = match std::str::from_utf8(&self.cur) {
                        Ok(t) => Obj::Lit(Rc::from(t)),
                        Err(_) => Obj::LitBytes(Rc::from(&self.cur[..])),
                    };
                    self.add(obj);
                    self.state = State::Main;
                    j
                }
            },
            State::LiteralHex => {
                let c = s.get(i).copied();
                if let Some(c) = c {
                    if c.is_ascii_hexdigit() && self.hex.len() < 2 {
                        self.hex.push(c);
                        return i + 1;
                    }
                }
                if !self.hex.is_empty() {
                    let v = u8::from_str_radix(std::str::from_utf8(&self.hex).unwrap(), 16).unwrap();
                    self.cur.push(v);
                }
                self.state = State::Literal;
                i
            }
            State::Number => match (i..s.len()).find(|&j| !s[j].is_ascii_digit()) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    if s[j] == b'.' {
                        self.cur.push(b'.');
                        self.state = State::Float;
                        return j + 1;
                    }
                    if let Some(v) = py_int(&self.cur) {
                        self.add(Obj::Int(v));
                    }
                    self.state = State::Main;
                    j
                }
            },
            State::Float => match (i..s.len()).find(|&j| !s[j].is_ascii_digit()) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    if let Some(v) = py_float(&self.cur) {
                        self.add(Obj::Real(v));
                    }
                    self.state = State::Main;
                    j
                }
            },
            State::Keyword => match (i..s.len()).find(|&j| is_end_literal(s[j])) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    let tok = match &self.cur[..] {
                        b"true" => Obj::Bool(true),
                        b"false" => Obj::Bool(false),
                        k => Obj::Kwd(Rc::from(k)),
                    };
                    self.add(tok);
                    self.state = State::Main;
                    j
                }
            },
            State::Str => match (i..s.len()).find(|&j| matches!(s[j], b'(' | b')' | b'\\')) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    match s[j] {
                        b'\\' => {
                            self.oct.clear();
                            self.state = State::Str1;
                            j + 1
                        }
                        b'(' => {
                            self.paren += 1;
                            self.cur.push(b'(');
                            j + 1
                        }
                        _ => {
                            self.paren -= 1;
                            if self.paren != 0 {
                                self.cur.push(b')');
                                return j + 1;
                            }
                            let tok = Obj::Str(Rc::from(&self.cur[..]));
                            self.add(tok);
                            self.state = State::Main;
                            j + 1
                        }
                    }
                }
            },
            State::Str1 => {
                let c = s.get(i).copied();
                if let Some(c) = c {
                    if (b'0'..=b'7').contains(&c) && self.oct.len() < 3 {
                        self.oct.push(c);
                        return i + 1;
                    }
                }
                if !self.oct.is_empty() {
                    let code = u32::from_str_radix(std::str::from_utf8(&self.oct).unwrap(), 8).unwrap();
                    // pdfminer asserts code < 256; an assert error would abort.
                    self.cur.push((code & 0xff) as u8);
                    self.state = State::Str;
                    return i;
                }
                let mut i = i;
                match c {
                    Some(b'b') => self.cur.push(8),
                    Some(b't') => self.cur.push(9),
                    Some(b'n') => self.cur.push(10),
                    Some(b'f') => self.cur.push(12),
                    Some(b'r') => self.cur.push(13),
                    Some(b'(') => self.cur.push(40),
                    Some(b')') => self.cur.push(41),
                    Some(b'\\') => self.cur.push(92),
                    Some(b'\r') if s.len() > i + 1 && s[i + 1] == b'\n' => i += 1,
                    _ => {}
                }
                self.state = State::Str;
                i + 1
            }
            State::WOpen => {
                if s.get(i) == Some(&b'<') {
                    self.kwd(b"<<");
                    self.state = State::Main;
                    i + 1
                } else {
                    self.state = State::HexStr;
                    i
                }
            }
            State::WClose => {
                let mut i = i;
                if s.get(i) == Some(&b'>') {
                    self.kwd(b">>");
                    i += 1;
                }
                self.state = State::Main;
                i
            }
            State::HexStr => match (i..s.len()).find(|&j| !(is_space(s[j]) || s[j].is_ascii_hexdigit())) {
                None => {
                    self.cur.extend_from_slice(&s[i..]);
                    s.len()
                }
                Some(j) => {
                    self.cur.extend_from_slice(&s[i..j]);
                    let digits: Vec<u8> = self.cur.iter().copied().filter(|c| !is_space(*c)).collect();
                    let mut out = Vec::with_capacity(digits.len() / 2 + 1);
                    let mut k = 0;
                    while k < digits.len() {
                        let n = if k + 1 < digits.len() { 2 } else { 1 };
                        let v = u8::from_str_radix(std::str::from_utf8(&digits[k..k + n]).unwrap(), 16).unwrap();
                        out.push(v);
                        k += n;
                    }
                    self.add(Obj::Str(Rc::from(out)));
                    self.state = State::Main;
                    j
                }
            },
        }
    }

    /// The next token, or None at the end of the buffer.
    pub fn next_token(&mut self) -> Option<(usize, Obj)> {
        if self.eof {
            return None;
        }
        while self.tokens.is_empty() {
            if self.pos >= self.buf.len() {
                // At EOF pdfminer feeds a newline to finish a token in progress.
                self.step_on(b"\n", 0, self.buf.len());
                self.eof = true;
                return self.tokens.pop_front();
            }
            let buf = self.buf;
            self.pos = self.step(buf, self.pos, 0);
        }
        self.tokens.pop_front()
    }

    fn step_on(&mut self, s: &[u8], i: usize, base: usize) {
        let mut i = i;
        // One call, as pdfminer makes: `self._parse1(b"\n", 0)`.
        i = self.step(s, i, base);
        let _ = i;
    }
}

/// Python's `int(bytes)`: optional sign, digits; underscores are not in our input.
fn py_int(b: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(b).ok()?;
    if s.is_empty() || s == "-" || s == "+" {
        return None;
    }
    s.parse::<i64>().ok().or_else(|| {
        // Huge integers do not fit; pdfminer keeps them as Python ints.
        s.parse::<f64>().ok().map(|f| f as i64)
    })
}

/// Python's `float(bytes)` on tokens made of a sign, digits and dots.
fn py_float(b: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(b).ok()?;
    // Python accepts "1.", ".5", "-.5", "+1.5"; rejects ".", "-.", "1.2.3".
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if body.is_empty() || body == "." || body.matches('.').count() > 1 {
        return None;
    }
    if !body.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    s.parse::<f64>().ok()
}

/// What a keyword handler does with the stack.
pub trait KeywordHandler {
    /// Handle a keyword; return Err to abort like a Python exception.
    fn do_keyword(&mut self, p: &mut StackParser, pos: usize, kwd: &Obj) -> Result<(), String>;
}

#[derive(Default)]
struct Context {
    pos: usize,
    kind: Option<u8>,
    stack: Vec<(usize, Obj)>,
}

/// `PSStackParser`: arrays, dictionaries and procedures over the tokens.
pub struct StackParser<'a> {
    pub lex: Lexer<'a>,
    context: Vec<Context>,
    curtype: Option<u8>,
    pub curstack: Vec<(usize, Obj)>,
    pub results: std::collections::VecDeque<(usize, Obj)>,
    /// PDFContentParser flushes the stack into the results at top level.
    pub flush_at_top: bool,
}

impl<'a> StackParser<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        StackParser {
            lex: Lexer::new(buf),
            context: Vec::new(),
            curtype: None,
            curstack: Vec::new(),
            results: Default::default(),
            flush_at_top: false,
        }
    }

    pub fn push(&mut self, e: (usize, Obj)) {
        self.curstack.push(e);
    }

    pub fn pop(&mut self, n: usize) -> Vec<(usize, Obj)> {
        let at = self.curstack.len().saturating_sub(n);
        self.curstack.split_off(at)
    }

    pub fn popall(&mut self) -> Vec<(usize, Obj)> {
        std::mem::take(&mut self.curstack)
    }

    pub fn start_type(&mut self, pos: usize, kind: u8) {
        let old = Context { pos, kind: self.curtype, stack: std::mem::take(&mut self.curstack) };
        self.context.push(old);
        self.curtype = Some(kind);
    }

    /// `end_type`: Err when the open type differs (PSTypeError).
    pub fn end_type(&mut self, kind: u8) -> Result<(usize, Vec<Obj>), ()> {
        if self.curtype != Some(kind) {
            return Err(());
        }
        let objs: Vec<Obj> = std::mem::take(&mut self.curstack).into_iter().map(|(_, o)| o).collect();
        let ctx = self.context.pop().unwrap_or_default();
        self.curtype = ctx.kind;
        self.curstack = ctx.stack;
        Ok((ctx.pos, objs))
    }

    /// `nextobject`: Ok(None) at EOF (PSEOF), Err on a raised exception.
    pub fn next_object<H: KeywordHandler>(&mut self, h: &mut H) -> Result<Option<(usize, Obj)>, String> {
        while self.results.is_empty() {
            let Some((pos, token)) = self.lex.next_token() else {
                return Ok(None);
            };
            match &token {
                Obj::Int(_) | Obj::Real(_) | Obj::Bool(_) | Obj::Str(_) | Obj::Lit(_) | Obj::LitBytes(_) => {
                    self.push((pos, token));
                }
                Obj::Kwd(k) if &k[..] == b"[" => self.start_type(pos, b'a'),
                Obj::Kwd(k) if &k[..] == b"]" => {
                    if let Ok((p, objs)) = self.end_type(b'a') {
                        self.push((p, Obj::Array(Rc::new(objs))));
                    }
                }
                Obj::Kwd(k) if &k[..] == b"<<" => self.start_type(pos, b'd'),
                Obj::Kwd(k) if &k[..] == b">>" => {
                    if let Ok((p, objs)) = self.end_type(b'd') {
                        if objs.len() % 2 != 0 {
                            return Err("Invalid dictionary construct".into());
                        }
                        let mut d: Vec<(String, Obj)> = Vec::new();
                        for pair in objs.chunks(2) {
                            // `{literal_name(k): v ... if v is not None}`: later keys win.
                            let key = literal_name(&pair[0]);
                            if let Some(slot) = d.iter_mut().find(|(k, _)| *k == key) {
                                slot.1 = pair[1].clone();
                            } else {
                                d.push((key, pair[1].clone()));
                            }
                        }
                        self.push((p, Obj::Dict(Rc::new(d))));
                    }
                }
                Obj::Kwd(k) if &k[..] == b"{" => self.start_type(pos, b'p'),
                Obj::Kwd(k) if &k[..] == b"}" => {
                    if let Ok((p, objs)) = self.end_type(b'p') {
                        self.push((p, Obj::Array(Rc::new(objs))));
                    }
                }
                Obj::Kwd(_) => h.do_keyword(self, pos, &token)?,
                _ => {}
            }
            if !self.context.is_empty() {
                continue;
            }
            if self.flush_at_top {
                let all = self.popall();
                self.results.extend(all);
            }
        }
        Ok(self.results.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Push;
    impl KeywordHandler for Push {
        fn do_keyword(&mut self, p: &mut StackParser, pos: usize, kwd: &Obj) -> Result<(), String> {
            p.push((pos, kwd.clone()));
            Ok(())
        }
    }

    fn objs(src: &[u8]) -> Vec<Obj> {
        let mut p = StackParser::new(src);
        p.flush_at_top = true;
        let mut out = vec![];
        while let Some((_, o)) = p.next_object(&mut Push).unwrap() {
            out.push(o);
        }
        out
    }

    #[test]
    fn tokens_like_pdfminer() {
        let o = objs(b"BT /F1 12 Tf 1.5 -.5 (a\\(b\\)c\\101) <41 4> [1 2] T* ET");
        assert_eq!(o[0], Obj::Kwd(Rc::from(&b"BT"[..])));
        assert_eq!(o[1], Obj::Lit(Rc::from("F1")));
        assert_eq!(o[2], Obj::Int(12));
        assert_eq!(o[4], Obj::Real(1.5));
        assert_eq!(o[5], Obj::Real(-0.5));
        assert_eq!(o[6], Obj::Str(Rc::from(&b"a(b)cA"[..])));
        // An odd hex digit stands alone, as in pdfminer: 0x41 then 0x4.
        assert_eq!(o[7], Obj::Str(Rc::from(&[0x41u8, 0x04][..])));
        assert!(matches!(&o[8], Obj::Array(a) if a.len() == 2));
        assert!(o[9].is_kwd(b"T*"));
    }
}
