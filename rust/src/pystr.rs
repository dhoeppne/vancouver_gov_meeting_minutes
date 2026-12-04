//! Python `str` behaviour the port depends on: whitespace, strip and
//! splitlines follow Python's Unicode rules, not Rust's.

/// `str.isspace()` for one character.
pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{1f}' | ' ' | '\u{85}'
            | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}'
            | '\u{3000}'
    )
}

/// `str.isspace()`: non-empty and all whitespace.
pub fn isspace(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_space)
}

/// `str.strip()`.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.splitlines()`.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if brk {
            out.push(&s[start..i]);
            let mut next = i + c.len_utf8();
            if c == '\r' {
                if let Some(&(_, '\n')) = it.peek() {
                    it.next();
                    next += 1;
                }
            }
            start = next;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Python's `len()`: code points.
pub fn len(s: &str) -> usize {
    s.chars().count()
}

/// The value of a Unicode decimal digit (category Nd), as `int()` reads it.
pub fn digit_value(c: char) -> Option<u32> {
    if let Some(d) = c.to_digit(10) {
        return Some(d);
    }
    // Nd digits come in runs of ten starting at a zero.
    let re = regex::Regex::new(r"^\p{Nd}$").ok()?;
    let mut buf = [0u8; 4];
    if !re.is_match(c.encode_utf8(&mut buf)) {
        return None;
    }
    let mut zero = c as u32;
    let mut n = 0;
    while n < 10 {
        let Some(p) = char::from_u32(zero - 1) else { break };
        if !re.is_match(p.encode_utf8(&mut buf)) {
            break;
        }
        zero -= 1;
        n += 1;
    }
    Some((c as u32 - zero) % 10)
}

/// `int(s)` for a string of Unicode decimal digits.
pub fn int_of_digits(s: &str) -> Option<i64> {
    let mut v: i64 = 0;
    for c in s.chars() {
        v = v.checked_mul(10)?.checked_add(digit_value(c)? as i64)?;
    }
    if s.is_empty() {
        None
    } else {
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_like_python() {
        assert_eq!(splitlines("a\nb\r\nc\x0cd\u{2028}e\n"), vec!["a", "b", "c", "d", "e"]);
        assert_eq!(splitlines("a\n\nb"), vec!["a", "", "b"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn strip_like_python() {
        assert_eq!(strip("\u{1f} x \u{a0}"), "x");
        assert!(isspace("\u{3000}"));
        assert!(!isspace(""));
    }

    #[test]
    fn unicode_digits() {
        assert_eq!(int_of_digits("٢٣"), Some(23));
        assert_eq!(int_of_digits("12"), Some(12));
    }
}
