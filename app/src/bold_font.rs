//! A bolder cut of the Mac's own interface face.
//!
//! The Mac keeps San Francisco as one file with every weight in it, and
//! egui draws a file only at the weight it opens at. So the weight wanted is
//! worked out here - each letter's outline at it - and written as a small
//! font of its own, in memory, holding the letters the interface uses.
//! Windows has its semibold as a file, and needs none of this.

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};

/// The letters it is made for: Latin with its accents, Greek and Cyrillic,
/// punctuation, currencies, arrows and the signs of arithmetic. Any other
/// is drawn from the fonts behind it.
const LETTERS: [std::ops::RangeInclusive<u32>; 7] = [0x20..=0x7e, 0xa0..=0x24f, 0x370..=0x52f, 0x1e00..=0x1eff, 0x2010..=0x2044, 0x20a0..=0x2122, 0x2190..=0x2265];

/// One letter's outline as a TrueType font writes it: closed rounds of
/// points, each on the curve or pulling it.
#[derive(Default)]
struct Outline {
    rounds: Vec<Vec<(i16, i16, bool)>>,
}

impl Outline {
    fn point(&mut self, x: f32, y: f32, on: bool) {
        if let Some(round) = self.rounds.last_mut() {
            round.push((x.round() as i16, y.round() as i16, on));
        }
    }

    /// The letter as `glyf` holds it; nothing for one with no ink.
    fn written(&self) -> Vec<u8> {
        let rounds: Vec<&Vec<(i16, i16, bool)>> = self.rounds.iter().filter(|round| round.len() > 2).collect();
        let points = || rounds.iter().flat_map(|round| round.iter());
        if rounds.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut put = |value: i16| out.extend(value.to_be_bytes());
        put(rounds.len() as i16);
        put(points().map(|p| p.0).min().unwrap_or(0));
        put(points().map(|p| p.1).min().unwrap_or(0));
        put(points().map(|p| p.0).max().unwrap_or(0));
        put(points().map(|p| p.1).max().unwrap_or(0));
        let mut last = -1_i16;
        for round in &rounds {
            last += round.len() as i16;
            put(last);
        }
        // No instructions.
        put(0);
        out.extend(points().map(|(_, _, on)| u8::from(*on)));
        for axis in [|p: &(i16, i16, bool)| p.0, |p: &(i16, i16, bool)| p.1] {
            let mut before = 0_i16;
            for point in points() {
                out.extend(axis(point).wrapping_sub(before).to_be_bytes());
                before = axis(point);
            }
        }
        out.resize(out.len().next_multiple_of(4), 0);
        out
    }
}

impl OutlinePen for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.rounds.push(Vec::new());
        self.point(x, y, true);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.point(x, y, true);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.point(cx, cy, false);
        self.point(x, y, true);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        // A TrueType face has none; near enough where one ever does.
        self.quad_to((cx0 + cx1) / 2.0, (cy0 + cy1) / 2.0, x, y);
    }

    fn close(&mut self) {
        // The round closes by itself: its first point again is one too many.
        if let Some(round) = self.rounds.last_mut() {
            if round.len() > 1 && round.first() == round.last() {
                round.pop();
            }
        }
    }
}

/// `font` at `weight`, as a font file of its own. `None` where it has no
/// weights to choose from, or cannot be read.
pub fn at_weight(font: &[u8], weight: f32) -> Option<Vec<u8>> {
    let font = FontRef::new(font).ok()?;
    font.axes().get_by_tag(skrifa::Tag::new(b"wght")).filter(|axis| axis.max_value() >= weight)?;
    let location = font.axes().location([("wght", weight)]);
    let at = LocationRef::from(&location);
    let (outlines, metrics, letters) = (font.outline_glyphs(), font.glyph_metrics(Size::unscaled(), at), font.charmap());

    // Its first letter is the one drawn for a letter it lacks: empty here.
    let (mut glyf, mut loca, mut hmtx) = (Vec::new(), vec![0_u32, 0], vec![0_u8; 4]);
    let mut named: Vec<(u32, u32)> = Vec::new();
    for letter in LETTERS.into_iter().flatten() {
        let Some(id) = letters.map(letter).filter(|id| id.to_u32() != 0) else { continue };
        let mut outline = Outline::default();
        if let Some(glyph) = outlines.get(id) {
            glyph.draw(DrawSettings::unhinted(Size::unscaled(), at), &mut outline).ok()?;
        }
        let left = outline.rounds.iter().flatten().map(|p| p.0).min().unwrap_or(0);
        named.push((letter, loca.len() as u32 - 1));
        glyf.extend(outline.written());
        loca.push(glyf.len() as u32);
        hmtx.extend((metrics.advance_width(id)?.round() as u16).to_be_bytes());
        hmtx.extend(left.to_be_bytes());
    }
    let count = loca.len() as u16 - 1;

    let table = |tag: &[u8; 4]| Some(font.data_for_tag(skrifa::Tag::new(tag))?.as_bytes().to_vec());
    let (mut head, mut hhea) = (table(b"head")?, table(b"hhea")?);
    // Where letters are is written in full numbers, and every one has its
    // own width.
    head.get_mut(50..52)?.copy_from_slice(&1_u16.to_be_bytes());
    hhea.get_mut(34..36)?.copy_from_slice(&count.to_be_bytes());
    let mut maxp = 0x0000_5000_u32.to_be_bytes().to_vec();
    maxp.extend(count.to_be_bytes());
    let mut cmap = Vec::new();
    for value in [0_u16, 1, 3, 10] {
        cmap.extend(value.to_be_bytes());
    }
    cmap.extend(12_u32.to_be_bytes());
    cmap.extend(12_u16.to_be_bytes());
    cmap.extend(0_u16.to_be_bytes());
    for value in [16 + 12 * named.len() as u32, 0, named.len() as u32] {
        cmap.extend(value.to_be_bytes());
    }
    for (letter, glyph) in named {
        for value in [letter, letter, glyph] {
            cmap.extend(value.to_be_bytes());
        }
    }
    let loca: Vec<u8> = loca.into_iter().flat_map(u32::to_be_bytes).collect();

    // The file: a list of its tables, in the order of their names, then
    // the tables.
    let tables = [(b"cmap", cmap), (b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
    let mut out = 0x0001_0000_u32.to_be_bytes().to_vec();
    for value in [tables.len() as u16, 64, 2, 48] {
        out.extend(value.to_be_bytes());
    }
    let mut start = 12 + 16 * tables.len();
    for (tag, bytes) in &tables {
        out.extend(*tag);
        for value in [0, start as u32, bytes.len() as u32] {
            out.extend(value.to_be_bytes());
        }
        start += bytes.len().next_multiple_of(4);
    }
    for (_, bytes) in tables {
        out.extend(&bytes);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Mac's own face at semibold: a font egui takes, wider and heavier
    /// than the one it was made from.
    #[test]
    fn the_macs_face_gets_bolder() {
        let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFNS.ttf") else { return };
        let bold = at_weight(&bytes, 600.0).expect("the system's face has its weights");
        assert!(bold.len() < 600_000, "only the letters the interface uses: {}", bold.len());
        let width = |bytes: Vec<u8>, text: &str| {
            let mut fonts = egui::FontDefinitions::empty();
            fonts.font_data.insert("one".into(), egui::FontData::from_owned(bytes));
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.insert(family, vec!["one".into()]);
            }
            let fonts = egui::text::Fonts::new(1.0, 2048, fonts);
            let galley = fonts.layout_no_wrap(text.into(), egui::FontId::proportional(20.0), egui::Color32::WHITE);
            assert!(galley.rows[0].glyphs.iter().all(|glyph| glyph.chr == ' ' || !glyph.uv_rect.is_nothing()), "every letter has its ink");
            galley.size().x
        };
        let text = "Three colour id\u{e9}as \u{2192} \u{416}";
        let (plain, heavy) = (width(bytes, text), width(bold, text));
        assert!(heavy > plain * 1.01 && heavy < plain * 1.2, "{plain} against {heavy}");
    }

    #[test]
    fn a_font_without_weights_is_left_alone() {
        assert!(at_weight(include_bytes!("../assets/fonts/lucide.ttf"), 600.0).is_none());
        assert!(at_weight(b"not a font", 600.0).is_none());
    }
}
