//! pdfplumber 0.11.9's `Page.extract_text(x_tolerance=1.5)`, ported.
//!
//! Characters are grouped into words and lines with the same tolerances
//! and the same stable sorts as `pdfplumber/utils/text.py`.

use crate::pystr;

const X_TOLERANCE: f64 = 1.5;
const Y_TOLERANCE: f64 = 3.0;

/// A character in pdfplumber's coordinates (top grows downwards).
#[derive(Debug, Clone)]
pub struct Char {
    pub text: String,
    pub x0: f64,
    pub x1: f64,
    pub top: f64,
    pub bottom: f64,
    pub upright: bool,
}

fn ligature(t: &str) -> &str {
    match t {
        "ﬀ" => "ff",
        "ﬃ" => "ffi",
        "ﬄ" => "ffl",
        "ﬁ" => "fi",
        "ﬂ" => "fl",
        "ﬆ" => "st",
        "ﬅ" => "st",
        other => other,
    }
}

fn total_cmp_py(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
}

/// `cluster_objects`: group items whose keys chain within `tol`.
fn cluster<T: Clone>(xs: &[T], key: impl Fn(&T) -> f64, tol: f64, preserve_order: bool) -> Vec<Vec<T>> {
    let mut vals: Vec<f64> = xs.iter().map(&key).collect();
    vals.sort_by(|a, b| total_cmp_py(*a, *b));
    vals.dedup_by(|a, b| a == b);
    // cluster_list over the sorted distinct values.
    let mut ids: Vec<(f64, usize)> = Vec::with_capacity(vals.len());
    if tol == 0.0 || vals.len() < 2 {
        for (i, v) in vals.iter().enumerate() {
            ids.push((*v, i));
        }
    } else {
        let mut g = 0;
        let mut last = vals[0];
        ids.push((last, 0));
        for &v in &vals[1..] {
            if !(v <= last + tol) {
                g += 1;
            }
            ids.push((v, g));
            last = v;
        }
    }
    let id_of = |v: f64| -> usize {
        let i = ids.partition_point(|(k, _)| total_cmp_py(*k, v) == std::cmp::Ordering::Less);
        ids.get(i).map(|t| t.1).unwrap_or(0)
    };
    let mut tuples: Vec<(T, usize)> = xs.iter().map(|x| (x.clone(), id_of(key(x)))).collect();
    if !preserve_order {
        tuples.sort_by_key(|t| t.1);
    }
    let mut out: Vec<Vec<T>> = Vec::new();
    let mut last: Option<usize> = None;
    for (x, id) in tuples {
        if last == Some(id) {
            out.last_mut().unwrap().push(x);
        } else {
            out.push(vec![x]);
            last = Some(id);
        }
    }
    out
}

fn begins_new_word(prev: &Char, cur: &Char, ltr: bool) -> bool {
    let (x, y, ay, cy, ax, bx, cx);
    if ltr {
        x = X_TOLERANCE;
        y = Y_TOLERANCE;
        ay = prev.top;
        cy = cur.top;
        ax = prev.x0;
        bx = prev.x1;
        cx = cur.x0;
    } else {
        x = Y_TOLERANCE;
        y = X_TOLERANCE;
        ay = prev.x0;
        cy = cur.x0;
        ax = prev.top;
        bx = prev.bottom;
        cx = cur.top;
    }
    (cx < ax) || (cx > bx + x) || (cy - ay).abs() > y
}

fn words_of_line(chars: &[Char], ltr: bool, out: &mut Vec<Vec<Char>>) {
    let mut cur: Vec<Char> = Vec::new();
    for c in chars {
        if pystr::isspace(&c.text) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if c.text.is_empty() {
            // `text in ""` is true for the empty string: a word of its own.
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            out.push(vec![c.clone()]);
        } else if !cur.is_empty() && begins_new_word(cur.last().unwrap(), c, ltr) {
            out.push(std::mem::take(&mut cur));
            cur.push(c.clone());
        } else {
            cur.push(c.clone());
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
}

/// The text of one page.
pub fn extract_text(chars: &[Char]) -> String {
    if chars.is_empty() {
        return String::new();
    }
    let mut words: Vec<Vec<Char>> = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let upright = chars[start].upright;
        let mut end = start;
        while end < chars.len() && chars[end].upright == upright {
            end += 1;
        }
        let group = &chars[start..end];
        if upright {
            for mut line in cluster(group, |c| c.top, Y_TOLERANCE, false) {
                line.sort_by(|a, b| total_cmp_py(a.x0, b.x0));
                words_of_line(&line, true, &mut words);
            }
        } else {
            for mut line in cluster(group, |c| c.x0, X_TOLERANCE, false) {
                line.sort_by(|a, b| total_cmp_py(a.top, b.top).then(total_cmp_py(a.bottom, b.bottom)));
                words_of_line(&line, false, &mut words);
            }
        }
        start = end;
    }
    let tops: Vec<(f64, usize)> = words
        .iter()
        .enumerate()
        .map(|(i, w)| (w.iter().map(|c| c.top).fold(f64::INFINITY, |m, t| if t < m { t } else { m }), i))
        .collect();
    let mut out = String::new();
    for (i, line) in cluster(&tops, |t| t.0, Y_TOLERANCE, true).iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut line_len = 0usize;
        for (_, wi) in line {
            if line_len > 0 {
                out.push(' ');
                line_len += 1;
            }
            for c in &words[*wi] {
                let letters = ligature(&c.text);
                out.push_str(letters);
                line_len += letters.chars().count();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(t: &str, x0: f64, top: f64) -> Char {
        Char { text: t.into(), x0, x1: x0 + 5.0, top, bottom: top + 10.0, upright: true }
    }

    #[test]
    fn words_and_lines() {
        let cs = vec![
            ch("b", 105.0, 100.0),
            ch("a", 100.0, 101.0),
            ch(" ", 110.0, 100.0),
            ch("c", 115.0, 100.0),
            ch("d", 100.0, 120.0),
            ch("ﬁ", 120.0, 100.0),
        ];
        assert_eq!(extract_text(&cs), "ab cfi\nd");
    }

    #[test]
    fn gap_splits_words() {
        let cs = vec![ch("a", 100.0, 100.0), ch("b", 106.6, 100.0)];
        assert_eq!(extract_text(&cs), "a b");
    }
}
