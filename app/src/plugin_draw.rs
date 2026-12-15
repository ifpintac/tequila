//! Drawing the plugins' panels: the elements `plugin_panels` reads, laid
//! out and drawn in Tequila's own look, and what the person does with them
//! turned back into commands for the plugin's code.
//!
//! A panel floats as a small window of its own, or docks along the left,
//! right or bottom of the main window. What the person changes is kept in
//! the panel's values and sent with the next command; an element with an
//! `on_change` (`on_click`, `on_select`) sends its command itself, with
//! what happened in `_event`. Dragging a slider or a colour sends a few
//! times a second at most, and once more when let go, so a plugin is never
//! sent a change per frame.

use crate::plugin_panels::{ButtonStyle, ChoiceStyle, Dock, Field, FieldKind, Ink, Select, Shape, TextStyle};
use crate::plugins::{OpenPanel, Plugins};
use crate::plugins_ui::PluginsAction;
use eframe::egui;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tequila_format::json::Value;

/// How often a change being dragged is sent, at most.
const LIVE_EVERY: Duration = Duration::from_millis(50);

/// Draw the open floating panels of the enabled plugins. A button gives its
/// command with the panel's values; closing a panel takes it away.
pub fn panels(ctx: &egui::Context, plugins: &mut Plugins) -> Vec<PluginsAction> {
    let folders = folders(plugins);
    let mut actions = Vec::new();
    let mut closed = Vec::new();
    for (index, open) in plugins.panels.iter_mut().enumerate() {
        if open.spec.dock != Dock::Float {
            continue;
        }
        let folder = folders.get(&open.plugin).cloned().unwrap_or_default();
        let mut shown = true;
        let resizable = open.spec.resizable;
        let mut window = egui::Window::new(open.spec.title.clone())
            .id(egui::Id::new(("plugin-panel", &open.plugin, &open.panel)))
            .open(&mut shown)
            .collapsible(true)
            .resizable(resizable)
            .default_width(open.spec.width.unwrap_or(300.0));
        if let Some(height) = open.spec.height {
            window = window.default_height(height);
        }
        window.show(ctx, |ui| {
            if resizable {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| body(ui, open, &folder, &mut actions));
            } else {
                body(ui, open, &folder, &mut actions);
            }
        });
        if !shown {
            closed.push(index);
        }
    }
    for index in closed.into_iter().rev() {
        plugins.panels.remove(index);
    }
    flush_all(ctx, plugins, &mut actions);
    actions
}

/// Draw the panels docked along the window's edges: called among the main
/// window's own panels, before the view takes what is left.
pub fn docked_panels(ctx: &egui::Context, plugins: &mut Plugins) -> Vec<PluginsAction> {
    let folders = folders(plugins);
    let mut actions = Vec::new();
    let mut closed = Vec::new();
    for (index, open) in plugins.panels.iter_mut().enumerate() {
        let dock = open.spec.dock;
        if dock == Dock::Float {
            continue;
        }
        let folder = folders.get(&open.plugin).cloned().unwrap_or_default();
        let id = egui::Id::new(("plugin-dock", &open.plugin, &open.panel));
        let p = crate::theme::p();
        let frame = egui::Frame::none().fill(p.panel).inner_margin(egui::Margin::symmetric(12.0, 8.0));
        let mut close = false;
        let (width, height, resizable) = (open.spec.width, open.spec.height, open.spec.resizable);
        let mut contents = |ui: &mut egui::Ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&open.spec.title).font(crate::theme::strong(14.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if crate::icons::button(ui, crate::icons::Icon::Close, false, 22.0, egui::Sense::click()).on_hover_text("Close this panel").clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical().id_salt(id.with("scroll")).auto_shrink([false, false]).show(ui, |ui| body(ui, open, &folder, &mut actions));
        };
        match dock {
            Dock::Left | Dock::Right => {
                let panel = if dock == Dock::Left { egui::SidePanel::left(id) } else { egui::SidePanel::right(id) };
                panel.resizable(resizable).default_width(width.unwrap_or(320.0)).width_range(200.0..=900.0).frame(frame).show(ctx, |ui| contents(ui));
            }
            _ => {
                egui::TopBottomPanel::bottom(id)
                    .resizable(resizable)
                    .default_height(height.unwrap_or(220.0))
                    .height_range(80.0..=900.0)
                    .frame(frame)
                    .show(ctx, |ui| contents(ui));
            }
        }
        if close {
            closed.push(index);
        }
    }
    for index in closed.into_iter().rev() {
        plugins.panels.remove(index);
    }
    actions
}

fn folders(plugins: &Plugins) -> HashMap<String, PathBuf> {
    plugins.plugins.iter().map(|p| (p.manifest.id.clone(), p.folder.clone())).collect()
}

/// Send what is waiting to be sent, now its time has come, and come back
/// for the rest.
fn flush_all(ctx: &egui::Context, plugins: &mut Plugins, actions: &mut Vec<PluginsAction>) {
    let now = Instant::now();
    let mut waiting = false;
    for open in &mut plugins.panels {
        let due: Vec<String> = open.live.iter().filter(|(_, (last, pending))| pending.is_some() && now.duration_since(*last) >= LIVE_EVERY).map(|(k, _)| k.clone()).collect();
        for element in due {
            if let Some((command, event)) = open.live.insert(element, (now, None)).and_then(|(_, pending)| pending) {
                actions.push(run(open, &command, Some(event)));
            }
        }
        waiting |= open.live.values().any(|(_, pending)| pending.is_some());
    }
    if waiting {
        ctx.request_repaint_after(LIVE_EVERY);
    }
}

fn run(open: &OpenPanel, command: &str, event: Option<Value>) -> PluginsAction {
    let mut values = open.command_values();
    if let Some(event) = event {
        values.push(("_event".into(), event));
    }
    PluginsAction::Run { plugin: open.plugin.clone(), command: command.to_string(), values }
}

/// Something an element did that its plugin asked to hear of.
struct Fired {
    element: String,
    command: String,
    event: Value,
    /// Let go, chosen, clicked: sent now. Otherwise still moving: sent a
    /// few times a second.
    commit: bool,
}

struct Draw<'a> {
    plugin: &'a str,
    panel: &'a str,
    folder: &'a Path,
    values: &'a mut BTreeMap<String, Value>,
    fired: Vec<Fired>,
    /// Buttons clicked: their commands, sent as the old panels sent them.
    clicked: Vec<String>,
}

impl Draw<'_> {
    fn fire(&mut self, field: &Field, kind: &str, commit: bool, extra: &[(&str, Value)]) {
        let Some(command) = &field.on_change else { return };
        self.fire_command(field, command.clone(), kind, commit, extra);
    }

    fn fire_command(&mut self, field: &Field, command: String, kind: &str, commit: bool, extra: &[(&str, Value)]) {
        let mut event = BTreeMap::new();
        event.insert("from".to_string(), Value::String(field.id.clone()));
        event.insert("kind".to_string(), Value::String(kind.to_string()));
        for (key, value) in extra {
            event.insert(key.to_string(), value.clone());
        }
        self.fired.push(Fired { element: field.id.clone(), command, event: Value::Object(event), commit });
    }

    fn salt(&self, what: &str, id: &str) -> egui::Id {
        egui::Id::new(("plugin", what, self.plugin, self.panel, id.to_string()))
    }
}

/// A panel's elements, and what was done with them turned into commands.
fn body(ui: &mut egui::Ui, open: &mut OpenPanel, folder: &Path, actions: &mut Vec<PluginsAction>) {
    let OpenPanel { plugin, panel, spec, values, .. } = open;
    let fields = spec.fields.clone();
    let mut draw = Draw { plugin, panel, folder, values, fired: Vec::new(), clicked: Vec::new() };
    fields_ui(ui, &fields, &mut draw);
    let (fired, clicked) = (std::mem::take(&mut draw.fired), std::mem::take(&mut draw.clicked));
    for command in clicked {
        actions.push(run(open, &command, None));
    }
    send(open, fired, Instant::now(), actions);
}

/// Send what the elements did: now, if it was let go of or chosen, or it
/// has been long enough since the last; otherwise kept, newest only, for
/// [`flush_all`] to send when its time comes.
fn send(open: &mut OpenPanel, fired: Vec<Fired>, now: Instant, actions: &mut Vec<PluginsAction>) {
    for Fired { element, command, event, commit } in fired {
        let last = open.live.get(&element).map(|(last, _)| *last);
        let due = commit || last.map_or(true, |last| now.duration_since(last) >= LIVE_EVERY);
        if due {
            open.live.insert(element, (now, None));
            actions.push(run(open, &command, Some(event)));
        } else if let Some(slot) = open.live.get_mut(&element) {
            slot.1 = Some((command, event));
        }
    }
}

fn fields_ui(ui: &mut egui::Ui, fields: &[Field], draw: &mut Draw) {
    for field in fields {
        field_ui(ui, field, draw);
    }
}

fn field_ui(ui: &mut egui::Ui, field: &Field, draw: &mut Draw) {
    if !field.visible {
        return;
    }
    ui.add_enabled_ui(field.enabled, |ui| {
        let response = match field.width {
            Some(width) => {
                ui.allocate_ui_with_layout(egui::vec2(width, ui.available_height().max(20.0)), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_max_width(width);
                    kind_ui(ui, field, draw)
                })
                .inner
            }
            None => kind_ui(ui, field, draw),
        };
        if let Some(response) = response {
            if !field.tooltip.is_empty() {
                response.on_hover_text(&field.tooltip);
            }
        }
    });
}

/// The name of an icon a button may show.
pub fn icon(name: &str) -> Option<crate::icons::Icon> {
    use crate::icons::Icon::*;
    Some(match name {
        "render" | "aperture" => Aperture,
        "camera" => Camera,
        "light" => Light,
        "sun" => Sun,
        "moon" => Moon,
        "environment" => Environment,
        "material" => Material,
        "palette" => Palette,
        "image" => Image,
        "screenshot" => Screenshot,
        "scene" => Scene,
        "part" => Part,
        "group" => Group,
        "studio" | "studios" => Studios,
        "library" => Library,
        "script" => Script,
        "play" => Play,
        "pause" => Pause,
        "refresh" => Refresh,
        "search" => Search,
        "plus" | "add" => Plus,
        "trash" | "delete" => Trash,
        "copy" => Copy,
        "paste" => Paste,
        "pencil" | "edit" => Pencil,
        "folder" => FolderOpen,
        "save" => Save,
        "download" => Download,
        "upload" => Upload,
        "import" => Import,
        "eye" => Eye,
        "eye_closed" | "hide" => EyeClosed,
        "lock" => Lock,
        "unlock" => Unlock,
        "star" => Star,
        "clock" => Clock,
        "check" => Check,
        "close" => Close,
        "help" => Help,
        "link" => Link,
        "external" => ExternalLink,
        "pin" => Pin,
        "shuffle" => Shuffle,
        "sort" => Sort,
        "sliders" => Sliders,
        "gem" => Gem,
        "package" => Package,
        "puzzle" | "plugin" => Puzzle,
        "grid" => Grid,
        "ruler" => Ruler,
        "pipette" => Pipette,
        "history" => History,
        "turn" | "rotate" => Turn,
        "arrow_up" => ArrowUp,
        "arrow_down" => ArrowDown,
        "book" => Book,
        "sticker" | "label" => Sticker,
        "gauge" => Gauge,
        "texture" => Texture,
        _ => return None,
    })
}

/// The names [`icon`] knows, for the guide.
pub const ICONS: &[&str] = &[
    "render", "camera", "light", "sun", "moon", "environment", "material", "palette", "image", "screenshot", "scene", "part", "group", "studio", "library",
    "script", "play", "pause", "refresh", "search", "plus", "trash", "copy", "paste", "pencil", "folder", "save", "download", "upload", "import", "eye",
    "eye_closed", "lock", "unlock", "star", "clock", "check", "close", "help", "link", "external", "pin", "shuffle", "sort", "sliders", "gem", "package",
    "puzzle", "grid", "ruler", "pipette", "history", "turn", "arrow_up", "arrow_down", "book", "sticker", "gauge", "texture",
];

fn colour(ink: Ink) -> egui::Color32 {
    let p = crate::theme::p();
    match ink {
        Ink::Rgba(c) => {
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            egui::Color32::from_rgba_unmultiplied(byte(c[0]), byte(c[1]), byte(c[2]), byte(c[3]))
        }
        Ink::Accent => p.accent,
        Ink::Text => p.text,
        Ink::Dim => p.text_dim,
        Ink::Faint => p.text_faint,
        Ink::Line => p.line_strong,
        Ink::Field => p.field,
        Ink::Card => p.card,
        Ink::Danger => p.danger,
        Ink::Success => p.success,
        Ink::Warning => p.busy,
    }
}

/// How wide an element that fills its line may be. Down a column, the
/// line; across a row, `across`: what is left of a row is not the element's
/// to take, as the next one would land past the edge and widen the panel,
/// frame after frame.
fn room(ui: &egui::Ui, across: f32) -> f32 {
    if ui.layout().main_dir().is_horizontal() {
        across.min(ui.available_width().max(across))
    } else {
        ui.available_width()
    }
}

fn kind_ui(ui: &mut egui::Ui, field: &Field, draw: &mut Draw) -> Option<egui::Response> {
    let p = crate::theme::p();
    let id = field.id.clone();
    match &field.kind {
        FieldKind::Number { min, max, step, slider, suffix, decimals, logarithmic, .. } => {
            let mut number = draw.values.get(&id).and_then(Value::as_f64).unwrap_or(*min);
            let response = if *slider {
                let mut slider = crate::field::Slider::new(&mut number, *min..=*max).text(field.label.clone()).logarithmic(*logarithmic);
                if !suffix.is_empty() {
                    slider = slider.suffix(suffix);
                }
                if *step > 0.0 {
                    slider = slider.step_by(*step);
                }
                if let Some(decimals) = decimals {
                    slider = slider.fixed_decimals(*decimals);
                }
                ui.add(slider)
            } else {
                ui.horizontal(|ui| {
                    ui.label(&field.label);
                    let mut drag = egui::DragValue::new(&mut number).range(*min..=*max);
                    if *step > 0.0 {
                        drag = drag.speed(*step).fixed_decimals(if step.fract() == 0.0 { 0 } else { 2 });
                    } else {
                        drag = drag.speed((max - min) / 200.0);
                    }
                    if let Some(decimals) = decimals {
                        drag = drag.fixed_decimals(*decimals);
                    }
                    if !suffix.is_empty() {
                        drag = drag.suffix(suffix);
                    }
                    ui.add(drag)
                })
                .inner
            };
            if response.changed() {
                draw.values.insert(id.clone(), Value::Number(number));
            }
            let commit = response.drag_stopped() || (response.changed() && !response.dragged());
            if commit {
                draw.fire(field, "change", true, &[]);
            } else if response.changed() && field.live {
                draw.fire(field, "change", false, &[]);
            }
            Some(response)
        }
        FieldKind::Text { lines, hint: placeholder, .. } => {
            let mut text = draw.values.get(&id).and_then(Value::as_str).unwrap_or_default().to_string();
            let width = if field.width.is_some() { f32::INFINITY } else { 180.0 };
            let response = if *lines <= 1 {
                ui.horizontal(|ui| {
                    if !field.label.is_empty() {
                        ui.label(&field.label);
                    }
                    ui.add(egui::TextEdit::singleline(&mut text).desired_width(width).hint_text(placeholder.as_str()))
                })
                .inner
            } else {
                if !field.label.is_empty() {
                    ui.label(&field.label);
                }
                ui.add(egui::TextEdit::multiline(&mut text).desired_rows(*lines).desired_width(f32::INFINITY).hint_text(placeholder.as_str()))
            };
            if response.changed() {
                draw.values.insert(id.clone(), Value::String(text));
                if field.live {
                    draw.fire(field, "change", false, &[]);
                }
            }
            if response.lost_focus() {
                draw.fire(field, "change", true, &[]);
            }
            Some(response)
        }
        FieldKind::Toggle { .. } => {
            let mut on = draw.values.get(&id).and_then(Value::as_bool).unwrap_or(false);
            let response = ui.add(crate::field::Checkbox::new(&mut on, &field.label));
            if response.changed() {
                draw.values.insert(id.clone(), Value::Bool(on));
                draw.fire(field, "change", true, &[]);
            }
            Some(response)
        }
        FieldKind::Choice { options, style, .. } => {
            let chosen = draw.values.get(&id).and_then(Value::as_str).unwrap_or_default().to_string();
            let mut index = options.iter().position(|o| *o == chosen).unwrap_or(0);
            let before = index;
            let response = match style {
                ChoiceStyle::Dropdown => {
                    ui.horizontal(|ui| {
                        ui.label(&field.label);
                        let mut picked = chosen.clone();
                        let response = egui::ComboBox::from_id_salt(("plugin-choice", draw.plugin, &field.id)).selected_text(&picked).show_ui(ui, |ui| {
                            for option in options {
                                ui.selectable_value(&mut picked, option.clone(), option);
                            }
                        });
                        if let Some(found) = options.iter().position(|o| *o == picked) {
                            index = found;
                        }
                        response.response
                    })
                    .inner
                }
                ChoiceStyle::Radio => {
                    ui.vertical(|ui| {
                        if !field.label.is_empty() {
                            ui.label(&field.label);
                        }
                        for (i, option) in options.iter().enumerate() {
                            ui.radio_value(&mut index, i, option);
                        }
                    })
                    .response
                }
                ChoiceStyle::Buttons => {
                    let named: Vec<(usize, &str)> = options.iter().enumerate().map(|(i, o)| (i, o.as_str())).collect();
                    // In a row, as wide as its words; down a column, the line.
                    let words: f32 = options.iter().map(|o| ui.painter().layout_no_wrap(o.clone(), crate::theme::strong(crate::theme::BODY - 1.0), p.text).size().x + 28.0).sum::<f32>() + 6.0;
                    let label = if field.label.is_empty() { 0.0 } else { crate::field::LABEL + ui.spacing().item_spacing.x };
                    let width = room(ui, words + label);
                    ui.allocate_ui_with_layout(egui::vec2(width, 28.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(width);
                        if field.label.is_empty() {
                            crate::theme::segmented(ui, &mut index, &named);
                        } else {
                            crate::field::row(ui, &field.label, |ui| crate::theme::segmented(ui, &mut index, &named));
                        }
                    })
                    .response
                }
            };
            if index != before || draw.values.get(&id).and_then(Value::as_str) != Some(options[index].as_str()) {
                draw.values.insert(id.clone(), Value::String(options[index].clone()));
                if index != before {
                    draw.fire(field, "change", true, &[]);
                }
            }
            Some(response)
        }
        FieldKind::Colour { .. } => {
            let channels: Vec<f32> = draw.values.get(&id).map(|v| v.as_array().iter().filter_map(|c| c.as_f32()).collect()).unwrap_or_default();
            let rgb = if channels.len() == 3 { [channels[0], channels[1], channels[2]] } else { [0.8, 0.8, 0.8] };
            let response = ui
                .horizontal(|ui| {
                    ui.label(&field.label);
                    let mut srgb = rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
                    let response = ui.color_edit_button_srgb(&mut srgb);
                    if response.changed() {
                        let rgb = srgb.map(|c| c as f32 / 255.0);
                        draw.values.insert(id.clone(), Value::Array(rgb.iter().map(|c| Value::Number(*c as f64)).collect()));
                    }
                    response
                })
                .inner;
            if response.changed() {
                // A colour is picked by dragging in its popup: sent as it
                // goes, a few times a second, and the last always.
                draw.fire(field, "change", false, &[]);
            }
            Some(response)
        }
        FieldKind::Path { folder, save, extensions, .. } => {
            let mut path = draw.values.get(&id).and_then(Value::as_str).unwrap_or_default().to_string();
            ui.label(&field.label);
            let response = ui
                .horizontal(|ui| {
                    let edit = ui.add(egui::TextEdit::singleline(&mut path).desired_width(200.0).hint_text(if *folder { "a folder" } else { "a file" }));
                    let picked = ui.button("Browse…").clicked().then(|| {
                        let mut dialog = rfd::FileDialog::new().set_title(&field.label);
                        if !extensions.is_empty() {
                            dialog = dialog.add_filter(&field.label, extensions);
                        }
                        match (*folder, *save) {
                            (true, _) => dialog.pick_folder(),
                            (false, true) => dialog.save_file(),
                            (false, false) => dialog.pick_file(),
                        }
                    });
                    if let Some(Some(chosen)) = &picked {
                        path = chosen.display().to_string();
                    }
                    if edit.changed() || picked.is_some() {
                        draw.values.insert(id.clone(), Value::String(path.clone()));
                    }
                    if edit.lost_focus() || matches!(picked, Some(Some(_))) {
                        draw.fire(field, "change", true, &[]);
                    }
                    edit
                })
                .inner;
            Some(response)
        }
        FieldKind::Button { command, style, icon: icon_name } => {
            let response = match icon_name.as_deref().and_then(icon) {
                Some(icon) => crate::icons::labelled(ui, icon, &field.label, *style == ButtonStyle::Primary),
                None => match style {
                    ButtonStyle::Normal => ui.button(&field.label),
                    ButtonStyle::Primary => ui.add(egui::Button::new(egui::RichText::new(&field.label).color(p.on_accent).strong()).fill(p.accent)),
                    ButtonStyle::Danger => ui.add(egui::Button::new(egui::RichText::new(&field.label).color(p.danger).strong())),
                    ButtonStyle::Small => ui.small_button(&field.label),
                    ButtonStyle::Link => ui.link(&field.label),
                },
            };
            if response.clicked() {
                draw.clicked.push(command.clone());
            }
            Some(response)
        }
        FieldKind::Label { style, ink, size, .. } => {
            let text = draw.values.get(&id).and_then(Value::as_str).map(str::to_string).unwrap_or_default();
            let mut rich = egui::RichText::new(text);
            rich = match style {
                TextStyle::Hint => rich.small().color(p.text_dim),
                TextStyle::Body => rich.color(p.text),
                TextStyle::Strong => rich.strong().color(p.text),
                TextStyle::Heading => rich.font(crate::theme::strong(16.0)).color(p.text),
                TextStyle::Mono => rich.monospace(),
                TextStyle::Success => rich.color(p.success),
                TextStyle::Warning => rich.color(p.busy),
                TextStyle::Error => rich.color(p.danger),
            };
            if let Some(ink) = ink {
                rich = rich.color(colour(*ink));
            }
            if let Some(size) = size {
                rich = rich.size(*size);
            }
            if *style == TextStyle::Heading {
                ui.add_space(4.0);
            }
            let sense = if field.on_change.is_some() { egui::Sense::click() } else { egui::Sense::hover() };
            let response = ui.add(egui::Label::new(rich).sense(sense));
            if field.on_change.is_some() && response.clicked() {
                draw.fire(field, "click", true, &[]);
            }
            Some(if field.on_change.is_some() { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response })
        }
        FieldKind::Separator => {
            ui.separator();
            None
        }
        FieldKind::Space { size } => {
            ui.add_space(*size);
            None
        }
        FieldKind::Progress { value, text } => Some(progress(ui, *value, text)),
        FieldKind::Image { path, width, height, rounding } => {
            let response = picture(ui, draw.folder, path, *width, *height, *rounding, field.on_change.is_some());
            if response.clicked() {
                draw.fire(field, "click", true, &[]);
            }
            Some(response)
        }
        FieldKind::Table { columns, rows, select, height, .. } => Some(table(ui, field, columns, rows, *select, *height, draw)),
        FieldKind::Canvas { height, view, background, shapes, on_drag } => Some(canvas(ui, field, *height, *view, *background, shapes, on_drag.as_deref(), draw)),
        FieldKind::Row { children, wrap } => {
            let inner = |ui: &mut egui::Ui| fields_ui(ui, children, draw);
            if *wrap {
                ui.horizontal_wrapped(inner);
            } else {
                ui.horizontal(inner);
            }
            None
        }
        FieldKind::Column { children } => {
            ui.vertical(|ui| fields_ui(ui, children, draw));
            None
        }
        FieldKind::Columns { children } => {
            if !children.is_empty() {
                ui.columns(children.len(), |columns| {
                    for (column, child) in columns.iter_mut().zip(children) {
                        // egui's columns are justified, which spreads the
                        // words of wrapped text across the line.
                        column.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| field_ui(ui, child, draw));
                    }
                });
            }
            None
        }
        FieldKind::Group { title, children } => {
            crate::theme::card(ui, |ui| {
                if !title.is_empty() {
                    ui.label(egui::RichText::new(title).font(crate::theme::strong(crate::theme::BODY)).color(p.text));
                    ui.add_space(2.0);
                }
                fields_ui(ui, children, draw);
            });
            ui.add_space(2.0);
            None
        }
        FieldKind::Section { title, open, children } => {
            let salt = draw.salt("section", &field.id);
            crate::field::Fold::new(title.as_str()).id_salt(salt).default_open(*open).show(ui, |ui| fields_ui(ui, children, draw));
            None
        }
        FieldKind::Tabs { tabs, .. } => {
            let mut index = draw.values.get(&id).and_then(Value::as_f64).map_or(0, |i| (i.max(0.0) as usize).min(tabs.len() - 1));
            let before = index;
            let named: Vec<(usize, &str)> = tabs.iter().enumerate().map(|(i, t)| (i, t.title.as_str())).collect();
            crate::theme::segmented(ui, &mut index, &named);
            ui.add_space(6.0);
            if index != before {
                draw.values.insert(id.clone(), Value::Number(index as f64));
                draw.fire(field, "change", true, &[]);
            }
            fields_ui(ui, &tabs[index].children, draw);
            None
        }
        FieldKind::Grid { columns, striped, children } => {
            egui::Grid::new(draw.salt("grid", &field.id)).num_columns(*columns).striped(*striped).spacing([10.0, 6.0]).show(ui, |ui| {
                for (i, child) in children.iter().enumerate() {
                    field_ui(ui, child, draw);
                    if (i + 1) % columns == 0 {
                        ui.end_row();
                    }
                }
            });
            None
        }
        FieldKind::Scroll { height, children } => {
            egui::ScrollArea::vertical().id_salt(draw.salt("scroll", &field.id)).max_height(*height).auto_shrink([false, true]).show(ui, |ui| fields_ui(ui, children, draw));
            None
        }
    }
}

/// A bar filled to `value`, or a band sweeping along it when there is none
/// - work whose end is not known - with its text over it.
fn progress(ui: &mut egui::Ui, value: Option<f64>, text: &str) -> egui::Response {
    let p = crate::theme::p();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(room(ui, 180.0).max(60.0), 18.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 6.0, p.field);
        match value {
            Some(value) => {
                let fill = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * value as f32, rect.height()));
                if fill.width() > 0.5 {
                    painter.rect_filled(fill, 6.0, p.accent);
                }
            }
            None => {
                let t = ui.input(|i| i.time) as f32;
                let band = rect.width() * 0.3;
                let left = rect.left() - band + (t * 0.6).fract() * (rect.width() + band);
                let sweep = egui::Rect::from_min_max(egui::pos2(left.max(rect.left()), rect.top()), egui::pos2((left + band).min(rect.right()), rect.bottom()));
                painter.rect_filled(sweep, 6.0, p.accent);
                ui.ctx().request_repaint();
            }
        }
        let words = match (value, text.is_empty()) {
            (Some(value), true) => format!("{:.0}%", value * 100.0),
            (None, true) => "Working…".to_string(),
            _ => text.to_string(),
        };
        let galley = painter.layout_no_wrap(words, egui::FontId::proportional(crate::theme::BODY - 1.5), p.text);
        let at = rect.center() - galley.size() * 0.5;
        // Readable over the fill and over the well alike.
        painter.galley(at + egui::vec2(0.0, 0.5), galley.clone(), egui::Color32::from_black_alpha(if p.dark { 120 } else { 0 }));
        painter.galley(at, galley, p.text);
    }
    response
}

/// A picture, fitted to the width it has unless told its size; clickable
/// when its plugin listens.
fn picture(ui: &mut egui::Ui, folder: &Path, path: &str, width: Option<f32>, height: Option<f32>, rounding: f32, clickable: bool) -> egui::Response {
    let p = crate::theme::p();
    let file = resolve(folder, path);
    let state = if path.is_empty() { Picture::Missing("No picture yet".into()) } else { pictures().get(ui.ctx(), &file) };
    let natural = match &state {
        Picture::Ready(_, size) => egui::vec2(size[0] as f32, size[1] as f32),
        _ => egui::vec2(160.0, 100.0),
    };
    let available = room(ui, 320.0).max(16.0);
    let size = match (width, height) {
        (Some(w), Some(h)) => egui::vec2(w, h),
        (Some(w), None) => egui::vec2(w, w * natural.y / natural.x.max(1.0)),
        (None, Some(h)) => egui::vec2(h * natural.x / natural.y.max(1.0), h),
        (None, None) => {
            let w = natural.x.min(available);
            egui::vec2(w, w * natural.y / natural.x.max(1.0))
        }
    };
    let size = if size.x > available { size * (available / size.x) } else { size };
    let sense = if clickable { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        match &state {
            Picture::Ready(texture, _) => {
                egui::Image::new((texture.id(), rect.size())).rounding(rounding).paint_at(ui, rect);
            }
            Picture::Loading => {
                painter.rect_filled(rect, rounding, p.field);
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, "Loading…", egui::FontId::proportional(11.0), p.text_faint);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            Picture::Missing(why) => {
                painter.rect_filled(rect, rounding, p.field);
                let galley = painter.layout(why.clone(), egui::FontId::proportional(11.0), p.text_faint, rect.width() - 12.0);
                painter.galley(rect.center() - galley.size() * 0.5, galley, p.text_faint);
            }
        }
        if clickable && response.hovered() {
            painter.rect_stroke(rect, rounding, egui::Stroke::new(2.0_f32, p.accent));
        }
    }
    if clickable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn resolve(folder: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        folder.join(path)
    }
}

/// A table: column names over rows, a row chosen with a click (and more
/// with Ctrl or ⌘ when `select` is multi), drawn only where it shows so a
/// few thousand rows cost what a screenful does.
fn table(ui: &mut egui::Ui, field: &Field, columns: &[String], rows: &[Vec<String>], select: Select, height: f32, draw: &mut Draw) -> egui::Response {
    let p = crate::theme::p();
    let count = columns.len().max(rows.iter().map(Vec::len).max().unwrap_or(0)).max(1);
    let row_height = 22.0;
    let chosen: Vec<usize> = match draw.values.get(&field.id) {
        Some(Value::Number(n)) if *n >= 0.0 => vec![*n as usize],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_f64).filter(|n| *n >= 0.0).map(|n| n as usize).collect(),
        _ => Vec::new(),
    };
    let mut picked: Option<(usize, bool)> = None;
    let width = room(ui, 320.0);
    let frame = egui::Frame::none().fill(p.field).rounding(8.0).inner_margin(egui::Margin::symmetric(6.0, 4.0)).show(ui, |ui| {
        ui.set_width(width - 12.0);
        let cell_width = ui.available_width() / count as f32;
        let cells = |ui: &egui::Ui, rect: egui::Rect, texts: &[String], font: egui::FontId, ink: egui::Color32| {
            for (c, text) in texts.iter().enumerate().take(count) {
                let cell = egui::Rect::from_min_size(egui::pos2(rect.left() + c as f32 * cell_width + 4.0, rect.top()), egui::vec2(cell_width - 8.0, rect.height()));
                let mut job = egui::text::LayoutJob::simple_singleline(text.clone(), font.clone(), ink);
                job.wrap = egui::text::TextWrapping { max_width: cell.width(), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let galley = ui.fonts(|f| f.layout_job(job));
                ui.painter().galley(egui::pos2(cell.left(), cell.center().y - galley.size().y * 0.5), galley, ink);
            }
        };
        if !columns.is_empty() {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_height), egui::Sense::hover());
            cells(ui, rect, columns, crate::theme::strong(crate::theme::BODY - 1.0), p.text_dim);
            ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0_f32, p.line));
        }
        if rows.is_empty() {
            ui.label(egui::RichText::new("Nothing here yet").small().color(p.text_faint));
            return;
        }
        egui::ScrollArea::vertical().id_salt(draw.salt("table", &field.id)).max_height(height).auto_shrink([false, true]).show_rows(ui, row_height, rows.len(), |ui, range| {
            for index in range {
                let sense = if select == Select::None && field.on_change.is_none() { egui::Sense::hover() } else { egui::Sense::click() };
                let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_height), sense);
                let on = chosen.contains(&index);
                if on {
                    ui.painter().rect_filled(rect, 5.0, p.accent_fill);
                } else if response.hovered() && sense == egui::Sense::click() {
                    ui.painter().rect_filled(rect, 5.0, p.hover);
                } else if index % 2 == 1 {
                    ui.painter().rect_filled(rect, 0.0, p.text.gamma_multiply(0.03));
                }
                cells(ui, rect, &rows[index], egui::FontId::proportional(crate::theme::BODY - 0.5), if on { p.text } else { p.text });
                if response.double_clicked() {
                    picked = Some((index, true));
                } else if response.clicked() {
                    picked = Some((index, false));
                }
            }
        });
    });
    if let Some((index, double)) = picked {
        let adding = ui.input(|i| i.modifiers.command || i.modifiers.shift);
        let value = match select {
            Select::None => None,
            Select::Single => Some(Value::Number(index as f64)),
            Select::Multi => {
                let mut list = if adding { chosen.clone() } else { Vec::new() };
                match list.iter().position(|i| *i == index) {
                    Some(at) if adding => {
                        list.remove(at);
                    }
                    Some(_) => {}
                    None => list.push(index),
                }
                Some(Value::Array(list.into_iter().map(|i| Value::Number(i as f64)).collect()))
            }
        };
        if let Some(value) = value {
            draw.values.insert(field.id.clone(), value);
        }
        draw.fire(field, if double { "activate" } else { "select" }, true, &[("row", Value::Number(index as f64))]);
    }
    frame.response
}

/// A surface the plugin draws on, in its own coordinates (`view`), telling
/// it where it was clicked or dragged in the same coordinates.
#[allow(clippy::too_many_arguments)]
fn canvas(ui: &mut egui::Ui, field: &Field, height: f32, view: [f32; 4], background: Option<Ink>, shapes: &[Shape], on_drag: Option<&str>, draw: &mut Draw) -> egui::Response {
    let p = crate::theme::p();
    let wanted = field.source.get("width").and_then(Value::as_f32);
    let width = wanted.unwrap_or(f32::INFINITY).min(room(ui, wanted.unwrap_or(280.0))).max(16.0);
    let sense = match (field.on_change.is_some(), on_drag.is_some()) {
        (_, true) => egui::Sense::click_and_drag(),
        (true, false) => egui::Sense::click(),
        _ => egui::Sense::hover(),
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), sense);
    let scale = egui::vec2(rect.width() / (view[2] - view[0]), rect.height() / (view[3] - view[1]));
    let to_screen = |at: [f32; 2]| egui::pos2(rect.left() + (at[0] - view[0]) * scale.x, rect.top() + (at[1] - view[1]) * scale.y);
    let to_view = |at: egui::Pos2| [view[0] + (at.x - rect.left()) / scale.x, view[1] + (at.y - rect.top()) / scale.y];
    if ui.is_rect_visible(rect) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 8.0, background.map(colour).unwrap_or(p.field));
        let stroke = |ink: Option<Ink>, width: f32| ink.map_or(egui::Stroke::NONE, |ink| egui::Stroke::new(width, colour(ink)));
        for shape in shapes {
            match shape {
                Shape::Line { points, width, ink, closed } => {
                    let points: Vec<egui::Pos2> = points.iter().map(|p| to_screen(*p)).collect();
                    let stroke = egui::Stroke::new(*width, colour(*ink));
                    if *closed {
                        painter.add(egui::Shape::closed_line(points, stroke));
                    } else {
                        painter.add(egui::Shape::line(points, stroke));
                    }
                }
                Shape::Rect { rect: r, fill, stroke: line, width, radius } => {
                    let area = egui::Rect::from_two_pos(to_screen([r[0], r[1]]), to_screen([r[2], r[3]]));
                    painter.rect(area, *radius, fill.map(colour).unwrap_or(egui::Color32::TRANSPARENT), stroke(*line, *width));
                }
                Shape::Circle { centre, radius, fill, stroke: line, width } => {
                    let radius = radius * scale.x.abs().min(scale.y.abs());
                    painter.add(egui::Shape::circle_filled(to_screen(*centre), radius, fill.map(colour).unwrap_or(egui::Color32::TRANSPARENT)));
                    if line.is_some() {
                        painter.add(egui::Shape::circle_stroke(to_screen(*centre), radius, stroke(*line, *width)));
                    }
                }
                Shape::Polygon { points, fill, stroke: line, width } => {
                    let points: Vec<egui::Pos2> = points.iter().map(|p| to_screen(*p)).collect();
                    painter.add(egui::Shape::convex_polygon(points, fill.map(colour).unwrap_or(egui::Color32::TRANSPARENT), stroke(*line, *width)));
                }
                Shape::Text { text, at, size, ink, align } => {
                    let anchor = match align {
                        -1 => egui::Align2::LEFT_CENTER,
                        0 => egui::Align2::CENTER_CENTER,
                        _ => egui::Align2::RIGHT_CENTER,
                    };
                    painter.text(to_screen(*at), anchor, text, egui::FontId::proportional(*size), colour(*ink));
                }
                Shape::Image { path, rect: r } => {
                    let area = egui::Rect::from_two_pos(to_screen([r[0], r[1]]), to_screen([r[2], r[3]]));
                    match pictures().get(ui.ctx(), &resolve(draw.folder, path)) {
                        Picture::Ready(texture, _) => {
                            painter.image(texture.id(), area, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                        }
                        Picture::Loading => ui.ctx().request_repaint_after(Duration::from_millis(100)),
                        Picture::Missing(_) => {
                            painter.rect_stroke(area, 2.0, egui::Stroke::new(1.0_f32, p.line));
                        }
                    }
                }
            }
        }
    }
    let at = |response: &egui::Response| response.interact_pointer_pos().or(response.hover_pos()).map(to_view);
    let place = |at: [f32; 2], button: &str| -> Vec<(&'static str, Value)> {
        vec![("x", Value::Number(at[0] as f64)), ("y", Value::Number(at[1] as f64)), ("button", Value::String(button.to_string()))]
    };
    if let Some(command) = on_drag {
        if let Some(point) = at(&response) {
            if response.drag_started() {
                // Where the button went down, not where the pointer had got
                // to by the time it counted as a drag.
                let point = response.ctx.input(|i| i.pointer.press_origin()).map(to_view).unwrap_or(point);
                draw.fire_command(field, command.to_string(), "press", true, &place(point, "left"));
            } else if response.drag_stopped() {
                draw.fire_command(field, command.to_string(), "release", true, &place(point, "left"));
            } else if response.dragged() {
                draw.fire_command(field, command.to_string(), "drag", false, &place(point, "left"));
            }
        }
    }
    if let Some(point) = at(&response) {
        if response.clicked() {
            draw.fire(field, "click", true, &place(point, "left"));
        } else if response.secondary_clicked() {
            draw.fire(field, "click", true, &place(point, "right"));
        }
    }
    if sense != egui::Sense::hover() {
        response.on_hover_cursor(egui::CursorIcon::Crosshair)
    } else {
        response
    }
}

/// A picture as the panels have it.
#[derive(Clone)]
enum Picture {
    Loading,
    Ready(egui::TextureHandle, [usize; 2]),
    Missing(String),
}

/// The pictures plugins' panels show, read off the window's thread and
/// read again when the file changes: a plugin that renders over the same
/// file has its thumbnail follow.
struct Pictures {
    slots: Arc<Mutex<HashMap<PathBuf, Slot>>>,
}

struct Slot {
    picture: Picture,
    modified: Option<std::time::SystemTime>,
    checked: Instant,
}

/// The largest side a picture is kept at: they are thumbnails and panels.
const PICTURE_SIDE: usize = 1024;
/// The largest file read as one.
const PICTURE_BYTES: u64 = 96 << 20;

fn pictures() -> &'static Pictures {
    static PICTURES: std::sync::OnceLock<Pictures> = std::sync::OnceLock::new();
    PICTURES.get_or_init(|| Pictures { slots: Arc::new(Mutex::new(HashMap::new())) })
}

impl Pictures {
    fn get(&self, ctx: &egui::Context, path: &Path) -> Picture {
        let now = Instant::now();
        let mut slots = self.slots.lock().unwrap();
        if let Some(slot) = slots.get_mut(path) {
            if now.duration_since(slot.checked) < Duration::from_millis(700) || matches!(slot.picture, Picture::Loading) {
                return slot.picture.clone();
            }
            slot.checked = now;
            let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
            if modified == slot.modified {
                return slot.picture.clone();
            }
        }
        // New, or changed since it was read: read it, keeping what was
        // shown until the new one is ready.
        let shown = slots.get(path).map(|s| s.picture.clone()).filter(|p| matches!(p, Picture::Ready(..))).unwrap_or(Picture::Loading);
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        slots.insert(path.to_path_buf(), Slot { picture: Picture::Loading, modified, checked: now });
        let (slots_handle, ctx, file) = (self.slots.clone(), ctx.clone(), path.to_path_buf());
        let spawned = std::thread::Builder::new().name("plugin-picture".into()).spawn(move || {
            let picture = read_picture(&ctx, &file);
            if let Some(slot) = slots_handle.lock().unwrap().get_mut(&file) {
                slot.picture = picture;
            }
            ctx.request_repaint();
        });
        if spawned.is_err() {
            if let Some(slot) = slots.get_mut(path) {
                slot.picture = Picture::Missing("could not be read".into());
            }
        }
        shown
    }
}

fn read_picture(ctx: &egui::Context, file: &Path) -> Picture {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match std::fs::metadata(file) {
        Err(_) => return Picture::Missing(format!("{name} is not there")),
        Ok(meta) if meta.len() > PICTURE_BYTES => return Picture::Missing(format!("{name} is too large to show")),
        Ok(_) => {}
    }
    let Ok(image) = tequila_texture::Image::load_raw(file) else {
        return Picture::Missing(format!("{name} could not be read as a picture"));
    };
    let (width, height, channels) = (image.width.max(1), image.height.max(1), image.channels.max(1));
    let step = (width.max(height) as f32 / PICTURE_SIDE as f32).max(1.0);
    let (out_w, out_h) = (((width as f32 / step).round() as usize).max(1), ((height as f32 / step).round() as usize).max(1));
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut rgba = Vec::with_capacity(out_w * out_h * 4);
    for y in 0..out_h {
        let sy = ((y as f32 * step) as usize).min(height - 1);
        for x in 0..out_w {
            let sx = ((x as f32 * step) as usize).min(width - 1);
            let at = (sy * width + sx) * channels;
            let pixel = &image.data[at..at + channels];
            rgba.extend(match channels {
                1 => [byte(pixel[0]), byte(pixel[0]), byte(pixel[0]), 255],
                2 => [byte(pixel[0]), byte(pixel[0]), byte(pixel[0]), byte(pixel[1])],
                3 => [byte(pixel[0]), byte(pixel[1]), byte(pixel[2]), 255],
                _ => [byte(pixel[0]), byte(pixel[1]), byte(pixel[2]), byte(pixel[3])],
            });
        }
    }
    let texture = ctx.load_texture(format!("plugin-picture-{}", file.display()), egui::ColorImage::from_rgba_unmultiplied([out_w, out_h], &rgba), egui::TextureOptions::LINEAR);
    Picture::Ready(texture, [out_w, out_h])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Origin;

    /// Every icon the guide names is one.
    #[test]
    fn every_named_icon_is_one() {
        for name in ICONS {
            assert!(icon(name).is_some(), "{name}");
        }
        assert!(icon("rocket").is_none());
    }

    fn frame(ctx: &egui::Context, plugins: &mut Plugins, input: egui::RawInput) -> Vec<PluginsAction> {
        let mut actions = Vec::new();
        let _ = ctx.run(input, |ctx| {
            actions.extend(docked_panels(ctx, plugins));
            actions.extend(panels(ctx, plugins));
        });
        actions
    }

    /// A panel of every new element lays out, floating and docked: the
    /// tree draws, tabs switch, a picture of its own folder shows, and
    /// nothing is sent to the plugin without the person doing something.
    #[test]
    fn a_panel_of_every_element_lays_out() {
        let root = std::env::temp_dir().join(format!("tequila-plugin-draw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("showcase");
        std::fs::create_dir_all(&dir).unwrap();
        // A 2x2 picture of its own.
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[255u8; 16]).unwrap();
        }
        std::fs::write(dir.join("swatch.png"), png).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            r##"{"id":"show.case","name":"Showcase","tequila":2,"main":"main.py","commands":[{"id":"open","panel":"float"},{"id":"dock","panel":"dock"}],
               "panels":[
                 {"id":"float","title":"Everything","width":380,"fields":[
                   {"type":"heading","text":"Heading"},
                   {"type":"tabs","id":"page","tabs":[
                     {"title":"Inputs","children":[
                       {"type":"slider","id":"s","label":"Size","min":0,"max":10,"default":5,"suffix":" mm","on_change":"size"},
                       {"type":"choice","id":"c","label":"Mood","options":["Calm","Loud"],"style":"buttons"},
                       {"type":"choice","id":"r","label":"Pick","options":["One","Two"],"style":"radio"},
                       {"type":"row","children":[{"type":"button","id":"a","label":"Go","command":"go","style":"primary","icon":"camera"},{"type":"button","id":"b","label":"Reset","command":"reset","style":"danger"}]}]},
                     {"title":"Show","children":[]}]},
                   {"type":"columns","children":[{"type":"progress","id":"p","value":0.4},{"type":"progress","id":"q"}]},
                   {"type":"group","title":"Pictures","children":[{"type":"grid","columns":2,"children":[{"type":"image","id":"i","path":"swatch.png","width":60,"height":60,"on_click":"pick"},{"type":"image","id":"j","path":""}]}]},
                   {"type":"section","title":"Folded","open":false,"children":[{"type":"label","text":"hidden","style":"warning"}]},
                   {"type":"table","id":"t","columns":["Part","Material"],"rows":[["Lid","Chrome"],["Base","Rubber"]],"select":"multi","on_select":"pick"},
                   {"type":"canvas","id":"k","height":120,"on_click":"aim","on_drag":"drag","shapes":[
                     {"shape":"rect","rect":[10,10,100,60],"fill":"accent","radius":4},{"shape":"circle","centre":[140,60],"radius":30,"stroke":[1,0,0]},
                     {"shape":"line","points":[[0,0],[280,120]],"color":"#33aa55"},{"shape":"polygon","points":[[200,10],[240,10],[220,40]],"fill":"success"},
                     {"shape":"text","text":"Key","at":[140,100],"align":"centre"},{"shape":"image","path":"swatch.png","rect":[240,80,270,110]}]},
                   {"type":"scroll","height":60,"children":[{"type":"label","text":"a"},{"type":"label","text":"b"},{"type":"separator"},{"type":"space","size":40}]}]},
                 {"id":"dock","title":"Docked","dock":"right","fields":[{"type":"label","text":"On the right","style":"strong"}]}]}"##,
        )
        .unwrap();
        let mut plugins = Plugins::load_from(vec![(root.clone(), Origin::User)], root.join("plugins.json"));
        assert!(plugins.problems.is_empty(), "{:?}", plugins.problems);
        plugins.open_panel("show.case", "float");
        plugins.open_panel("show.case", "dock");
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0));
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        for _ in 0..3 {
            assert!(frame(&ctx, &mut plugins, input()).is_empty(), "something was sent untouched");
        }
        let window = ctx.memory(|m| m.area_rect(egui::Id::new(("plugin-panel", "show.case", "float")))).expect("the floating panel is not on screen");
        assert!(window.height() > 400.0, "the panel's elements are missing: {window:?}");
        // The picture is read off the window's thread; give it a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(pictures().get(&ctx, &dir.join("swatch.png")), Picture::Ready(..)) {
            assert!(Instant::now() < deadline, "the plugin's own picture never loaded");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The docked panel takes the window's right edge.
        assert_eq!(plugins.panels.len(), 2);
        // A value the plugin sets through `set_panel` lands: a progress
        // bar's fraction, a label's text.
        let open = plugins.panels.iter_mut().find(|p| p.panel == "float").unwrap();
        assert!(open.set_values(vec![("p".into(), Value::Number(0.9)), ("q".into(), Value::Null)]).is_empty());
        assert!(matches!(open.spec.find("p").unwrap().kind, FieldKind::Progress { value: Some(v), .. } if (v - 0.9).abs() < 1e-9));
        // Its command values leave out what was given no id, and include
        // the tabs' page and the table's (empty) choice.
        let values: Vec<String> = open.command_values().into_iter().map(|(k, _)| k).collect();
        assert!(values.iter().all(|k| !k.starts_with('_')), "{values:?}");
        assert!(values.contains(&"page".to_string()) && values.contains(&"t".to_string()), "{values:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What fills a line, put in a row beside something else, does not
    /// push the panel wider frame after frame.
    #[test]
    fn a_row_does_not_widen_its_panel() {
        let spec = crate::plugin_panels::parse_panel(
            &tequila_format::json::parse(
                br#"{"id":"p","width":360,"fields":[{"type":"row","children":[
                    {"type":"choice","id":"c","label":"Ink","options":["Accent","Coral","Mint","Ink"],"style":"buttons"},
                    {"type":"progress","id":"g","value":0.5},{"type":"table","id":"t","rows":[["a"]]},{"type":"canvas","id":"k"},
                    {"type":"button","id":"b","label":"Clear","command":"clear"}]}]}"#,
            )
            .unwrap(),
            false,
        )
        .unwrap();
        let mut plugins = Plugins::load_from(Vec::new(), std::env::temp_dir().join("tequila-row-width-none.json"));
        plugins.panels.push(OpenPanel::new("x", spec));
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2400.0, 900.0));
        let width = |ctx: &egui::Context| ctx.memory(|m| m.area_rect(egui::Id::new(("plugin-panel", "x", "p")))).map(|r| r.width()).unwrap_or(0.0);
        for _ in 0..4 {
            frame(&ctx, &mut plugins, egui::RawInput { screen_rect: Some(screen), ..Default::default() });
        }
        let settled = width(&ctx);
        for _ in 0..20 {
            frame(&ctx, &mut plugins, egui::RawInput { screen_rect: Some(screen), ..Default::default() });
        }
        assert!(width(&ctx) <= settled + 1.0, "the panel grew from {settled} to {}", width(&ctx));
    }

    /// A row of a table clicked is chosen, and its plugin told which - in
    /// a panel that scrolls as well as the table.
    #[test]
    fn a_table_row_clicked_is_chosen() {
        let spec = crate::plugin_panels::parse_panel(
            &tequila_format::json::parse(br#"{"id":"p","width":400,"fields":[{"type":"table","id":"t","columns":["A"],"rows":[["one"],["two"],["three"]],"select":"single","on_select":"pick"}]}"#).unwrap(),
            false,
        )
        .unwrap();
        let mut plugins = Plugins::load_from(Vec::new(), std::env::temp_dir().join("tequila-table-click-none.json"));
        plugins.panels.push(OpenPanel::new("x", spec));
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 900.0));
        let input = |events: Vec<egui::Event>| egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        for _ in 0..3 {
            frame(&ctx, &mut plugins, input(Vec::new()));
        }
        let window = ctx.memory(|m| m.area_rect(egui::Id::new(("plugin-panel", "x", "p")))).expect("on screen");
        // Click down the window until a row is chosen.
        let mut row = None;
        let x = window.left() + 40.0;
        let mut y = window.top() + 30.0;
        let mut actions = Vec::new();
        while y < window.bottom() && row.is_none() {
            let pos = egui::pos2(x, y);
            frame(&ctx, &mut plugins, input(vec![egui::Event::PointerMoved(pos)]));
            frame(&ctx, &mut plugins, input(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() }]));
            actions = frame(&ctx, &mut plugins, input(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }]));
            row = plugins.panels[0].values.get("t").and_then(Value::as_f64);
            y += 6.0;
        }
        assert!(row.is_some(), "no click anywhere on the panel chose a row");
        assert!(actions.iter().any(|a| matches!(a, PluginsAction::Run { command, .. } if command == "pick")), "{actions:?}");
    }

    /// A drag on a canvas tells its plugin where it was pressed, where it
    /// went, and where it was let go - every time, so each stroke is its own.
    #[test]
    fn a_canvas_hears_each_drag_from_press_to_release() {
        let spec = crate::plugin_panels::parse_panel(
            &tequila_format::json::parse(br#"{"id":"p","width":400,"fields":[{"type":"canvas","id":"k","height":200,"on_drag":"drag"}]}"#).unwrap(),
            false,
        )
        .unwrap();
        let mut plugins = Plugins::load_from(Vec::new(), std::env::temp_dir().join("tequila-canvas-drag-none.json"));
        plugins.panels.push(OpenPanel::new("x", spec));
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 900.0));
        let input = |events: Vec<egui::Event>| egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        for _ in 0..3 {
            frame(&ctx, &mut plugins, input(Vec::new()));
        }
        let window = ctx.memory(|m| m.area_rect(egui::Id::new(("plugin-panel", "x", "p")))).expect("on screen");
        let kinds = |actions: &[PluginsAction]| -> Vec<String> {
            actions
                .iter()
                .filter_map(|a| match a {
                    PluginsAction::Run { values, .. } => values.iter().find(|(k, _)| k == "_event").and_then(|(_, e)| e.get("kind")).and_then(Value::as_str).map(str::to_string),
                    _ => None,
                })
                .collect()
        };
        for stroke in 0..2 {
            let start = egui::pos2(window.left() + 60.0, window.top() + 120.0 + 20.0 * stroke as f32);
            let mut heard = Vec::new();
            heard.extend(kinds(&frame(&ctx, &mut plugins, input(vec![egui::Event::PointerMoved(start)]))));
            heard.extend(kinds(&frame(&ctx, &mut plugins, input(vec![egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() }]))));
            for step in 1..6 {
                std::thread::sleep(Duration::from_millis(20));
                heard.extend(kinds(&frame(&ctx, &mut plugins, input(vec![egui::Event::PointerMoved(start + egui::vec2(30.0 * step as f32, 0.0))]))));
            }
            let end = start + egui::vec2(150.0, 0.0);
            heard.extend(kinds(&frame(&ctx, &mut plugins, input(vec![egui::Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }]))));
            heard.extend(kinds(&frame(&ctx, &mut plugins, input(Vec::new()))));
            assert_eq!(heard.first().map(String::as_str), Some("press"), "stroke {stroke}: {heard:?}");
            assert_eq!(heard.last().map(String::as_str), Some("release"), "stroke {stroke}: {heard:?}");
            assert!(heard.iter().any(|k| k == "drag"), "stroke {stroke}: {heard:?}");
        }
    }

    /// A change being dragged is sent a few times a second, with what
    /// happened in `_event`, and its last value is always sent.
    #[test]
    fn a_dragged_change_is_sent_a_few_times_a_second() {
        let spec = crate::plugin_panels::parse_panel(
            &tequila_format::json::parse(br#"{"id":"p","fields":[{"type":"slider","id":"s","min":0,"max":1,"on_change":"size","live":true}]}"#).unwrap(),
            false,
        )
        .unwrap();
        let mut open = OpenPanel::new("x", spec);
        let field = open.spec.find("s").unwrap().clone();
        let mut actions = Vec::new();
        for value in [0.1, 0.2, 0.3] {
            open.values.insert("s".into(), Value::Number(value));
            let mut draw = Draw { plugin: "x", panel: "p", folder: Path::new("."), values: &mut open.values, fired: Vec::new(), clicked: Vec::new() };
            draw.fire(&field, "change", false, &[]);
            let fired = std::mem::take(&mut draw.fired);
            send(&mut open, fired, Instant::now(), &mut actions);
        }
        assert_eq!(actions.len(), 1, "every frame of the drag was sent");
        match &actions[0] {
            PluginsAction::Run { command, values, .. } => {
                assert_eq!(command, "size");
                let event = values.iter().find(|(k, _)| k == "_event").map(|(_, v)| v.clone()).expect("no _event");
                assert_eq!(event.get("from").and_then(Value::as_str), Some("s"));
                assert_eq!(event.get("kind").and_then(Value::as_str), Some("change"));
            }
            other => panic!("{other:?}"),
        }
        assert!(open.live.get("s").is_some_and(|(_, pending)| pending.is_some()), "the last value is not waiting to be sent");
    }
}
