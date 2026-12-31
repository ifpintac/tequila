//! Letters scattered over a page, put back into lines.
//!
//! A PDF says where each letter goes and nothing about words, lines or
//! columns. Letters that follow on from one another are run together into
//! spans, spans on one baseline into lines, and a page whose text stands in
//! two columns is read down one and then the other. Text on its side - a
//! drawing's upright dimensions - is laid out along its own direction and
//! comes after the rest.

use std::collections::HashMap;

/// A letter (or a ligature's few) from where it starts on its baseline to
/// where the next would start, on a page whose y runs down.
#[derive(Clone, Debug)]
pub(crate) struct Glyph {
    pub text: String,
    pub start: (f64, f64),
    pub end: (f64, f64),
    /// The direction the baseline runs, of any length.
    pub along: (f64, f64),
    pub size: f64,
}

#[derive(Clone, Debug)]
struct Span {
    text: String,
    x0: f64,
    x1: f64,
    y: f64,
    size: f64,
}

pub(crate) fn text(glyphs: &[Glyph]) -> String {
    let mut out = String::new();
    // Along the page, then down it, upside down, and up it.
    for quarter in 0..4 {
        let turned: Vec<Glyph> = glyphs.iter().filter(|g| quarter_of(g.along) == quarter).map(|g| turn(g, quarter)).collect();
        let spans = spans(&turned);
        for block in order(spans, 0) {
            let block = lines(block);
            if !block.trim().is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&block);
            }
        }
    }
    out
}

fn quarter_of((x, y): (f64, f64)) -> usize {
    if x.abs() >= y.abs() {
        if x >= 0.0 { 0 } else { 2 }
    } else if y > 0.0 {
        1
    } else {
        3
    }
}

/// `glyph` with its baseline brought round to run left to right.
fn turn(glyph: &Glyph, quarter: usize) -> Glyph {
    let point = |(x, y): (f64, f64)| match quarter {
        0 => (x, y),
        1 => (y, -x),
        2 => (-x, -y),
        _ => (-y, x),
    };
    Glyph { start: point(glyph.start), end: point(glyph.end), ..glyph.clone() }
}

fn spans(glyphs: &[Glyph]) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    // Where each text already stands, to drop the second copy of one drawn
    // twice a hair apart, which is how some programs make bold.
    let mut seen: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
    let mut open: Option<Span> = None;
    let mut close = |span: Option<Span>, spans: &mut Vec<Span>| {
        let Some(mut span) = span else { return };
        span.text.truncate(span.text.trim_end().len());
        if span.text.is_empty() {
            return;
        }
        let places = seen.entry(span.text.clone()).or_default();
        if places.iter().any(|&(x, y)| (x - span.x0).abs() < span.size * 0.15 && (y - span.y).abs() < span.size * 0.15) {
            return;
        }
        places.push((span.x0, span.y));
        spans.push(span);
    };
    for glyph in glyphs {
        let blank = glyph.text.trim().is_empty();
        let follows = open.as_ref().is_some_and(|span| {
            let gap = glyph.start.0 - span.x1;
            (glyph.start.1 - span.y).abs() < 0.3 * span.size.max(glyph.size)
                && gap > -0.5 * span.size
                && gap < 1.2 * span.size
                && (span.size / glyph.size.max(1e-6)).clamp(0.0, 100.0).max(glyph.size / span.size.max(1e-6)) < 1.7
        });
        if !follows {
            close(open.take(), &mut spans);
            if blank {
                continue;
            }
            open = Some(Span { text: glyph.text.clone(), x0: glyph.start.0, x1: glyph.end.0, y: glyph.start.1, size: glyph.size });
            continue;
        }
        if let Some(span) = open.as_mut() {
            if blank || (glyph.start.0 - span.x1 > 0.18 * span.size && !span.text.ends_with(' ')) {
                if !span.text.ends_with(' ') {
                    span.text.push(' ');
                }
            }
            if !blank {
                span.text.push_str(&glyph.text);
            }
            span.x1 = span.x1.max(glyph.end.0);
        }
    }
    close(open, &mut spans);
    spans
}

/// The spans in reading order: one block, or the columns of a page (and
/// what is above and below them) one after another.
fn order(spans: Vec<Span>, depth: usize) -> Vec<Vec<Span>> {
    if spans.len() < 10 || depth > 6 {
        return vec![spans];
    }
    if let Some(x) = gutter(&spans) {
        let (left, right): (Vec<Span>, Vec<Span>) = spans.into_iter().partition(|s| (s.x0 + s.x1) * 0.5 < x);
        let mut blocks = order(left, depth + 1);
        blocks.extend(order(right, depth + 1));
        return blocks;
    }
    // A heading across both columns hides the gutter between them: try
    // without what is above, or below, the widest gaps.
    let mut ys: Vec<(f64, f64)> = spans.iter().map(|s| (s.y - s.size, s.y)).collect();
    ys.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut gaps = Vec::new();
    let mut bottom = f64::MIN;
    for (top, base) in ys {
        if bottom > f64::MIN && top > bottom {
            gaps.push((top - bottom, (top + bottom) * 0.5));
        }
        bottom = bottom.max(base);
    }
    gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
    for &(_, y) in gaps.iter().take(6) {
        let (above, below): (Vec<Span>, Vec<Span>) = spans.iter().cloned().partition(|s| s.y < y);
        if gutter(&above).is_some() || gutter(&below).is_some() {
            let mut blocks = order(above, depth + 1);
            blocks.extend(order(below, depth + 1));
            return blocks;
        }
    }
    vec![spans]
}

/// Where a page of prose divides into columns: an upright gap with several
/// long lines on both sides of it. A table has gaps too, but short entries,
/// and is better read across.
fn gutter(spans: &[Span]) -> Option<f64> {
    if spans.len() < 10 {
        return None;
    }
    let mut sizes: Vec<f64> = spans.iter().map(|s| s.size).collect();
    sizes.sort_by(f64::total_cmp);
    let size = sizes[sizes.len() / 2];
    let mut sides: Vec<(f64, f64)> = spans.iter().map(|s| (s.x0, s.x1)).collect();
    sides.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut right = sides[0].1;
    let mut best: Option<(f64, f64)> = None;
    for &(x0, x1) in &sides {
        let gap = x0 - right;
        if gap > size && best.is_none_or(|(widest, _)| gap > widest) {
            let at = (x0 + right) * 0.5;
            let prose = |side: &dyn Fn(&Span) -> bool| {
                let mut lengths: Vec<usize> = spans.iter().filter(|s| side(s)).map(|s| s.text.chars().count()).collect();
                lengths.sort_unstable();
                lengths.len() >= 5 && lengths[lengths.len() / 2] >= 25
            };
            if prose(&|s| s.x1 <= at) && prose(&|s| s.x0 >= at) {
                best = Some((gap, at));
            }
        }
        right = right.max(x1);
    }
    best.map(|(_, at)| at)
}

fn lines(mut spans: Vec<Span>) -> String {
    spans.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x0.total_cmp(&b.x0)));
    let mut lines: Vec<Vec<Span>> = Vec::new();
    for span in spans {
        match lines.last_mut() {
            Some(line) if (span.y - line[0].y).abs() < 0.45 * span.size.min(line[0].size) => line.push(span),
            _ => lines.push(vec![span]),
        }
    }
    let mut out = String::new();
    let mut before: Option<(f64, f64)> = None;
    for mut line in lines {
        line.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let size = line.iter().map(|s| s.size).fold(0.0, f64::max);
        let y = line[0].y;
        if before.is_some_and(|(above, its)| y - above > 1.9 * size.max(its)) {
            out.push('\n');
        }
        let mut right = f64::MIN;
        for span in &line {
            if right > f64::MIN {
                let gap = span.x0 - right;
                // Far apart on one line is a table's columns, near is words.
                out.push_str(if gap > 1.1 * span.size {
                    "   "
                } else if gap > 0.12 * span.size {
                    " "
                } else {
                    ""
                });
            }
            out.push_str(&span.text);
            right = right.max(span.x1);
        }
        out.push('\n');
        before = Some((y, size));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` set from (x, y) in letters half as wide as they are tall,
    /// spaces moved over rather than drawn, as typesetting programs do.
    fn set(text: &str, x: f64, y: f64, size: f64) -> Vec<Glyph> {
        text.chars()
            .enumerate()
            .filter(|(_, c)| *c != ' ')
            .map(|(i, c)| {
                let at = x + i as f64 * size * 0.5;
                Glyph { text: c.to_string(), start: (at, y), end: (at + size * 0.5, y), along: (1.0, 0.0), size }
            })
            .collect()
    }

    #[test]
    fn letters_become_words_and_a_table_keeps_its_rows() {
        let mut glyphs = set("Finish spec", 40.0, 50.0, 20.0);
        // Drawn column by column, as some programs export a table.
        glyphs.extend(set("Knob", 40.0, 100.0, 10.0));
        glyphs.extend(set("Panel", 40.0, 114.0, 10.0));
        glyphs.extend(set("RAL 9005", 200.0, 100.0, 10.0));
        glyphs.extend(set("RAL 7016", 200.0, 114.0, 10.0));
        assert_eq!(text(&glyphs), "Finish spec\n\nKnob   RAL 9005\nPanel   RAL 7016\n");
    }

    #[test]
    fn two_columns_of_prose_are_read_one_after_the_other() {
        let mut glyphs = set("One heading that runs all the way across both of the columns", 40.0, 40.0, 14.0);
        for i in 0..6 {
            let y = 100.0 + i as f64 * 12.0;
            glyphs.extend(set(&format!("left column line number {i} here"), 40.0, y, 10.0));
            glyphs.extend(set(&format!("right column line number {i} here"), 300.0, y, 10.0));
        }
        let text = text(&glyphs);
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what} in {text}"));
        assert!(at("One heading") < at("left column line number 0"));
        assert!(at("left column line number 5") < at("right column line number 0"), "{text}");
    }

    #[test]
    fn bold_made_by_drawing_twice_is_read_once() {
        let mut glyphs = set("BOLD", 40.0, 50.0, 10.0);
        glyphs.extend(set("BOLD", 40.4, 50.0, 10.0));
        assert_eq!(text(&glyphs), "BOLD\n");
    }

    #[test]
    fn text_up_the_side_of_a_drawing_reads_along_itself() {
        let mut glyphs = set("PLAN", 40.0, 50.0, 10.0);
        for (i, c) in "12.5".chars().enumerate() {
            let y = 200.0 - i as f64 * 5.0;
            glyphs.push(Glyph { text: c.to_string(), start: (20.0, y), end: (20.0, y - 5.0), along: (0.0, -1.0), size: 10.0 });
        }
        assert_eq!(text(&glyphs), "PLAN\n\n12.5\n");
    }
}
