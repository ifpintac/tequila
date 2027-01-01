//! Attached files as the Assistant's panel draws them: chips over the
//! message box while a message is being written, the same chips in the chat
//! once it is sent, the sign that says where a drop goes, and the menu
//! behind the `+`.

use crate::assistant::Action;
use crate::assistant_panel::{quiet, State as Panel};
use crate::attachments::{self, Attached, State};
use crate::icons::{self, Icon};
use crate::theme;
use std::path::PathBuf;
use tequila_ai::chat;
use tequila_documents as documents;

/// How tall a chip is, and the picture or the letters at its left.
const CHIP: f32 = 44.0;
const TILE: f32 = 34.0;
/// Two chips to a row where each has at least this.
const NARROWEST: f32 = 150.0;
/// How tall the attached files may grow before they scroll.
const TALLEST: f32 = 210.0;

/// The tile at a chip's left: the file's first picture, or its kind in
/// letters.
fn tile(ui: &egui::Ui, rect: egui::Rect, picture: Option<&egui::TextureHandle>, badge: &str, whole: bool, colour: egui::Color32) {
    let p = theme::p();
    ui.painter().rect_filled(rect, 5.0, p.control);
    match picture {
        // Artwork is shown whole: a logo cut to a square is no logo.
        Some(texture) if whole => {
            let size = texture.size_vec2();
            let inside = egui::Rect::from_center_size(rect.center(), size * ((rect.width() - 4.0) / size.max_elem().max(1.0)));
            ui.painter().image(texture.id(), inside, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        }
        Some(texture) => {
            // Filled to the edges, cut to a square from the middle.
            let size = texture.size_vec2();
            let side = egui::Vec2::splat(size.min_elem()) / size;
            let uv = egui::Rect::from_center_size(egui::pos2(0.5, 0.5), side);
            let shape = egui::epaint::RectShape { rect, rounding: 5.0.into(), fill: egui::Color32::WHITE, stroke: egui::Stroke::NONE, blur_width: 0.0, fill_texture_id: texture.id(), uv };
            ui.painter().add(shape);
        }
        None => {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, badge, theme::strong(9.5), colour);
        }
    }
    // A white page on a white chip has no edge of its own.
    if picture.is_some() {
        ui.painter().rect_stroke(rect, 5.0, egui::Stroke::new(1.0_f32, p.line));
    }
}

/// A line of a chip, cut short with an ellipsis where it does not fit.
fn line(ui: &egui::Ui, at: egui::Pos2, width: f32, text: &str, font: egui::FontId, colour: egui::Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, colour);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let galley = ui.fonts(|f| f.layout_job(job));
    ui.painter().galley(at, galley, colour);
}

/// One chip: a tile, a name, and what the file is. `end` is how much room
/// is left free at its right.
fn chip(ui: &egui::Ui, rect: egui::Rect, name: &str, says: &str, colour: egui::Color32, end: f32) -> egui::Rect {
    let p = theme::p();
    ui.painter().rect(rect, 8.0, p.raised, egui::Stroke::new(1.0_f32, p.line));
    let square = egui::Rect::from_min_size(rect.min + egui::vec2(5.0, (rect.height() - TILE) / 2.0), egui::Vec2::splat(TILE));
    let left = square.right() + 7.0;
    let width = (rect.right() - end - left).max(10.0);
    line(ui, egui::pos2(left, rect.center().y - 15.0), width, name, egui::FontId::proportional(12.5), p.text);
    line(ui, egui::pos2(left, rect.center().y + 1.5), width, says, egui::FontId::proportional(10.5), colour);
    square
}

/// What is attached to the message being written, each with a way to take
/// it off again.
pub fn attached(ui: &mut egui::Ui, panel: &mut Panel, action: &mut Action) {
    if panel.attached.is_empty() {
        return;
    }
    let mut off = None;
    let mut folder_off = None;
    egui::ScrollArea::vertical().id_salt("assistant-attached").max_height(TALLEST).auto_shrink([false, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
        for name in panel.attached.looking() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.add(egui::Label::new(egui::RichText::new(format!("Looking through {name}\u{2026}")).size(12.0).color(theme::p().text_dim)).truncate());
            });
        }
        // Files on their own first, then each folder with its own under it.
        files_of(ui, panel, None, action, &mut off);
        for index in 0..panel.attached.folders.len() {
            folder_line(ui, panel, index, &mut folder_off);
            let id = panel.attached.folders[index].id;
            files_of(ui, panel, Some(id), action, &mut off);
        }
    });
    if let Some(id) = off {
        panel.attached.remove(id);
    }
    if let Some(id) = folder_off {
        panel.attached.remove_folder(id);
    }
}

/// The files that came in one folder, or in none.
fn files_of(ui: &mut egui::Ui, panel: &mut Panel, folder: Option<u64>, action: &mut Action, off: &mut Option<u64>) {
    let width = ui.available_width();
    let across = if width >= NARROWEST * 2.0 + 6.0 { 2 } else { 1 };
    // Files to be read, side by side; those with more to say than fits a
    // chip, under them on lines of their own.
    let these = (0..panel.attached.items.len()).filter(|i| panel.attached.items[*i].folder == folder);
    let (wide, plain): (Vec<usize>, Vec<usize>) = these.partition(|i| matches!(panel.attached.items[*i].state, State::Failed(_) | State::Offer(_)));
    for row in plain.chunks(across) {
        ui.horizontal(|ui| {
            for index in row {
                let size = egui::vec2(((width - 6.0 * (across - 1) as f32) / across as f32).floor(), CHIP);
                let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
                if file(ui, panel, *index, rect, response) {
                    *off = Some(panel.attached.items[*index].id);
                }
            }
        });
    }
    for index in wide {
        let item = &panel.attached.items[index];
        let taken = match &item.state {
            State::Failed(why) => failed(ui, item, why),
            _ => to_open(ui, item, action),
        };
        if taken {
            *off = Some(item.id);
        }
    }
}

/// The close cross at a chip's right.
fn cross(ui: &mut egui::Ui, rect: egui::Rect, id: egui::Id, name: &str) -> bool {
    let p = theme::p();
    let at = egui::Rect::from_center_size(egui::pos2(rect.right() - 13.0, rect.center().y), egui::Vec2::splat(20.0));
    let response = ui.interact(at, id, egui::Sense::click()).on_hover_text("Take it off the message");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Remove {name}")));
    if response.hovered() {
        ui.painter().rect_filled(at, 5.0, p.hover);
    }
    icons::paint(ui.painter(), egui::Rect::from_center_size(at.center(), egui::Vec2::splat(11.0)), Icon::Close, if response.hovered() { p.text } else { p.text_dim });
    response.clicked()
}

fn file(ui: &mut egui::Ui, panel: &mut Panel, index: usize, rect: egui::Rect, response: egui::Response) -> bool {
    let p = theme::p();
    let thumbnail = panel.attached.items[index].thumbnail.clone();
    let texture = thumbnail.and_then(|picture| panel.texture(ui.ctx(), &picture));
    let item = &panel.attached.items[index];
    let square = chip(ui, rect, &item.name, &item.says(), p.text_dim, 26.0);
    match item.state {
        State::Waiting | State::Reading(_) => {
            on(ui, square.shrink(9.0), egui::Spinner::new().size(16.0));
        }
        _ => tile(ui, square, texture.as_ref(), &item.badge(), item.badge() == "SVG", p.text_dim),
    }
    // Something of it is left out: a mark on the tile, and what under the
    // pointer.
    if !item.notes().is_empty() {
        let dot = square.right_top() + egui::vec2(-1.0, 1.0);
        ui.painter().circle(dot, 4.0, p.busy, egui::Stroke::new(1.5_f32, p.raised));
    }
    response.on_hover_ui(|ui| {
        ui.set_max_width(300.0);
        ui.label(egui::RichText::new(&item.name).strong());
        ui.label(egui::RichText::new(item.says()).small().color(theme::dim()));
        for note in item.notes() {
            ui.label(egui::RichText::new(note).small());
        }
    });
    cross(ui, rect, ui.id().with(("attached-off", item.id)), &item.name)
}

/// A widget on a chip already laid out: `Ui::put` would move what comes
/// next up to it.
fn on(ui: &mut egui::Ui, rect: egui::Rect, widget: impl egui::Widget) -> egui::Response {
    let mut over = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)));
    over.spacing_mut().button_padding = egui::vec2(8.0, 2.0);
    over.add(widget)
}

/// A file that could not be read: its name and why, in full.
fn failed(ui: &mut egui::Ui, item: &Attached, why: &str) -> bool {
    let p = theme::p();
    let mut off = false;
    egui::Frame::none().fill(theme::mix(p.raised, p.danger, 0.08)).stroke(egui::Stroke::new(1.0_f32, theme::mix(p.raised, p.danger, 0.5))).rounding(8.0).inner_margin(egui::Margin { left: 9.0, right: 4.0, top: 5.0, bottom: 6.0 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let shown = ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 0.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            ui.set_max_width(ui.available_width() - 26.0);
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(egui::RichText::new(&item.name).size(12.5).color(p.text)).truncate());
            ui.add(egui::Label::new(egui::RichText::new(format!("Can't be read, so it won't be sent. {why}")).size(11.0).color(p.danger)).wrap());
        });
        let rect = shown.response.rect.with_max_x(ui.max_rect().right());
        off = cross(ui, rect, ui.id().with(("attached-off", item.id)), &item.name);
    });
    off
}

/// A model, a project or a material: brought into Tequila by its button.
fn to_open(ui: &mut egui::Ui, item: &Attached, action: &mut Action) -> bool {
    let p = theme::p();
    let (State::Offer(what), Some(path)) = (&item.state, &item.path) else { return false };
    let Some(offer) = attachments::offer(*what) else { return false };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CHIP), egui::Sense::hover());
    let font = egui::FontId::proportional(12.0);
    let button_width = ui.fonts(|f| f.layout_no_wrap(offer.button.into(), font.clone(), p.text)).size().x + 22.0;
    let square = chip(ui, rect, &item.name, &item.says(), p.text_dim, 32.0 + button_width);
    tile(ui, square, None, offer.badge, false, p.accent_text);
    let at = egui::Rect::from_center_size(egui::pos2(rect.right() - 28.0 - button_width / 2.0, rect.center().y), egui::vec2(button_width, 24.0));
    let hint = format!("The Assistant does not read this kind of file. {} brings it into Tequila now.", offer.button);
    let button = egui::Button::new(egui::RichText::new(offer.button).font(font)).wrap_mode(egui::TextWrapMode::Extend);
    let button = on(ui, at, button.min_size(at.size())).on_hover_text(hint);
    if button.clicked() {
        *action = Action::Bring(path.clone());
        return true;
    }
    cross(ui, rect, ui.id().with(("attached-off", item.id)), &item.name)
}

/// A folder dropped: how much of it was taken, and what was not.
fn folder_line(ui: &mut egui::Ui, panel: &mut Panel, index: usize, off: &mut Option<u64>) {
    let p = theme::p();
    let items = &panel.attached.items;
    let folder = &mut panel.attached.folders[index];
    let taken = items.iter().filter(|item| item.folder == Some(folder.id)).count();
    let left = folder.left_out.len();
    ui.horizontal(|ui| {
        ui.set_min_height(22.0);
        let (icon, _) = ui.allocate_exact_size(egui::Vec2::splat(15.0), egui::Sense::hover());
        icons::paint(ui.painter(), icon, Icon::FolderOpen, p.text_dim);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if quiet(ui, Icon::Close, false).on_hover_text("Take the folder and its files off the message").clicked() {
                *off = Some(folder.id);
            }
            if left > 0 || folder.unfinished {
                let words = if left > 0 { format!("{left} left out") } else { "Not all of it".into() };
                let show = ui.add(egui::Button::new(egui::RichText::new(words).size(11.5).color(p.accent_text)).frame(false)).on_hover_text("See what was left out, and why");
                if show.clicked() {
                    folder.open = !folder.open;
                }
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let files = match taken {
                    0 => "nothing in it to read".to_string(),
                    1 => "1 file attached".into(),
                    n => format!("{n} files attached"),
                };
                let mut job = egui::text::LayoutJob::default();
                job.append(&folder.name, 0.0, egui::TextFormat { font_id: theme::strong(12.5), color: p.text, ..Default::default() });
                job.append(&format!("  {files}"), 0.0, egui::TextFormat { font_id: egui::FontId::proportional(11.5), color: p.text_dim, ..Default::default() });
                ui.add(egui::Label::new(job).truncate());
            });
        });
    });
    if folder.open {
        egui::Frame::none().fill(p.raised).rounding(8.0).inner_margin(egui::Margin::symmetric(9.0, 6.0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            const MOST: usize = 40;
            for left in folder.left_out.iter().take(MOST) {
                ui.add(egui::Label::new(egui::RichText::new(format!("{} \u{2014} {}", left.name, left.why)).size(11.0).color(p.text_dim)).wrap());
            }
            if left > MOST {
                ui.label(egui::RichText::new(format!("and {} more", left - MOST)).size(11.0).color(p.text_dim));
            }
            if folder.unfinished {
                ui.add(egui::Label::new(egui::RichText::new("There is more in this folder than the Assistant looks through. Drop the part that matters.").size(11.0).color(p.text_dim)).wrap());
            }
        });
    }
}

/// The files and pictures of a message already sent, at the right, over its
/// words: pictures as pictures, the rest as chips, no wider than `widest`
/// together. The picture that was clicked, if one was.
pub fn sent(ui: &mut egui::Ui, panel: &mut Panel, pictures: &[chat::Picture], files: &[chat::Attached], widest: f32) -> Option<chat::Picture> {
    const GAP: f32 = 6.0;
    let p = theme::p();
    let shown = |file: &&chat::Attached| matches!(file.kind.as_str(), "picture" | "drawing") && !file.pictures.is_empty();
    let mut opened = None;
    let drawn: Vec<(&chat::Picture, egui::Vec2)> = pictures
        .iter()
        .chain(files.iter().filter(shown).flat_map(|file| &file.pictures))
        .map(|picture| (picture, crate::assistant_panel::png_size(&picture.png).unwrap_or(egui::Vec2::splat(1.0))))
        .collect();
    let height = if drawn.len() == 1 { 132.0 } else { 84.0 };
    let width_of = |size: egui::Vec2| (height * size.x / size.y).clamp(height * 0.6, height * 1.9).min(widest).floor();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut taken = f32::INFINITY;
    for (index, (_, size)) in drawn.iter().enumerate() {
        let width = width_of(*size);
        if taken + GAP + width > widest {
            rows.push(Vec::new());
            taken = -GAP;
        }
        taken += GAP + width;
        rows.last_mut().expect("a row was just begun").push(index);
    }
    for (number, row) in rows.iter().enumerate() {
        if number > 0 {
            ui.add_space(GAP);
        }
        let (place, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
        let whole: f32 = row.iter().map(|index| width_of(drawn[*index].1) + GAP).sum::<f32>() - GAP;
        let mut x = place.right() - whole;
        for index in row {
            let (picture, size) = drawn[*index];
            let rect = egui::Rect::from_min_size(egui::pos2(x, place.top()), egui::vec2(width_of(size), height));
            x = rect.right() + GAP;
            // Read once it is on screen.
            let Some(texture) = ui.is_rect_visible(rect).then(|| panel.texture(ui.ctx(), picture)).flatten() else { continue };
            let response = ui.interact(rect, ui.id().with(("sent-picture", picture.id)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            crate::assistant_chat::picture(ui, rect, &texture, response.hovered());
            if response.clicked() {
                opened = Some(picture.clone());
            }
        }
    }
    for (index, file) in files.iter().filter(|file| !shown(file)).enumerate() {
        if index > 0 || !rows.is_empty() {
            ui.add_space(GAP - 1.0);
        }
        let (place, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CHIP), egui::Sense::hover());
        let rect = egui::Rect::from_min_max(egui::pos2(place.right() - widest.min(250.0), place.top()), place.max);
        let response = ui.interact(rect, ui.id().with(("sent-file", index)), egui::Sense::hover());
        let square = chip(ui, rect, &file.name, &file.says, p.text_dim, 8.0);
        let first = file.pictures.first().filter(|_| ui.is_rect_visible(rect)).and_then(|picture| panel.texture(ui.ctx(), picture));
        tile(ui, square, first.as_ref(), &attachments::badge(&file.kind, &file.name), false, p.text_dim);
        response.on_hover_text(format!("{}\n{}", file.name, file.says));
    }
    opened
}

/// Over the chat while files are held above it: `here` when letting go
/// would attach them, or only that it could be done.
pub fn drop_sign(painter: &egui::Painter, rect: egui::Rect, files: usize, here: bool) {
    let p = theme::p();
    let inside = rect.shrink(6.0);
    if here {
        painter.rect_filled(rect, 0.0, p.panel.gamma_multiply(0.9));
        painter.rect(inside, 12.0, p.accent.gamma_multiply(0.14), egui::Stroke::new(2.5_f32, p.accent));
        let centre = inside.center();
        icons::paint(painter, egui::Rect::from_center_size(centre - egui::vec2(0.0, 34.0), egui::Vec2::splat(30.0)), Icon::FilePlus, p.accent);
        let (what, goes) = if files > 1 { (format!("Drop to attach these {files}"), "They go") } else { ("Drop to attach".into(), "It goes") };
        painter.text(centre, egui::Align2::CENTER_CENTER, what, theme::strong(17.0), p.text);
        painter.text(centre + egui::vec2(0.0, 22.0), egui::Align2::CENTER_CENTER, format!("{goes} into your message. Nothing is sent yet."), egui::FontId::proportional(12.5), p.text_dim);
    } else {
        painter.rect(inside, 12.0, egui::Color32::from_black_alpha(140), egui::Stroke::new(1.5_f32, egui::Color32::from_white_alpha(110)));
        painter.text(inside.center(), egui::Align2::CENTER_CENTER, "or here, to attach to your message", egui::FontId::proportional(14.0), egui::Color32::from_white_alpha(220));
    }
}

/// The `+`: files, or a whole folder.
pub fn add_button(ui: &mut egui::Ui) -> Vec<PathBuf> {
    let button = quiet(ui, Icon::Plus, false).on_hover_text("Attach files or a folder (or drop them here)");
    let id = ui.id().with("assistant-add");
    if button.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    let mut chosen = None;
    egui::popup_above_or_below_widget(ui, id, &button, egui::AboveOrBelow::Above, egui::PopupCloseBehavior::CloseOnClick, |ui| {
        ui.set_min_width(190.0);
        for (icon, words, folder) in [(Icon::FilePlus, "Files\u{2026}", false), (Icon::FolderOpen, "A folder\u{2026}", true)] {
            let row = ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(15.0), egui::Sense::hover());
                icons::paint(ui.painter(), rect, icon, theme::p().text_dim);
                ui.add(egui::Button::new(words).frame(false))
            });
            if row.inner.clicked() || row.response.interact(egui::Sense::click()).clicked() {
                chosen = Some(folder);
            }
        }
        // The menu's own layout stretches a line of words to its width.
        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
            ui.add(egui::Label::new(egui::RichText::new("PDF, Word, Excel, PowerPoint, text, pictures").small().color(theme::dim())).wrap());
        });
    });
    match chosen {
        None => Vec::new(),
        Some(true) => rfd::FileDialog::new().set_title("Attach a folder").pick_folder().into_iter().collect(),
        Some(false) => {
            let every: Vec<&str> = documents::EXTENSIONS.iter().flat_map(|(_, list)| list.iter().copied()).chain(documents::system_extensions().iter().copied()).collect();
            let mut dialog = rfd::FileDialog::new().set_title("Attach files").add_filter("Everything it reads", &every);
            for (name, list) in documents::EXTENSIONS {
                dialog = dialog.add_filter(*name, list);
            }
            // A Mac's window shows what any of the filters allows, so there
            // "any file" would be all there is to it.
            if cfg!(not(target_os = "macos")) {
                dialog = dialog.add_filter("Any file", &["*"]);
            }
            dialog.pick_files().unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row starts below the one before it, whatever is drawn on it.
    #[test]
    fn rows_do_not_run_into_each_other() {
        let folder = std::env::temp_dir().join(format!("tequila-chips-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut panel = Panel::default();
        for name in ["a.obj", "b.obj", "c.txt", "d.txt", "e.txt"] {
            std::fs::write(folder.join(name), "v 0 0 0").unwrap();
            panel.attached.add(&folder.join(name));
        }
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::style_for_tests(&ctx);
        let output = ctx.run(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 600.0))), ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| attached(ui, &mut panel, &mut Action::None));
        });
        let chips: Vec<egui::Rect> = output
            .shapes
            .iter()
            .filter_map(|shape| if let egui::Shape::Rect(chip) = &shape.shape { Some(chip.rect) } else { None })
            .filter(|rect| rect.height() == CHIP)
            .collect();
        assert_eq!(chips.len(), 5, "{chips:?}");
        for (n, one) in chips.iter().enumerate() {
            assert!(chips[n + 1..].iter().all(|other| !one.shrink(0.5).intersects(*other)), "{chips:?}");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A click on + offers files and a folder, each its own choice: a
    /// Mac's window can pick either, but Windows' only one kind at a time.
    #[test]
    fn the_plus_offers_files_and_a_folder() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::style_for_tests(&ctx);
        let mut at = egui::Pos2::ZERO;
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 400.0))), events, ..Default::default() };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(300.0);
                    let top = ui.cursor().min;
                    assert!(add_button(ui).is_empty(), "nothing is asked for before one is chosen");
                    at = top + egui::vec2(10.0, 10.0);
                });
            });
            let mut said = String::new();
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    said.push_str(text.galley.text());
                    said.push('\n');
                }
            }
            (said, at)
        };
        let (closed, at) = frame(Vec::new());
        assert!(!closed.contains("Files"), "{closed}");
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerMoved(at), egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        frame(Vec::new());
        let (open, _) = frame(Vec::new());
        assert!(open.contains("Files\u{2026}") && open.contains("A folder\u{2026}") && open.contains("PDF, Word, Excel"), "{open}");
    }
}
