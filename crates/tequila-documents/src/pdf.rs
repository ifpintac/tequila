//! PDFs, and Illustrator files saved with a PDF inside, through hayro.

use crate::layout::{self, Glyph};
use crate::picture::{encode, Picture};
use crate::{count, Contents, Limits, Piece, Unread, Watch};
use hayro::hayro_interpret::font::{Glyph as PdfGlyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache, InterpreterSettings,
    SoftMask, TransformExt,
};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::{Affine, BezPath, Point, Rect};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};

/// A page longer than this, in points, is a sheet of drawings (A3 and up):
/// the whole of it in one picture is too small to read.
const SHEET: f32 = 1000.0;
/// The most letters taken from one page; a page of print has a few thousand.
const MOST_GLYPHS: usize = 200_000;

/// What is on a page, as it is drawn.
#[derive(Default)]
struct Reader {
    glyphs: Vec<Glyph>,
    /// How much there is to see besides words.
    images: usize,
    paths: usize,
}

impl<'a> Device<'a> for Reader {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {
        self.paths += 1;
    }

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for placed in run.glyphs() {
            if self.glyphs.len() >= MOST_GLYPHS {
                return;
            }
            let (unicode, advance) = match &**placed {
                PdfGlyph::Outline(g) => (g.as_unicode(), g.advance_width()),
                PdfGlyph::Type3(g) => (g.as_unicode(), g.advance_width()),
            };
            let text = match unicode {
                Some(BfString::Char(c)) => c.to_string(),
                Some(BfString::String(s)) => s,
                None => continue,
            };
            // Private-use letters are a symbol font's own, and mean nothing
            // outside it.
            let text: String = text.chars().filter(|c| !c.is_control() && !('\u{E000}'..='\u{F8FF}').contains(c)).map(unjoined).collect();
            if text.is_empty() {
                continue;
            }
            let place = props.transform * placed.transform();
            let start = place * Point::ZERO;
            let along = place * Point::new(1000.0, 0.0) - start;
            let up = place * Point::new(0.0, 1000.0) - start;
            let size = up.hypot();
            if !size.is_finite() || size <= 0.0 {
                continue;
            }
            let end = place * Point::new(f64::from(advance.unwrap_or(500.0)), 0.0);
            self.glyphs.push(Glyph { text, start: (start.x, start.y), end: (end.x, end.y), along: (along.x, along.y), size });
        }
    }

    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {
        self.images += 1;
    }

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {}
}

pub(crate) fn read(bytes: Vec<u8>, extension: &str, limits: &Limits, watch: &Watch) -> Result<Contents, Unread> {
    let pdf = Pdf::new(bytes).map_err(|e| match e {
        LoadPdfError::Decryption(_) => Unread::Locked,
        LoadPdfError::Invalid => Unread::Damaged("a PDF"),
    })?;
    let pages = pdf.pages();
    let total = pages.len();
    if total == 0 {
        return Err(Unread::Damaged("a PDF"));
    }
    let settings = InterpreterSettings::default();
    let mut notes = Vec::new();

    let texts_cache = InterpreterCache::new();
    let mut read: Vec<(String, usize)> = Vec::new();
    let mut chars = 0;
    for page in pages.iter().take(limits.pages) {
        if chars >= limits.chars || (!read.is_empty() && watch.late()) {
            break;
        }
        let (text, seen) = words(page, &texts_cache, &settings);
        chars += text.chars().count();
        read.push((text, seen));
    }
    if watch.stopped() {
        return Err(Unread::Stopped);
    }
    if read.len() < total {
        notes.push(format!("Only the first {} of {total} pages were read.", read.len()));
    }

    let pictured = worth_picturing(&read, limits.page_pictures);
    let cache = RenderCache::new();
    let mut pieces = Vec::new();
    let mut shown = Vec::new();
    for (i, (text, _)) in read.iter().enumerate() {
        let page = &pages[i];
        if !text.trim().is_empty() {
            pieces.push(Piece::Text(format!("[Page {}]\n{}", i + 1, text.trim_end())));
        }
        if !pictured.contains(&i) || (!shown.is_empty() && watch.late()) {
            continue;
        }
        let (width, height) = page.render_dimensions();
        let long = width.max(height);
        if !long.is_finite() || long <= 0.0 {
            continue;
        }
        let closer = total <= 2 && long > SHEET && limits.page_pictures >= 5 * total;
        let side = if closer { limits.side * 2 } else { limits.side };
        // A stamp-sized page is brought up to be looked at, though not
        // without end.
        let scale = (side as f32 / long).min(12.0);
        let pixmap = render(
            page,
            &cache,
            &settings,
            &RenderSettings::default(),
            &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
        );
        let (width, height) = (pixmap.width() as usize, pixmap.height() as usize);
        let pixels = pixmap.data_as_u8_slice();
        if width == 0 || height == 0 {
            continue;
        }
        pieces.push(Piece::Picture(Picture { label: format!("page {}", i + 1), ..encode(width, height, pixels, limits.side, limits.picture_bytes) }));
        if closer {
            for (name, right, low) in [("top left", 0, 0), ("top right", 1, 0), ("bottom left", 0, 1), ("bottom right", 1, 1)] {
                // A little over half each way, so that nothing falls on the
                // cut.
                let (w, h) = ((width * 21).div_ceil(40), (height * 21).div_ceil(40));
                let (x, y) = (right * (width - w), low * (height - h));
                let part: Vec<u8> = (y..y + h).flat_map(|row| pixels[(row * width + x) * 4..][..w * 4].iter().copied()).collect();
                pieces.push(Piece::Picture(Picture {
                    label: format!("page {}, {name}, closer", i + 1),
                    ..encode(w, h, &part, limits.side, limits.picture_bytes)
                }));
            }
        }
        shown.push(i + 1);
    }
    if shown.len() < read.len() {
        notes.push(match shown.len() {
            0 => "The pages came through as text only, without pictures of them.".into(),
            _ => format!("Pictures were made of {} of the {}: {}. The rest came through as text only.", shown.len(), count(total, "page"), listed(&shown)),
        });
    }
    if pieces.iter().all(|p| matches!(p, Piece::Picture(_))) && !pieces.is_empty() {
        notes.push("The pages are pictures with no text in them, so only what can be seen came through.".into());
    }
    Ok(Contents {
        what: if extension == "ai" { "Illustrator".into() } else { "PDF".into() },
        extent: count(total, "page"),
        pieces,
        notes,
    })
}

/// A page's words, and how much else there is to see on it.
fn words<'a>(page: &'a Page<'a>, cache: &InterpreterCache<'a>, settings: &InterpreterSettings) -> (String, usize) {
    let (width, height) = page.render_dimensions();
    let (width, height) = (f64::from(width), f64::from(height));
    let transform: Affine = page.initial_transform(true).to_kurbo();
    let mut context = Context::new(transform, Rect::new(0.0, 0.0, width, height), cache, page.xref(), settings.clone());
    let mut reader = Reader::default();
    interpret_page(page, &mut context, &mut reader);
    // Off the page is a printer's slug or a program's leftovers.
    reader.glyphs.retain(|g| (-2.0..=width + 2.0).contains(&g.start.0) && (-2.0..=height + 2.0).contains(&g.start.1));
    (layout::text(&reader.glyphs), reader.images * 40 + reader.paths.min(2000))
}

/// Letters joined into one for looks, as the letters they are: a search for
/// "finish" should find it.
fn unjoined(c: char) -> std::borrow::Cow<'static, str> {
    match c {
        'ﬀ' => "ff".into(),
        'ﬁ' => "fi".into(),
        'ﬂ' => "fl".into(),
        'ﬃ' => "ffi".into(),
        'ﬄ' => "ffl".into(),
        c => c.to_string().into(),
    }
}

/// The pages to make pictures of, when there are more than may be sent: the
/// first, then those with the most to see on them.
fn worth_picturing(read: &[(String, usize)], most: usize) -> Vec<usize> {
    let mut pages: Vec<usize> = (0..read.len()).collect();
    if read.len() > most {
        // Sorting keeps equal pages in order, so a plain report shows its
        // first pages.
        pages.sort_by_key(|&i| (i != 0, std::cmp::Reverse(read[i].1)));
        pages.truncate(most);
        pages.sort_unstable();
    }
    pages
}

/// Page numbers with runs closed up: "1, 4 to 7 and 12".
fn listed(pages: &[usize]) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some(run) if run.1 + 1 == page => run.1 = page,
            _ => runs.push((page, page)),
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for (from, to) in runs {
        match to - from {
            0 => parts.push(from.to_string()),
            1 => parts.extend([from.to_string(), to.to_string()]),
            _ => parts.push(format!("{from} to {to}")),
        }
    }
    let last = parts.pop().unwrap_or_default();
    let word = if pages.len() == 1 { "page" } else { "pages" };
    if parts.is_empty() {
        format!("{word} {last}")
    } else {
        format!("{word} {} and {last}", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers_are_listed_as_a_person_would() {
        assert_eq!(listed(&[3]), "page 3");
        assert_eq!(listed(&[1, 2]), "pages 1 and 2");
        assert_eq!(listed(&[1, 4, 5, 6, 7, 12]), "pages 1, 4 to 7 and 12");
    }

    #[test]
    fn a_long_manual_shows_its_cover_and_its_drawings() {
        let mut read: Vec<(String, usize)> = (0..40).map(|_| ("words".to_string(), 2)).collect();
        read[11].1 = 900;
        read[29].1 = 40;
        assert_eq!(worth_picturing(&read, 4), vec![0, 1, 11, 29]);
        assert_eq!(worth_picturing(&read[..3], 4), vec![0, 1, 2]);
    }
}
