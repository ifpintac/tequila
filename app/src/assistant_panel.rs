//! The Assistant's panel: a chat, as the Claude and ChatGPT apps have one.
//!
//! From the top: the chat's title with the list of past chats, New chat,
//! and the button that moves the panel into a window of its own; the
//! conversation ([`crate::assistant_chat`]), or in an empty chat what could
//! be asked of the scene ([`crate::assistant_ideas`]); and the message box,
//! with what can go into a message on its left - files, the viewport as it
//! is, a part or material by name - and on its right who answers and how
//! hard it thinks, and Send.
//!
//! What the panel draws is the chat ([`tequila_ai::chat`]), whoever is
//! answering it. What it cannot do itself - start a request, answer a
//! question, take the viewport's picture - it hands back as an
//! [`Action`] for the application.

use crate::assistant::{Action, Around, Assistant, Backend, Setup};
use crate::assistant_agents as agents;
use crate::assistant_chat::{line, push, side, Viewing};
use crate::assistant_ideas::Facts;
use crate::attachments::Attachments;
use crate::attachments_ui;
use crate::icons::{self, Icon};
use crate::theme;
use crate::paste::{self, Pasted};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;
use tequila_ai::acp;
use tequila_ai::chat::{Picture, Summary};

/// Something of the scene a message can name: the selection, a part, a
/// material.
#[derive(Clone, Debug, PartialEq)]
pub struct Thing {
    /// Its name, as it is written after the `@`.
    pub label: String,
    /// What it is, in a word, for the list.
    pub kind: String,
    /// What the model is told it is: "Grille is part 12".
    pub context: String,
}

/// What the panel keeps between frames.
#[derive(Default)]
pub struct State {
    /// The view is being drawn on.
    pub drawing: bool,
    /// The list of past chats is showing, in place of the conversation.
    history: bool,
    /// The past chats, and when they were read from disk.
    past: Option<(std::time::Instant, Vec<Summary>)>,
    /// A chat asked to be deleted, waiting for a second click.
    deleting: Option<String>,
    /// Files, folders and pictures attached to the message being written.
    pub(crate) attached: Attachments,
    /// Watches the message box for files and pictures pasted into it.
    pasting: paste::Watch,
    /// Things named in the message being written.
    mentions: Vec<Thing>,
    /// The list of things to name is showing, opened by the button; which
    /// of them the arrow keys are on; and the `@` it was closed at with Esc.
    naming: bool,
    pointed: usize,
    unlisted: Option<usize>,
    /// Where that list was drawn last: a click in it takes the keyboard from
    /// the message box, and it has to stand until the click is over.
    listed: Option<egui::Rect>,
    /// Where the message box was drawn last, for the list above it.
    boxed: Option<egui::Rect>,
    /// Pictures as the graphics card holds them, by [`Picture::id`].
    textures: HashMap<u64, egui::TextureHandle>,
    /// Where the panel is in the main window, for a file dropped on it;
    /// nowhere while it is not shown there.
    pub(crate) rect: Option<egui::Rect>,
    /// What an install or a sign-in last said.
    notice: Option<String>,
    /// How tall each finished request was drawn, and at what width, by its
    /// first item: one out of sight only keeps its place. Of which chat.
    pub(crate) heights: HashMap<usize, (f32, f32)>,
    pub(crate) heights_of: String,
    /// Go down to the latest at the next chance.
    pub(crate) to_end: bool,
    /// When a line of the conversation was last opened or closed.
    pub(crate) toggled: Option<Instant>,
    /// The answer copied last, and when, for the tick that says so.
    pub(crate) copied: Option<(usize, Instant)>,
    /// A picture of the chat, open large.
    pub(crate) viewing: Option<Viewing>,
    /// What the ideas of an empty chat go by, and when it was looked at;
    /// how often other ideas were asked for; and what the model is told
    /// with one that was put in the message box to change.
    pub(crate) facts: Option<(Instant, Facts)>,
    pub(crate) others: usize,
    pub(crate) suggested: Option<String>,
    /// What past chats are looked through for, and their last pictures.
    search: String,
    covers: HashMap<PathBuf, Option<egui::TextureHandle>>,
}

/// `0:42`, `12:05`, `1:02:03`.
pub(crate) fn clock(elapsed: std::time::Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// `8 s`, `2 min 5 s`.
pub(crate) fn spoken(seconds: f32) -> String {
    let whole = seconds.round().max(1.0) as u64;
    match (whole / 60, whole % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// How long ago a chat was last touched: "5 min ago", "3 days ago".
fn ago(updated: u64, now: u64) -> String {
    let seconds = now.saturating_sub(updated);
    let many = |n: u64, one: &str, more: &str| if n == 1 { format!("1 {one} ago") } else { format!("{n} {more} ago") };
    match seconds {
        0..=59 => "just now".into(),
        60..=3_599 => many(seconds / 60, "min", "min"),
        3_600..=86_399 => many(seconds / 3_600, "hour", "hours"),
        86_400..=2_591_999 => many(seconds / 86_400, "day", "days"),
        _ => many(seconds / 2_592_000, "month", "months"),
    }
}

/// Whether a past chat has every one of `words` in its title or in what the
/// person wrote.
fn holds(chat: &Summary, words: &[String]) -> bool {
    let (title, said) = (chat.title.to_lowercase(), chat.words.to_lowercase());
    words.iter().all(|word| title.contains(word) || said.contains(word))
}

/// When a chat was last touched, as the list says it.
fn day(updated: u64, now: u64) -> &'static str {
    match now.saturating_sub(updated) / 86_400 {
        0 => "Today",
        1 => "Yesterday",
        2..=6 => "This week",
        _ => "Earlier",
    }
}

/// The longest side a picture of the conversation is kept at on the
/// graphics card: as large as the largest is drawn there, on a display of
/// two pixels to a point.
const DRAWN: usize = 440;

/// How large a PNG is, read from its first bytes: enough to leave the room
/// for a picture that is not on screen yet.
pub(crate) fn png_size(png_bytes: &[u8]) -> Option<egui::Vec2> {
    let side = |at: usize| Some(u32::from_be_bytes(png_bytes.get(at..at + 4)?.try_into().ok()?) as f32);
    let (width, height) = (side(16)?, side(20)?);
    (png_bytes.starts_with(b"\x89PNG") && width >= 1.0 && height >= 1.0).then(|| egui::vec2(width, height))
}

/// A PNG as a picture egui can draw, its longest side no more than `limit`.
pub(crate) fn decode(png_bytes: &[u8], limit: usize) -> Option<egui::ColorImage> {
    let (width, height, rgba) = crate::assistant::read_png(png_bytes)?;
    let (width, height, rgba) = crate::render_window::shrink(width, height, &rgba, limit);
    Some(egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba))
}

/// A small button that is only its icon, for the header and the message
/// box: quiet until the pointer is on it.
pub(crate) fn quiet(ui: &mut egui::Ui, icon: Icon, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = theme::p();
        let enabled = ui.is_enabled();
        let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), enabled && response.hovered(), 0.1);
        let fill = if on { p.control } else { p.hover.gamma_multiply(ease) };
        ui.painter().rect_filled(rect, 6.0, fill);
        let colour = if enabled { theme::mix(p.text_dim, p.text, ease.max(if on { 1.0 } else { 0.0 })) } else { p.text_faint };
        icons::paint(ui.painter(), egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(15.0)), icon, colour);
    }
    response
}

/// A menu over `button`, its right bottom corner at `corner`, while `id` is
/// the open popup: any click closes it, as Esc does.
fn popup_above(ui: &egui::Ui, id: egui::Id, button: &egui::Response, corner: egui::Pos2, contents: impl FnOnce(&mut egui::Ui)) {
    if !ui.memory(|m| m.is_popup_open(id)) {
        return;
    }
    egui::Area::new(id).kind(egui::UiKind::Popup).order(egui::Order::Foreground).pivot(egui::Align2::RIGHT_BOTTOM).fixed_pos(corner).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), contents));
    });
    if button.clicked_elsewhere() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        ui.memory_mut(|m| m.close_popup());
    }
}

/// The button that opens the list of things to name.
fn at_sign(ui: &mut egui::Ui, on: bool) -> egui::Response {
    let p = theme::p();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
    let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), on || response.hovered(), 0.1);
    ui.painter().rect_filled(rect, 6.0, p.hover.gamma_multiply(ease));
    ui.painter().text(rect.center() - egui::vec2(0.0, 0.5), egui::Align2::CENTER_CENTER, "@", egui::FontId::proportional(15.0), theme::mix(p.text_dim, p.text, ease));
    response
}

/// A small heading over a group in a menu or a list.
fn heading(ui: &mut egui::Ui, text: &str) {
    let p = theme::p();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 21.0), egui::Sense::hover());
    line(ui, egui::pos2(rect.left() + 8.0, rect.center().y), rect.width() - 12.0, text, theme::bold(11.5), p.text_dim);
}

fn rule(ui: &mut egui::Ui) {
    ui.add_space(5.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::p().line);
    ui.add_space(5.0);
}

/// A choice in the menu of who answers: its name, a line about it, and a
/// tick on the one chosen.
fn option(ui: &mut egui::Ui, name: &str, about: &str, on: bool) -> bool {
    let p = theme::p();
    let height = if about.is_empty() { 29.0 } else { 43.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name));
    if response.hovered() {
        ui.painter().rect_filled(rect, 7.0, p.hover);
    } else if on {
        ui.painter().rect_filled(rect, 7.0, p.accent_fill);
    }
    let (left, width) = (rect.left() + 9.0, rect.width() - 40.0);
    let middle = if about.is_empty() { rect.center().y } else { rect.top() + 14.0 };
    line(ui, egui::pos2(left, middle), width, name, if on { theme::bold(13.0) } else { egui::FontId::proportional(13.0) }, p.text);
    if !about.is_empty() {
        line(ui, egui::pos2(left, rect.top() + 30.0), width, about, egui::FontId::proportional(11.5), p.text_dim);
    }
    if on {
        icons::paint(ui.painter(), egui::Rect::from_center_size(egui::pos2(rect.right() - 17.0, rect.center().y), egui::Vec2::splat(14.0)), Icon::Check, p.accent_text);
    }
    let clicked = response.clicked();
    // In full, where the line has no room for it.
    if about.chars().count() > 40 {
        response.on_hover_text(about);
    }
    clicked
}

/// A short choice among a few in a row.
fn chip(ui: &mut egui::Ui, name: &str, about: &str, on: bool) -> bool {
    let p = theme::p();
    let colour = if on { p.on_accent } else { p.text };
    let galley = ui.painter().layout_no_wrap(name.to_string(), if on { theme::bold(12.0) } else { egui::FontId::proportional(12.0) }, colour);
    let (rect, response) = ui.allocate_exact_size(galley.size() + egui::vec2(18.0, 10.0), egui::Sense::click());
    ui.painter().rect_filled(rect, rect.height() / 2.0, if on { p.accent } else if response.hovered() { p.hover } else { p.control });
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, colour);
    let clicked = response.clicked();
    if !about.is_empty() {
        response.on_hover_text(about);
    }
    clicked
}

impl State {
    /// Show the list of past chats, or go back to the conversation.
    pub(crate) fn toggle_history(&mut self) {
        self.show_history(!self.history);
    }

    pub(crate) fn show_history(&mut self, show: bool) {
        self.history = show;
        self.past = None;
    }

    pub(crate) fn texture(&mut self, ctx: &egui::Context, picture: &Picture) -> Option<egui::TextureHandle> {
        if let Some(texture) = self.textures.get(&picture.id) {
            return Some(texture.clone());
        }
        let image = decode(&picture.png, DRAWN)?;
        let texture = ctx.load_texture(format!("assistant-picture-{}", picture.id), image, egui::TextureOptions::LINEAR);
        self.textures.insert(picture.id, texture.clone());
        Some(texture)
    }

    /// What the model is told of the things of the scene `text` names; the
    /// next message starts with none.
    pub(crate) fn named(&mut self, text: &str) -> String {
        self.naming = false;
        self.unlisted = None;
        let named: Vec<String> = std::mem::take(&mut self.mentions).into_iter().filter(|thing| text.contains(&format!("@{}", thing.label))).map(|thing| thing.context).collect();
        let named = (!named.is_empty()).then(|| format!("(In this scene: {}.)", named.join("; ")));
        self.suggested.take().into_iter().chain(named).collect::<Vec<_>>().join("\n")
    }

    /// A message is back in the box, as `input`: what its names stand for
    /// is kept with it, and they are not asked about again.
    pub(crate) fn recall(&mut self, context: &str, input: &str) {
        if !context.is_empty() {
            self.suggested = Some([context].into_iter().chain(self.suggested.as_deref()).collect::<Vec<_>>().join("\n"));
        }
        self.unlisted = input.rfind('@');
    }

    /// Forget drawn pictures no chat on screen has any more.
    pub(crate) fn forget_textures(&mut self, kept: &HashSet<u64>) {
        self.textures.retain(|id, _| kept.contains(id));
    }
}

impl Assistant {
    /// What the model picker says is answering.
    pub(crate) fn answering(&self) -> String {
        let name = match self.backend() {
            Some(Backend::Agent(kind)) => match self.agent.as_ref().and_then(|(_, agent)| agent.setting("model")) {
                // The model's own name, with whose it is where it does not
                // say: "Sonnet" as "Claude Sonnet".
                Some(model) if model.current_name().to_lowercase().contains(&kind.name().to_lowercase()) => model.current_name().to_string(),
                Some(model) => format!("{} {}", kind.name(), model.current_name()),
                None => kind.name().to_string(),
            },
            Some(Backend::Provider(provider)) if provider.model.is_empty() => provider.name,
            Some(Backend::Provider(provider)) => provider.model,
            None => "Choose an AI".into(),
        };
        // Short enough to leave the row's other buttons their room.
        if name.chars().count() > 22 {
            format!("{}\u{2026}", name.chars().take(21).collect::<String>().trim_end())
        } else {
            name
        }
    }

    /// Attach files and folders to the message being written: dropped,
    /// picked, pasted, or named by a script. They are read at once, and
    /// sent when the person sends the message.
    pub fn attach(&mut self, paths: impl IntoIterator<Item = std::path::PathBuf>) {
        for path in paths {
            self.panel.attached.add(&path);
        }
        self.open = true;
        self.focus_input = true;
        self.panel.show_history(false);
    }

    /// Whether files let go of at `at` in the main window are for the
    /// message box.
    pub fn takes_drop(&self, at: Option<egui::Pos2>) -> bool {
        self.open && self.panel.rect.zip(at).is_some_and(|(rect, at)| rect.contains(at))
    }

    /// In a window of its own, everything dropped is for the message.
    fn own_window_drops(&mut self, ui: &egui::Ui) {
        let (held, dropped) = ui.input(|i| (i.raw.hovered_files.len(), i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect::<Vec<_>>()));
        if held > 0 {
            let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("assistant-file-drop")));
            attachments_ui::drop_sign(&painter, ui.ctx().screen_rect(), held, true);
        }
        if !dropped.is_empty() {
            self.attach(dropped);
        }
    }

    /// The panel. `things` lists what a message can name with `@`, asked
    /// for only while that list is open; `scene` what the ideas go by, only
    /// while the chat is empty.
    pub fn show(&mut self, ui: &mut egui::Ui, can_undo_turn: bool, around: &Around, things: &dyn Fn() -> Vec<Thing>, scene: &dyn Fn() -> Facts) -> Action {
        let mut action = Action::None;
        if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
            self.panel.rect = Some(ui.max_rect());
        } else {
            self.own_window_drops(ui);
        }
        let p = theme::p();
        let working = self.is_working();

        // An agent chosen and not yet started is started as the panel
        // opens: its models are what the picker lists, and what it still
        // needs - installing, signing in - is said before anything is asked.
        if let (Some(Backend::Agent(kind)), None, None, false, false) = (self.backend(), &self.agent, &self.setup, working, self.rested) {
            self.start_agent(kind, around);
        }

        let header = egui::TopBottomPanel::top("assistant-header").show_separator_line(false).frame(egui::Frame::none().inner_margin(egui::Margin { left: 8.0, right: 8.0, top: 8.0, bottom: 7.0 })).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let (icon, hint) = if self.panel.history { (Icon::ChevronLeft, "Back to the chat") } else { (Icon::History, "Past chats") };
                if quiet(ui, icon, false).on_hover_text(hint).clicked() {
                    self.panel.toggle_history();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if quiet(ui, Icon::Close, false).on_hover_text("Close the Assistant").clicked() {
                        action = Action::Close;
                    }
                    let (icon, hint) = if self.detached { (Icon::PanelRight, "Back beside the viewport") } else { (Icon::ExternalLink, "Open in its own window") };
                    if quiet(ui, icon, false).on_hover_text(hint).clicked() {
                        action = Action::Detach(!self.detached);
                    }
                    if quiet(ui, Icon::NewChat, false).on_hover_text("New chat").clicked() {
                        action = Action::NewChat;
                        self.panel.show_history(false);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(3.0);
                        let title = if self.panel.history {
                            "Chats".to_string()
                        } else if self.chat.title.is_empty() {
                            "New chat".to_string()
                        } else {
                            self.chat.title.clone()
                        };
                        ui.add(egui::Label::new(egui::RichText::new(title).font(theme::bold(13.5)).color(p.text)).truncate());
                    });
                });
            });
        });
        ui.painter().hline(header.response.rect.x_range(), header.response.rect.bottom(), egui::Stroke::new(1.0_f32, p.line));

        if !self.panel.history {
            let sides = side(ui.available_width());
            egui::TopBottomPanel::bottom("assistant-prompt").show_separator_line(false).frame(egui::Frame::none().inner_margin(egui::Margin { left: sides - 4.0, right: sides - 4.0, top: 4.0, bottom: 12.0 })).show_inside(ui, |ui| {
                self.lineup(ui);
                self.message_box(ui, around, things, &mut action);
            });
        }

        egui::CentralPanel::default().frame(egui::Frame::none()).show_inside(ui, |ui| {
            if self.panel.history {
                self.history(ui, &mut action);
            } else {
                self.conversation(ui, around, scene, can_undo_turn, &mut action);
            }
        });
        if matches!(action, Action::Send | Action::Ask { .. }) {
            self.panel.to_end = true;
        }
        action
    }

    /// The word being written after an `@`, and where that is, unless it is
    /// a name already chosen.
    fn naming_word(&self) -> Option<(usize, String)> {
        let at = self.input.rfind('@').filter(|at| self.panel.unlisted != Some(*at))?;
        let word = &self.input[at + 1..];
        // An `@` inside a word is an address, not a name.
        let starts = self.input[..at].chars().next_back().is_none_or(char::is_whitespace);
        (starts && word.len() < 30 && !word.contains('\n') && !self.panel.mentions.iter().any(|named| word.starts_with(&named.label))).then(|| (at, word.to_string()))
    }

    /// Put `thing`'s name in the message, in place of what was written of it.
    fn name(&mut self, thing: Thing) {
        if let Some((at, _)) = self.naming_word() {
            self.input.truncate(at);
        }
        if !self.input.is_empty() && !self.input.ends_with([' ', '\n']) {
            self.input.push(' ');
        }
        self.input.push_str(&format!("@{} ", thing.label));
        self.panel.mentions.push(thing);
        self.panel.naming = false;
        self.focus_input = true;
    }

    /// What can be named, over the message box: the arrow keys and Enter
    /// choose from it while a name is being written. The name chosen.
    fn names(&mut self, ui: &mut egui::Ui, writing: bool, things: &dyn Fn() -> Vec<Thing>) -> Option<Thing> {
        const MOST: usize = 8;
        let within = self.panel.listed.take().is_some_and(|listed| ui.input(|i| i.pointer.latest_pos()).is_some_and(|at| listed.contains(at)));
        let word = self.naming_word().filter(|_| writing || within);
        if word.is_none() && !self.panel.naming {
            self.panel.pointed = 0;
            return None;
        }
        let filter = word.as_ref().map(|(_, word)| word.trim().to_lowercase()).unwrap_or_default();
        let mut matching: Vec<Thing> = things().into_iter().filter(|thing| filter.is_empty() || thing.label.to_lowercase().contains(&filter)).collect();
        // What starts with it before what only has it in it.
        matching.sort_by_key(|thing| !thing.label.to_lowercase().starts_with(&filter));
        let more = matching.len().saturating_sub(MOST);
        matching.truncate(MOST);
        if matching.is_empty() && !self.panel.naming {
            return None;
        }
        let key = |ui: &mut egui::Ui, key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let mut chosen = None;
        if writing || self.panel.naming {
            if key(ui, egui::Key::Escape) {
                self.panel.naming = false;
                self.panel.unlisted = word.map(|(at, _)| at);
                return None;
            }
            let count = matching.len().max(1);
            if key(ui, egui::Key::ArrowDown) {
                self.panel.pointed = (self.panel.pointed + 1) % count;
            }
            if key(ui, egui::Key::ArrowUp) {
                self.panel.pointed = (self.panel.pointed + count - 1) % count;
            }
            self.panel.pointed = self.panel.pointed.min(count - 1);
            if !matching.is_empty() && (key(ui, egui::Key::Enter) || key(ui, egui::Key::Tab)) {
                chosen = matching.get(self.panel.pointed).cloned();
            }
        }
        let p = theme::p();
        let over = self.panel.boxed.unwrap_or_else(|| ui.max_rect());
        let shown = egui::Area::new(ui.id().with("assistant-names")).order(egui::Order::Foreground).pivot(egui::Align2::LEFT_BOTTOM).fixed_pos(over.left_top() - egui::vec2(0.0, 6.0)).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).inner_margin(6.0).show(ui, |ui| {
                ui.set_width(over.width() - 14.0);
                ui.spacing_mut().item_spacing.y = 1.0;
                if matching.is_empty() {
                    ui.label(egui::RichText::new("Nothing in the scene to name yet.").size(12.0).color(p.text_dim));
                }
                for (index, thing) in matching.iter().enumerate() {
                    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 27.0), egui::Sense::click());
                    let moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
                    if response.hovered() && moved {
                        self.panel.pointed = index;
                    }
                    if self.panel.pointed == index {
                        ui.painter().rect_filled(rect, 6.0, p.accent_fill);
                    }
                    let icon = match thing.kind.as_str() {
                        "part" => Icon::Part,
                        "group" => Icon::Group,
                        "material" => Icon::Material,
                        _ => Icon::Pointer,
                    };
                    icons::paint(ui.painter(), egui::Rect::from_center_size(egui::pos2(rect.left() + 15.0, rect.center().y), egui::Vec2::splat(14.0)), icon, p.text_dim);
                    let kind = ui.painter().text(rect.right_center() - egui::vec2(8.0, 0.0), egui::Align2::RIGHT_CENTER, &thing.kind, egui::FontId::proportional(11.5), p.text_dim);
                    line(ui, egui::pos2(rect.left() + 30.0, rect.center().y), kind.left() - rect.left() - 38.0, &thing.label, egui::FontId::proportional(13.0), p.text);
                    if response.clicked() {
                        chosen = Some(thing.clone());
                    }
                }
                if more > 0 {
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(format!("  and {more} more: write a few letters of the name")).size(11.5).color(p.text_dim));
                }
            });
        });
        self.panel.listed = Some(shown.response.rect);
        chosen
    }

    /// The message box: what is attached, the words, and the row under
    /// them - what can be added on the left, who answers on the right.
    fn message_box(&mut self, ui: &mut egui::Ui, around: &Around, things: &dyn Fn() -> Vec<Thing>, action: &mut Action) {
        let p = theme::p();
        let working = self.is_working();
        let id = ui.make_persistent_id("assistant-input");
        let writing = ui.memory(|m| m.has_focus(id));
        // The list of names has the keys first: its Enter chooses a name.
        if let Some(thing) = self.names(ui, writing, things) {
            self.name(thing);
        }
        // In an empty box the up arrow fetches the last message lined up.
        if writing && self.input.is_empty() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
            if let Some(last) = self.later.items.last().map(|later| later.id) {
                self.take_back(last);
            }
        }
        // Enter sends; Shift+Enter is a new line.
        let enter = writing && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        if writing {
            match ui.input_mut(|i| self.panel.pasting.frame(i, std::time::Instant::now(), paste::clipboard)) {
                Some(Pasted::Files(paths)) => self.attach(paths),
                Some(Pasted::Picture { width, height, rgba }) => {
                    self.panel.attached.add_picture("Pasted picture", width, height, &rgba);
                }
                None => {}
            }
        }
        let mut send = false;
        let lit = ui.ctx().animate_bool_with_time(id.with("lit"), writing, 0.12);
        let edge = egui::Stroke::new(1.0 + 0.25 * lit, theme::mix(p.line_strong, p.accent, 0.75 * lit));
        let shown = egui::Frame::none().fill(if p.dark { p.field } else { p.card }).rounding(16.0).stroke(edge).inner_margin(egui::Margin { left: 9.0, right: 8.0, top: 10.0, bottom: 7.0 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(notice) = self.panel.notice.clone().or(self.panel.attached.notice.clone()) {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(notice).small().color(p.danger)).wrap());
                    if ui.small_button("OK").clicked() {
                        self.panel.notice = None;
                        self.panel.attached.notice = None;
                    }
                });
            }
            // What is attached, each with a way to take it off again, and
            // where it will go.
            if !self.panel.attached.is_empty() {
                attachments_ui::attached(ui, &mut self.panel, action);
                ui.add_space(3.0);
                if let Some(goes) = self.goes() {
                    ui.add(egui::Label::new(egui::RichText::new(goes).size(11.0).color(theme::dim())).wrap());
                }
                ui.add_space(4.0);
            }
            // As tall as its words, to a point: a long message scrolls
            // rather than push the conversation out of the panel.
            let tallest = (ui.ctx().screen_rect().height() * 0.3).clamp(90.0, 260.0);
            let response = egui::ScrollArea::vertical().id_salt("assistant-writing").max_height(tallest).auto_shrink([false, true]).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.input)
                        .id(id)
                        .frame(false)
                        .font(egui::FontId::proportional(13.5))
                        .margin(egui::Margin { left: 5.0, right: 4.0, top: 1.0, bottom: 3.0 })
                        .desired_rows(1)
                        .desired_width(f32::INFINITY)
                        .hint_text(egui::RichText::new(if working { "Add something else\u{2026}" } else { "Ask for anything" }).color(p.text_dim)),
                )
            });
            let response = response.inner;
            if self.panel.listed.is_some() {
                // Esc closes the list and Tab chooses from it, where either
                // would take the keyboard from the box.
                let filter = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
                ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
            }
            if std::mem::take(&mut self.focus_input) {
                response.request_focus();
                // After what is there, to go on writing.
                let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                let end = egui::text::CCursor::new(self.input.chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.store(ui.ctx(), id);
            }
            if self.input.is_empty() {
                self.panel.suggested = None;
                self.panel.unlisted = None;
            }
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let picked = attachments_ui::add_button(ui);
                if !picked.is_empty() {
                    self.attach(picked);
                }
                if quiet(ui, Icon::Camera, false).on_hover_text("Add a picture of the view as it is now").clicked() {
                    *action = Action::SendViewport;
                }
                let says = if self.panel.drawing { "Stop drawing on the view" } else { "Draw on the view to show what you mean: circle a part, point at it, write on it" };
                if quiet(ui, Icon::Marker, self.panel.drawing).on_hover_text(says).clicked() {
                    *action = Action::Draw;
                }
                if at_sign(ui, self.panel.naming).on_hover_text("Name a part, a material or the selection").clicked() {
                    self.panel.naming = !self.panel.naming;
                    self.panel.unlisted = None;
                    self.focus_input = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Send, or Stop while it works: one round button. With
                    // something written meanwhile, both.
                    let ready = !self.input.trim().is_empty() || self.panel.attached.sendable();
                    if !working || ready {
                        let (rect, button) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
                        let ease = ui.ctx().animate_bool_with_time(button.id.with("ease"), ready, 0.12);
                        let fill = theme::mix(p.control, p.accent, ease);
                        ui.painter().circle_filled(rect.center(), 15.0, if ready && button.hovered() { theme::mix(fill, p.text, 0.14) } else { fill });
                        let ink = theme::mix(p.text_dim, p.on_accent, ease);
                        if self.sending {
                            ui.put(rect.shrink(7.0), egui::Spinner::new().size(16.0).color(ink));
                        } else {
                            icons::paint(ui.painter(), egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(16.0)), Icon::ArrowUp, ink);
                        }
                        let button = button.on_hover_text(match (self.sending, working) {
                            (true, _) => "Sends when your files have been read. Click to wait.",
                            (_, true) => "Add this to what it is doing (Enter)",
                            _ => "Send (Enter)",
                        });
                        if self.sending && button.clicked() {
                            self.sending = false;
                        } else if ready && (button.clicked() || enter) {
                            send = true;
                        }
                    }
                    if working {
                        // The one thing to press while nothing is written;
                        // quieter beside Send.
                        let (rect, button) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::click());
                        let fill = if ready { p.control } else { p.accent };
                        ui.painter().circle_filled(rect.center(), 15.0, if button.hovered() { theme::mix(fill, p.text, 0.14) } else { fill });
                        ui.painter().rect_filled(egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(10.0)), 2.5, if ready { p.text } else { p.on_accent });
                        if button.on_hover_text("Stop").clicked() {
                            *action = Action::Stop;
                        }
                    }
                    ui.add_space(4.0);
                    self.who_answers(ui, around);
                });
            });
        });
        self.panel.boxed = Some(shown.response.rect);
        // Anywhere in the box is a place to start writing.
        if !writing && ui.input(|i| i.pointer.primary_clicked()) && ui.rect_contains_pointer(shown.response.rect) && ui.ctx().memory(|m| m.focused().is_none()) && ui.ctx().dragged_id().is_none() {
            let below = ui.input(|i| i.pointer.interact_pos()).is_some_and(|at| at.y > shown.response.rect.bottom() - 40.0);
            self.focus_input |= !below;
        }
        if send && !self.sending {
            *action = Action::Send;
        }
    }

    /// Where what is attached will go, and when: said before it does.
    fn goes(&self) -> Option<String> {
        if self.sending {
            return Some("Sending as soon as your files have been read\u{2026}".into());
        }
        let reader = self.reader()?;
        let mut goes = if reader.local {
            format!("{} reads this on your computer. Nothing is sent over the internet.", reader.name)
        } else {
            format!("Goes to {} when you press Send.", reader.name)
        };
        if self.sees() == Some(false) {
            goes.push_str(" It can't see pictures, so it only gets the words.");
        }
        Some(goes)
    }

    /// How hard the model thinks, where the one answering offers a choice.
    fn thinking(&self) -> Option<acp::Setting> {
        // Only that of the agent that is chosen: another's may still be
        // running.
        let Some(Backend::Agent(kind)) = self.backend() else { return None };
        let (_, agent) = self.agent.as_ref().filter(|(running, _)| *running == kind)?;
        agent.setting("thought_level").cloned()
    }

    /// Who answers, as one quiet word with a menu behind it: the agent's own
    /// models while it runs, each connected provider, how hard it thinks,
    /// and the way to connect more.
    fn who_answers(&mut self, ui: &mut egui::Ui, around: &Around) {
        let p = theme::p();
        let working = self.is_working();
        let thinking = self.thinking();
        let mut label = self.answering();
        if let Some(level) = &thinking {
            label = format!("{label} \u{b7} {}", level.current_name());
        }
        // Its words, cut to the room there is, and a chevron.
        let mut job = egui::text::LayoutJob::simple_singleline(label, egui::FontId::proportional(12.0), egui::Color32::PLACEHOLDER);
        job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width() - 30.0).clamp(20.0, 260.0));
        let galley = ui.fonts(|f| f.layout_job(job));
        let (rect, button) = ui.allocate_exact_size(egui::vec2(galley.size().x + 27.0, 26.0), egui::Sense::click());
        button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, "Who answers"));
        let menu = ui.id().with("assistant-who");
        let open = ui.memory(|m| m.is_popup_open(menu));
        let ease = ui.ctx().animate_bool_with_time(button.id.with("ease"), button.hovered() || open, 0.1);
        let ink = theme::mix(p.text_dim, p.text, ease);
        ui.painter().rect_filled(rect, 7.0, p.hover.gamma_multiply(ease));
        ui.painter().galley(egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, ink);
        icons::paint(ui.painter(), egui::Rect::from_center_size(egui::pos2(rect.right() - 11.0, rect.center().y), egui::Vec2::splat(12.0)), Icon::ChevronDown, ink);
        let button = button.on_hover_text("Who answers, and how hard it thinks");
        if button.clicked() {
            ui.memory_mut(|m| m.toggle_popup(menu));
        }

        let mut chosen: Option<(Backend, Option<(String, String)>)> = None;
        let mut level = None;
        let mut connections = false;
        let tallest = (ui.ctx().screen_rect().height() - 180.0).clamp(160.0, 520.0);
        let right = self.panel.boxed.map_or(rect.right(), |boxed| boxed.right());
        popup_above(ui, menu, &button, egui::pos2(right, rect.top() - 6.0), |ui| {
            ui.set_width(278.0);
            ui.spacing_mut().item_spacing.y = 1.0;
            let current = self.backend();
            egui::ScrollArea::vertical().max_height(tallest).show(ui, |ui| {
                for kind in agents::Kind::ALL {
                    let on = current == Some(Backend::Agent(kind));
                    let running = self.agent.as_ref().filter(|(running, _)| *running == kind).and_then(|(_, agent)| agent.setting("model"));
                    match running {
                        Some(model) => {
                            let mut group = "";
                            heading(ui, kind.name());
                            for choice in &model.choices {
                                if choice.group != group && !choice.group.is_empty() {
                                    heading(ui, &choice.group);
                                }
                                group = &choice.group;
                                if option(ui, &choice.name, &choice.description, on && model.current == choice.value) {
                                    chosen = Some((Backend::Agent(kind), Some((model.id.clone(), choice.value.clone()))));
                                }
                            }
                            ui.add_space(5.0);
                        }
                        None => {
                            if option(ui, kind.name(), "", on) {
                                chosen = Some((Backend::Agent(kind), None));
                            }
                        }
                    }
                }
                if !self.settings.providers.is_empty() {
                    ui.add_space(5.0);
                    heading(ui, "Your keys and this computer");
                    for provider in &self.settings.providers {
                        if option(ui, &provider.name, &provider.model, current.as_ref().is_some_and(|c| c.id() == provider.id)) {
                            chosen = Some((Backend::Provider(provider.clone()), None));
                        }
                    }
                }
            });
            if let Some(thinking) = &thinking {
                rule(ui);
                heading(ui, "How hard it thinks");
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                    ui.add_space(6.0);
                    for choice in &thinking.choices {
                        if chip(ui, &choice.name, &choice.description, choice.value == thinking.current) {
                            level = Some(choice.value.clone());
                        }
                    }
                });
                ui.add_space(3.0);
            }
            rule(ui);
            connections = option(ui, "Connections\u{2026}", "", false);
            if working {
                ui.add_space(2.0);
                ui.label(egui::RichText::new("  Another can be chosen once it has finished.").size(11.5).color(p.text_dim));
            }
        });
        if connections {
            self.set_providers_open(true);
        }
        if let (Some(value), Some(level), Some(Backend::Agent(kind))) = (level, thinking, self.backend()) {
            self.settings.choices.insert(format!("{}/thought_level", kind.id()), value.clone());
            self.save_settings();
            if let Some((_, agent)) = &mut self.agent {
                agent.set(&level.id, &value);
            }
        }
        if let Some((backend, setting)) = chosen.filter(|_| !working) {
            self.choose(&backend);
            if let (Backend::Agent(kind), Some((setting, value))) = (&backend, setting) {
                self.settings.choices.insert(format!("{}/model", kind.id()), value.clone());
                self.save_settings();
                if let Some((_, agent)) = &mut self.agent {
                    agent.set(&setting, &value);
                }
            }
            if let (Backend::Agent(kind), None) = (&backend, &self.agent) {
                self.start_agent(*kind, around);
            }
        }
    }

    /// The past chats, newest first, under the day they were last touched:
    /// each with its last picture, who answered it and when.
    fn history(&mut self, ui: &mut egui::Ui, action: &mut Action) {
        let p = theme::p();
        let stale = self.panel.past.as_ref().is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_secs(10));
        if stale {
            let chats = self.store.as_ref().map(|store| store.list()).unwrap_or_default();
            self.panel.past = Some((Instant::now(), chats));
        }
        let chats = self.panel.past.as_ref().map(|(_, chats)| chats.clone()).unwrap_or_default();
        if chats.is_empty() {
            theme::empty_state(ui, Icon::History, p.accent_text, "No chats yet", "What you ask the Assistant is kept here, to open again and carry on.");
            return;
        }
        let sides = side(ui.available_width());
        egui::Frame::none().inner_margin(egui::Margin { left: sides, right: sides, top: 10.0, bottom: 6.0 }).show(ui, |ui| {
            theme::search_field(ui, &mut self.panel.search, "Search your chats");
        });
        let wanted: Vec<String> = self.panel.search.to_lowercase().split_whitespace().map(str::to_string).collect();
        let found: Vec<&Summary> = chats.iter().filter(|chat| holds(chat, &wanted)).collect();
        let now = tequila_ai::chat::now();
        let mut ready = true;
        egui::ScrollArea::vertical().id_salt("assistant-history").auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::none().inner_margin(egui::Margin { left: sides - 6.0, right: sides - 6.0, top: 0.0, bottom: 14.0 }).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if found.is_empty() {
                    theme::empty_state(ui, Icon::SearchX, p.text_dim, "Nothing found", "No chat has those words in it.");
                }
                let mut group = "";
                for chat in found {
                    let when = day(chat.updated, now);
                    if when != group {
                        ui.add_space(if group.is_empty() { 2.0 } else { 12.0 });
                        heading(ui, when);
                        group = when;
                    }
                    self.past_chat(ui, chat, now, &mut ready, action);
                }
            });
        });
        if !ready {
            ui.ctx().request_repaint();
        }
    }

    /// One past chat in the list. `ready` is unset by the first picture read
    /// this frame: the next is read in the next one, so a long list opens at
    /// once and fills in.
    fn past_chat(&mut self, ui: &mut egui::Ui, chat: &Summary, now: u64, ready: &mut bool, action: &mut Action) {
        let p = theme::p();
        let id = ui.id().with(("past", &chat.id));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), egui::Sense::hover());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let response = ui.interact(rect, id, egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let title = if chat.title.is_empty() { "Untitled" } else { chat.title.as_str() };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
        let over = ui.rect_contains_pointer(rect);
        let open = chat.id == self.chat.id;
        let ease = ui.ctx().animate_bool_with_time(id.with("ease"), over, 0.1);
        ui.painter().rect_filled(rect, 10.0, if open { theme::mix(p.panel, p.accent, 0.13 + 0.05 * ease) } else { p.hover.gamma_multiply(ease * 0.8) });

        let cover = egui::Rect::from_min_size(rect.min + egui::vec2(7.0, 6.0), egui::Vec2::splat(44.0));
        let texture = chat.picture.as_ref().and_then(|path| match self.panel.covers.get(path) {
            Some(cover) => cover.clone(),
            None if *ready => {
                *ready = false;
                let image = std::fs::read(path).ok().and_then(|png| decode(&png, 128));
                let texture = image.map(|image| ui.ctx().load_texture("assistant-chat-cover", image, egui::TextureOptions::LINEAR));
                self.panel.covers.insert(path.clone(), texture.clone());
                texture
            }
            None => None,
        });
        match texture {
            Some(texture) => crate::assistant_chat::picture(ui, cover, &texture, false),
            None => {
                ui.painter().rect_filled(cover, 8.0, p.control);
                icons::paint(ui.painter(), cover.shrink(14.0), Icon::Assistant, p.text_faint);
            }
        }

        // Deleting is asked once more, in the same place.
        let deleting = self.panel.deleting.as_deref() == Some(chat.id.as_str());
        let mut end = rect.right() - 10.0;
        if deleting || over {
            let mut beside = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(8.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            beside.spacing_mut().item_spacing.x = 5.0;
            if deleting {
                if push(&mut beside, None, "Keep", false).clicked() {
                    self.panel.deleting = None;
                }
                let delete = egui::Button::new(egui::RichText::new("Delete").font(theme::bold(12.5)).color(egui::Color32::WHITE)).fill(p.danger).rounding(8.0).min_size(egui::vec2(0.0, 29.0));
                if beside.add(delete).clicked() {
                    *action = Action::DeleteChat(chat.id.clone());
                    self.panel.deleting = None;
                    self.panel.past = None;
                }
            } else if quiet(&mut beside, Icon::Trash, false).on_hover_text("Delete this chat").clicked() {
                self.panel.deleting = Some(chat.id.clone());
            }
            end = beside.min_rect().left() - 8.0;
        }
        let by = agents::Kind::from_id(&chat.backend).map(|kind| kind.name().to_string()).or_else(|| self.settings.providers.iter().find(|p| p.id == chat.backend).map(|p| p.name.clone()));
        let messages = if chat.messages == 1 { "1 message".to_string() } else { format!("{} messages", chat.messages) };
        let says: Vec<String> = by.into_iter().chain([ago(chat.updated, now), messages]).collect();
        let left = cover.right() + 11.0;
        line(ui, egui::pos2(left, rect.top() + 19.0), end - left, title, theme::bold(13.0), p.text);
        line(ui, egui::pos2(left, rect.top() + 37.5), end - left, &says.join(" \u{b7} "), egui::FontId::proportional(11.5), p.text_dim);
        if response.clicked() && !deleting && !matches!(action, Action::DeleteChat(_)) {
            *action = Action::OpenChat(chat.id.clone());
            self.panel.show_history(false);
        }
    }

    /// What stands between the person and an agent that answers: a card
    /// that says so, with the button that deals with it.
    pub(crate) fn setup_card(&mut self, ui: &mut egui::Ui, around: &Around) {
        let p = theme::p();
        let Some(Backend::Agent(kind)) = self.backend() else { return };
        let Some(setup) = &self.setup else { return };
        let mut install = false;
        let mut retry = false;
        let mut key = false;
        let mut sign_in: Option<acp::SignIn> = None;
        let mut authenticate: Option<String> = None;
        let mut subscribe = false;
        egui::Frame::none().fill(p.card).rounding(12.0).stroke(egui::Stroke::new(1.0_f32, p.line_strong)).inner_margin(14.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let say = |ui: &mut egui::Ui, text: &str| {
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(text).size(12.5).color(p.text_dim)).wrap());
            };
            let head = |ui: &mut egui::Ui, text: String| {
                ui.add(egui::Label::new(egui::RichText::new(text).font(theme::bold(14.0)).color(p.text)).wrap());
            };
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
            match setup {
                Setup::Missing { node: true } => {
                    head(ui, format!("{} is not on this computer yet", kind.name()));
                    say(ui, &kind.install_says());
                    ui.add_space(12.0);
                    install = push(ui, Some(Icon::Download), "Install", true).clicked();
                }
                Setup::Missing { node: false } => {
                    head(ui, format!("{} needs Node.js", kind.name()));
                    say(ui, &format!("The program that runs {} here is installed with Node.js, which is not on this computer. Install Node.js, then try again.", kind.name()));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if push(ui, None, "Get Node.js", true).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab("https://nodejs.org"));
                        }
                        retry = push(ui, Some(Icon::Refresh), "Try again", false).clicked();
                    });
                }
                Setup::Installing(_) => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        ui.label(egui::RichText::new(format!("Installing {}\u{2026}", kind.name())).font(theme::bold(14.0)).color(p.text));
                    });
                    say(ui, "This can take a few minutes. You can go on working.");
                }
                Setup::SignIn { ways, subscription } => {
                    head(ui, format!("{} needs an account to answer", kind.name()));
                    match kind {
                        agents::Kind::Claude if !self.settings.claude_subscription => {
                            if *subscription {
                                say(ui, "A Claude subscription is signed in on this computer, and Tequila is not using it.");
                            }
                            say(ui, "Claude can be paid for by use, with an Anthropic API key or Console account, or by your Claude subscription. Anthropic's terms do not plainly allow a subscription in an application that is not theirs, so that one is yours to turn on.");
                        }
                        agents::Kind::Claude => say(ui, "Signing in happens in its own program, in a terminal window. Tequila never sees the login."),
                        agents::Kind::ChatGpt => say(ui, "Sign in with your ChatGPT account on OpenAI's own page, which opens in your browser, or connect an OpenAI API key, billed by use. Tequila never sees the login."),
                        agents::Kind::Gemini => say(ui, "Sign in with your Google account on Google's own page, which opens in your browser, or connect a Gemini API key, billed by use. Tequila never sees the login."),
                    }
                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        // A key is signed in with by connecting it, not by a
                        // button that has nothing to hand over.
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for (index, way) in ways.iter().filter(|way| !way.id.contains("api-key")).enumerate() {
                            let button = push(ui, None, &way.name, index == 0);
                            let button = if way.description.is_empty() { button } else { button.on_hover_text(&way.description) };
                            if button.clicked() {
                                match way.terminal {
                                    Some(_) => sign_in = Some(way.clone()),
                                    None => authenticate = Some(way.id.clone()),
                                }
                            }
                        }
                        if kind == agents::Kind::Claude && !self.settings.claude_subscription {
                            subscribe = push(ui, None, "Use my Claude subscription", false)
                                .on_hover_text("Signs in with your Claude plan, in Claude's own program. Nothing is billed by use. You can turn it off again under Connections.")
                                .clicked();
                        }
                        key = push(ui, None, "Add an API key\u{2026}", false).clicked();
                        retry = push(ui, Some(Icon::Refresh), "Try again", false).on_hover_text("After signing in or adding a key").clicked();
                    });
                }
                Setup::SigningIn => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0));
                        head(ui, format!("Signing in to {}", kind.name()));
                    });
                    say(ui, "Finish in the browser page that opened. This goes away by itself when it is done.");
                    ui.add_space(12.0);
                    retry = push(ui, None, "Start over", false).clicked();
                }
                Setup::Failed(error) => {
                    head(ui, format!("{} could not start", kind.name()));
                    say(ui, error);
                    ui.add_space(12.0);
                    retry = push(ui, Some(Icon::Refresh), "Try again", false).clicked();
                }
            }
        });
        if install {
            self.install(kind);
        }
        if let Some(way) = sign_in {
            self.sign_in(&way);
        }
        if let Some(method) = authenticate {
            self.authenticate(&method);
        }
        if subscribe {
            self.set_claude_subscription(true);
        }
        if key {
            self.add_provider(kind.key_preset());
        }
        if retry {
            self.retry(around);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pictures_size_is_read_from_its_first_bytes() {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 3, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().unwrap().write_image_data(&[200; 24]).unwrap();
        assert_eq!(png_size(&png), Some(egui::vec2(3.0, 2.0)));
        assert_eq!(png_size(&png[..20]), None);
        assert_eq!(png_size(b"not a picture, though long enough"), None);
    }

    #[test]
    fn a_past_chat_is_found_by_its_title_or_its_words() {
        let chat = Summary { id: "a".into(), title: "Premium edition".into(), backend: String::new(), model: String::new(), updated: 0, messages: 1, words: "Tan leather, champagne metal".into(), picture: None };
        let words = |text: &str| text.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(holds(&chat, &[]) && holds(&chat, &words("leather premium")) && !holds(&chat, &words("leather glass")));
        assert_eq!([ago(100, 130), ago(100, 160), ago(0, 7300), ago(0, 90_000), ago(0, 5_300_000)], ["just now", "1 min ago", "2 hours ago", "1 day ago", "2 months ago"]);
    }

    #[test]
    fn times_read_at_a_glance() {
        assert_eq!(clock(std::time::Duration::from_secs(42)), "0:42");
        assert_eq!(clock(std::time::Duration::from_secs(725)), "12:05");
        assert_eq!(clock(std::time::Duration::from_secs(3723)), "1:02:03");
        assert_eq!(spoken(7.6), "8 s");
        assert_eq!(spoken(125.0), "2 min 5 s");
        assert_eq!(spoken(120.0), "2 min");
    }

    #[test]
    fn past_chats_are_grouped_by_when() {
        let now = 100_000_000;
        assert_eq!(day(now - 60, now), "Today");
        assert_eq!(day(now - 90_000, now), "Yesterday");
        assert_eq!(day(now - 4 * 86_400, now), "This week");
        assert_eq!(day(now - 30 * 86_400, now), "Earlier");
    }
}
