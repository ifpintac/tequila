//! An answer's words, laid out: as much of Markdown as an assistant writes
//! about a scene - paragraphs, headings, lists, tables, quotes, code, bold,
//! italics and links - and a colour written as `#C8A24B` with a swatch of it
//! beside its number.
//!
//! What is still being written is laid out as it stands: a table without
//! its second line yet, or a block of code not yet closed, is no mistake.

use crate::icons::{self, Icon};
use crate::theme;
use egui::text::{LayoutJob, TextFormat};
use std::ops::Range;
use std::sync::Arc;

/// The size answers are set in, and how far apart their lines are.
pub(crate) const SIZE: f32 = 13.5;
const LEADING: f32 = 1.45;

/// What stands before an item of a list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Mark {
    Dot,
    Number(String),
    /// `- [x]`: something to do, and whether it is done.
    Tick(bool),
}

/// One piece of an answer, from the top.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Block {
    Heading(usize, String),
    Words(String),
    Item { depth: usize, mark: Mark, text: String },
    Code(String),
    Quote(String),
    Table { head: Vec<String>, rows: Vec<Vec<String>> },
    Rule,
}

/// An item of a list: what stands before it, and its words.
fn item(line: &str) -> Option<(Mark, &str)> {
    if let Some(rest) = ["- ", "* ", "+ ", "\u{2022} "].iter().find_map(|mark| line.strip_prefix(mark)) {
        let rest = rest.trim_start();
        for (mark, done) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
            if let Some(rest) = rest.strip_prefix(mark) {
                return Some((Mark::Tick(done), rest));
            }
        }
        return Some((Mark::Dot, rest));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = line.get(digits..)?;
    let rest = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))?;
    (1..=3).contains(&digits).then(|| (Mark::Number(line[..digits].to_string()), rest.trim_start()))
}

/// The cells of a table's line.
fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = line.strip_suffix('|').unwrap_or(line);
    line.split('|').map(|cell| cell.trim().to_string()).collect()
}

/// Whether a line is the one of dashes under a table's headings.
fn dashes(line: &str) -> bool {
    line.contains('-') && line.contains('|') && cells(line).iter().all(|cell| {
        let cell = cell.trim_matches(':');
        !cell.is_empty() && cell.bytes().all(|b| b == b'-')
    })
}

/// An answer in its pieces.
pub(crate) fn blocks(text: &str) -> Vec<Block> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<Block> = Vec::new();
    // How far in each level of the list being read starts.
    let mut levels: Vec<usize> = Vec::new();
    // Whether a blank line has ended what came before.
    let mut ended = true;
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        at += 1;
        let indent: usize = line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum();
        let words = line.trim();
        if words.is_empty() {
            ended = true;
            continue;
        }
        if let Some(fence) = ["```", "~~~"].into_iter().find(|fence| words.starts_with(fence)) {
            let end = lines[at..].iter().position(|line| line.trim().starts_with(fence)).map_or(lines.len(), |end| at + end);
            // What is common to every line's start is the list's indent, not
            // the code's.
            let code: Vec<&str> = lines[at..end].iter().map(|line| line.get(indent.min(line.len() - line.trim_start().len())..).unwrap_or(line)).collect();
            out.push(Block::Code(code.join("\n")));
            at = (end + 1).min(lines.len());
            ended = true;
            continue;
        }
        if let Some((mark, text)) = item(words) {
            while levels.last().is_some_and(|level| *level > indent) {
                levels.pop();
            }
            if levels.last().is_none_or(|level| *level < indent) {
                levels.push(indent);
            }
            out.push(Block::Item { depth: levels.len() - 1, mark, text: text.to_string() });
            ended = false;
            continue;
        }
        // More of the item above it, on a line of its own.
        if let (Some(Block::Item { text, .. }), true) = (out.last_mut(), indent > 0 || !ended) {
            text.push('\n');
            text.push_str(words);
            ended = false;
            continue;
        }
        levels.clear();
        let hashes = words.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&hashes) && words[hashes..].starts_with(' ') {
            out.push(Block::Heading(hashes, words[hashes..].trim().trim_end_matches('#').trim_end().to_string()));
            ended = true;
        } else if words.len() >= 3 && ["-", "*", "_"].iter().any(|mark| words.replace(' ', "").trim_matches(|c| mark.starts_with(c)).is_empty()) {
            out.push(Block::Rule);
            ended = true;
        } else if let Some(quoted) = words.strip_prefix('>') {
            let quoted = quoted.trim();
            match out.last_mut() {
                Some(Block::Quote(text)) if !ended => {
                    text.push('\n');
                    text.push_str(quoted);
                }
                _ => out.push(Block::Quote(quoted.to_string())),
            }
            ended = false;
        } else if words.contains('|') && lines.get(at).is_some_and(|next| dashes(next)) {
            let head = cells(words);
            at += 1;
            let mut rows = Vec::new();
            while let Some(row) = lines.get(at).filter(|row| row.contains('|') && !row.trim().is_empty()) {
                let mut row = cells(row);
                row.resize(head.len(), String::new());
                rows.push(row);
                at += 1;
            }
            out.push(Block::Table { head, rows });
            ended = true;
        } else {
            match out.last_mut() {
                // Each line stays a line of its own: that is how an
                // assistant in a chat means them.
                Some(Block::Words(text)) if !ended => {
                    text.push('\n');
                    text.push_str(words);
                }
                _ => out.push(Block::Words(words.to_string())),
            }
            ended = false;
        }
    }
    out
}

/// How a run of words within a line is set.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Look {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Where it leads, for a link.
    pub link: Option<String>,
    /// The colour it names.
    pub colour: Option<[u8; 3]>,
}

/// `#C8A24B` as the colour it is.
fn hex(word: &str) -> Option<[u8; 3]> {
    let digits = word.strip_prefix('#').filter(|d| d.len() == 6 && d.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let part = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// Only a page on the web is opened from an answer: never a file, nor
/// anything another application would act on.
fn page(address: &str) -> bool {
    ["https://", "http://"].iter().any(|scheme| address.strip_prefix(scheme).is_some_and(|rest| !rest.is_empty())) && !address.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Words split at their marks: bold, italics, code, links, colours. A mark
/// that is never closed is left as it was written.
pub(crate) fn runs(text: &str) -> Vec<(String, Look)> {
    let mut out = Vec::new();
    split(text, &Look::default(), &mut out);
    out
}

/// An address up to the `)` that closes it, and what follows: one with
/// brackets of its own, as an encyclopedia's have, is whole.
fn closed(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0;
    let end = text.char_indices().find_map(|(at, c)| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        (depth < 0).then_some(at)
    })?;
    Some((&text[..end], &text[end + 1..]))
}

fn split(text: &str, look: &Look, out: &mut Vec<(String, Look)>) {
    fn put(out: &mut Vec<(String, Look)>, words: &str, look: &Look) {
        if words.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((before, same)) if same == look && look.colour.is_none() => before.push_str(words),
            _ => out.push((words.to_string(), look.clone())),
        }
    }
    let mut plain = String::new();
    let mut rest = text;
    // The character before `rest`, which says whether a word starts there.
    let mut before: Option<char> = None;
    while let Some(first) = rest.chars().next() {
        let starts = before.is_none_or(|c| !c.is_alphanumeric());
        let ends = |rest: &str| rest.chars().next().is_none_or(|c| !c.is_alphanumeric());
        // What this place opens, if it is closed: its words, their look, and
        // what follows.
        let found: Option<(&str, Look, &str, bool)> = match first {
            '`' => rest[1..].split_once('`').filter(|(code, _)| !code.is_empty()).map(|(code, after)| (code, Look { code: true, colour: hex(code), ..look.clone() }, after, false)),
            '*' | '_' => ["**", "__", "*", "_"].into_iter().find(|mark| rest.starts_with(mark)).and_then(|mark| {
                let inside = &rest[mark.len()..];
                if inside.starts_with(char::is_whitespace) || (first == '_' && !starts) {
                    return None;
                }
                let end = inside.match_indices(mark).map(|(end, _)| end).find(|end| {
                    // `**` is no end of `*`, and an end has a word before it.
                    let doubled = mark.len() == 1 && (inside[end + 1..].starts_with(first) || inside[..*end].ends_with(first));
                    *end > 0 && !doubled && !inside[..*end].ends_with(char::is_whitespace) && (first == '*' || ends(&inside[end + mark.len()..]))
                })?;
                let look = if mark.len() == 2 { Look { bold: true, ..look.clone() } } else { Look { italic: true, ..look.clone() } };
                Some((&inside[..end], look, &inside[end + mark.len()..], true))
            }),
            '[' => rest[1..].split_once("](").and_then(|(words, after)| {
                let (address, after) = closed(after)?;
                let fine = !words.is_empty() && !words.contains(['[', '\n']);
                fine.then(|| (words, Look { link: page(address).then(|| address.to_string()), ..look.clone() }, after, true))
            }),
            'h' if starts && look.link.is_none() && (rest.starts_with("https://") || rest.starts_with("http://")) => {
                let end = rest.find(|c: char| c.is_whitespace() || "<>\"|".contains(c)).unwrap_or(rest.len());
                let address = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '*', '_']);
                page(address).then(|| (address, Look { link: Some(address.to_string()), ..look.clone() }, &rest[address.len()..], false))
            }
            '#' if starts && rest.is_char_boundary(7) && rest.len() >= 7 && ends(&rest[7..]) => hex(&rest[..7]).map(|colour| (&rest[..7], Look { colour: Some(colour), ..look.clone() }, &rest[7..], false)),
            '\\' if rest[1..].starts_with(|c: char| c.is_ascii_punctuation()) => {
                let mark = &rest[1..2];
                plain.push_str(mark);
                before = mark.chars().next();
                rest = &rest[2..];
                continue;
            }
            _ => None,
        };
        match found {
            Some((words, inside, after, deeper)) => {
                put(out, &std::mem::take(&mut plain), look);
                if deeper { split(words, &inside, out) } else { put(out, words, &inside) }
                before = Some('.');
                rest = after;
            }
            None => {
                plain.push(first);
                before = Some(first);
                rest = &rest[first.len_utf8()..];
            }
        }
    }
    put(out, &plain, look);
}

/// What is drawn behind or before a run of words, or done by a click on it.
enum Extra {
    Code,
    Swatch([u8; 3]),
    Link(String),
}

/// Words ready to be laid out, and what goes with which of their characters.
struct Set {
    job: LayoutJob,
    extras: Vec<(Range<usize>, Extra)>,
    colour: egui::Color32,
}

/// The room a colour's swatch takes before its number.
const SWATCH: f32 = 15.0;

fn set(text: &str, size: f32, colour: egui::Color32, heavy: bool) -> Set {
    let p = theme::p();
    let mut job = LayoutJob::default();
    let mut extras = Vec::new();
    let mut at = 0;
    // The room after a run of code, taken by what follows it.
    let mut after = 0.0;
    for (words, look) in runs(text) {
        let font_id = match (look.code, look.bold || heavy) {
            (true, _) => egui::FontId::monospace(size - 1.0),
            (_, true) => theme::bold(size),
            _ => egui::FontId::proportional(size),
        };
        let mut format = TextFormat { font_id, color: if look.link.is_some() { p.accent_text } else { colour }, italics: look.italic, line_height: Some((size * LEADING).round()), valign: egui::Align::Center, ..Default::default() };
        if look.link.is_some() {
            format.underline = egui::Stroke::new(1.0_f32, p.accent_text.gamma_multiply(0.5));
        }
        let range = at..at + words.chars().count();
        at = range.end;
        let mut room = std::mem::take(&mut after);
        if look.code {
            room += 4.0;
            after = 4.0;
            extras.push((range.clone(), Extra::Code));
        }
        if let Some(colour) = look.colour {
            room += SWATCH;
            extras.push((range.clone(), Extra::Swatch(colour)));
        }
        if let Some(address) = look.link {
            extras.push((range, Extra::Link(address)));
        }
        job.append(&words, room, format);
    }
    Set { job, extras, colour }
}

/// Where the characters of `range` are, one box for each line they are on.
fn boxes(galley: &egui::Galley, range: &Range<usize>) -> Vec<egui::Rect> {
    let mut out = Vec::new();
    let mut at = 0;
    for row in &galley.rows {
        let on = row.glyphs.iter().enumerate().filter(|(index, _)| range.contains(&(at + index))).map(|(_, glyph)| (glyph.pos.x, glyph.max_x()));
        if let Some((left, right)) = on.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) {
            out.push(egui::Rect::from_x_y_ranges(left..=right, row.rect.y_range()));
        }
        at += row.char_count_including_newline();
    }
    out
}

/// Words on the page: they can be selected and copied, and their links
/// lead where they say.
fn put(ui: &mut egui::Ui, set: Set) -> egui::Response {
    let p = theme::p();
    let (at, galley, response) = egui::Label::new(set.job).wrap().layout_in_ui(ui);
    if !ui.is_rect_visible(response.rect) {
        return response;
    }
    for (range, extra) in &set.extras {
        for (line, place) in boxes(&galley, range).into_iter().enumerate() {
            let place = place.translate(at.to_vec2());
            match extra {
                Extra::Code => {
                    let left = if line == 0 && set.extras.iter().any(|(other, extra)| other == range && matches!(extra, Extra::Swatch(_))) { SWATCH } else { 0.0 };
                    let pill = egui::Rect::from_min_max(egui::pos2(place.left() - 3.5 - left, place.top() + 1.5), egui::pos2(place.right() + 3.5, place.bottom() - 1.0));
                    ui.painter().rect(pill, 4.5, theme::mix(p.panel, p.text, 0.08), egui::Stroke::NONE);
                }
                Extra::Swatch([r, g, b]) if line == 0 => {
                    let chip = egui::Rect::from_center_size(egui::pos2(place.left() - SWATCH + 5.5, place.center().y), egui::Vec2::splat(10.0));
                    ui.painter().rect(chip, 3.0, egui::Color32::from_rgb(*r, *g, *b), egui::Stroke::new(1.0_f32, theme::mix(p.line_strong, p.text, 0.25)));
                }
                _ => {}
            }
        }
    }
    let over = response.hover_pos().map(|pointer| galley.cursor_from_pos(pointer - at).ccursor.index).and_then(|index| {
        let pointer = response.hover_pos()? - at.to_vec2();
        set.extras.iter().find_map(|(range, extra)| match extra {
            Extra::Link(address) if range.contains(&index) || range.end == index => boxes(&galley, range).iter().any(|place| place.contains(pointer)).then_some(address),
            _ => None,
        })
    });
    egui::text_selection::LabelSelectionState::label_text_selection(ui, &response, at, galley, set.colour, egui::Stroke::NONE);
    match over {
        Some(address) => {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if response.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(address));
            }
            response.on_hover_text_at_pointer(address)
        }
        None => response,
    }
}

/// A line or a paragraph, with its bold, code, links and colours.
pub(crate) fn words(ui: &mut egui::Ui, text: &str, size: f32, colour: egui::Color32) -> egui::Response {
    put(ui, set(text, size, colour, false))
}

/// The room a list's marks have at its left, and each level's further in.
const GUTTER: f32 = 21.0;

/// An answer, laid out.
pub(crate) fn answer(ui: &mut egui::Ui, text: &str) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let blocks = blocks(text);
        for (index, block) in blocks.iter().enumerate() {
            if let Some(before) = index.checked_sub(1).map(|i| &blocks[i]) {
                ui.add_space(match (before, block) {
                    (_, Block::Heading(..)) => 14.0,
                    (Block::Heading(..), _) => 5.0,
                    (Block::Item { .. }, Block::Item { .. }) => 4.0,
                    (Block::Words(_), Block::Item { .. }) => 6.0,
                    _ => 10.0,
                });
            }
            one(ui, block, index);
        }
    });
}

fn one(ui: &mut egui::Ui, block: &Block, index: usize) {
    let p = theme::p();
    match block {
        Block::Heading(level, text) => {
            put(ui, set(text, SIZE + [3.0, 2.0, 1.0][(*level - 1).min(2)], p.text, true));
        }
        Block::Words(text) => {
            words(ui, text, SIZE, p.text);
        }
        Block::Item { depth, mark, text } => {
            let left = ui.max_rect().left() + (*depth).min(5) as f32 * (GUTTER - 3.0);
            let top = ui.cursor().top();
            let line = (SIZE * LEADING).round();
            let place = egui::Rect::from_min_max(egui::pos2(left + GUTTER, top), egui::pos2(ui.max_rect().right().max(left + GUTTER + 40.0), f32::INFINITY));
            let mut beside = ui.new_child(egui::UiBuilder::new().max_rect(place).layout(egui::Layout::top_down(egui::Align::LEFT)));
            let done = matches!(mark, Mark::Tick(true));
            words(&mut beside, text, SIZE, if done { p.text_dim } else { p.text });
            let middle = egui::pos2(left + 10.0, top + line / 2.0);
            match mark {
                Mark::Dot => {
                    if *depth % 2 == 0 {
                        ui.painter().circle_filled(middle, 2.2, p.text_dim);
                    } else {
                        ui.painter().circle_stroke(middle, 2.2, egui::Stroke::new(1.2_f32, p.text_dim));
                    }
                }
                Mark::Number(number) => {
                    // Laid out as the words beside it are, to stand on their line.
                    let galley = ui.fonts(|f| f.layout_job(set(&format!("{number}."), SIZE, p.text_dim, false).job));
                    ui.painter().galley(egui::pos2(left + GUTTER - 6.0 - galley.size().x, top), galley, p.text_dim);
                }
                Mark::Tick(done) => {
                    let square = egui::Rect::from_center_size(middle - egui::vec2(1.0, 0.0), egui::Vec2::splat(13.0));
                    if *done {
                        ui.painter().rect_filled(square, 3.5, p.accent);
                        icons::paint(ui.painter(), square.shrink(1.5), Icon::Check, p.on_accent);
                    } else {
                        ui.painter().rect_stroke(square.shrink(0.5), 3.5, egui::Stroke::new(1.2_f32, p.text_faint));
                    }
                }
            }
            ui.allocate_rect(beside.min_rect().union(egui::Rect::from_min_size(egui::pos2(ui.max_rect().left(), top), egui::vec2(1.0, line))), egui::Sense::hover());
        }
        Block::Code(code) => {
            let shown = egui::Frame::none().fill(theme::mix(p.panel, p.field, 0.9)).stroke(egui::Stroke::new(1.0_f32, p.line)).rounding(9.0).inner_margin(egui::Margin::symmetric(11.0, 9.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::horizontal().id_salt(("assistant-code", index)).show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(code).monospace().size(SIZE - 1.5).color(p.text)).extend());
                });
            });
            copy_over(ui, shown.response.rect, code);
        }
        Block::Quote(text) => {
            let shown = egui::Frame::none().inner_margin(egui::Margin { left: 13.0, right: 0.0, top: 1.0, bottom: 1.0 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                words(ui, text, SIZE, p.text_dim);
            });
            let rect = shown.response.rect;
            ui.painter().rect_filled(egui::Rect::from_min_max(rect.min + egui::vec2(1.0, 0.0), egui::pos2(rect.left() + 4.0, rect.bottom())), 1.5, theme::mix(p.panel, p.accent, 0.6));
        }
        Block::Table { head, rows } => table(ui, head, rows, index),
        Block::Rule => {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 0.0, p.line);
        }
    }
}

/// The button that copies a block of code, in its corner while the pointer
/// is on it.
fn copy_over(ui: &mut egui::Ui, rect: egui::Rect, text: &str) {
    if !ui.rect_contains_pointer(rect) {
        return;
    }
    let p = theme::p();
    let at = egui::Rect::from_min_size(egui::pos2(rect.right() - 29.0, rect.top() + 5.0), egui::Vec2::splat(24.0));
    let button = ui.interact(at, ui.id().with(("copy-code", rect.min.y as i32)), egui::Sense::click());
    ui.painter().rect(at, 6.0, if button.hovered() { p.hover } else { p.raised }, egui::Stroke::new(1.0_f32, p.line));
    icons::paint(ui.painter(), at.shrink(5.5), Icon::Copy, if button.hovered() { p.text } else { p.text_dim });
    if button.on_hover_text("Copy").clicked() {
        ui.output_mut(|o| o.copied_text = text.to_string());
    }
}

/// How wide each column of a table is, `room` between them: as wide as
/// their words where that fits, otherwise each at least its longest word
/// and a share of what is left by how much more it wants.
fn columns(wanted: &[f32], least: &[f32], room: f32) -> Vec<f32> {
    let all: f32 = wanted.iter().sum();
    if all <= room {
        // What is over goes to every column alike, so the table is as wide
        // as the words around it.
        let more = (room - all) / wanted.len().max(1) as f32;
        return wanted.iter().map(|w| w + more).collect();
    }
    let narrow: f32 = least.iter().sum();
    if narrow >= room {
        return least.to_vec();
    }
    let more: f32 = wanted.iter().zip(least).map(|(w, l)| (w - l).max(0.0)).sum::<f32>().max(1.0);
    wanted.iter().zip(least).map(|(w, l)| l + (room - narrow) * (w - l).max(0.0) / more).collect()
}

fn table(ui: &mut egui::Ui, head: &[String], rows: &[Vec<String>], index: usize) {
    let p = theme::p();
    let size = SIZE - 1.0;
    let (across, down) = (9.0, 6.0);
    let lay = |ui: &egui::Ui, text: &str, heavy: bool, width: f32| -> Arc<egui::Galley> {
        let mut job = set(text, size, p.text, heavy).job;
        job.wrap.max_width = width;
        ui.fonts(|f| f.layout_job(job))
    };
    let all = || std::iter::once((head, true)).chain(rows.iter().map(|row| (row.as_slice(), false)));
    let mut wanted = vec![0.0_f32; head.len()];
    let mut least = vec![0.0_f32; head.len()];
    for (row, heavy) in all() {
        for (column, text) in row.iter().enumerate().take(head.len()) {
            wanted[column] = wanted[column].max(lay(ui, text, heavy, f32::INFINITY).size().x + across * 2.0 + 1.0);
            for word in text.split_whitespace() {
                least[column] = least[column].max(lay(ui, word, heavy, f32::INFINITY).size().x + across * 2.0 + 1.0);
            }
        }
    }
    let widths = columns(&wanted, &least, ui.available_width());
    let heights: Vec<f32> = all().map(|(row, heavy)| row.iter().zip(&widths).map(|(text, width)| lay(ui, text, heavy, width - across * 2.0).size().y).fold(0.0, f32::max) + down * 2.0).collect();
    let size_of = egui::vec2(widths.iter().sum(), heights.iter().sum());
    egui::ScrollArea::horizontal().id_salt(("assistant-table", index)).auto_shrink([false, true]).show(ui, |ui| {
        let (rect, _) = ui.allocate_exact_size(size_of, egui::Sense::hover());
        let top = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), heights[0]));
        ui.painter().rect_filled(top, egui::Rounding { nw: 8.0, ne: 8.0, sw: 0.0, se: 0.0 }, p.card);
        let mut y = rect.top();
        for ((row, heavy), height) in all().zip(&heights) {
            let mut x = rect.left();
            for (text, width) in row.iter().zip(&widths) {
                let cell = egui::Rect::from_min_size(egui::pos2(x + across, y + down), egui::vec2(width - across * 2.0, height - down * 2.0));
                let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(cell).layout(egui::Layout::top_down(egui::Align::LEFT)));
                put(&mut inside, set(text, size, if heavy { p.text_dim } else { p.text }, heavy));
                x += width;
            }
            y += height;
            if y < rect.bottom() - 1.0 {
                ui.painter().hline(rect.x_range(), y, egui::Stroke::new(1.0_f32, p.line));
            }
        }
        ui.painter().rect_stroke(rect.shrink(0.5), 8.0, egui::Stroke::new(1.0_f32, p.line));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Vec<(String, &'static str)> {
        runs(text)
            .into_iter()
            .map(|(words, look)| {
                let kind = match look {
                    Look { link: Some(_), .. } => "link",
                    Look { colour: Some(_), .. } => "colour",
                    Look { code: true, .. } => "code",
                    Look { bold: true, italic: true, .. } => "both",
                    Look { bold: true, .. } => "bold",
                    Look { italic: true, .. } => "italic",
                    _ => "plain",
                };
                (words, kind)
            })
            .collect()
    }

    fn expect(text: &str, wanted: &[(&str, &str)]) {
        let got = said(text);
        let got: Vec<(&str, &str)> = got.iter().map(|(words, kind)| (words.as_str(), *kind)).collect();
        assert_eq!(got, wanted, "{text}");
    }

    #[test]
    fn a_line_is_split_at_its_marks() {
        expect("Plain words.", &[("Plain words.", "plain")]);
        expect("The **grille** is `part 12`, done.", &[("The ", "plain"), ("grille", "bold"), (" is ", "plain"), ("part 12", "code"), (", done.", "plain")]);
        expect("An *orange peel* and _satin_ finish", &[("An ", "plain"), ("orange peel", "italic"), (" and ", "plain"), ("satin", "italic"), (" finish", "plain")]);
        expect("**bold with `code`**", &[("bold with ", "bold"), ("code", "code")]);
        // A mark never closed is words, and so is one that marks nothing.
        expect("2 ** 3 is eight", &[("2 ** 3 is eight", "plain")]);
        expect("2 * 3 * 4", &[("2 * 3 * 4", "plain")]);
        expect("shell_left_01 and __init__x", &[("shell_left_01 and __init__x", "plain")]);
        expect("an open **mark", &[("an open **mark", "plain")]);
        expect("`a ** b` then **bold**", &[("a ** b", "code"), (" then ", "plain"), ("bold", "bold")]);
        expect("\\*not italic\\*", &[("*not italic*", "plain")]);
        expect("caf\u{e9} **\u{fc}ber** \u{2192} \u{2014}", &[("caf\u{e9} ", "plain"), ("\u{fc}ber", "bold"), (" \u{2192} \u{2014}", "plain")]);
    }

    #[test]
    fn a_colour_is_known_by_its_number() {
        expect("Shell: #C8A24B, satin", &[("Shell: ", "plain"), ("#C8A24B", "colour"), (", satin", "plain")]);
        assert_eq!(runs("`#0a141e`")[0].1.colour, Some([10, 20, 30]));
        // An issue's number, a longer word and half a colour are not one.
        expect("#123 #C8A24B7 x#C8A24B #C8A2", &[("#123 #C8A24B7 x#C8A24B #C8A2", "plain")]);
        expect("#\u{e9}\u{e9}\u{e9}\u{e9}", &[("#\u{e9}\u{e9}\u{e9}\u{e9}", "plain")]);
    }

    #[test]
    fn a_link_leads_to_a_page_and_to_nothing_else() {
        assert_eq!(runs("See [the guide](https://example.com/a_b).")[1], ("the guide".into(), Look { link: Some("https://example.com/a_b".into()), ..Look::default() }));
        assert_eq!(runs("At https://example.com/x.")[1], ("https://example.com/x".into(), Look { link: Some("https://example.com/x".into()), ..Look::default() }));
        assert_eq!(runs("[one](https://example.com/a_(b)) and")[0].1.link.as_deref(), Some("https://example.com/a_(b)"));
        for elsewhere in ["file:///etc/passwd", "javascript:alert(1)", "tequila:open", "https://", "/tmp/a"] {
            let got = runs(&format!("[words]({elsewhere})"));
            assert_eq!(got[0].0, "words", "{elsewhere}");
            assert!(got.iter().all(|(_, look)| look.link.is_none()), "{elsewhere}");
        }
    }

    #[test]
    fn an_answer_is_read_in_pieces() {
        let text = "# Looks\nFirst line\nsecond line\n\nNext.\n\n- one\n  - inner\n- two\n  more of two\n1. first\n2) second\n- [x] done\n\n> quoted\n> on\n\n---\n| Part | Finish |\n|---|:-:|\n| Shell | satin |\n| Foot |\n\n```rust\nlet a = 1;\n```\nEnd";
        let dot = |depth: usize, text: &str| Block::Item { depth, mark: Mark::Dot, text: text.into() };
        assert_eq!(
            blocks(text),
            [
                Block::Heading(1, "Looks".into()),
                Block::Words("First line\nsecond line".into()),
                Block::Words("Next.".into()),
                dot(0, "one"),
                dot(1, "inner"),
                dot(0, "two\nmore of two"),
                Block::Item { depth: 0, mark: Mark::Number("1".into()), text: "first".into() },
                Block::Item { depth: 0, mark: Mark::Number("2".into()), text: "second".into() },
                Block::Item { depth: 0, mark: Mark::Tick(true), text: "done".into() },
                Block::Quote("quoted\non".into()),
                Block::Rule,
                Block::Table { head: vec!["Part".into(), "Finish".into()], rows: vec![vec!["Shell".into(), "satin".into()], vec!["Foot".into(), String::new()]] },
                Block::Code("let a = 1;".into()),
                Block::Words("End".into()),
            ]
        );
        // Cut off anywhere, as it is while it is being written, it is still
        // read: no slice lands inside a character, no line is missing.
        for (end, _) in text.char_indices() {
            let _ = blocks(&text[..end]);
        }
        assert_eq!(blocks("```\nhalf"), [Block::Code("half".into())]);
        assert_eq!(blocks("#1 pick"), [Block::Words("#1 pick".into())]);
        assert_eq!(blocks(""), []);
    }

    #[test]
    fn a_table_fits_the_room_it_has() {
        assert_eq!(columns(&[50.0, 50.0], &[20.0, 20.0], 200.0), [100.0, 100.0]);
        let narrow = columns(&[50.0, 300.0], &[40.0, 60.0], 200.0);
        assert!((narrow.iter().sum::<f32>() - 200.0).abs() < 0.01 && narrow[0] >= 40.0 && narrow[1] > narrow[0]);
        // No room even for the longest words: it is scrolled, not cut.
        assert_eq!(columns(&[90.0, 90.0], &[80.0, 80.0], 100.0), [80.0, 80.0]);
    }

    #[test]
    fn every_kind_of_piece_is_drawn() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_max_width(260.0);
                answer(ui, "## Head\nWords `code #x` `#C8A24B` #112233 and [a link](https://example.com)\n- one\n  1. two\n- [ ] tick\n> quote\n\n| a | b |\n|-|-|\n| a longer cell with many words in it | b |\n\n```\ncode\n```\n---\n");
            });
        });
    }
}
