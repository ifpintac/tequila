//! How finely a CAD model is divided into triangles, as the import dialog
//! and the Improve model window both ask it: the four presets, a Detail
//! slider that runs smoothly through and past them, and the exact numbers
//! behind it for whoever wants them.
//!
//! The presets alone left a gap a person could feel: High not quite smooth
//! enough for a close-up, Ultra far more triangles than it needed. The
//! slider fills it, one number for both tolerances
//! ([`Tessellation::at_detail`]), and lands on a preset's name when it
//! passes one.

use crate::theme;
use eframe::egui;
use tequila_import::step::Tessellation;

/// The presets, the Detail slider and the exact numbers. `custom` is the
/// custom pair as last set, kept while a preset is chosen. Returns whether
/// the quality changed.
pub fn editor(ui: &mut egui::Ui, quality: &mut Tessellation, custom: &mut (f64, f64)) -> bool {
    let before = *quality;
    let mut index = match *quality {
        Tessellation::Draft => 0,
        Tessellation::Medium => 1,
        Tessellation::High => 2,
        Tessellation::Ultra => 3,
        Tessellation::Custom { .. } => 4,
    };
    theme::segmented(ui, &mut index, &[(0, "Draft"), (1, "Medium"), (2, "High"), (3, "Ultra"), (4, "Custom")]);
    *quality = match index {
        0 => Tessellation::Draft,
        1 => Tessellation::Medium,
        2 => Tessellation::High,
        3 => Tessellation::Ultra,
        // Custom starts from the preset it was on.
        _ if matches!(quality, Tessellation::Custom { .. }) => *quality,
        _ => Tessellation::custom(quality.chord(), quality.angle()),
    };

    ui.add_space(4.0);
    detail_slider(ui, quality);

    egui::CollapsingHeader::new("Exact numbers").id_salt("tessellation-exact").default_open(false).show(ui, |ui| {
        ui.horizontal(|ui| {
            let mut percent = quality.chord() * 100.0;
            let mut degrees = quality.angle().to_degrees();
            ui.label("Deviation");
            let chord = ui
                .add(
                    egui::DragValue::new(&mut percent)
                        .range(Tessellation::CHORDS.start() * 100.0..=Tessellation::CHORDS.end() * 100.0)
                        .speed(0.001)
                        .fixed_decimals(3)
                        .suffix(" %"),
                )
                .on_hover_text("How far a triangle may stray from the true surface, as a share of each part's size. Smaller is smoother, and more triangles.");
            ui.add_space(12.0);
            ui.label("Angle");
            let angle = ui
                .add(egui::DragValue::new(&mut degrees).range(3.0..=60.0).speed(0.2).fixed_decimals(1).suffix("°"))
                .on_hover_text("How far a curve may turn from one triangle's edge to the next: smaller keeps small fillets round.");
            if chord.changed() || angle.changed() {
                *quality = Tessellation::custom(percent / 100.0, degrees.to_radians());
            }
        });
        theme::note(ui, "The slider sets both together. Set them apart here: a fine angle with a loose deviation rounds small fillets without dividing large faces.");
    });

    if let Tessellation::Custom { chord, angle } = *quality {
        *custom = (chord, angle);
    }
    *quality != before
}

/// The Detail slider, with the presets marked where they sit on it.
fn detail_slider(ui: &mut egui::Ui, quality: &mut Tessellation) {
    let mut detail = quality.detail();
    ui.horizontal(|ui| {
        ui.label("Detail");
        let value_width = 104.0;
        ui.spacing_mut().slider_width = (ui.available_width() - value_width).max(120.0);
        let response = ui
            .add(egui::Slider::new(&mut detail, 0.0..=100.0).show_value(false))
            .on_hover_text("One number for how smooth curved surfaces come out: right is smoother, and more triangles. It passes through the presets, marked below it.");
        if response.changed() {
            *quality = Tessellation::at_detail(detail);
        }
        ui.label(egui::RichText::new(format!("{:.0} · {}", quality.detail(), quality.label())).color(theme::p().text_dim));
        marks(ui, response.rect);
    });
    // Room for the presets' names under the rail.
    ui.add_space(22.0);
    theme::note(ui, describe(*quality));
}

/// The presets' places along the slider's rail, as small ticks and names
/// under it.
fn marks(ui: &egui::Ui, slider: egui::Rect) {
    // egui's rail runs between the handle's centres at either end.
    let handle = slider.height() / 2.5;
    let (left, right) = (slider.left() + handle, slider.right() - handle);
    let painter = ui.painter();
    let colour = theme::p().text_dim;
    // Medium and High sit close together: every other name a line lower,
    // so they never run into each other however narrow the slider.
    for (i, preset) in Tessellation::ALL.into_iter().enumerate() {
        let x = left + (right - left) * (preset.detail() / 100.0) as f32;
        let drop = if i % 2 == 1 { 11.0 } else { 0.0 };
        painter.line_segment([egui::pos2(x, slider.bottom() - 2.0), egui::pos2(x, slider.bottom() + 2.0 + drop)], egui::Stroke::new(1.0_f32, colour));
        painter.text(egui::pos2(x, slider.bottom() + 3.0 + drop), egui::Align2::CENTER_TOP, preset.label(), egui::FontId::proportional(9.5), colour);
    }
}

/// A guessed count to two figures, 422,237 as 420,000: a guess written to
/// the last triangle reads as a promise.
pub fn rough(n: usize) -> usize {
    if n < 100 {
        return n;
    }
    let step = 10usize.pow((n as f64).log10().floor() as u32 - 1);
    (n + step / 2) / step * step
}

/// What a quality is for, in a line.
pub fn describe(quality: Tessellation) -> String {
    match quality {
        Tessellation::Draft => "Fewest triangles: a big assembly seen whole.".into(),
        Tessellation::Medium => "Smooth at a normal distance: how a CAD file comes in.".into(),
        Tessellation::High => "For close-ups of curved edges.".into(),
        Tessellation::Ultra => "For extreme close-ups; many triangles.".into(),
        custom => {
            let at = custom.detail();
            let below = Tessellation::ALL.into_iter().filter(|p| p.detail() < at).last();
            let above = Tessellation::ALL.into_iter().find(|p| p.detail() > at);
            match (below, above) {
                (Some(b), Some(a)) => format!("Between {} and {}.", b.label(), a.label()),
                (None, Some(_)) => "Coarser than Draft: the fewest triangles there can be.".into(),
                (Some(_), None) => "Finer than Ultra: for the closest close-ups, and very many triangles.".into(),
                (None, None) => String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_guess_keeps_two_figures() {
        assert_eq!(super::rough(422_237), 420_000);
        assert_eq!(super::rough(1_158_106), 1_200_000);
        assert_eq!(super::rough(96), 96);
        assert_eq!(super::rough(4_550), 4_600);
    }
}
