//! The conversation, as the Assistant's panel draws it: what the person
//! asked, what was done about it, and the answer.
//!
//! An assistant takes a dozen steps for each thing it says, and most of
//! them - reading the parts, looking a material up - only matter when
//! something went wrong. So a request's steps fold into one line that says
//! how long it worked and opens to show them all, with the pictures it took
//! as a strip beneath; while it works, that line says what it is doing and
//! the last few steps show under it. What is left in full is what a person
//! reads: their own words and the answer.

use crate::assistant::{Action, Around, Assistant, Backend};
use crate::assistant_agents as agents;
use crate::assistant_ideas::{self as ideas, Facts, Idea};
use crate::assistant_panel::{clock, png_size, spoken};
use crate::assistant_words as words;
use crate::attachments_ui;
use crate::icons::{self, Icon};
use crate::theme;
use std::ops::Range;
use std::time::Instant;
use tequila_ai::chat::{Item, Picture, Status};

/// The widest the conversation gets, in a window of its own: longer lines
/// than this are hard to read.
pub(crate) const COLUMN: f32 = 720.0;
/// The room at its sides where the panel is no wider.
pub(crate) const SIDE: f32 = 14.0;

/// The room at each side of the conversation in a panel `width` wide.
pub(crate) fn side(width: f32) -> f32 {
    ((width - COLUMN) / 2.0).max(SIDE).floor()
}

/// One part of what came back for a request, by its items' places in the
/// chat.
#[derive(Debug, PartialEq)]
enum Piece {
    /// Steps, reasoning, and what was said in passing: one line that opens.
    Work(Vec<usize>),
    Said(usize),
    /// A question still waiting for its answer.
    Question(usize),
    /// Something that went wrong, and what was noted about it.
    Problem(usize, Option<usize>),
    Note(usize),
}

/// A request and what came of it.
#[derive(Debug, PartialEq)]
struct Turn {
    /// The person's message; none for what stands before the first.
    you: Option<usize>,
    pieces: Vec<Piece>,
    /// Its items, message and all.
    all: Range<usize>,
}

/// Whether something said between steps was said in passing - "Now the
/// cushions." - rather than an answer: short, and nothing but words.
fn in_passing(text: &str) -> bool {
    text.chars().count() <= 320 && {
        let blocks = words::blocks(text);
        blocks.len() <= 2 && blocks.iter().all(|block| matches!(block, words::Block::Words(_)))
    }
}

/// The chat in its requests, each with its steps gathered.
fn turns(items: &[Item]) -> Vec<Turn> {
    let mut starts: Vec<usize> = items.iter().enumerate().filter(|(_, item)| matches!(item, Item::You { .. })).map(|(at, _)| at).collect();
    if starts.first() != Some(&0) && !items.is_empty() {
        starts.insert(0, 0);
    }
    let ends = starts.iter().skip(1).copied().chain([items.len()]);
    starts.iter().zip(ends).map(|(start, end)| {
        let you = matches!(items[*start], Item::You { .. }).then_some(*start);
        let from = start + usize::from(you.is_some());
        Turn { you, pieces: pieces(items, from..end), all: *start..end }
    }).collect()
}

fn pieces(items: &[Item], range: Range<usize>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let last_step = range.clone().rev().find(|at| matches!(items[*at], Item::Step(_)));
    for at in range {
        let folds = match &items[at] {
            Item::You { .. } => continue,
            Item::Said(text) if text.trim().is_empty() => continue,
            Item::Thought { text, .. } if text.trim().is_empty() => continue,
            Item::Step(_) | Item::Thought { .. } => true,
            Item::Asked(asked) => asked.answer.is_some(),
            Item::Said(text) => last_step.is_some_and(|step| step > at) && in_passing(text),
            Item::Problem(_) | Item::Note(_) => false,
        };
        match (&items[at], out.last_mut()) {
            (_, Some(Piece::Work(work))) if folds => work.push(at),
            _ if folds => out.push(Piece::Work(vec![at])),
            (Item::Said(_), _) => out.push(Piece::Said(at)),
            (Item::Asked(_), _) => out.push(Piece::Question(at)),
            (Item::Problem(_), _) => out.push(Piece::Problem(at, None)),
            (Item::Note(_), Some(Piece::Problem(_, note @ None))) => *note = Some(at),
            _ => out.push(Piece::Note(at)),
        }
    }
    // Words with no step among them are words, not work.
    out.into_iter()
        .flat_map(|piece| match piece {
            Piece::Work(work) if work.iter().all(|at| matches!(items[*at], Item::Said(_))) => work.into_iter().map(Piece::Said).collect(),
            other => vec![other],
        })
        .collect()
}

/// The icon of a step, by what it is called: the names are Tequila's own
/// (`step_label`), so an old chat's steps have theirs too. An agent's own
/// step, which it names itself, gets the plain one.
fn icon_of(title: &str) -> Icon {
    let starts = |words: &[&str]| words.iter().any(|word| title.starts_with(word));
    if starts(&["Looked at the viewport", "Viewport"]) {
        Icon::Eye
    } else if starts(&["Render", "Image"]) {
        Icon::Image
    } else if starts(&["Camera", "Moved the camera", "Framed"]) {
        Icon::Camera
    } else if starts(&["Library", "Looked in the library", "Put a library"]) {
        Icon::Library
    } else if starts(&["Material", "Made a material", "Changed a material", "Tinted", "Tried a material", "Save a material"]) {
        Icon::Material
    } else if starts(&["Environment", "Light", "Studio", "Applied a studio", "Added a studio", "Save a studio"]) {
        Icon::Light
    } else if starts(&["Undid", "Redid"]) {
        Icon::Undo
    } else if starts(&["Selected"]) {
        Icon::Pointer
    } else if starts(&["Added a", "Scene", "Node"]) {
        Icon::Part
    } else if starts(&["Import", "Update the model", "Bring in"]) {
        Icon::Import
    } else if starts(&["Export", "Write a UV"]) {
        Icon::ExportImage
    } else if starts(&["Save the project"]) {
        Icon::Save
    } else if title.contains("plugin") {
        Icon::Puzzle
    } else if title.contains("guide") || starts(&["Read the command", "Looked up"]) {
        Icon::Book
    } else if starts(&["Read", "Found", "Checked"]) {
        Icon::Search
    } else {
        Icon::Sliders
    }
}

/// A line of the work, opened.
struct Row<'a> {
    /// The item it is first of, and how many alike follow one another.
    at: usize,
    times: usize,
    item: &'a Item,
}

/// The work's lines: the same step several times over is one line that says
/// how often, unless one of them went wrong.
fn rows<'a>(items: &'a [Item], work: &[usize]) -> Vec<Row<'a>> {
    let mut out: Vec<Row> = Vec::new();
    for at in work {
        let item = &items[*at];
        if let (Some(Row { item: Item::Step(before), times, .. }), Item::Step(step)) = (out.last_mut(), item) {
            if before.title == step.title && before.status == Status::Done && step.status == Status::Done {
                *times += 1;
                continue;
            }
        }
        out.push(Row { at: *at, times: 1, item });
    }
    out
}

/// What the line over finished work says: how long it took, and how much
/// there was.
fn summary(items: &[Item], work: &[usize], seconds: Option<f32>) -> (String, String) {
    let steps = work.iter().filter(|at| matches!(items[**at], Item::Step(_))).count();
    let failed = work.iter().filter(|at| matches!(&items[**at], Item::Step(step) if step.status == Status::Failed)).count();
    let thought: f32 = work.iter().map(|at| if let Item::Thought { seconds, .. } = &items[*at] { *seconds } else { 0.0 }).sum();
    let count = |n: usize| if n == 1 { "1 step".to_string() } else { format!("{n} steps") };
    let (first, mut rest) = match (steps, seconds) {
        (0, _) if thought > 0.0 => return (format!("Thought for {}", spoken(thought)), String::new()),
        (0, _) => return ("What it did".into(), String::new()),
        (n, Some(seconds)) => (format!("Worked for {}", spoken(seconds)), count(n)),
        (n, None) => (count(n), String::new()),
    };
    if failed > 0 {
        let failed = format!("{failed} didn\u{2019}t work");
        rest = if rest.is_empty() { failed } else { format!("{rest} \u{b7} {failed}") };
    }
    (first, rest)
}

/// What a step is called while it runs: "Reading the parts", where it is
/// "Read the parts" once it has.
fn under_way(title: &str) -> String {
    let (first, rest) = title.split_once(' ').unwrap_or((title, ""));
    let now = match first {
        "Added" => "Adding",
        "Applied" => "Applying",
        "Changed" => "Changing",
        "Checked" => "Checking",
        "Found" => "Finding",
        "Framed" => "Framing",
        "Looked" => "Looking",
        "Made" => "Making",
        "Moved" => "Moving",
        "Put" => "Putting",
        "Read" => "Reading",
        "Redid" => "Redoing",
        "Rendered" => "Rendering",
        "Selected" => "Selecting",
        "Stopped" => "Stopping",
        "Tinted" => "Tinting",
        "Tried" => "Trying",
        "Undid" => "Undoing",
        _ => return title.to_string(),
    };
    format!("{now} {rest}").trim_end().to_string()
}

/// What it is doing now, for the line over work in progress.
struct Now {
    doing: String,
    since: Option<Instant>,
    /// Reasoning as it streams.
    thought: String,
}

/// A picture opened large, among the others of its chat.
pub(crate) struct Viewing {
    pictures: Vec<Picture>,
    at: usize,
    /// The one on show as the graphics card holds it, by its id.
    shown: Option<(u64, egui::TextureHandle)>,
}

/// The longest side a picture is opened at, in pixels.
const LARGE: usize = 2048;

/// A button with words: the one to press filled with the theme's colour,
/// the others quiet beside it.
pub(crate) fn push(ui: &mut egui::Ui, icon: Option<Icon>, text: &str, main: bool) -> egui::Response {
    let p = theme::p();
    let enabled = ui.is_enabled();
    let colour = if main { p.on_accent } else { p.text };
    let galley = ui.painter().layout_no_wrap(text.to_string(), theme::bold(12.5), colour);
    let left = if icon.is_some() { 31.0 } else { 13.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(left + galley.size().x + 13.0, 29.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), enabled && response.hovered(), 0.1);
        let fill = if main { theme::mix(p.accent, p.text, 0.14 * ease) } else { theme::mix(p.control, p.hover, ease) };
        ui.painter().rect_filled(rect, 8.0, if enabled { fill } else { fill.gamma_multiply(0.5) });
        if let Some(icon) = icon {
            icons::paint(ui.painter(), egui::Rect::from_center_size(egui::pos2(rect.left() + 19.0, rect.center().y), egui::Vec2::splat(14.0)), icon, colour);
        }
        ui.painter().galley(egui::pos2(rect.left() + left, rect.center().y - galley.size().y / 2.0), galley, colour);
    }
    response
}

/// A small icon and a word, dimmed until the pointer is on it: what can be
/// done with an answer, under it.
fn small(ui: &mut egui::Ui, icon: Icon, text: &str) -> egui::Response {
    let p = theme::p();
    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(12.0), egui::Color32::PLACEHOLDER);
    let left = if text.is_empty() { 24.0 } else { 23.0 };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(left + if text.is_empty() { 0.0 } else { galley.size().x + 8.0 }, 24.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, text));
    let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), response.hovered(), 0.1);
    let colour = theme::mix(p.text_dim, p.text, ease);
    ui.painter().rect_filled(rect, 6.0, p.hover.gamma_multiply(ease));
    icons::paint(ui.painter(), egui::Rect::from_center_size(egui::pos2(rect.left() + 12.0, rect.center().y), egui::Vec2::splat(13.0)), icon, colour);
    ui.painter().galley(egui::pos2(rect.left() + left, rect.center().y - galley.size().y / 2.0), galley, colour);
    response
}

/// One line of text at `at`, cut short where it does not fit `width`: how
/// far it goes.
pub(crate) fn line(ui: &egui::Ui, at: egui::Pos2, width: f32, text: &str, font: egui::FontId, colour: egui::Color32) -> f32 {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, colour);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(8.0));
    let galley = ui.fonts(|f| f.layout_job(job));
    let size = galley.size();
    ui.painter().galley(egui::pos2(at.x, at.y - size.y / 2.0), galley, colour);
    size.x
}

/// The mark of something under way: a small arc going round.
fn turning(ui: &egui::Ui, centre: egui::Pos2, colour: egui::Color32) {
    let time = ui.input(|i| i.time);
    let points: Vec<egui::Pos2> = (0..=18).map(|n| centre + 5.2 * egui::Vec2::angled((time * 4.6) as f32 + n as f32 * 0.24)).collect();
    ui.painter().circle_stroke(centre, 5.2, egui::Stroke::new(1.8_f32, colour.gamma_multiply(0.22)));
    ui.painter().add(egui::Shape::line(points, egui::Stroke::new(1.8_f32, colour)));
    ui.ctx().request_repaint();
}

/// The gutter the work's icons stand in.
const GUTTER: f32 = 24.0;

/// One line of the work. True when it was opened or closed.
fn row(ui: &mut egui::Ui, row: &Row, more: bool) -> bool {
    let p = theme::p();
    let mut toggled = false;
    let top = ui.cursor().top();
    let left = ui.max_rect().left();
    let width = ui.available_width();
    let mut icon = Icon::Sliders;
    let mut colour = p.text_dim;
    match row.item {
        Item::Step(step) => {
            icon = icon_of(&step.title);
            let failed = step.status == Status::Failed;
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
            let text = if row.times > 1 { format!("{} \u{d7}{}", step.title, row.times) } else { step.title.clone() };
            line(ui, egui::pos2(left + GUTTER, rect.center().y), width - GUTTER, &text, egui::FontId::proportional(12.5), p.text_dim);
            if failed {
                (icon, colour) = (Icon::Close, p.danger);
                if let Some(why) = step.detail.lines().map(str::trim).find(|line| !line.is_empty()) {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 17.0), egui::Sense::hover());
                    line(ui, egui::pos2(left + GUTTER, rect.center().y - 2.0), width - GUTTER, why, egui::FontId::proportional(11.5), theme::mix(p.text_dim, p.danger, 0.35));
                }
            }
            if !step.detail.is_empty() {
                response.on_hover_text(&step.detail);
            }
        }
        Item::Thought { text, seconds } => {
            icon = Icon::Brain;
            let id = ui.id().with(("thought", row.at));
            let mut open = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
            let response = ui.interact(rect, id.with("line"), egui::Sense::click());
            let ink = if response.hovered() { p.text } else { p.text_dim };
            let said = line(ui, egui::pos2(left + GUTTER, rect.center().y), width - GUTTER - 20.0, &format!("Thought for {}", spoken(*seconds)), egui::FontId::proportional(12.5), ink);
            chevron(ui, egui::pos2(left + GUTTER + said + 11.0, rect.center().y), open.openness(ui.ctx()), ink);
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open.toggle(ui);
                toggled = true;
            }
            open.show_body_unindented(ui, |ui| {
                let place = egui::Frame::none().inner_margin(egui::Margin { left: GUTTER, right: 0.0, top: 0.0, bottom: 5.0 });
                place.show(ui, |ui| words::words(ui, text.trim(), 12.0, p.text_dim));
            });
        }
        Item::Said(text) => {
            icon = Icon::Assistant;
            let place = egui::Frame::none().inner_margin(egui::Margin { left: GUTTER, right: 0.0, top: 2.0, bottom: 2.0 });
            place.show(ui, |ui| words::words(ui, text.trim(), 12.5, p.text));
        }
        Item::Asked(asked) => {
            let allowed = asked.answer == Some(true);
            (icon, colour) = if allowed { (Icon::Shield, p.success) } else { (Icon::Close, p.text_dim) };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
            line(ui, egui::pos2(left + GUTTER, rect.center().y), width - GUTTER, &format!("{} {}", asked.title, if allowed { "You allowed it" } else { "You said no" }), egui::FontId::proportional(12.5), p.text_dim);
            if !asked.detail.is_empty() {
                response.on_hover_text(&asked.detail);
            }
        }
        _ => {}
    }
    let centre = egui::pos2(left + 8.0, top + 11.0);
    if matches!(row.item, Item::Step(step) if step.status == Status::Running) {
        turning(ui, centre, p.accent_text);
    } else {
        icons::paint(ui.painter(), egui::Rect::from_center_size(centre, egui::Vec2::splat(13.0)), icon, colour);
    }
    // Joined to the next where words stand between them.
    if more && ui.cursor().top() - top > 30.0 {
        ui.painter().vline(centre.x, centre.y + 10.0..=ui.cursor().top() + 1.0, egui::Stroke::new(1.0_f32, p.line_strong));
    }
    toggled
}

/// A chevron that turns down as what it stands for opens.
fn chevron(ui: &egui::Ui, centre: egui::Pos2, openness: f32, colour: egui::Color32) {
    let turn = egui::emath::Rot2::from_angle(openness * std::f32::consts::FRAC_PI_2);
    let points = [(-1.7, -3.4), (1.7, 0.0), (-1.7, 3.4)].map(|(x, y)| centre + turn * egui::vec2(x, y));
    ui.painter().add(egui::Shape::line(points.to_vec(), egui::Stroke::new(1.5_f32, colour)));
}

/// What Try again and Carry on say: the chat has the request still, so the
/// one answering only needs telling to go on with it.
fn carry_on() -> Action {
    Action::Ask { text: "Carry on.".into(), context: String::new() }
}

/// How many of a strip's pictures, `widths` wide in order, fit `room` -
/// the latest first, as they are what came of it.
fn fit(widths: &[f32], room: f32, gap: f32) -> usize {
    let mut left = room;
    let fits = widths.iter().rev().take_while(|width| {
        left -= **width + gap;
        left + gap >= 0.0
    });
    fits.count().max(1).min(widths.len())
}

impl Assistant {
    /// The conversation: each request, what was done about it and what was
    /// said, then the reply on its way.
    pub(crate) fn conversation(&mut self, ui: &mut egui::Ui, around: &Around, scene: &dyn Fn() -> Facts, can_undo_turn: bool, action: &mut Action) {
        let working = self.is_working();
        let live = self.live.clone().filter(|_| working);
        let thinking = working && self.chat.is_thinking();
        // Once stopped it is not working any more, though its program may take a
        // moment to say so.
        let now = (working && self.asked.is_some() && !self.is_asking()).then(|| Now {
            doing: under_way(&self.doing().0),
            since: self.asked,
            thought: match (&live, self.chat.items.last()) {
                (Some(live), _) if !live.reasoning.trim().is_empty() => live.reasoning.trim().to_string(),
                (_, Some(Item::Thought { text, .. })) if thinking => text.trim().to_string(),
                _ => String::new(),
            },
        });
        // Taken out while they are drawn, since drawing them needs the rest
        // of the Assistant; anything said meanwhile goes after them.
        let items = std::mem::take(&mut self.chat.items);
        let chips = self.panel.attached.items.iter().filter_map(|item| item.thumbnail.as_ref()).map(|picture| picture.id);
        let kept: std::collections::HashSet<u64> = items
            .iter()
            .flat_map(|item| {
                let (own, files) = match item {
                    Item::You { pictures, files, .. } => (pictures.as_slice(), files.as_slice()),
                    Item::Step(step) => (step.pictures.as_slice(), [].as_slice()),
                    _ => ([].as_slice(), [].as_slice()),
                };
                own.iter().chain(files.iter().flat_map(|file| &file.pictures)).map(|picture| picture.id)
            })
            .chain(chips)
            .collect();
        self.panel.forget_textures(&kept);
        if self.panel.heights_of != self.chat.id {
            self.panel.heights_of = self.chat.id.clone();
            self.panel.heights.clear();
        }

        let side = side(ui.available_width());
        let follow = self.panel.toggled.is_none_or(|at| at.elapsed().as_secs_f32() > 0.5);
        let shown = egui::ScrollArea::vertical().id_salt(("assistant-conversation", &self.chat.id)).auto_shrink([false, false]).stick_to_bottom(follow).show(ui, |ui| {
            egui::Frame::none().inner_margin(egui::Margin { left: side, right: side, top: 14.0, bottom: 10.0 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                if items.is_empty() {
                    self.welcome(ui, scene, action);
                }
                let turns = turns(&items);
                let last = turns.len().saturating_sub(1);
                // Selected words are copied from where they are drawn, so
                // while some are, everything is.
                let selecting = egui::text_selection::LabelSelectionState::load(ui.ctx()).has_selection();
                for (index, turn) in turns.iter().enumerate() {
                    if index > 0 {
                        ui.add_space(8.0);
                    }
                    let (key, width, top) = (turn.all.start, ui.available_width(), ui.cursor().top());
                    // A long chat costs what is on screen: a request out of
                    // sight only keeps its place.
                    if let Some((_, height)) = self.panel.heights.get(&key).filter(|(was, _)| *was == width && index != last && !selecting) {
                        let place = egui::Rect::from_min_size(egui::pos2(ui.cursor().left(), top), egui::vec2(width, *height));
                        if !place.expand(120.0).intersects(ui.clip_rect()) {
                            ui.allocate_exact_size(place.size(), egui::Sense::hover());
                            continue;
                        }
                    }
                    ui.push_id(("turn", key), |ui| {
                        let now = now.as_ref().filter(|_| index == last);
                        let said = live.as_ref().map(|live| live.text.trim()).filter(|text| index == last && !text.is_empty());
                        self.turn(ui, &items, turn, now, said, index == last, working, can_undo_turn, action);
                    });
                    self.panel.heights.insert(key, (width, ui.cursor().top() - top));
                }
                if self.setup.is_some() {
                    ui.add_space(10.0);
                    self.setup_card(ui, around);
                }
                if items.is_empty() {
                    self.small_print(ui);
                }
            });
            if std::mem::take(&mut self.panel.to_end) {
                ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
            }
        });
        let since = std::mem::replace(&mut self.chat.items, items);
        self.chat.items.extend(since);

        // Read back up, and the latest is out of sight: a way down to it.
        let below = shown.content_size.y - shown.inner_rect.height() - shown.state.offset.y;
        self.to_latest(ui, shown.inner_rect, below > 90.0, working);
        self.lightbox(ui.ctx());
    }

    fn to_latest(&mut self, ui: &mut egui::Ui, rect: egui::Rect, wanted: bool, working: bool) {
        let id = ui.id().with("to-latest");
        let ease = ui.ctx().animate_bool_with_time(id, wanted, 0.15);
        if ease <= 0.0 {
            return;
        }
        let p = theme::p();
        let text = if working { "Still working" } else { "Latest" };
        let galley = ui.painter().layout_no_wrap(text.into(), theme::bold(12.0), p.text);
        let size = egui::vec2(galley.size().x + 40.0, 30.0);
        let place = egui::Rect::from_center_size(egui::pos2(rect.center().x, rect.bottom() - 25.0 + 8.0 * (1.0 - ease)), size);
        let response = ui.interact(place, id.with("button"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let mut painter = ui.painter().clone();
        painter.set_opacity(ease);
        painter.add(egui::epaint::Shadow { offset: egui::vec2(0.0, 3.0), blur: 12.0, spread: 0.0, color: p.shadow }.as_shape(place, 15.0));
        painter.rect(place, 15.0, if response.hovered() { theme::mix(p.raised, p.hover, 0.8) } else { p.raised }, egui::Stroke::new(1.0_f32, p.line_strong));
        icons::paint(&painter, egui::Rect::from_center_size(egui::pos2(place.left() + 17.0, place.center().y), egui::Vec2::splat(13.0)), Icon::ArrowDown, p.accent_text);
        painter.galley(egui::pos2(place.left() + 28.0, place.center().y - galley.size().y / 2.0), galley, p.text);
        if response.clicked() {
            self.panel.to_end = true;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn turn(&mut self, ui: &mut egui::Ui, items: &[Item], turn: &Turn, now: Option<&Now>, said: Option<&str>, last: bool, working: bool, can_undo_turn: bool, action: &mut Action) {
        let top = ui.cursor().min;
        if let Some(Item::You { text, pictures, files }) = turn.you.map(|at| &items[at]) {
            self.bubble(ui, text, pictures, files);
            // Said together with the next, or right after it.
            if turn.pieces.is_empty() && !last {
                return;
            }
            ui.add_space(14.0);
        }
        // The time a request took is said of its work where that is in one
        // piece; in several, no piece took all of it.
        let one = turn.pieces.iter().filter(|piece| matches!(piece, Piece::Work(_))).count() == 1;
        let took = turn.you.and_then(|at| self.chat.took.get(&at).copied()).filter(|_| one && !(last && working));
        let mut under_way = false;
        for (index, piece) in turn.pieces.iter().enumerate() {
            if index > 0 {
                ui.add_space(11.0);
            }
            match piece {
                Piece::Work(work) => {
                    let now = now.filter(|_| index + 1 == turn.pieces.len());
                    under_way |= now.is_some();
                    self.work(ui, items, work, now, took);
                }
                Piece::Said(at) => {
                    if let Item::Said(text) = &items[*at] {
                        words::answer(ui, text);
                    }
                }
                Piece::Question(at) => question(ui, &items[*at], action),
                Piece::Problem(at, note) => {
                    let again = last && !working && index + 1 == turn.pieces.len() && turn.you.is_some();
                    if let Item::Problem(text) = &items[*at] {
                        let note = note.and_then(|at| if let Item::Note(text) = &items[at] { Some(text.as_str()) } else { None });
                        if problem(ui, text, note, again) {
                            *action = carry_on();
                        }
                    }
                }
                Piece::Note(at) => {
                    if let Item::Note(text) = &items[*at] {
                        let again = last && !working && index + 1 == turn.pieces.len() && turn.you.is_some();
                        if note(ui, text, again && text == "Stopped.") {
                            *action = carry_on();
                        }
                    }
                }
            }
        }
        if let Some(text) = said {
            ui.add_space(if turn.pieces.is_empty() { 0.0 } else { 11.0 });
            words::answer(ui, text);
        }
        if let Some(now) = now.filter(|_| !under_way) {
            ui.add_space(if turn.pieces.is_empty() && said.is_none() { 0.0 } else { 11.0 });
            self.work(ui, items, &[], Some(now), None);
        }

        // What can be done with the answer: always under the last one, and
        // under an earlier one while the pointer is on it.
        let said_in = |piece: &Piece| match piece {
            Piece::Said(at) => if let Item::Said(text) = &items[*at] { Some(text.trim().to_string()) } else { None },
            _ => None,
        };
        let answer: Vec<String> = turn.pieces.iter().filter_map(said_in).collect();
        if answer.is_empty() && !last {
            ui.add_space(10.0);
            return;
        }
        ui.add_space(5.0);
        let (foot, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::hover());
        let all = egui::Rect::from_min_max(top, foot.max);
        if (last && !working) || (!last && ui.rect_contains_pointer(all)) {
            let mut under = ui.new_child(egui::UiBuilder::new().max_rect(foot.translate(egui::vec2(-5.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
            under.spacing_mut().item_spacing.x = 2.0;
            if !answer.is_empty() {
                let copied = self.panel.copied.is_some_and(|(key, at)| key == turn.all.start && at.elapsed().as_secs_f32() < 1.6);
                if small(&mut under, if copied { Icon::Check } else { Icon::Copy }, "").on_hover_text(if copied { "Copied" } else { "Copy the answer" }).clicked() {
                    ui.output_mut(|o| o.copied_text = answer.join("\n\n"));
                    self.panel.copied = Some((turn.all.start, Instant::now()));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(1650));
                }
            }
            // One run of work, however many messages joined it on the way.
            let (undo, hint) = match self.later.joined {
                0 => ("Undo this request".to_string(), "Take back everything it changed in the scene for this request"),
                more => (format!("Undo these {} requests", more + 1), "Take back everything it changed in the scene since the first of them"),
            };
            if last && can_undo_turn && small(&mut under, Icon::Undo, &undo).on_hover_text(hint).clicked() {
                *action = Action::UndoTurn;
            }
        }
    }

    /// The person's message: its files and pictures, and the words in a
    /// bubble no wider than they are, at the right.
    fn bubble(&mut self, ui: &mut egui::Ui, text: &str, pictures: &[Picture], files: &[tequila_ai::chat::Attached]) {
        let p = theme::p();
        let widest = (ui.available_width() * 0.86).floor();
        let mut gap = 0.0;
        if !files.is_empty() || !pictures.is_empty() {
            if let Some(opened) = attachments_ui::sent(ui, &mut self.panel, pictures, files, widest) {
                self.open_picture(opened, &[]);
            }
            gap = 6.0;
        }
        if text.is_empty() {
            return;
        }
        ui.add_space(gap);
        let (across, down) = (13.0, 9.0);
        let format = egui::TextFormat { font_id: egui::FontId::proportional(words::SIZE), color: p.text, line_height: Some(19.0), ..Default::default() };
        let mut job = egui::text::LayoutJob::single_section(text.to_string(), format);
        job.wrap.max_width = widest - across * 2.0;
        let size = ui.fonts(|f| f.layout_job(job.clone())).size();
        let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), size.y + down * 2.0), egui::Sense::hover());
        let rect = egui::Rect::from_min_max(egui::pos2(line.right() - size.x.ceil() - across * 2.0 - 1.0, line.top()), line.max);
        let fill = theme::mix(p.panel, p.accent, if p.dark { 0.2 } else { 0.13 });
        ui.painter().rect_filled(rect, egui::Rounding { nw: 15.0, ne: 15.0, sw: 15.0, se: 5.0 }, fill);
        let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(rect.min + egui::vec2(across, down), egui::pos2(rect.right() - across + 2.0, rect.bottom()))).layout(egui::Layout::top_down(egui::Align::LEFT)));
        inside.add(egui::Label::new(job).wrap());
    }

    /// Steps and reasoning, folded into a line that opens; with what is
    /// going on now, that and the last few of them.
    fn work(&mut self, ui: &mut egui::Ui, items: &[Item], work: &[usize], now: Option<&Now>, took: Option<f32>) {
        let p = theme::p();
        let mut rows = rows(items, work);
        // Reasoning that is still coming is shown below as it comes.
        if now.is_some_and(|now| !now.thought.is_empty()) && matches!(rows.last(), Some(Row { item: Item::Thought { .. }, .. })) {
            rows.pop();
        }
        let pictures: Vec<Picture> = work.iter().filter_map(|at| if let Item::Step(step) = &items[*at] { Some(step.pictures.iter().cloned()) } else { None }).flatten().collect();
        // One thing done is said as it is: nothing is folded away by it.
        let mut toggled = false;
        if let (None, [only]) = (now, rows.as_slice()) {
            toggled |= row(ui, only, false);
            self.stay(toggled);
            self.strip(ui, items, &pictures);
            return;
        }
        let id = ui.make_persistent_id(("work", work.first()));
        let mut open = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::hover());
        let response = ui.interact(rect, id.with("line"), if rows.is_empty() { egui::Sense::hover() } else { egui::Sense::click() });
        let ease = ui.ctx().animate_bool_with_time(id.with("ease"), response.hovered() && !rows.is_empty(), 0.1);
        let ink = theme::mix(p.text_dim, p.text, ease);
        let (left, middle) = (rect.left(), rect.center().y);
        let mark = egui::pos2(left + 8.0, middle);
        let (text, end) = match now {
            Some(now) => {
                turning(ui, mark, p.accent_text);
                let time = now.since.map(|since| clock(since.elapsed())).unwrap_or_default();
                let galley = ui.painter().layout_no_wrap(time, egui::FontId::monospace(11.5), p.text_dim);
                let end = rect.right() - galley.size().x;
                ui.painter().galley(egui::pos2(end, middle - galley.size().y / 2.0), galley, p.text_dim);
                let steps = work.iter().filter(|at| matches!(items[**at], Item::Step(_))).count();
                let more = if steps > 1 { format!("{steps} steps") } else { String::new() };
                ((format!("{}\u{2026}", now.doing.trim_end_matches('\u{2026}')), more), end - 10.0)
            }
            None => {
                icons::paint(ui.painter(), egui::Rect::from_center_size(mark, egui::Vec2::splat(14.0)), Icon::Assistant, theme::mix(p.accent_text, p.text, 0.3 * ease));
                (summary(items, work, took), rect.right())
            }
        };
        let room = end - left - GUTTER - if rows.is_empty() { 0.0 } else { 20.0 };
        let count = if text.1.is_empty() { 0.0 } else { ui.painter().layout_no_wrap(format!(" \u{b7} {}", text.1), egui::FontId::proportional(12.5), p.text_dim).size().x };
        let first = line(ui, egui::pos2(left + GUTTER, middle), room - count, &text.0, theme::bold(12.5), if now.is_some() { p.text } else { ink });
        let mut x = left + GUTTER + first;
        if count > 0.0 {
            line(ui, egui::pos2(x, middle), count + 2.0, &format!(" \u{b7} {}", text.1), egui::FontId::proportional(12.5), p.text_dim);
            x += count;
        }
        if !rows.is_empty() {
            chevron(ui, egui::pos2(x + 11.0, middle), open.openness(ui.ctx()), ink);
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::CollapsingHeader, true, &text.0));
            if response.clicked() {
                open.toggle(ui);
                toggled = true;
            }
        }
        // The last few while it works, so there is something to follow.
        if now.is_some() && open.openness(ui.ctx()) == 0.0 && !rows.is_empty() {
            ui.add_space(2.0);
            let from = rows.len().saturating_sub(3);
            for (index, line) in rows.iter().enumerate().skip(from) {
                toggled |= row(ui, line, index + 1 < rows.len());
            }
        }
        open.show_body_unindented(ui, |ui| {
            ui.add_space(2.0);
            for (index, line) in rows.iter().enumerate() {
                toggled |= row(ui, line, index + 1 < rows.len());
            }
        });
        self.stay(toggled);
        if let Some(now) = now.filter(|now| !now.thought.is_empty()) {
            egui::Frame::none().inner_margin(egui::Margin { left: GUTTER, right: 0.0, top: 3.0, bottom: 3.0 }).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("assistant-thought").max_height(96.0).stick_to_bottom(true).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    words::words(ui, &now.thought, 12.0, p.text_dim);
                });
            });
        }
        self.strip(ui, items, &pictures);
    }

    /// Keep the conversation where it is while something in it opens: at its
    /// end it would follow the end down, and take away the line clicked.
    fn stay(&mut self, toggled: bool) {
        if toggled {
            self.panel.toggled = Some(Instant::now());
        }
    }

    /// The pictures taken along the way, in a row: the latest, and how many
    /// more there are. One on its own is shown larger.
    fn strip(&mut self, ui: &mut egui::Ui, items: &[Item], pictures: &[Picture]) {
        if pictures.is_empty() {
            return;
        }
        ui.add_space(6.0);
        let gap = 6.0;
        let height = if pictures.len() == 1 { 118.0 } else { 62.0 };
        // Only those on screen are read: a request can take dozens.
        let widths: Vec<f32> = pictures.iter().map(|picture| png_size(&picture.png).map_or(height, |size| (height * size.x / size.y).clamp(height * 0.7, height * 1.9)).floor()).collect();
        let room = ui.available_width() - GUTTER;
        let hidden = pictures.len() - fit(&widths, room, gap);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
        let mut x = rect.left() + GUTTER;
        for (index, (shot, width)) in pictures.iter().zip(&widths).enumerate().skip(hidden) {
            let place = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(width.min(room), height));
            x += width + gap;
            if !ui.is_rect_visible(place) {
                continue;
            }
            let response = ui.interact(place, ui.id().with(("picture", shot.id)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            match self.panel.texture(ui.ctx(), shot) {
                Some(texture) => picture(ui, place, &texture, response.hovered()),
                None => drop(ui.painter().rect_filled(place, 8.0, theme::p().control)),
            }
            if index == hidden && hidden > 0 {
                ui.painter().rect_filled(place, 8.0, egui::Color32::from_black_alpha(140));
                ui.painter().text(place.center(), egui::Align2::CENTER_CENTER, format!("+{hidden}"), theme::bold(14.0), egui::Color32::WHITE);
            }
            if response.clicked() {
                self.open_picture(shot.clone(), items);
            }
        }
    }

    /// Open a picture large, with the others of the chat to go through.
    fn open_picture(&mut self, picture: Picture, items: &[Item]) {
        let mut pictures: Vec<Picture> = items.iter().filter_map(|item| if let Item::Step(step) = item { Some(step.pictures.iter().cloned()) } else { None }).flatten().collect();
        let at = pictures.iter().position(|other| other.id == picture.id).unwrap_or_else(|| {
            pictures = vec![picture];
            0
        });
        self.panel.viewing = Some(Viewing { pictures, at, shown: None });
    }

    /// The picture that is open, over the whole window.
    fn lightbox(&mut self, ctx: &egui::Context) {
        let Some(viewing) = &mut self.panel.viewing else { return };
        let mut close = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let count = viewing.pictures.len();
        let (back, on) = ctx.input_mut(|i| (i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft), i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)));
        let mut step = i32::from(on) - i32::from(back);
        let picture = &viewing.pictures[viewing.at];
        if viewing.shown.as_ref().is_none_or(|(id, _)| *id != picture.id) {
            let Some(image) = crate::assistant_panel::decode(&picture.png, LARGE) else {
                self.panel.viewing = None;
                return;
            };
            viewing.shown = Some((picture.id, ctx.load_texture("assistant-picture-large", image, egui::TextureOptions::LINEAR)));
        }
        let Some((_, texture)) = &viewing.shown else { return };
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("assistant-picture-open")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let ground = ui.allocate_rect(screen, egui::Sense::click());
            ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha(215));
            let size = texture.size_vec2();
            let room = screen.shrink2(egui::vec2(64.0, 52.0)).size();
            // As large as fits, and no larger than it is: enlarged, it would
            // look worse than what it is a picture of.
            let scale = (room.x / size.x).min(room.y / size.y).min(1.0);
            let place = egui::Rect::from_center_size(screen.center(), size * scale);
            ui.painter().add(egui::epaint::RectShape { rect: place, rounding: 10.0.into(), fill: egui::Color32::WHITE, stroke: egui::Stroke::NONE, blur_width: 0.0, fill_texture_id: texture.id(), uv: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)) });
            let round = |at: egui::Pos2, icon: Icon, tip: &str| {
                let rect = egui::Rect::from_center_size(at, egui::Vec2::splat(36.0));
                let response = ui.interact(rect, ui.id().with(tip), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                ui.painter().circle_filled(at, 18.0, egui::Color32::from_white_alpha(if response.hovered() { 60 } else { 28 }));
                icons::paint(ui.painter(), egui::Rect::from_center_size(at, egui::Vec2::splat(17.0)), icon, egui::Color32::WHITE);
                response.on_hover_text(tip).clicked()
            };
            close |= round(screen.right_top() + egui::vec2(-32.0, 32.0), Icon::Close, "Close (Esc)");
            if count > 1 {
                step -= i32::from(round(egui::pos2(screen.left() + 32.0, screen.center().y), Icon::ChevronLeft, "The one before"));
                step += i32::from(round(egui::pos2(screen.right() - 32.0, screen.center().y), Icon::ChevronRight, "The next one"));
                ui.painter().text(egui::pos2(screen.center().x, screen.bottom() - 26.0), egui::Align2::CENTER_CENTER, format!("{} of {count}", viewing.at + 1), egui::FontId::proportional(13.0), egui::Color32::from_white_alpha(200));
            }
            close |= ground.clicked() && ground.interact_pointer_pos().is_some_and(|at| !place.contains(at)) && step == 0;
        });
        viewing.at = (viewing.at as i32 + step).rem_euclid(count as i32) as usize;
        if close {
            self.panel.viewing = None;
        }
    }

    /// Take in how the scene is, for the ideas of an empty chat.
    pub(crate) fn look(&mut self, facts: Facts) {
        self.panel.facts = Some((Instant::now(), facts));
    }

    /// The ideas on show: none once the chat has begun, or while nobody is
    /// there to answer them.
    pub(crate) fn offered(&self) -> Vec<Idea> {
        match &self.panel.facts {
            Some((_, facts)) if self.chat.items.is_empty() && self.setup.is_none() && self.backend().is_some() => ideas::shown(&ideas::ideas(facts), self.panel.others),
            _ => Vec::new(),
        }
    }

    /// An empty chat: a greeting, and what could be asked of this scene.
    fn welcome(&mut self, ui: &mut egui::Ui, scene: &dyn Fn() -> Facts, action: &mut Action) {
        let p = theme::p();
        if self.panel.facts.as_ref().is_none_or(|(at, _)| at.elapsed().as_secs_f32() > 0.6) {
            self.look(scene());
        }
        let Some(facts) = self.panel.facts.as_ref().map(|(_, facts)| facts.clone()) else { return };
        let connected = self.backend().is_some();
        let cards = self.offered();
        // Low enough to stand in the panel rather than hang from its top.
        let height = 118.0 + cards.len() as f32 * 66.0;
        ui.add_space(((ui.clip_rect().height() - height) * 0.32).clamp(12.0, 150.0));
        ui.vertical_centered(|ui| {
            let (disc, _) = ui.allocate_exact_size(egui::Vec2::splat(46.0), egui::Sense::hover());
            ui.painter().rect_filled(disc, 14.0, theme::mix(p.panel, p.accent, if p.dark { 0.22 } else { 0.15 }));
            icons::paint(ui.painter(), disc.shrink(11.5), Icon::Assistant, p.accent_text);
            ui.add_space(12.0);
            let title = match &facts.name {
                Some(name) if facts.parts > 0 && name.chars().count() <= 24 => format!("What\u{2019}s next for {name}?"),
                _ => "What should we make?".into(),
            };
            ui.add(egui::Label::new(egui::RichText::new(title).font(theme::bold(19.0)).color(p.text)).wrap());
            ui.add_space(5.0);
            let line = match (connected, self.setup.is_some()) {
                (true, false) => "Pick one, or ask in your own words. Every step can be undone.",
                (true, true) => "One thing first, then ask for anything.",
                (false, _) => "Choose who answers. You can change it at any time.",
            };
            ui.add(egui::Label::new(egui::RichText::new(line).size(12.5).color(p.text_dim)).wrap());
        });
        ui.add_space(18.0);
        if !connected {
            for kind in agents::Kind::ALL {
                let idea = Idea { icon: Icon::Assistant, hue: theme::Hue::Violet, title: kind.name().into(), detail: "With an account you have".into(), ask: String::new(), context: String::new() };
                if card(ui, &idea, false).0 {
                    self.choose(&Backend::Agent(kind));
                }
                ui.add_space(7.0);
            }
            let other = Idea { icon: Icon::Link, hue: theme::Hue::Slate, title: "Something else\u{2026}".into(), detail: "An API key, or a model on this computer".into(), ask: String::new(), context: String::new() };
            if card(ui, &other, false).0 {
                self.set_providers_open(true);
            }
            return;
        }
        // Two to a row where there is room for them.
        let across = if ui.available_width() >= 560.0 { 2 } else { 1 };
        let mut chosen = None;
        for pair in cards.chunks(across) {
            ui.columns(across, |columns| {
                for (column, idea) in columns.iter_mut().zip(pair) {
                    let (send, change) = card(column, idea, true);
                    if send || change {
                        chosen = Some((idea.clone(), send && !change));
                    }
                }
            });
            ui.add_space(7.0);
        }
        if !cards.is_empty() && ideas::ideas(&facts).len() > 4 {
            ui.vertical_centered(|ui| {
                if small(ui, Icon::Refresh, "Other ideas").clicked() {
                    self.panel.others += 1;
                }
            });
        }
        match chosen {
            // Sent beside whatever is being written, which stays.
            Some((idea, true)) => *action = Action::Ask { text: idea.ask, context: idea.context },
            Some((idea, false)) => {
                if !self.input.trim().is_empty() {
                    self.input.push_str("\n\n");
                }
                self.input.push_str(&idea.ask);
                self.panel.suggested = Some(idea.context).filter(|context| !context.is_empty());
                self.focus_input = true;
            }
            None => {}
        }
    }

    /// Under an empty chat: how far the one answering reaches, where that
    /// is further than Tequila's own tools, and what pays for it - said
    /// before anything is asked of it.
    fn small_print(&mut self, ui: &mut egui::Ui) {
        let p = theme::p();
        let Some(Backend::Agent(kind)) = self.backend() else { return };
        let mut lines = Vec::new();
        if let Some((account, label)) = &self.account {
            let paid = match account.as_str() {
                "account" => "a subscription",
                "api_key" => "an API key, by use",
                "none" => "",
                _ => "its own account",
            };
            if !paid.is_empty() {
                let who = if label.is_empty() { String::new() } else { format!(" ({label})") };
                lines.push(format!("Paid for by {paid}{who}."));
            }
        }
        lines.extend(kind.caveat().map(str::to_string));
        for text in lines {
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                ui.set_max_width(ui.available_width().min(430.0));
                ui.add(egui::Label::new(egui::RichText::new(text).size(11.5).color(p.text_dim)).wrap().halign(egui::Align::Center));
            });
        }
    }
}

/// A picture in the chat: rounded, filled to its edges, a little brighter
/// at the rim under the pointer.
pub(crate) fn picture(ui: &egui::Ui, place: egui::Rect, texture: &egui::TextureHandle, hovered: bool) {
    let p = theme::p();
    let (size, room) = (texture.size_vec2(), place.size());
    // Cut to the place's shape from the middle.
    let scale = (room.x / size.x.max(1.0)).max(room.y / size.y.max(1.0));
    let uv = egui::Rect::from_center_size(egui::pos2(0.5, 0.5), room / (size * scale));
    ui.painter().add(egui::epaint::RectShape { rect: place, rounding: 8.0.into(), fill: egui::Color32::WHITE, stroke: egui::Stroke::NONE, blur_width: 0.0, fill_texture_id: texture.id(), uv });
    ui.painter().rect_stroke(place, 8.0, if hovered { egui::Stroke::new(2.0_f32, p.accent) } else { egui::Stroke::new(1.0_f32, p.line_strong) });
}

/// Something to ask, as a card: whether it was clicked, and whether the
/// pencil on it was, which puts its words in the message box to change.
fn card(ui: &mut egui::Ui, idea: &Idea, pencil: bool) -> (bool, bool) {
    let p = theme::p();
    let id = ui.id().with(("idea", &idea.title));
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::hover());
    let response = ui.interact(rect, id, egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &idea.title));
    let over = ui.rect_contains_pointer(rect);
    let ease = ui.ctx().animate_bool_with_time(id.with("ease"), over, 0.12);
    ui.painter().rect(rect, 12.0, theme::mix(p.card, p.hover, 0.55 * ease), egui::Stroke::new(1.0_f32, theme::mix(p.line, theme::mix(p.line_strong, p.accent, 0.6), ease)));
    theme::badge(ui.painter(), egui::Rect::from_min_size(rect.min + egui::vec2(12.0, 13.0), egui::Vec2::splat(32.0)), idea.icon, theme::hue(idea.hue));
    let left = rect.left() + 56.0;
    let width = rect.right() - left - 38.0;
    line(ui, egui::pos2(left, rect.top() + 20.0), width, &idea.title, theme::bold(13.0), p.text);
    line(ui, egui::pos2(left, rect.top() + 38.5), width, &idea.detail, egui::FontId::proportional(12.0), p.text_dim);
    let end = egui::Rect::from_center_size(egui::pos2(rect.right() - 21.0, rect.center().y), egui::Vec2::splat(26.0));
    let mut change = false;
    if pencil && over {
        let button = ui.interact(end, id.with("change"), egui::Sense::click()).on_hover_text("Change the words first");
        if button.hovered() {
            ui.painter().rect_filled(end, 7.0, p.pressed);
        }
        icons::paint(ui.painter(), end.shrink(6.0), Icon::Pencil, if button.hovered() { p.text } else { p.text_dim });
        change = button.clicked();
    } else {
        icons::paint(ui.painter(), end.shrink(6.0), Icon::ArrowRight, theme::mix(p.text_faint, p.text, ease));
    }
    (response.clicked(), change)
}

/// A question that waits for the person: what would leave the scene, and
/// the two answers.
fn question(ui: &mut egui::Ui, item: &Item, action: &mut Action) {
    let p = theme::p();
    let Item::Asked(asked) = item else { return };
    egui::Frame::none().fill(theme::mix(p.panel, p.accent, if p.dark { 0.1 } else { 0.06 })).rounding(12.0).stroke(egui::Stroke::new(1.5_f32, theme::mix(p.panel, p.accent, 0.65))).inner_margin(egui::Margin::same(13.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 11.0;
            let (badge, _) = ui.allocate_exact_size(egui::Vec2::splat(32.0), egui::Sense::hover());
            theme::badge(ui.painter(), badge, Icon::Shield, p.accent_text);
            ui.vertical(|ui| {
                ui.add(egui::Label::new(egui::RichText::new(&asked.title).font(theme::bold(14.0)).color(p.text)).wrap());
                if !asked.detail.is_empty() {
                    ui.add_space(4.0);
                    words::words(ui, &asked.detail, 12.5, p.text_dim);
                }
                ui.add_space(11.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if push(ui, Some(Icon::Check), "Allow", true).clicked() {
                        *action = Action::Answer { question: asked.id, allow: true };
                    }
                    if push(ui, None, "Don\u{2019}t allow", false).clicked() {
                        *action = Action::Answer { question: asked.id, allow: false };
                    }
                });
            });
        });
    });
}

/// Something Tequila has to say about the request, beside its icon. True when
/// Carry on, offered `again`, was pressed.
fn note(ui: &mut egui::Ui, text: &str, again: bool) -> bool {
    let p = theme::p();
    let top = ui.cursor().top();
    let left = ui.max_rect().left();
    let stopped = text == "Stopped.";
    let mut pressed = false;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(GUTTER);
        if stopped {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(58.0, 24.0), egui::Sense::hover());
            line(ui, rect.left_center(), 58.0, text, egui::FontId::proportional(12.5), p.text_dim);
            pressed = again && small(ui, Icon::ArrowRight, "Carry on").on_hover_text("Ask it to go on from where it stopped").clicked();
        } else {
            let place = egui::Frame::none().inner_margin(egui::Margin { left: 0.0, right: 0.0, top: 3.0, bottom: 3.0 });
            place.show(ui, |ui| ui.vertical(|ui| words::words(ui, text, 12.5, p.text_dim)));
        }
    });
    let icon = egui::Rect::from_center_size(egui::pos2(left + 8.0, top + 12.0), egui::Vec2::splat(if stopped { 11.0 } else { 14.0 }));
    icons::paint(ui.painter(), icon, if stopped { Icon::Stop } else { Icon::Alert }, p.text_dim);
    pressed
}

/// Something that went wrong: what, what was noted of it, and - at the end
/// of the chat - the way on. True when that was pressed.
fn problem(ui: &mut egui::Ui, text: &str, note: Option<&str>, again: bool) -> bool {
    let p = theme::p();
    let mut pressed = false;
    egui::Frame::none().fill(theme::mix(p.panel, p.danger, if p.dark { 0.12 } else { 0.07 })).rounding(12.0).stroke(egui::Stroke::new(1.0_f32, theme::mix(p.panel, p.danger, 0.45))).inner_margin(egui::Margin::same(13.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (mark, _) = ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::hover());
            icons::paint(ui.painter(), mark, Icon::Alert, p.danger);
            ui.vertical(|ui| {
                words::words(ui, text, words::SIZE - 0.5, p.text);
                if let Some(note) = note {
                    ui.add_space(5.0);
                    words::words(ui, note, 12.0, p.text_dim);
                }
                if again {
                    ui.add_space(10.0);
                    pressed = push(ui, Some(Icon::Refresh), "Try again", false).on_hover_text("Ask it to carry on with your request").clicked();
                }
            });
        });
    });
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tequila_ai::chat::{Asked, Step};

    fn you(text: &str) -> Item {
        Item::You { text: text.into(), pictures: Vec::new(), files: Vec::new() }
    }

    fn step(title: &str, status: Status) -> Item {
        Item::Step(Step { id: title.into(), title: title.into(), status, detail: String::new(), pictures: Vec::new() })
    }

    fn asked(answer: Option<bool>) -> Item {
        Item::Asked(Asked { id: 1, title: "Import a file?".into(), detail: String::new(), answer })
    }

    #[test]
    fn a_requests_steps_are_gathered_and_its_answer_is_left() {
        let items = [
            Item::Note("Before anything.".into()),
            you("Make it tan"),
            Item::Thought { text: "The cushions.".into(), seconds: 3.0 },
            step("Read the parts", Status::Done),
            Item::Said("Now the cushions.".into()),
            step("Library: Leather", Status::Done),
            Item::Said(" ".into()),
            asked(Some(true)),
            Item::Said("Done: **tan leather** on both.".into()),
            you("And the logo?"),
            Item::Said("Gold.".into()),
        ];
        let turns = turns(&items);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0], Turn { you: None, pieces: vec![Piece::Note(0)], all: 0..1 });
        assert_eq!(turns[1], Turn { you: Some(1), pieces: vec![Piece::Work(vec![2, 3, 4, 5, 7]), Piece::Said(8)], all: 1..9 });
        assert_eq!(turns[2], Turn { you: Some(9), pieces: vec![Piece::Said(10)], all: 9..11 });
    }

    #[test]
    fn an_answer_in_the_middle_is_not_folded_away() {
        let table = "| a | b |\n|---|---|\n| 1 | 2 |";
        let items = [step("Read the parts", Status::Done), Item::Said(table.into()), step("Look", Status::Done), Item::Said("Next, the light.".into()), Item::Problem("No answer.".into()), Item::Note("Ask again.".into()), asked(None)];
        assert_eq!(pieces(&items, 0..items.len()), [Piece::Work(vec![0]), Piece::Said(1), Piece::Work(vec![2]), Piece::Said(3), Piece::Problem(4, Some(5)), Piece::Question(6)]);
        // Words before a problem, though steps come after it: no work line
        // with nothing but words in it.
        let items = [Item::Said("Starting.".into()), Item::Problem("No answer.".into()), step("Look", Status::Done)];
        assert_eq!(pieces(&items, 0..3), [Piece::Said(0), Piece::Problem(1, None), Piece::Work(vec![2])]);
        assert!(in_passing("Now the cushions."));
        assert!(!in_passing("- one\n- two") && !in_passing(&"word ".repeat(80)));
    }

    #[test]
    fn the_line_says_how_long_and_how_much() {
        let items = [Item::Thought { text: "x".into(), seconds: 8.0 }, step("a", Status::Done), step("b", Status::Failed), step("c", Status::Done)];
        assert_eq!(summary(&items, &[0, 1, 2, 3], Some(80.0)), ("Worked for 1 min 20 s".into(), "3 steps \u{b7} 1 didn\u{2019}t work".into()));
        assert_eq!(summary(&items, &[1, 3], None), ("2 steps".into(), String::new()));
        assert_eq!(summary(&items, &[0], Some(80.0)), ("Thought for 8 s".into(), String::new()));
    }

    #[test]
    fn a_step_under_way_is_said_so() {
        assert_eq!(under_way("Read the parts"), "Reading the parts");
        assert_eq!(under_way("Looked in the library for \"leather\""), "Looking in the library for \"leather\"");
        assert_eq!(under_way("Library: Leather"), "Library: Leather");
        assert_eq!(under_way("Thinking"), "Thinking");
    }

    #[test]
    fn the_same_step_over_and_over_is_one_line() {
        let items = [step("Read the parts", Status::Done), step("Read the parts", Status::Done), step("Read the parts", Status::Failed), step("Look", Status::Done)];
        let rows: Vec<(usize, usize)> = rows(&items, &[0, 1, 2, 3]).iter().map(|row| (row.at, row.times)).collect();
        assert_eq!(rows, [(0, 2), (2, 1), (3, 1)]);
    }

    #[test]
    fn a_strip_shows_the_latest_that_fit() {
        assert_eq!(fit(&[100.0, 100.0, 100.0], 330.0, 6.0), 3);
        assert_eq!(fit(&[100.0, 100.0, 100.0], 212.0, 6.0), 2);
        // One is always shown, however narrow the panel.
        assert_eq!(fit(&[100.0, 100.0], 40.0, 6.0), 1);
        assert_eq!(fit(&[100.0; 5], 206.0, 6.0), 2);
    }

    #[test]
    fn a_step_has_the_icon_of_what_it_does() {
        for (title, icon) in [
            ("Looked at the viewport", Icon::Eye),
            ("Library: Leather, in tan", Icon::Library),
            ("Material: set color", Icon::Material),
            ("Camera: front view", Icon::Camera),
            ("Render to a file", Icon::Image),
            ("Found parts named \"logo\"", Icon::Search),
            ("Read the plugin guide", Icon::Puzzle),
            ("Something of its own", Icon::Sliders),
        ] {
            assert_eq!(icon_of(title), icon, "{title}");
        }
    }

    #[test]
    fn the_conversation_keeps_to_a_readable_width() {
        assert_eq!(side(400.0), SIDE);
        assert_eq!(side(1120.0), 200.0);
    }
}
