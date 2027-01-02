//! Dashed lines over a view, laid only where the view shows them.
//!
//! [`egui::Shape::dashed_line`] lays a dash every few points of the whole
//! line. A line in a 3D view can be far longer than the view: a studio
//! panel whose edge passes beside the camera ends a million points away,
//! and its dashes, none of them on screen, took 66 ms of every frame of the
//! window on a car with five lights, in every shading. These lay the dashes
//! of the part inside the view, where the whole line's would have been, so
//! that none crawl along it as the view turns.

use eframe::egui;

/// `line`'s dashes of `dash` points with `gap` between them that cross
/// `within`, each a line of its own.
pub fn within(line: &[egui::Pos2], stroke: egui::Stroke, dash: f32, gap: f32, within: egui::Rect) -> Vec<egui::Shape> {
    let mut shapes = Vec::new();
    let period = (dash + gap) as f64;
    if !(period > 0.0 && dash > 0.0 && within.is_finite()) {
        return shapes;
    }
    // A line's own width shows past the line.
    let within = within.expand(stroke.width.max(0.0) + 1.0);
    // How far along the line its next piece starts. In double precision: a
    // dash is a few points, and the line may be millions.
    let mut along = 0.0f64;
    for pair in line.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let length = ((b.x as f64 - a.x as f64).powi(2) + (b.y as f64 - a.y as f64).powi(2)).sqrt();
        if !length.is_finite() {
            continue;
        }
        if let Some((from, to)) = inside(a, b, within).filter(|_| length > 0.0) {
            let at = |s: f64| {
                let t = ((s - along) / length).clamp(0.0, 1.0);
                egui::pos2((a.x as f64 + (b.x as f64 - a.x as f64) * t) as f32, (a.y as f64 + (b.y as f64 - a.y as f64) * t) as f32)
            };
            let (from, to) = (along + from * length, along + to * length);
            // No more than the view is long, whatever the line is.
            let first = (from / period).floor();
            let count = ((to - first * period) / period).ceil().max(0.0) as usize;
            for k in 0..count {
                let start = (first + k as f64) * period;
                let (start, end) = (start.max(from), (start + dash as f64).min(to));
                if end > start {
                    shapes.push(egui::Shape::line_segment([at(start), at(end)], stroke));
                }
            }
        }
        along += length;
    }
    shapes
}

/// The part of the line from `a` to `b` inside `rect`, as how far along it
/// that starts and ends, from nought to one; none where it passes by.
fn inside(a: egui::Pos2, b: egui::Pos2, rect: egui::Rect) -> Option<(f64, f64)> {
    let (mut from, mut to) = (0.0f64, 1.0f64);
    for (a, b, low, high) in [(a.x, b.x, rect.left(), rect.right()), (a.y, b.y, rect.top(), rect.bottom())] {
        let (a, b, low, high) = (a as f64, b as f64, low as f64, high as f64);
        let way = b - a;
        if way == 0.0 {
            if a < low || a > high {
                return None;
            }
            continue;
        }
        let (enter, leave) = ((low - a) / way, (high - a) / way);
        from = from.max(enter.min(leave));
        to = to.min(enter.max(leave));
    }
    (from < to).then_some((from, to))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, Pos2, Rect, Shape, Stroke};

    fn ends(shapes: &[Shape]) -> Vec<[Pos2; 2]> {
        shapes
            .iter()
            .map(|s| match s {
                Shape::LineSegment { points, .. } => *points,
                other => panic!("not a dash: {other:?}"),
            })
            .collect()
    }

    fn stroke() -> Stroke {
        Stroke::new(1.0_f32, eframe::egui::Color32::WHITE)
    }

    /// Inside the view the dashes are egui's own, round the corners too.
    #[test]
    fn a_line_in_view_is_dashed_as_egui_dashes_it() {
        let line = [pos2(10.0, 10.0), pos2(73.0, 10.0), pos2(73.0, 48.0), pos2(20.0, 90.0)];
        let ours = ends(&within(&line, stroke(), 6.0, 4.0, Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0))));
        let theirs = ends(&Shape::dashed_line(&line, stroke(), 6.0, 4.0));
        assert_eq!(ours.len(), theirs.len());
        for (a, b) in ours.iter().zip(&theirs) {
            assert!(a[0].distance(b[0]) < 1e-2 && a[1].distance(b[1]) < 1e-2, "{a:?} is not {b:?}");
        }
    }

    /// A line millions of points long costs the dashes the view shows, and
    /// those are where they would be had the whole line been dashed.
    #[test]
    fn a_line_far_past_the_view_lays_only_what_shows() {
        let view = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let dashes = ends(&within(&[pos2(-4_000_000.0, 400.0), pos2(9_000_000.0, 400.0)], stroke(), 6.0, 4.0, view));
        assert!((95..=102).contains(&dashes.len()), "{} dashes", dashes.len());
        for [a, b] in &dashes {
            assert!(a.x >= -3.0 && b.x <= 1003.0, "a dash out of view, {a:?} to {b:?}");
            assert!(b.x - a.x <= 6.01);
        }
        // The line starts a whole number of dashes and gaps to the left.
        assert!(dashes.iter().any(|[a, _]| (a.x - 500.0).abs() < 0.01), "the dashes moved: {:?}", &dashes[48..52]);
    }

    /// Nothing for a line that passes by, one with no length, and one whose
    /// end has no place on screen.
    #[test]
    fn nothing_is_laid_for_a_line_out_of_view() {
        let view = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0));
        for line in [
            [pos2(-50.0, -50.0), pos2(5000.0, -50.0)],
            [pos2(-60.0, 50.0), pos2(50.0, -900.0)],
            [pos2(20.0, 20.0), pos2(20.0, 20.0)],
            [pos2(20.0, 20.0), pos2(f32::INFINITY, 20.0)],
            [pos2(f32::NAN, 20.0), pos2(50.0, 20.0)],
        ] {
            assert!(within(&line, stroke(), 6.0, 4.0, view).is_empty(), "{line:?}");
        }
    }
}
