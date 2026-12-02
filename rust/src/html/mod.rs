//! HTML parsing as `BeautifulSoup(html, "html.parser")` does it.
//!
//! This ports the tokenizer of Python 3.14.4's `html.parser` (production
//! runs that version, with `convert_charrefs=False` as bs4 sets it) and
//! the tree building of beautifulsoup4 4.15. Text extraction must match
//! byte for byte, because the scraper compares agenda texts to decide
//! whether an agenda changed.

mod tables;

use std::collections::HashMap;

use crate::pystr;

/// The class of a string node; only Main and CData count as text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StrKind {
    Main,
    CData,
    /// Comments, doctypes, script and style text and the like.
    Other,
}

#[derive(Debug)]
pub enum Node {
    Tag { name: String, attrs: Vec<(String, String)>, children: Vec<usize> },
    Text { kind: StrKind, text: String },
}

/// A parsed document. Node 0 is the `[document]` root.
#[derive(Debug)]
pub struct Soup {
    pub nodes: Vec<Node>,
}

const STRING_CONTAINERS: [&str; 5] = ["rt", "rp", "style", "script", "template"];
const EMPTY_ELEMENTS: [&str; 24] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "menuitem", "meta", "param",
    "source", "track", "wbr", "basefont", "bgsound", "command", "frame", "image", "isindex", "nextid", "spacer",
];
const CDATA_CONTENT: [&str; 6] = ["script", "style", "xmp", "iframe", "noembed", "noframes"];
const RCDATA_CONTENT: [&str; 2] = ["textarea", "title"];

fn lookup(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.binary_search_by(|(k, _)| (*k).cmp(key)).ok().map(|i| table[i].1)
}

/// `html.unescape`, used on attribute values.
fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] != b'&' {
            i += 1;
            continue;
        }
        // _charref: &(#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[^\t\n\f <&#;]{1,32};?)
        let start = i + 1;
        let mut j = start;
        let mut kind = 0; // 1 dec, 2 hex, 3 named
        if j < b.len() && b[j] == b'#' {
            if j + 1 < b.len() && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                kind = 1;
            } else if j + 2 < b.len() + 0 && (b[j + 1] == b'x' || b[j + 1] == b'X') && j + 2 < b.len() && b[j + 2].is_ascii_hexdigit() {
                j += 2;
                while j < b.len() && b[j].is_ascii_hexdigit() {
                    j += 1;
                }
                kind = 2;
            }
        } else {
            let mut n = 0;
            let mut k = start;
            for (off, c) in s[start..].char_indices() {
                if n == 32 || matches!(c, '\t' | '\n' | '\u{c}' | ' ' | '<' | '&' | '#' | ';') {
                    break;
                }
                n += 1;
                k = start + off + c.len_utf8();
            }
            if n > 0 {
                j = k;
                kind = 3;
            }
        }
        if kind == 0 {
            i += 1;
            continue;
        }
        if j < b.len() && b[j] == b';' {
            j += 1;
        }
        out.push_str(&s[last..i]);
        out.push_str(&replace_charref(&s[start..j]));
        i = j;
        last = j;
    }
    out.push_str(&s[last..]);
    out
}

fn replace_charref(s: &str) -> String {
    if let Some(num) = s.strip_prefix('#') {
        let n: Option<u64> = if let Some(h) = num.strip_prefix(['x', 'X']) {
            u64::from_str_radix(h.trim_end_matches(';'), 16).ok()
        } else {
            num.trim_end_matches(';').parse().ok()
        };
        let n = n.unwrap_or(u64::MAX);
        let invalid: Option<&str> = match n {
            0x00 => Some("\u{fffd}"),
            0x0d => Some("\r"),
            0x80..=0x9f => tables::WIN1252_C1.iter().find(|(k, _)| *k as u64 == n).map(|(_, v)| *v).or(Some("")),
            _ => None,
        };
        if let Some(v) = invalid {
            // 0x81, 0x8d, 0x8f, 0x90, 0x9d map to themselves in Python.
            if v.is_empty() {
                return char::from_u32(n as u32).unwrap().to_string();
            }
            return v.to_string();
        }
        if (0xD800..=0xDFFF).contains(&n) || n > 0x10FFFF {
            return "\u{fffd}".into();
        }
        let invalid_cp = matches!(n, 0x1..=0x8 | 0xe..=0x1f | 0x7f..=0x9f | 0xfdd0..=0xfdef | 0xb)
            || (n & 0xfffe) == 0xfffe;
        if invalid_cp {
            return String::new();
        }
        return char::from_u32(n as u32).unwrap().to_string();
    }
    if let Some(v) = lookup(tables::HTML5, s) {
        return v.to_string();
    }
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut x = chars.len().saturating_sub(1);
    while x > 1 {
        let cut = chars[x].0;
        if let Some(v) = lookup(tables::HTML5, &s[..cut]) {
            return format!("{v}{}", &s[cut..]);
        }
        x -= 1;
    }
    format!("&{s}")
}

/// `_unescape_attrvalue`: only exact entity names are replaced.
fn unescape_attr(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        if b[i] != b'&' {
            i += 1;
            continue;
        }
        // &(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z][a-zA-Z0-9]*)[;=]?
        let mut j = i + 1;
        let ok;
        if j < b.len() && b[j] == b'#' {
            if j + 1 < b.len() && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                ok = true;
            } else if j + 2 < b.len() && (b[j + 1] == b'x' || b[j + 1] == b'X') && b[j + 2].is_ascii_hexdigit() {
                j += 2;
                while j < b.len() && b[j].is_ascii_hexdigit() {
                    j += 1;
                }
                ok = true;
            } else {
                ok = false;
            }
        } else if j < b.len() && b[j].is_ascii_alphabetic() {
            while j < b.len() && b[j].is_ascii_alphanumeric() {
                j += 1;
            }
            ok = true;
        } else {
            ok = false;
        }
        if !ok {
            i += 1;
            continue;
        }
        if j < b.len() && (b[j] == b';' || b[j] == b'=') {
            j += 1;
        }
        let r = &s[i..j];
        let rep = if r.starts_with("&#") {
            unescape(r)
        } else if !r.ends_with('=') && lookup(tables::HTML5, &r[1..]).is_some() {
            unescape(r)
        } else {
            r.to_string()
        };
        out.push_str(&s[last..i]);
        out.push_str(&rep);
        i = j;
        last = j;
    }
    out.push_str(&s[last..]);
    out
}

fn is_ws(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | b'\r' | 0x0c | b' ')
}

/// tagfind_tolerant at `pos`: (name end, match end).
fn tagfind(s: &[u8], pos: usize) -> Option<(usize, usize)> {
    if pos >= s.len() || !s[pos].is_ascii_alphabetic() {
        return None;
    }
    let mut j = pos + 1;
    while j < s.len() && !(is_ws(s[j]) || s[j] == b'/' || s[j] == b'>') {
        j += 1;
    }
    let name_end = j;
    loop {
        if j < s.len() && is_ws(s[j]) {
            j += 1;
        } else if j < s.len() && s[j] == b'/' && s.get(j + 1) != Some(&b'>') {
            j += 1;
        } else {
            break;
        }
    }
    Some((name_end, j))
}

/// The attribute name, value indicator and value of attrfind_tolerant.
/// Returns (name, Some(value incl. quotes) or None, end).
fn attr_at(s: &[u8], k: usize, ws_with_slash: bool) -> Option<(usize, usize, Option<(usize, usize)>, usize)> {
    if k == 0 || k >= s.len() {
        return None;
    }
    let prev = s[k - 1];
    if !(prev == b'\'' || prev == b'"' || is_ws(prev) || prev == b'/') {
        return None;
    }
    let c = s[k];
    if is_ws(c) || c == b'/' || c == b'>' {
        return None;
    }
    let mut j = k + 1;
    while j < s.len() && !(is_ws(s[j]) || s[j] == b'/' || s[j] == b'=' || s[j] == b'>') {
        j += 1;
    }
    let name_end = j;
    // Optional value: [ws]*=[ws]*(value)
    let mut value = None;
    let mut v = j;
    while v < s.len() && is_ws(s[v]) {
        v += 1;
    }
    if v < s.len() && s[v] == b'=' {
        v += 1;
        while v < s.len() && is_ws(s[v]) {
            v += 1;
        }
        let vstart = v;
        let got = if v < s.len() && (s[v] == b'\'' || s[v] == b'"') {
            let q = s[v];
            s[v + 1..].iter().position(|&c| c == q).map(|p| v + 1 + p + 1)
        } else {
            let mut e = v;
            while e < s.len() && !(s[e] == b'>' || is_ws(s[e])) {
                e += 1;
            }
            Some(e)
        };
        if let Some(vend) = got {
            value = Some((vstart, vend));
            j = vend;
        }
    }
    // Trailing space.
    loop {
        if j < s.len() && is_ws(s[j]) {
            j += 1;
        } else if j < s.len() && s[j] == b'/' && (ws_with_slash || s.get(j + 1) != Some(&b'>')) {
            j += 1;
        } else {
            break;
        }
    }
    Some((k, name_end, value, j))
}

/// locatetagend at `pos`: the end of the match.
fn locatetagend(s: &[u8], pos: usize) -> usize {
    if pos >= s.len() || !s[pos].is_ascii_alphabetic() {
        return pos;
    }
    let mut j = pos + 1;
    while j < s.len() && !(is_ws(s[j]) || s[j] == b'/' || s[j] == b'>') {
        j += 1;
    }
    while j < s.len() && (is_ws(s[j]) || s[j] == b'/') {
        j += 1;
    }
    while let Some((_, _, _, end)) = attr_at(s, j, true) {
        j = end;
    }
    if j < s.len() && s[j] == b'>' {
        j += 1;
    }
    j
}

struct Builder {
    nodes: Vec<Node>,
    stack: Vec<usize>,
    open_count: HashMap<String, usize>,
    preserve_ws: Vec<usize>,
    containers: Vec<usize>,
    current_data: Vec<String>,
    already_closed: Vec<String>,
}

impl Builder {
    fn name(&self, i: usize) -> &str {
        match &self.nodes[i] {
            Node::Tag { name, .. } => name,
            _ => "",
        }
    }

    fn append(&mut self, child: usize) {
        let cur = *self.stack.last().unwrap();
        if let Node::Tag { children, .. } = &mut self.nodes[cur] {
            children.push(child);
        }
    }

    fn end_data(&mut self, special: Option<StrKind>) {
        if self.current_data.is_empty() {
            return;
        }
        let mut data: String = self.current_data.concat();
        self.current_data.clear();
        if self.preserve_ws.is_empty() && data.chars().all(|c| matches!(c, ' ' | '\n' | '\t' | '\u{c}' | '\r')) {
            data = if data.contains('\n') { "\n".into() } else { " ".into() };
        }
        let kind = match special {
            Some(k) => k,
            None => {
                if self.containers.is_empty() {
                    StrKind::Main
                } else {
                    StrKind::Other
                }
            }
        };
        self.nodes.push(Node::Text { kind, text: data });
        let id = self.nodes.len() - 1;
        self.append(id);
    }

    fn data(&mut self, d: &str) {
        self.current_data.push(d.to_string());
    }

    fn push_tag(&mut self, name: &str, attrs: Vec<(String, String)>) -> usize {
        self.end_data(None);
        self.nodes.push(Node::Tag { name: name.to_string(), attrs, children: Vec::new() });
        let id = self.nodes.len() - 1;
        self.append(id);
        self.stack.push(id);
        *self.open_count.entry(name.to_string()).or_insert(0) += 1;
        if name == "pre" || name == "textarea" {
            self.preserve_ws.push(id);
        }
        if STRING_CONTAINERS.contains(&name) {
            self.containers.push(id);
        }
        id
    }

    fn pop_tag(&mut self) {
        if self.stack.len() <= 1 {
            return;
        }
        let id = self.stack.pop().unwrap();
        let name = self.name(id).to_string();
        if let Some(c) = self.open_count.get_mut(&name) {
            *c = c.saturating_sub(1);
        }
        if self.preserve_ws.last() == Some(&id) {
            self.preserve_ws.pop();
        }
        if self.containers.last() == Some(&id) {
            self.containers.pop();
        }
    }

    fn pop_to_tag(&mut self, name: &str) {
        let size = self.stack.len();
        for i in (1..size).rev() {
            if self.open_count.get(name).copied().unwrap_or(0) == 0 {
                break;
            }
            let t = self.stack[i];
            if self.name(t) == name {
                self.pop_tag();
                break;
            }
            self.pop_tag();
        }
    }

    fn soup_endtag(&mut self, name: &str) {
        self.end_data(None);
        self.pop_to_tag(name);
    }

    // BeautifulSoupHTMLParser handlers.
    fn starttag(&mut self, tag: &str, attrs: Vec<(String, Option<String>)>, handle_empty: bool) {
        let mut d: Vec<(String, String)> = Vec::new();
        for (k, v) in attrs {
            let v = v.unwrap_or_default();
            if let Some(slot) = d.iter_mut().find(|(n, _)| *n == k) {
                slot.1 = v;
            } else {
                d.push((k, v));
            }
        }
        self.push_tag(tag, d);
        if handle_empty && EMPTY_ELEMENTS.contains(&tag) {
            self.endtag(tag, false);
            self.already_closed.push(tag.to_string());
        }
    }

    fn endtag(&mut self, tag: &str, check_already_closed: bool) {
        if check_already_closed {
            if let Some(p) = self.already_closed.iter().position(|t| t == tag) {
                self.already_closed.remove(p);
                return;
            }
        }
        self.soup_endtag(tag);
    }

    fn charref(&mut self, name: &str) {
        let (base, digits_ok): (u32, fn(char) -> bool) = if name.starts_with(['x', 'X']) {
            (16, |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c))
        } else {
            (10, |c: char| c.is_ascii_digit())
        };
        let body = if base == 16 { &name[1..] } else { name };
        let parse = |t: &str| -> Option<u128> {
            let t = pystr::strip(t);
            if t.is_empty() {
                return None;
            }
            let mut v: u128 = 0;
            for c in t.chars() {
                let d = c.to_digit(base)?;
                v = v.saturating_mul(base as u128).saturating_add(d as u128);
            }
            Some(v)
        };
        let mut extra = String::new();
        let real = match parse(body) {
            Some(v) => Some(v),
            None => {
                // `^([0-9]+)(.*)` or `^([0-9a-f]+)(.*)`; `.` stops at a newline.
                let n = body.chars().take_while(|c| digits_ok(*c)).count();
                if n > 0 {
                    let cut: usize = body.chars().take(n).map(|c| c.len_utf8()).sum();
                    let rest = &body[cut..];
                    extra = rest.split('\n').next().unwrap_or("").to_string();
                    parse(&body[..cut])
                } else {
                    None
                }
            }
        };
        let deref = match real {
            None => {
                extra = body.to_string();
                String::new()
            }
            Some(n) => numeric_character_reference(n),
        };
        self.data(&deref);
        self.data(&extra);
    }

    fn entityref(&mut self, name: &str) {
        match lookup(tables::BS4_ENTITIES, name) {
            Some(c) => self.data(c),
            None => self.data(&format!("&{name}")),
        }
    }

    fn special(&mut self, kind: StrKind, data: &str) {
        self.end_data(None);
        self.data(data);
        self.end_data(Some(kind));
    }
}

fn numeric_character_reference(n: u128) -> String {
    let r = "\u{fffd}".to_string();
    if n == 0 || n > 0x10ffff || (0xd800..=0xdfff).contains(&n) {
        return r;
    }
    let n = n as u32;
    if (0xfdd0..=0xfdef).contains(&n) || tables::NONCHARACTERS.contains(&n) {
        return char::from_u32(n).unwrap().to_string();
    }
    if (0x80..=0x9f).contains(&n) {
        if let Some((_, v)) = tables::WIN1252_C1.iter().find(|(k, _)| *k == n) {
            return v.to_string();
        }
    }
    char::from_u32(n).map(|c| c.to_string()).unwrap_or(r)
}

/// Count of chars in `s[i..]` is greater than `k`.
fn more_than(s: &str, i: usize, k: usize) -> bool {
    s[i..].chars().nth(k).is_some()
}

struct Parser {
    raw: String,
    cdata_elem: Option<String>,
    escapable: bool,
    b: Builder,
}

impl Parser {
    fn find_interesting(&self, i: usize) -> Option<usize> {
        let s = self.raw.as_bytes();
        match &self.cdata_elem {
            None => s[i..].iter().position(|&c| c == b'&' || c == b'<').map(|p| p + i),
            Some(elem) if elem == "plaintext" => Some(s.len()),
            Some(elem) => {
                let e = elem.as_bytes();
                let mut j = i;
                while j + 1 < s.len() {
                    if self.escapable && s[j] == b'&' {
                        return Some(j);
                    }
                    if s[j] == b'<' && s[j + 1] == b'/' {
                        let a = j + 2;
                        if a + e.len() < s.len()
                            && s[a..a + e.len()].eq_ignore_ascii_case(e)
                            && (is_ws(s[a + e.len()]) || s[a + e.len()] == b'/' || s[a + e.len()] == b'>')
                        {
                            return Some(j);
                        }
                    }
                    j += 1;
                }
                if self.escapable && j < s.len() && s[j] == b'&' {
                    return Some(j);
                }
                None
            }
        }
    }

    fn set_cdata_mode(&mut self, elem: &str, escapable: bool) {
        self.cdata_elem = Some(elem.to_lowercase());
        self.escapable = escapable;
    }

    fn clear_cdata_mode(&mut self) {
        self.cdata_elem = None;
        self.escapable = true;
    }

    fn parse_comment(&mut self, i: usize) -> isize {
        let s = &self.raw;
        let from = i + 4;
        // commentclose `--!?>` search, else commentabruptclose `-?>` match.
        let mut found: Option<(usize, usize)> = None;
        let bytes = s.as_bytes();
        let mut j = from;
        while j + 2 < bytes.len() + 0 {
            if bytes[j] == b'-' && bytes[j + 1] == b'-' {
                if bytes[j + 2] == b'>' {
                    found = Some((j, j + 3));
                    break;
                }
                if bytes[j + 2] == b'!' && bytes.get(j + 3) == Some(&b'>') {
                    found = Some((j, j + 4));
                    break;
                }
            }
            j += 1;
        }
        if found.is_none() {
            if bytes.get(from) == Some(&b'>') {
                found = Some((from, from + 1));
            } else if bytes.get(from) == Some(&b'-') && bytes.get(from + 1) == Some(&b'>') {
                found = Some((from, from + 2));
            }
        }
        let Some((st, end)) = found else { return -1 };
        let text = s[from..st].to_string();
        self.b.special(StrKind::Other, &text);
        end as isize
    }

    fn parse_bogus_comment(&mut self, i: usize) -> isize {
        let Some(p) = self.raw[i + 2..].find('>') else { return -1 };
        let pos = i + 2 + p;
        let text = self.raw[i + 2..pos].to_string();
        self.b.special(StrKind::Other, &text);
        (pos + 1) as isize
    }

    fn parse_pi(&mut self, i: usize) -> isize {
        let Some(p) = self.raw[i + 2..].find('>') else { return -1 };
        let j = i + 2 + p;
        let text = self.raw[i + 2..j].to_string();
        self.b.special(StrKind::Other, &text);
        (j + 1) as isize
    }

    fn parse_html_declaration(&mut self, i: usize) -> isize {
        let s = &self.raw;
        if s[i..].starts_with("<!--") {
            return self.parse_comment(i);
        }
        if s[i..].starts_with("<![CDATA[") {
            let Some(p) = s[i + 9..].find("]]>") else { return -1 };
            let j = i + 9 + p;
            let data = s[i + 3..j].to_string();
            self.unknown_decl(&data);
            return (j + 3) as isize;
        }
        if s.len() >= i + 9 && s.as_bytes()[i..i + 9].eq_ignore_ascii_case(b"<!doctype") {
            let Some(p) = s[i + 9..].find('>') else { return -1 };
            let gt = i + 9 + p;
            let decl = s[i + 2..gt].to_string();
            self.handle_decl(&decl);
            return (gt + 1) as isize;
        }
        self.parse_bogus_comment(i)
    }

    fn handle_decl(&mut self, decl: &str) {
        let rest: String = decl.chars().skip("DOCTYPE ".len()).collect();
        self.b.special(StrKind::Other, &rest);
    }

    fn unknown_decl(&mut self, data: &str) {
        if data.to_uppercase().starts_with("CDATA[") {
            let rest: String = data.chars().skip(6).collect();
            self.b.special(StrKind::CData, &rest);
        } else {
            self.b.special(StrKind::Other, data);
        }
    }

    fn parse_starttag(&mut self, i: usize) -> isize {
        let s = self.raw.as_bytes();
        let endpos = locatetagend(s, i + 1);
        if endpos == 0 || s[endpos - 1] != b'>' {
            return -1;
        }
        let (name_end, mut k) = tagfind(s, i + 1).expect("tagfind");
        let tag = self.raw[i + 1..name_end].to_lowercase();
        let mut attrs: Vec<(String, Option<String>)> = Vec::new();
        while k < endpos {
            let Some((ns, ne, val, end)) = attr_at(s, k, false) else { break };
            let name = self.raw[ns..ne].to_lowercase();
            let value = val.map(|(a, b)| {
                let mut v = &self.raw[a..b];
                let vb = v.as_bytes();
                if v.len() >= 1 && ((vb[0] == b'\'' && vb[vb.len() - 1] == b'\'') || (vb[0] == b'"' && vb[vb.len() - 1] == b'"')) {
                    v = if v.len() >= 2 { &v[1..v.len() - 1] } else { "" };
                }
                if v.is_empty() {
                    String::new()
                } else {
                    unescape_attr(v)
                }
            });
            attrs.push((name, value));
            k = end;
        }
        let end = pystr::strip(&self.raw[k..endpos]).to_string();
        if end != ">" && end != "/>" {
            let text = self.raw[i..endpos].to_string();
            self.b.data(&text);
            return endpos as isize;
        }
        if end.ends_with("/>") {
            self.b.starttag(&tag, attrs, false);
            self.b.endtag(&tag, false);
        } else {
            self.b.starttag(&tag, attrs, true);
            if CDATA_CONTENT.contains(&tag.as_str()) || tag == "plaintext" {
                self.set_cdata_mode(&tag, false);
            } else if RCDATA_CONTENT.contains(&tag.as_str()) {
                self.set_cdata_mode(&tag, true);
            }
        }
        endpos as isize
    }

    fn parse_endtag(&mut self, i: usize) -> isize {
        let s = self.raw.as_bytes();
        if !self.raw[i + 2..].contains('>') {
            return -1;
        }
        if !(i + 2 < s.len() && s[i + 2].is_ascii_alphabetic()) {
            if s.get(i + 2) == Some(&b'>') {
                return (i + 3) as isize;
            }
            return self.parse_bogus_comment(i);
        }
        let j = locatetagend(s, i + 2);
        if s[j - 1] != b'>' {
            return -1;
        }
        let (name_end, _) = tagfind(s, i + 2).expect("tagfind");
        let tag = self.raw[i + 2..name_end].to_lowercase();
        self.b.endtag(&tag, true);
        self.clear_cdata_mode();
        j as isize
    }

    fn goahead(&mut self, end: bool) {
        let mut i = 0usize;
        let n = self.raw.len();
        while i < n {
            let j = match self.find_interesting(i) {
                Some(j) => j,
                None => {
                    if self.cdata_elem.is_some() {
                        break;
                    }
                    n
                }
            };
            if i < j {
                let d = self.raw[i..j].to_string();
                self.b.data(&d);
            }
            i = j;
            if i == n {
                break;
            }
            let rest = &self.raw[i..];
            let rb = rest.as_bytes();
            if rb[0] == b'<' {
                let k: isize;
                if rb.len() > 1 && rb[1].is_ascii_alphabetic() {
                    k = self.parse_starttag(i);
                } else if rest.starts_with("</") {
                    k = self.parse_endtag(i);
                } else if rest.starts_with("<!--") {
                    k = self.parse_comment(i);
                } else if rest.starts_with("<?") {
                    k = self.parse_pi(i);
                } else if rest.starts_with("<!") {
                    k = self.parse_html_declaration(i);
                } else if more_than(&self.raw, i, 1) || end {
                    self.b.data("<");
                    k = (i + 1) as isize;
                } else {
                    break;
                }
                let k = if k < 0 {
                    if !end {
                        break;
                    }
                    let rest = self.raw[i..].to_string();
                    let rb = rest.as_bytes();
                    if rb.len() > 1 && rb[1].is_ascii_alphabetic() {
                    } else if rest.starts_with("</") {
                        if i + 2 == n {
                            self.b.data("</");
                        } else if rb.len() > 2 && rb[2].is_ascii_alphabetic() {
                        } else {
                            self.b.special(StrKind::Other, &rest[2..]);
                        }
                    } else if rest.starts_with("<!--") {
                        let mut j = rest.len();
                        for suf in ["--!", "--", "-"] {
                            if rest.len() >= 4 + suf.len() && rest[4..].ends_with(suf) {
                                j -= suf.len();
                                break;
                            }
                        }
                        self.b.special(StrKind::Other, &rest[4..j]);
                    } else if rest.starts_with("<![CDATA[") {
                        self.unknown_decl(&rest[3..]);
                    } else if rest.len() >= 9 && rest.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
                        self.handle_decl(&rest[2..]);
                    } else if rest.starts_with("<!") {
                        self.b.special(StrKind::Other, &rest[2..]);
                    } else if rest.starts_with("<?") {
                        self.b.special(StrKind::Other, &rest[2..]);
                    }
                    n
                } else {
                    k as usize
                };
                i = k;
            } else if rest.starts_with("&#") {
                if let Some((name, k)) = match_charref(rest) {
                    self.b.charref(&name);
                    i += k;
                    continue;
                }
                let incomplete = rb.len() > 2
                    && (rb[2].is_ascii_digit() || ((rb[2] == b'x' || rb[2] == b'X') && rb.len() > 3 && rb[3].is_ascii_hexdigit()));
                if incomplete {
                    if end {
                        let name = rest[2..].to_string();
                        self.b.charref(&name);
                        i = n;
                    }
                    break;
                } else if more_than(&self.raw, i, 3) {
                    self.b.data("&#");
                    i += 2;
                } else {
                    break;
                }
            } else if rb[0] == b'&' {
                if let Some((name, k)) = match_entityref(rest) {
                    self.b.entityref(&name);
                    i += k;
                    continue;
                }
                let incomplete = rb.len() > 1 && (rb[1].is_ascii_alphabetic() || rb[1] == b'#');
                if incomplete {
                    if end {
                        let name = rest[1..].to_string();
                        self.b.entityref(&name);
                        i = n;
                    }
                    break;
                } else if more_than(&self.raw, i, 1) {
                    self.b.data("&");
                    i += 1;
                } else {
                    break;
                }
            } else {
                unreachable!("interesting search lied");
            }
        }
        if end && i < n {
            let d = self.raw[i..n].to_string();
            self.b.data(&d);
            i = n;
        }
        self.raw = self.raw[i..].to_string();
    }
}

/// charref: `&#(?:[0-9]+|[xX][0-9a-fA-F]+)[^0-9a-fA-F]`; (name, advance).
fn match_charref(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    let mut j = 2;
    if j < b.len() && b[j].is_ascii_digit() {
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    } else if j + 1 < b.len() && (b[j] == b'x' || b[j] == b'X') && b[j + 1].is_ascii_hexdigit() {
        j += 1;
        while j < b.len() && b[j].is_ascii_hexdigit() {
            j += 1;
        }
    } else {
        return None;
    }
    if j >= b.len() || b[j].is_ascii_hexdigit() {
        return None;
    }
    let name = s[2..j].to_string();
    let term_len = s[j..].chars().next().unwrap().len_utf8();
    let mut k = j + term_len;
    if b[j] != b';' {
        k = j;
    }
    Some((name, k))
}

/// entityref: `&([a-zA-Z][-.a-zA-Z0-9]*)[^a-zA-Z0-9]`, with backtracking.
fn match_entityref(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.len() < 2 || !b[1].is_ascii_alphabetic() {
        return None;
    }
    let mut j = 2;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'-' || b[j] == b'.') {
        j += 1;
    }
    let name_end = if j < b.len() {
        j
    } else {
        // Give back a trailing '-' or '.' to serve as the terminator.
        let mut p = j - 1;
        loop {
            if p < 2 {
                return None;
            }
            if b[p] == b'-' || b[p] == b'.' {
                break p;
            }
            p -= 1;
        }
    };
    let name = s[1..name_end].to_string();
    let term = s[name_end..].chars().next().unwrap();
    let k = if term == ';' { name_end + 1 } else { name_end };
    Some((name, k))
}

impl Soup {
    pub fn parse(html: &str) -> Soup {
        let b = Builder {
            nodes: vec![Node::Tag { name: "[document]".into(), attrs: vec![], children: vec![] }],
            stack: vec![0],
            open_count: HashMap::new(),
            preserve_ws: Vec::new(),
            containers: Vec::new(),
            current_data: Vec::new(),
            already_closed: Vec::new(),
        };
        let mut p = Parser { raw: html.to_string(), cdata_elem: None, escapable: true, b };
        if !p.raw.is_empty() {
            p.goahead(false);
        }
        p.goahead(true);
        p.b.end_data(None);
        Soup { nodes: p.b.nodes }
    }

    pub fn root(&self) -> usize {
        0
    }

    fn children(&self, i: usize) -> &[usize] {
        match &self.nodes[i] {
            Node::Tag { children, .. } => children,
            _ => &[],
        }
    }

    pub fn name(&self, i: usize) -> &str {
        match &self.nodes[i] {
            Node::Tag { name, .. } => name,
            _ => "",
        }
    }

    pub fn attr(&self, i: usize, key: &str) -> Option<&str> {
        match &self.nodes[i] {
            Node::Tag { attrs, .. } => attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    fn descendants(&self, i: usize, skip: &[&str], out: &mut Vec<usize>) {
        for &c in self.children(i) {
            if skip.contains(&self.name(c)) {
                continue;
            }
            out.push(c);
            self.descendants(c, skip, out);
        }
    }

    /// `find_all(name)` under a node, in document order.
    pub fn find_all(&self, i: usize, name: &str) -> Vec<usize> {
        let mut all = Vec::new();
        self.descendants(i, &[], &mut all);
        all.into_iter().filter(|&n| self.name(n) == name).collect()
    }

    /// `find_all(name, href=True)`.
    pub fn find_all_with(&self, i: usize, name: &str, attr: &str) -> Vec<usize> {
        self.find_all(i, name).into_iter().filter(|&n| self.attr(n, attr).is_some()).collect()
    }

    fn strings(&self, i: usize, skip: &[&str]) -> Vec<&str> {
        let mut all = Vec::new();
        self.descendants(i, skip, &mut all);
        let own_types_main = !STRING_CONTAINERS.contains(&self.name(i));
        all.into_iter()
            .filter_map(|n| match &self.nodes[n] {
                Node::Text { kind, text } if own_types_main && matches!(kind, StrKind::Main | StrKind::CData) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect()
    }

    /// `get_text(sep, strip)`.
    pub fn get_text(&self, i: usize, sep: &str, strip: bool) -> String {
        let parts = self.strings(i, &[]);
        if strip {
            parts.into_iter().map(pystr::strip).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(sep)
        } else {
            parts.join(sep)
        }
    }

    /// The document text with script and style removed, `get_text(sep)`.
    pub fn text_without_scripts(&self, sep: &str) -> String {
        self.strings(0, &["script", "style"]).join(sep)
    }
}

/// `html_to_text` of scrape.py.
pub fn html_to_text(html: &str) -> String {
    let soup = Soup::parse(html);
    let text = soup.text_without_scripts("\n");
    let mut out: Vec<&str> = Vec::new();
    let mut blank = false;
    for ln in pystr::splitlines(&text) {
        let ln = pystr::strip(ln);
        if !ln.is_empty() {
            out.push(ln);
            blank = false;
        } else if !blank {
            out.push("");
            blank = true;
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_links() {
        let html = "<!DOCTYPE html><html><head><title>T &amp; x</title><style>p{}</style></head>\
            <body><p>One<br>two &nbsp;&#8217;s &foo; &#x41;</p><!-- c --><a href=\"/a.pdf\">A <b>b</b></a>\
            <a name=x>no</a><script>var a='<p>';</script></body></html>";
        let soup = Soup::parse(html);
        let links = soup.find_all_with(0, "a", "href");
        assert_eq!(links.len(), 1);
        assert_eq!(soup.attr(links[0], "href"), Some("/a.pdf"));
        assert_eq!(soup.get_text(links[0], " ", true), "A b");
        assert_eq!(html_to_text(html), "T & x\nOne\ntwo \u{a0}\u{2019}s &foo A\nA\nb\nno");
    }

    #[test]
    fn unescape_rules() {
        assert_eq!(unescape("&amp;&ampx;&#x41;&#128;&notit;"), "&&x;A\u{20ac}¬it;");
        assert_eq!(unescape_attr("a?b=1&amp;c=2&copy=3&ampx"), "a?b=1&c=2&copy=3&ampx");
    }
}
