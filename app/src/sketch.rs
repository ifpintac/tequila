//! Drawing on the view, to show the Assistant what is meant: a ring round a
//! part, an arrow to a spot, "more shine here" written beside it.
//!
//! The marks belong to the message being written, not to the scene. While
//! they are drawn the view holds still - no turning, no selecting, no
//! gizmos - and its tools make way for these. *Add to message* takes a
//! picture of the view with the marks on it and attaches it, with what the
//! marks are and which parts are under them in words
//! ([`Sketch::told`]): a model that sees pictures poorly, or not at all,
//! still gets the parts by name. Nothing goes anywhere until the person
//! sends the message.
//!
//! A mark is kept from the middle of the picture, in the units the camera
//! keeps when the picture changes shape ([`Keeps`]), so it stays on what it
//! was drawn on when a panel is opened beside the view. A view that turns -
//! the Assistant may move it while it works - is another picture: the marks
//! wait, and *Go back* returns to the view they were drawn on.

use crate::composition::Keeps;
use crate::gizmo_ui;
use crate::icons::{self, Icon, Tone};
use crate::orbit::OrbitCamera;
use crate::theme;
use crate::TequilaApp;
use eframe::egui;
use egui::{pos2, vec2, Color32, Pos2, Rect, Stroke, Vec2};
use std::time::{Duration, Instant};
use tequila_scene::tree::NodeId;

/// The colours a mark can have, by the names a model is told them by: ones
/// few products have, and that read on light and dark.
pub const COLOURS: [(&str, Color32); 4] = [
    ("red", Color32::from_rgb(255, 56, 92)),
    ("yellow", Color32::from_rgb(255, 212, 0)),
    ("green", Color32::from_rgb(46, 214, 115)),
    ("blue", Color32::from_rgb(38, 150, 255)),
];

/// The most parts named for one mark.
const MOST_PARTS: usize = 8;
/// The most marks on one picture: past this nobody can tell them apart.
pub const MOST_MARKS: usize = 40;
/// The longest a note on the view may be, in characters.
const LONGEST: usize = 400;
/// How long the picture may take before the marks are given back.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Pen,
    Ring,
    Arrow,
    Words,
}

impl Tool {
    const ALL: [Tool; 4] = [Tool::Pen, Tool::Ring, Tool::Arrow, Tool::Words];

    fn icon(self) -> Icon {
        match self {
            Tool::Pen => Icon::Marker,
            Tool::Ring => Icon::Ring,
            Tool::Arrow => Icon::ArrowUpRight,
            Tool::Words => Icon::Letter,
        }
    }

    fn says(self) -> (&'static str, &'static str) {
        match self {
            Tool::Pen => ("Pen", "Draw freely: go round a part, underline it, shade it."),
            Tool::Ring => ("Circle", "Drag across what you mean. Shift keeps it round."),
            Tool::Arrow => ("Arrow", "Drag towards what you mean: the tip says which part."),
            Tool::Words => ("Text", "Click where it goes and type. Enter when done."),
        }
    }
}

/// A mark's shape, each point from the middle of the picture in what the
/// camera keeps of it ([`units`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Line(Vec<Vec2>),
    /// An ellipse in the box between two corners.
    Ring(Vec2, Vec2),
    /// From, and to its tip.
    Arrow(Vec2, Vec2),
    /// Where its left edge is, half way down, and what it says.
    Words(Vec2, String),
}

/// A part under a mark, and whether all of it that shows there is inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub node: NodeId,
    pub whole: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub shape: Shape,
    /// Which of [`COLOURS`].
    pub colour: usize,
    pub parts: Vec<Found>,
}

/// A note being typed on the view.
struct Typing {
    at: Vec2,
    text: String,
}

/// The way from the drawing to the message.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Adding {
    #[default]
    No,
    /// Asked for: the tools are off the view from the next frame.
    Wanted(Instant),
    /// The picture is being taken.
    Taking,
}

/// What the person asked for on the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    Add,
    Cancel,
    GoBack,
}

/// The marks as they go with the message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    /// What the model is told of them.
    pub words: String,
    /// The parts marked, for the chip: "Knuckle R, Shell R".
    pub names: Vec<String>,
    /// Something is written on the picture, which can be the whole message.
    pub written: bool,
}

#[derive(Default)]
pub struct Sketch {
    on: bool,
    tool: Tool,
    colour: usize,
    marks: Vec<Mark>,
    /// Marks taken back, to be put on again.
    undone: Vec<Mark>,
    /// The one being drawn.
    stroke: Option<Shape>,
    typing: Option<Typing>,
    /// The view the marks were drawn on.
    view: Option<OrbitCamera>,
    adding: Adding,
}

/// How many points one unit of a mark's place is, across and down.
fn units(rect: Rect, keeps: Keeps) -> Vec2 {
    match keeps {
        Keeps::Width { .. } => Vec2::splat(rect.width().max(1.0)),
        Keeps::Height => Vec2::splat(rect.height().max(1.0)),
        Keeps::Whole => rect.size().max(Vec2::splat(1.0)),
    }
}

/// The picture on screen, and the way between it and the marks' places.
#[derive(Clone, Copy)]
struct Sheet {
    rect: Rect,
    units: Vec2,
}

impl Sheet {
    fn new(rect: Rect, keeps: Keeps) -> Sheet {
        Sheet { rect, units: units(rect, keeps) }
    }

    fn place(&self, at: Pos2) -> Vec2 {
        (self.rect.clamp(at) - self.rect.center()) / self.units
    }

    fn at(&self, place: Vec2) -> Pos2 {
        self.rect.center() + place * self.units
    }

    /// How thick a mark is drawn: more on a large view, so that it is as
    /// plain in the picture, which is made smaller for a model.
    fn thick(&self) -> f32 {
        (self.rect.height() * 0.0055).clamp(3.0, 7.0)
    }

    fn font(&self) -> egui::FontId {
        theme::strong((self.rect.height() * 0.026).clamp(14.0, 28.0))
    }

    /// Across and down the picture, as shares of it.
    fn shares(&self, place: Vec2) -> Vec2 {
        (self.at(place) - self.rect.min) / self.rect.size().max(Vec2::splat(1.0))
    }
}

/// A line that comes back to where it began goes round something.
fn closed(points: &[Pos2]) -> bool {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return false };
    let size = Rect::from_points(points).size();
    let long: f32 = points.windows(2).map(|pair| pair[0].distance(pair[1])).sum();
    size.min_elem() >= 8.0 && first.distance(*last) < 0.35 * size.max_elem() && long > 1.8 * size.max_elem()
}

/// Whether `at` is inside the outline, by how often a line from it crosses
/// the edge.
fn within(outline: &[Pos2], at: Pos2) -> bool {
    let mut inside = false;
    let mut before = match outline.last() {
        Some(last) => *last,
        None => return false,
    };
    for point in outline {
        if (point.y > at.y) != (before.y > at.y) && at.x < (before.x - point.x) * (at.y - point.y) / (before.y - point.y) + point.x {
            inside = !inside;
        }
        before = *point;
    }
    inside
}

/// The outline of an ellipse in the box between two corners.
fn ring(a: Pos2, b: Pos2) -> Vec<Pos2> {
    let rect = Rect::from_two_pos(a, b);
    let turn = |i: usize| i as f32 / 72.0 * std::f32::consts::TAU;
    (0..72).map(|i| rect.center() + vec2(turn(i).cos() * rect.width(), turn(i).sin() * rect.height()) * 0.5).collect()
}

/// Counts what is met at each place looked at.
#[derive(Default)]
struct Tally(Vec<(NodeId, usize, usize)>);

impl Tally {
    fn add(&mut self, node: NodeId, inside: bool) {
        let index = self.0.iter().position(|(n, _, _)| *n == node).unwrap_or_else(|| {
            self.0.push((node, 0, 0));
            self.0.len() - 1
        });
        let entry = &mut self.0[index];
        *if inside { &mut entry.1 } else { &mut entry.2 } += 1;
    }

    /// The parts a mark means, first those it takes in whole and then by how
    /// much of the mark they fill. A ring is drawn loosely: one that clips a
    /// square part's corners is still round all of it, and a sliver at its
    /// edge is not what it is round.
    fn parts(mut self) -> Vec<Found> {
        let whole = |inside: usize, outside: usize| outside * 12 <= inside;
        let all: usize = self.0.iter().map(|(_, inside, _)| inside).sum();
        self.0.retain(|(_, inside, outside)| *inside > 0 && (whole(*inside, *outside) || inside * 20 >= all));
        self.0.sort_by_key(|(_, inside, outside)| (!whole(*inside, *outside), std::cmp::Reverse(*inside)));
        self.0.into_iter().map(|(node, inside, outside)| Found { node, whole: whole(inside, outside) }).collect()
    }
}

/// The parts inside an outline, looked at in a grid over it and a little
/// beyond, which is what tells a part taken in whole from one that goes on.
fn inside(outline: &[Pos2], view: Rect, under: &dyn Fn(Pos2) -> Option<NodeId>) -> Vec<Found> {
    let bounds = Rect::from_points(outline);
    let around = bounds.expand2(bounds.size() * 0.35).intersect(view);
    let step = (around.size().max_elem() / 44.0).max(1.5);
    let mut tally = Tally::default();
    let mut y = around.top() + step * 0.5;
    while y < around.bottom() {
        let mut x = around.left() + step * 0.5;
        while x < around.right() {
            let at = pos2(x, y);
            if let Some(node) = under(at) {
                tally.add(node, within(outline, at));
            }
            x += step;
        }
        y += step;
    }
    tally.parts()
}

/// The parts a mark is on, `under` saying what is at a point of the view.
fn parts_under(shape: &Shape, sheet: &Sheet, under: &dyn Fn(Pos2) -> Option<NodeId>) -> Vec<Found> {
    match shape {
        Shape::Ring(a, b) => inside(&ring(sheet.at(*a), sheet.at(*b)), sheet.rect, under),
        Shape::Line(places) => {
            let points: Vec<Pos2> = places.iter().map(|place| sheet.at(*place)).collect();
            if closed(&points) {
                return inside(&points, sheet.rect, under);
            }
            let mut tally = Tally::default();
            // Every few points of the way, however fast it was drawn.
            for pair in points.windows(2) {
                let steps = (pair[0].distance(pair[1]) / 4.0).ceil().max(1.0) as usize;
                for i in 0..steps.min(400) {
                    under(pair[0] + (pair[1] - pair[0]) * (i as f32 / steps as f32)).into_iter().for_each(|node| tally.add(node, true));
                }
            }
            points.last().and_then(|at| under(*at)).into_iter().for_each(|node| tally.add(node, true));
            tally.parts().into_iter().map(|found| Found { whole: false, ..found }).collect()
        }
        Shape::Arrow(from, to) => {
            let (from, to) = (sheet.at(*from), sheet.at(*to));
            // An arrow stops short of a small thing as often as it touches
            // it: what is just ahead of the tip, then just behind.
            let ahead = (to - from).normalized();
            let reach = sheet.rect.height() * 0.05;
            let tries = [0.0, 0.25, 0.5, 0.75, 1.0, -0.25, -0.5];
            let node = tries.iter().find_map(|t| under(to + ahead * (reach * t)));
            node.map(|node| Found { node, whole: false }).into_iter().collect()
        }
        Shape::Words(at, _) => under(sheet.at(*at)).map(|node| Found { node, whole: false }).into_iter().collect(),
    }
}

/// "a", "a and b", "a, b and c".
fn joined(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

impl Sketch {
    pub fn on(&self) -> bool {
        self.on
    }

    /// Start with a clean view.
    pub fn start(&mut self) {
        *self = Sketch { on: true, tool: self.tool, colour: self.colour, ..Sketch::default() };
    }

    /// Stop, and let the marks go. The tool and the colour are kept for the
    /// next time.
    pub fn put_away(&mut self) {
        *self = Sketch { tool: self.tool, colour: self.colour, ..Sketch::default() };
    }

    /// The picture could not be taken: back to drawing, nothing lost.
    pub fn give_back(&mut self) {
        self.adding = Adding::No;
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    fn add(&mut self, mark: Mark) {
        if self.marks.len() < MOST_MARKS {
            self.marks.push(mark);
            self.undone.clear();
        }
    }

    /// Take the last mark back.
    pub fn undo(&mut self) {
        if self.typing.take().is_none() {
            self.undone.extend(self.marks.pop());
        }
    }

    pub fn redo(&mut self) {
        self.marks.extend(self.undone.pop());
    }

    fn clear(&mut self) {
        self.typing = None;
        // Taken back one by one, last first, as undoing them would.
        while let Some(mark) = self.marks.pop() {
            self.undone.push(mark);
        }
    }

    /// Whether the view is another one than the marks were drawn on.
    fn moved(&self, camera: &OrbitCamera) -> bool {
        let other = |view: &OrbitCamera| view.camera.camera_to_world != camera.camera.camera_to_world || view.camera.projection != camera.camera.projection;
        !(self.marks.is_empty() && self.typing.is_none()) && self.view.as_ref().is_some_and(other)
    }

    /// The parts marked, each once: what is written stands beside what it
    /// is about, so it only counts where nothing else is marked.
    fn parts(&self) -> Vec<NodeId> {
        let of = |words: bool| self.marks.iter().filter(move |mark| matches!(mark.shape, Shape::Words(..)) == words).flat_map(|mark| &mark.parts);
        let mut all: Vec<NodeId> = Vec::new();
        for found in of(false).chain(of(true).filter(|_| self.marks.iter().all(|mark| matches!(mark.shape, Shape::Words(..))))) {
            if !all.contains(&found.node) {
                all.push(found.node);
            }
        }
        all
    }

    /// The marks in words, `name` giving a part's.
    fn told(&self, sheet: &Sheet, name: &dyn Fn(NodeId) -> Option<String>) -> Told {
        let called = |found: &Found| name(found.node).map(|name| format!("{name} (id {})", found.node.0));
        let list = |parts: Vec<String>| {
            let more = parts.len().saturating_sub(MOST_PARTS);
            let mut some: Vec<String> = parts.into_iter().take(MOST_PARTS).collect();
            if more > 0 {
                some.push(format!("{more} more"));
            }
            joined(&some)
        };
        let mut lines = Vec::new();
        for (index, mark) in self.marks.iter().enumerate() {
            let colour = COLOURS[mark.colour].0;
            let whole: Vec<String> = mark.parts.iter().filter(|found| found.whole).filter_map(called).collect();
            let some: Vec<String> = mark.parts.iter().filter(|found| !found.whole).filter_map(called).collect();
            let round = || match (whole.is_empty(), some.is_empty()) {
                (true, true) => "no part of the model".to_string(),
                (false, true) => list(whole.clone()),
                (true, false) => format!("part of {}", list(some.clone())),
                (false, false) => format!("{}, on or beside {}", list(whole.clone()), list(some.clone())),
            };
            let (says, at) = match &mark.shape {
                Shape::Ring(a, b) => (format!("a {colour} circle round {}", round()), (*a + *b) * 0.5),
                Shape::Line(places) => {
                    let points: Vec<Pos2> = places.iter().map(|place| sheet.at(*place)).collect();
                    let middle = sheet.place(Rect::from_points(&points).center());
                    let over = if some.is_empty() { "no part of the model".into() } else { list(some.clone()) };
                    let says = if closed(&points) { format!("a {colour} line drawn round {}", round()) } else { format!("a {colour} line over {over}") };
                    (says, middle)
                }
                Shape::Arrow(_, to) => (format!("a {colour} arrow to {}", if some.is_empty() { "a place with no part".into() } else { list(some.clone()) }), *to),
                Shape::Words(at, text) => {
                    let over = if some.is_empty() { String::new() } else { format!(", over {}", list(some.clone())) };
                    let beside = self.beside(index).map(|other| format!(", beside mark {}", other + 1)).unwrap_or_default();
                    (format!("the words \"{}\" in {colour}{beside}{over}", text.trim()), *at)
                }
            };
            let share = sheet.shares(at);
            lines.push(format!("{}. {says} ({:.0}% across the picture, {:.0}% down)", index + 1, share.x * 100.0, share.y * 100.0));
        }
        let words = format!(
            "The person drew on this picture of the view to show what they mean. The marks are theirs, and what they wrote on it is part of what they ask. They are on the picture only, not in the scene:\n{}",
            lines.join("\n")
        );
        Told { words, names: self.parts().into_iter().filter_map(name).collect(), written: self.marks.iter().any(|mark| matches!(mark.shape, Shape::Words(..))) }
    }

    /// The mark that what is written at `index` stands next to.
    fn beside(&self, index: usize) -> Option<usize> {
        let Shape::Words(at, _) = &self.marks[index].shape else { return None };
        let near = |shape: &Shape| match shape {
            Shape::Words(..) => None,
            Shape::Line(places) => places.iter().map(|place| (*place - *at).length()).min_by(f32::total_cmp),
            Shape::Ring(a, b) => {
                let ring = Rect::from_two_pos(a.to_pos2(), b.to_pos2());
                Some(ring.distance_to_pos(at.to_pos2()))
            }
            // Written at either end of an arrow, it is about the arrow.
            Shape::Arrow(from, to) => Some((*from - *at).length().min((*to - *at).length())),
        };
        let nearest = self.marks.iter().enumerate().filter_map(|(i, mark)| near(&mark.shape).map(|far| (i, far))).min_by(|a, b| a.1.total_cmp(&b.1));
        nearest.filter(|(_, far)| *far < 0.2).map(|(i, _)| i)
    }

    /// The pointer on the view: a stroke begun, gone on with and ended. The
    /// mark it made, for its parts to be found.
    fn pointer(&mut self, ui: &egui::Ui, sheet: &Sheet, response: &egui::Response) -> Option<Shape> {
        if response.hovered() {
            ui.ctx().set_cursor_icon(if self.tool == Tool::Words { egui::CursorIcon::Text } else { egui::CursorIcon::Crosshair });
        }
        let (pressed, down, origin, shift) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.press_origin(), i.modifiers.shift));
        if pressed && response.is_pointer_button_down_on() {
            if let Some(at) = origin.filter(|at| sheet.rect.contains(*at)) {
                // A click away from what was written ends it, and only that.
                let written = self.written();
                if written.is_some() {
                    return written;
                }
                let place = sheet.place(at);
                match self.tool {
                    Tool::Pen => self.stroke = Some(Shape::Line(vec![place])),
                    Tool::Ring => self.stroke = Some(Shape::Ring(place, place)),
                    Tool::Arrow => self.stroke = Some(Shape::Arrow(place, place)),
                    Tool::Words => self.typing = Some(Typing { at: place, text: String::new() }),
                }
            }
        }
        let stroke = self.stroke.as_mut()?;
        // Each place the pointer was since the last frame, for a curve that
        // is one however slowly the view draws.
        let went: Vec<Pos2> = ui.input(|i| i.events.iter().filter_map(|event| if let egui::Event::PointerMoved(at) = event { Some(*at) } else { None }).collect());
        for at in went {
            let place = sheet.place(at);
            match stroke {
                Shape::Line(places) => {
                    if places.last().is_none_or(|last| ((place - *last) * sheet.units).length() >= 2.5) {
                        places.push(place);
                    }
                }
                Shape::Ring(from, to) => {
                    *to = place;
                    if shift {
                        let size = (place - *from) * sheet.units;
                        let side = size.abs().max_elem();
                        *to = *from + vec2(side.copysign(size.x), side.copysign(size.y)) / sheet.units;
                    }
                }
                Shape::Arrow(_, to) => *to = place,
                Shape::Words(..) => {}
            }
        }
        if down {
            return None;
        }
        let stroke = self.stroke.take()?;
        // A click with a tool that is dragged is a slip, not a mark.
        let kept = match &stroke {
            Shape::Ring(a, b) => ((*b - *a) * sheet.units).abs().min_elem() >= 6.0,
            Shape::Arrow(a, b) => ((*b - *a) * sheet.units).length() >= 10.0,
            _ => true,
        };
        kept.then_some(stroke)
    }

    /// What was being typed, done with.
    fn written(&mut self) -> Option<Shape> {
        let typing = self.typing.take()?;
        let text = typing.text.trim();
        (!text.is_empty()).then(|| Shape::Words(typing.at, text.into()))
    }
}

// ---- how it looks --------------------------------------------------------------------

/// Black or white, whichever reads on `colour`.
fn ink(colour: Color32) -> Color32 {
    let light = 0.299 * colour.r() as f32 + 0.587 * colour.g() as f32 + 0.114 * colour.b() as f32;
    if light > 140.0 {
        Color32::from_rgb(18, 18, 18)
    } else {
        Color32::WHITE
    }
}

/// A line in a mark's colour with a dark edge, so that it reads on a part of
/// its own colour as well.
fn line(painter: &egui::Painter, points: Vec<Pos2>, round: bool, colour: Color32, thick: f32) {
    let edge = Color32::from_black_alpha(130);
    for (colour, thick) in [(edge, thick + 3.0), (colour, thick)] {
        if let ([first, .., last], false) = (points.as_slice(), round) {
            painter.circle_filled(*first, thick * 0.5, colour);
            painter.circle_filled(*last, thick * 0.5, colour);
        }
        let stroke = Stroke::new(thick, colour);
        painter.add(if round { egui::Shape::closed_line(points.clone(), stroke) } else { egui::Shape::line(points.clone(), stroke) });
    }
}

/// A line's corners cut, twice, which leaves a curve.
fn smooth(mut points: Vec<Pos2>) -> Vec<Pos2> {
    for _ in 0..2 {
        if points.len() < 3 {
            break;
        }
        let mut out = vec![points[0]];
        for pair in points.windows(2) {
            out.push(pair[0].lerp(pair[1], 0.25));
            out.push(pair[0].lerp(pair[1], 0.75));
        }
        out.extend(points.last());
        points = out;
    }
    points
}

/// Where what is written goes: beside its place, and kept on the picture.
fn plate(sheet: &Sheet, at: Vec2, size: Vec2) -> Rect {
    let size = size + vec2(18.0, 10.0);
    let left = sheet.at(at) - vec2(9.0, size.y * 0.5);
    let room = sheet.rect.shrink(4.0);
    let most = (room.max - size).max(room.min);
    Rect::from_min_size(left.clamp(room.min, most), size)
}

fn widest(sheet: &Sheet) -> f32 {
    (sheet.rect.width() * 0.42).max(120.0)
}

fn plate_under(painter: &egui::Painter, rect: Rect, colour: Color32) {
    painter.rect_filled(rect.expand(1.5), 8.5, Color32::from_black_alpha(130));
    painter.rect_filled(rect, 7.0, colour);
}

fn paint(painter: &egui::Painter, sheet: &Sheet, shape: &Shape, colour: usize) {
    let (colour, thick) = (COLOURS[colour].1, sheet.thick());
    match shape {
        Shape::Line(places) => {
            let points: Vec<Pos2> = places.iter().map(|place| sheet.at(*place)).collect();
            if let [only] = points.as_slice() {
                painter.circle_filled(*only, thick + 1.5, Color32::from_black_alpha(130));
                painter.circle_filled(*only, thick, colour);
            } else {
                line(painter, smooth(points), false, colour, thick);
            }
        }
        Shape::Ring(a, b) => line(painter, ring(sheet.at(*a), sheet.at(*b)), true, colour, thick),
        Shape::Arrow(from, to) => {
            let (from, to) = (sheet.at(*from), sheet.at(*to));
            let long = (to - from).length();
            if long < 1.0 {
                return;
            }
            let back = (from - to) / long;
            let head = (thick * 5.0).min(long * 0.6);
            let side = |turn: f32| to + egui::emath::Rot2::from_angle(turn) * back * head;
            // One line through both, so that the dark edge goes round the
            // whole arrow and not between its strokes.
            let (left, right) = (side(0.52), side(-0.52));
            for (colour, thick) in [(Color32::from_black_alpha(130), thick + 3.0), (colour, thick)] {
                let stroke = Stroke::new(thick, colour);
                painter.line_segment([from, to + back * thick], stroke);
                painter.add(egui::Shape::line(vec![left, to, right], stroke));
                for end in [from, left, right] {
                    painter.circle_filled(end, thick * 0.5, colour);
                }
            }
        }
        Shape::Words(at, text) => {
            let ink = ink(colour);
            let galley = painter.layout(text.clone(), sheet.font(), ink, widest(sheet));
            let rect = plate(sheet, *at, galley.size());
            plate_under(painter, rect, colour);
            painter.galley(rect.min + vec2(9.0, 5.0), galley, ink);
        }
    }
}

/// A button of words on the bar.
fn worded(ui: &egui::Ui, rect: Rect, name: &str, text: &str, main: bool, enabled: bool) -> bool {
    let p = theme::p();
    let response = ui.interact(rect, ui.id().with(("sketch", name)), egui::Sense::click_and_drag());
    let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), enabled && response.hovered(), 0.1);
    let (fill, ink) = match (main, enabled) {
        (true, true) => (theme::mix(p.accent, p.text, 0.14 * ease), p.on_accent),
        (true, false) => (p.control, p.text_faint),
        _ => (p.hover.gamma_multiply(0.7 * ease), theme::mix(p.text_dim, p.text, ease)),
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, theme::strong(12.5), ink);
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && response.clicked()
}

impl Sketch {
    /// The bar over the view: the tools, the colours, back and clear, and
    /// what becomes of it. `under` is what has been marked, in a line, and
    /// `undo` the keys that take a mark back.
    fn bar(&mut self, ui: &egui::Ui, area: Rect, under: &str, undo: &str, moved: bool) -> Option<Ask> {
        const SIDE: f32 = 30.0;
        const GAP: f32 = 9.0;
        let sense = egui::Sense::click_and_drag();
        let wide = area.width() >= 560.0;
        let (cancel, add) = if wide { (64.0, 122.0) } else { (SIDE, 52.0) };
        let width = 4.0 + SIDE * 4.0 + GAP + 22.0 * 4.0 + GAP + SIDE * 2.0 + GAP + cancel + 4.0 + add + 4.0;
        let bar = Rect::from_center_size(pos2(area.center().x, area.top() + 12.0 + (SIDE + 8.0) * 0.5), vec2(width, SIDE + 8.0));
        icons::island(ui.painter(), bar);
        // Its ground takes what misses a button, or the view would draw.
        ui.interact(bar, ui.id().with("sketch-bar"), sense);
        let mut ask = None;
        let mut x = bar.left() + 4.0;
        let mut next = |width: f32| {
            let rect = Rect::from_min_size(pos2(x, bar.top() + 4.0), vec2(width, SIDE));
            x += width;
            rect
        };
        let divider = |rect: Rect| {
            ui.painter().line_segment([pos2(rect.center().x, rect.top() + 5.0), pos2(rect.center().x, rect.bottom() - 5.0)], Stroke::new(1.0_f32, theme::p().line));
        };
        for tool in Tool::ALL {
            let rect = next(SIDE);
            let response = ui.interact(rect, ui.id().with(("sketch-tool", tool as usize)), sense);
            icons::paint_button(ui, rect.shrink(1.0), &response, tool.icon(), if self.tool == tool { Tone::On } else { Tone::Quiet }, true);
            if response.clicked() {
                self.tool = tool;
            }
            let (name, says) = tool.says();
            icons::tip(response, name, says, "");
        }
        divider(next(GAP));
        for (index, (name, colour)) in COLOURS.into_iter().enumerate() {
            let rect = next(22.0);
            let response = ui.interact(rect, ui.id().with(("sketch-colour", index)), sense);
            let ease = ui.ctx().animate_bool_with_time(response.id.with("ease"), response.hovered(), 0.1);
            ui.painter().circle_filled(rect.center(), 6.0 + ease, colour);
            if self.colour == index {
                ui.painter().circle_stroke(rect.center(), 9.0, Stroke::new(1.5_f32, theme::p().text));
            }
            if response.clicked() {
                self.colour = index;
            }
            let mut name = name.to_string();
            name[..1].make_ascii_uppercase();
            response.on_hover_text(name);
        }
        divider(next(GAP));
        let some = !self.marks.is_empty() || self.typing.is_some();
        for (icon, name, keys) in [(Icon::Undo, "Take the last mark back", undo), (Icon::Trash, "Clear", "")] {
            let rect = next(SIDE);
            let response = ui.interact(rect, ui.id().with(("sketch-do", name)), sense);
            icons::paint_button(ui, rect.shrink(1.0), &response, icon, Tone::Quiet, some);
            if response.clicked() && some {
                if icon == Icon::Undo {
                    self.undo();
                } else {
                    self.clear();
                }
            }
            icons::tip(response, name, "", keys);
        }
        divider(next(GAP));
        if wide {
            if worded(ui, next(cancel), "cancel", "Cancel", false, true) {
                ask = Some(Ask::Cancel);
            }
        } else {
            let rect = next(cancel);
            let response = ui.interact(rect, ui.id().with("sketch-cancel"), sense);
            icons::paint_button(ui, rect.shrink(1.0), &response, Icon::Close, Tone::Quiet, true);
            if response.on_hover_text("Cancel").clicked() {
                ask = Some(Ask::Cancel);
            }
        }
        next(4.0);
        if worded(ui, next(add).shrink2(vec2(0.0, 1.0)), "add", if wide { "Add to message" } else { "Add" }, true, some && !moved) {
            ask = Some(Ask::Add);
        }

        // Under it, what it is about; and where the view has turned since,
        // the way back to the one the marks are on.
        let p = theme::p();
        let text = if moved { "The view has moved since you drew on it." } else { under };
        let mut job = egui::text::LayoutJob::simple_singleline(text.into(), egui::FontId::proportional(12.0), if some || moved { p.text } else { p.text_dim });
        job.wrap = egui::text::TextWrapping::truncate_at_width((area.width() - 60.0).clamp(80.0, 620.0));
        let galley = ui.fonts(|f| f.layout_job(job));
        let back = if moved { 78.0 } else { 0.0 };
        let line = Rect::from_center_size(pos2(area.center().x, bar.bottom() + 8.0 + 13.0), vec2(galley.size().x + 24.0 + back, 26.0));
        ui.painter().rect(line, 13.0, p.island, Stroke::new(1.0_f32, p.island_line));
        ui.painter().galley(pos2(line.left() + 12.0, line.center().y - galley.size().y * 0.5), galley, p.text);
        if moved {
            let rect = Rect::from_min_max(pos2(line.right() - back - 2.0, line.top() + 3.0), line.max - vec2(3.0, 3.0));
            if worded(ui, rect, "go back", "Go back", true, true) {
                ask = Some(Ask::GoBack);
            }
        }
        ask
    }

    /// The note being typed, on a plate as it will be.
    fn field(&mut self, ui: &mut egui::Ui, sheet: &Sheet) {
        let Some(typing) = &mut self.typing else { return };
        let (colour, font) = (COLOURS[self.colour].1, sheet.font());
        let ink = ink(colour);
        let shown = if typing.text.is_empty() { "Say it here" } else { typing.text.as_str() };
        let size = ui.painter().layout(shown.into(), font.clone(), ink, widest(sheet)).size();
        // Room for the next letter, so the line does not wrap as it is typed.
        let size = vec2((size.x + font.size).min(widest(sheet) + 2.0), size.y);
        let rect = plate(sheet, typing.at, size);
        plate_under(ui.painter(), rect, colour);
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(9.0, 5.0))));
        inner.visuals_mut().text_cursor.stroke = Stroke::new(2.0_f32, ink);
        inner.visuals_mut().selection.bg_fill = ink.gamma_multiply(0.3);
        let edit = egui::TextEdit::multiline(&mut typing.text)
            .id(egui::Id::new("sketch-words"))
            .frame(false)
            .margin(egui::Margin::ZERO)
            .desired_rows(1)
            .desired_width(size.x)
            .char_limit(LONGEST)
            .font(font.clone())
            .text_color(ink)
            .hint_text(egui::RichText::new("Say it here").font(font).color(ink.gamma_multiply(0.55)));
        let response = inner.add(edit);
        if !response.has_focus() {
            response.request_focus();
        }
    }

    /// The keys that mean something here, taken before anything else has
    /// them: Enter and Escape end what is typed first. Undo and redo are
    /// whichever keys the person has them on (`TequilaApp::global_hotkeys`).
    fn keys(&mut self, ui: &egui::Ui) -> (Option<Shape>, Option<Ask>) {
        let typing = self.typing.is_some();
        // Another field - the message box, a name in the tree - has its own.
        if !typing && ui.memory(|m| m.focused().is_some()) {
            return (None, None);
        }
        let key = |modifiers, key| ui.input_mut(|i| i.consume_key(modifiers, key));
        let enter = key(egui::Modifiers::NONE, egui::Key::Enter);
        let escape = key(egui::Modifiers::NONE, egui::Key::Escape);
        if typing {
            // What is typed has its own undo, a letter at a time.
            return (if enter || escape { self.written() } else { None }, None);
        }
        let ask = match (enter && !self.marks.is_empty(), escape) {
            (true, _) => Some(Ask::Add),
            (_, true) => Some(Ask::Cancel),
            _ => None,
        };
        (None, ask)
    }
}

// ---- in the application --------------------------------------------------------------

impl TequilaApp {
    fn sheet(&self, rect: Rect) -> Sheet {
        Sheet::new(rect, Keeps::of(&self.camera.camera.projection))
    }

    /// Put a mark on the view, with the parts it is on.
    pub(crate) fn mark(&mut self, rect: Rect, shape: Shape, colour: usize) {
        let (picker, camera, mapping) = (self.orchestrator.picker(), &self.camera.camera, self.project.mapping());
        let under = |at: Pos2| {
            let hit = picker.as_ref()?.pick(&gizmo_ui::ray_through(camera, rect, at)?)?;
            mapping.node_of(hit.instance)
        };
        let parts = parts_under(&shape, &self.sheet(rect), &under);
        if self.sketch.marks.is_empty() {
            self.sketch.view = Some(self.camera.clone());
        }
        self.sketch.add(Mark { shape, colour, parts });
    }

    fn part_name(&self, node: NodeId) -> Option<String> {
        self.project.document().tree.get(node).map(|node| node.name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect())
    }

    /// The parts marked so far, by name.
    pub(crate) fn marked(&self) -> Vec<String> {
        self.sketch.parts().into_iter().filter_map(|node| self.part_name(node)).collect()
    }

    /// Stop drawing where there is no message to draw for any more: the
    /// Assistant closed or hidden, or the view being presented.
    pub(crate) fn sketch_ends(&mut self) {
        let hidden = !self.assistant.open || (self.full_viewport && !self.assistant.detached) || self.presenting.is_some();
        if self.sketch.on && hidden {
            self.sketch.put_away();
        }
    }

    /// Ask for the marks to go with the message, as the button does.
    pub(crate) fn add_sketch(&mut self) -> bool {
        if let Some(shape) = self.sketch.written() {
            self.mark(self.viewport_rect, shape, self.sketch.colour);
        }
        let ready = self.sketch.on && !self.sketch.marks.is_empty() && !self.sketch.moved(&self.camera);
        if ready && self.sketch.adding == Adding::No {
            self.sketch.adding = Adding::Wanted(Instant::now());
        }
        ready
    }

    /// The drawing over the view, once the picture under it is painted:
    /// what the pointer and the keys do to it, the marks, and the bar.
    pub(crate) fn sketch_frame(&mut self, ui: &mut egui::Ui, area: Rect, rect: Rect, response: &egui::Response) {
        // Another picture of the window is being taken - the Assistant
        // looking at its own work, say. What is drawn is the person's until
        // they send it, so it is not on that one.
        if self.screenshot_requested && self.sketch.adding != Adding::Taking {
            return;
        }
        let sheet = self.sheet(rect);
        let moved = self.sketch.moved(&self.camera);
        let mut asked = None;
        if self.sketch.adding == Adding::No {
            let (typed, ask) = self.sketch.keys(ui);
            asked = ask;
            let drawn = if moved { None } else { typed.or_else(|| self.sketch.pointer(ui, &sheet, response)) };
            if self.sketch.marks.is_empty() && self.sketch.typing.is_some() && self.sketch.view.is_none() {
                self.sketch.view = Some(self.camera.clone());
            }
            if let Some(shape) = drawn {
                if self.sketch.marks.len() >= MOST_MARKS {
                    self.toasts.warn(format!("A picture takes up to {MOST_MARKS} marks."));
                }
                self.mark(rect, shape, self.sketch.colour);
            }
        }

        if !moved {
            let painter = ui.painter_at(rect);
            for mark in &self.sketch.marks {
                paint(&painter, &sheet, &mark.shape, mark.colour);
            }
            if let Some(stroke) = &self.sketch.stroke {
                paint(&painter, &sheet, stroke, self.sketch.colour);
            }
            self.sketch.field(ui, &sheet);
        }

        match self.sketch.adding {
            Adding::No => {
                // A line round the view says that it is being drawn on.
                ui.painter().rect_stroke(rect.shrink(1.0), 0.0, Stroke::new(2.0_f32, theme::p().accent.gamma_multiply(0.75)));
                let names = self.marked();
                let under = match (self.sketch.marks.is_empty(), names.is_empty()) {
                    (true, _) => "Circle it, point at it, or write on it.".to_string(),
                    (false, true) => "Your marks are not on a part.".to_string(),
                    (false, false) => format!("You marked {}", crate::attachments::listed(&names)),
                };
                // Out of the way of a stroke that goes under it.
                let drawing = self.sketch.stroke.is_some();
                let undo = self.key(crate::shortcuts::Action::Undo);
                let clear = ui.ctx().animate_bool_with_time(ui.id().with("sketch-clear"), drawing, 0.12);
                ui.scope(|ui| {
                    ui.set_opacity(1.0 - 0.75 * clear);
                    let pressed = self.sketch.bar(ui, area, &under, &undo, moved);
                    asked = asked.or(pressed);
                });
            }
            Adding::Wanted(since) => {
                let mut assistant = std::mem::take(&mut self.assistant);
                let name = |node| self.part_name(node);
                let told = self.sketch.told(&sheet, &name);
                if assistant.send_marked(self, told) {
                    self.sketch.adding = Adding::Taking;
                } else if since.elapsed() > PATIENCE {
                    self.sketch.give_back();
                    self.toasts.warn("The picture of the view could not be taken. Try again in a moment.");
                }
                self.assistant = assistant;
                ui.ctx().request_repaint();
            }
            Adding::Taking => ui.ctx().request_repaint(),
        }

        match asked {
            Some(Ask::Add) => {
                self.add_sketch();
                ui.ctx().request_repaint();
            }
            Some(Ask::Cancel) => self.sketch.put_away(),
            Some(Ask::GoBack) => {
                if let Some(view) = self.sketch.view.clone() {
                    self.camera = view;
                    self.submit();
                }
            }
            None => {}
        }
    }

    /// A mark as a script writes one, its places in shares of the picture,
    /// across and down.
    pub(crate) fn mark_from(&mut self, value: &tequila_format::json::Value) -> Result<(), String> {
        let sheet = self.sheet(self.viewport_rect);
        let place = |numbers: &[f64]| sheet.place(self.viewport_rect.min + vec2(numbers[0] as f32, numbers[1] as f32) * self.viewport_rect.size());
        let numbers = |key: &str, count: usize| -> Result<Option<Vec<f64>>, String> {
            let Some(value) = value.get(key) else { return Ok(None) };
            let list: Vec<f64> = value.as_array().iter().filter_map(|n| n.as_f64()).filter(|n| (0.0..=1.0).contains(n)).collect();
            (list.len() == count).then_some(Some(list)).ok_or(format!("`{key}` takes {count} numbers from 0 to 1, across and down the picture"))
        };
        let shape = if let Some(n) = numbers("circle", 4)? {
            Shape::Ring(place(&n[..2]), place(&n[2..]))
        } else if let Some(n) = numbers("arrow", 4)? {
            Shape::Arrow(place(&n[..2]), place(&n[2..]))
        } else if let Some(points) = value.get("line").map(|list| list.as_array()) {
            let mut places = Vec::new();
            for point in points {
                let pair: Vec<f64> = point.as_array().iter().filter_map(|n| n.as_f64()).filter(|n| (0.0..=1.0).contains(n)).collect();
                if pair.len() != 2 {
                    return Err("`line` takes a list of points, each two numbers from 0 to 1".into());
                }
                places.push(place(&pair));
            }
            if places.is_empty() {
                return Err("`line` takes at least one point".into());
            }
            Shape::Line(places)
        } else if let Some(text) = value.get("text").and_then(|text| text.as_str()).filter(|text| !text.trim().is_empty()) {
            let at = numbers("at", 2)?.ok_or("`text` needs `at`: two numbers from 0 to 1, across and down the picture")?;
            Shape::Words(place(&at), text.trim().chars().take(LONGEST).collect())
        } else {
            return Err("a mark is a `circle`, an `arrow`, a `line` or a `text`".into());
        };
        let colour = match value.get("colour").or_else(|| value.get("color")).and_then(|name| name.as_str()) {
            Some(name) => COLOURS.iter().position(|(colour, _)| *colour == name).ok_or("a mark is red, yellow, green or blue")?,
            None => self.sketch.colour,
        };
        if self.sketch.marks.len() >= MOST_MARKS {
            return Err(format!("a picture takes up to {MOST_MARKS} marks"));
        }
        self.mark(self.viewport_rect, shape, colour);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Rect = Rect { min: Pos2 { x: 100.0, y: 50.0 }, max: Pos2 { x: 700.0, y: 450.0 } };

    fn sheet() -> Sheet {
        Sheet::new(VIEW, Keeps::Width { shift_y: 0.0 })
    }

    /// A wide shell with a small knob on it, and a cable beside them.
    fn under(at: Pos2) -> Option<NodeId> {
        if at.distance(pos2(400.0, 250.0)) < 20.0 {
            Some(NodeId(1))
        } else if Rect::from_min_max(pos2(200.0, 150.0), pos2(600.0, 350.0)).contains(at) {
            Some(NodeId(2))
        } else if Rect::from_min_max(pos2(630.0, 60.0), pos2(640.0, 440.0)).contains(at) {
            Some(NodeId(3))
        } else {
            None
        }
    }

    fn name(node: NodeId) -> Option<String> {
        ["Knob", "Shell", "Cable"].get(node.0 as usize - 1).map(|name| name.to_string())
    }

    fn found(shape: &Shape) -> Vec<(u64, bool)> {
        parts_under(shape, &sheet(), &under).into_iter().map(|found| (found.node.0 as u64, found.whole)).collect()
    }

    fn at(x: f32, y: f32) -> Vec2 {
        sheet().place(pos2(x, y))
    }

    #[test]
    fn a_ring_means_what_it_goes_round_first_and_what_that_is_on_after() {
        assert_eq!(found(&Shape::Ring(at(370.0, 220.0), at(430.0, 280.0))), [(1, true), (2, false)]);
        // Round all of it but its very corners, and one drawn by hand, not
        // quite closed.
        assert_eq!(found(&Shape::Ring(at(150.0, 90.0), at(615.0, 420.0))), [(2, true), (1, true)]);
        let hand: Vec<Vec2> = (0..34).map(|i| i as f32 / 36.0 * std::f32::consts::TAU).map(|t| at(400.0 + 32.0 * t.cos(), 250.0 + 32.0 * t.sin())).collect();
        assert_eq!(found(&Shape::Line(hand)), [(1, true), (2, false)]);
        // Round nothing.
        assert_eq!(found(&Shape::Ring(at(110.0, 380.0), at(180.0, 440.0))), []);
    }

    #[test]
    fn a_line_means_what_it_runs_over_and_an_arrow_what_it_points_at() {
        assert_eq!(found(&Shape::Line(vec![at(220.0, 300.0), at(560.0, 300.0)])), [(2, false)]);
        assert_eq!(found(&Shape::Line(vec![at(384.0, 250.0), at(416.0, 250.0)])), [(1, false)]);
        // A dot.
        assert_eq!(found(&Shape::Line(vec![at(635.0, 100.0)])), [(3, false)]);
        // On it, a little short of it, and a little past it.
        for x in [634.0, 621.0, 646.0] {
            assert_eq!(found(&Shape::Arrow(at(605.0, 100.0), at(x, 100.0))), [(3, false)], "{x}");
        }
        assert_eq!(found(&Shape::Arrow(at(300.0, 90.0), at(120.0, 90.0))), []);
    }

    fn drawn(shapes: Vec<(Shape, usize)>) -> Sketch {
        let marks = shapes.into_iter().map(|(shape, colour)| Mark { parts: parts_under(&shape, &sheet(), &under), shape, colour }).collect();
        Sketch { on: true, marks, ..Default::default() }
    }

    #[test]
    fn the_marks_are_told_in_words_by_the_parts_they_are_on() {
        let sketch = drawn(vec![
            (Shape::Ring(at(370.0, 220.0), at(430.0, 280.0)), 0),
            (Shape::Words(at(440.0, 250.0), "more shine here".into()), 1),
            (Shape::Arrow(at(660.0, 200.0), at(636.0, 200.0)), 3),
            (Shape::Line(vec![at(120.0, 400.0), at(180.0, 400.0)]), 0),
        ]);
        let told = sketch.told(&sheet(), &name);
        let lines: Vec<&str> = told.words.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "1. a red circle round Knob (id 1), on or beside Shell (id 2) (50% across the picture, 50% down)",
                "2. the words \"more shine here\" in yellow, beside mark 1, over Shell (id 2) (57% across the picture, 50% down)",
                "3. a blue arrow to Cable (id 3) (89% across the picture, 38% down)",
                "4. a red line over no part of the model (8% across the picture, 88% down)",
            ]
        );
        assert_eq!((told.names.join(", ").as_str(), told.written), ("Knob, Shell, Cable", true));
        // Words alone say what they are over; a part that has gone is not
        // told of.
        let sketch = drawn(vec![(Shape::Words(at(300.0, 200.0), "matte".into()), 0)]);
        assert_eq!(sketch.told(&sheet(), &name).names, ["Shell"]);
        assert_eq!(sketch.told(&sheet(), &|_| None).names, Vec::<String>::new());
    }

    #[test]
    fn a_mark_stays_on_what_it_was_drawn_on_when_the_view_changes_shape() {
        use tequila_render_core::camera::{Camera, Projection};
        let mut camera = Camera::default();
        for projection in [Projection::Perspective { focal_length_mm: 50.0 }, Projection::Orthographic { scale: 4.0 }] {
            camera.projection = projection;
            let point = tequila_core::math::vec3(0.4, -0.3, -5.0);
            let narrow = Rect::from_min_size(pos2(10.0, 20.0), vec2(500.0, 600.0));
            let on = |rect| gizmo_ui::project_point(&camera, rect, point).unwrap();
            let place = Sheet::new(VIEW, Keeps::of(&projection)).place(on(VIEW));
            assert!(Sheet::new(narrow, Keeps::of(&projection)).at(place).distance(on(narrow)) < 0.5, "{projection:?}");
        }
    }

    // ---- in the application

    /// One frame of the view, a pixel a point, with these events.
    fn frame(app: &mut TequilaApp, ctx: &egui::Context, events: Vec<egui::Event>) {
        let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0))), events, ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.0);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| app.viewport(ui));
            app.global_hotkeys(ctx);
        });
    }

    fn button(at: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    fn drag(app: &mut TequilaApp, ctx: &egui::Context, from: Pos2, to: Pos2) {
        frame(app, ctx, vec![egui::Event::PointerMoved(from)]);
        frame(app, ctx, vec![button(from, true)]);
        frame(app, ctx, vec![egui::Event::PointerMoved(from.lerp(to, 0.5)), egui::Event::PointerMoved(to)]);
        frame(app, ctx, vec![button(to, false)]);
    }

    fn press(app: &mut TequilaApp, ctx: &egui::Context, key: egui::Key, modifiers: egui::Modifiers) {
        frame(app, ctx, vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
    }

    /// The demo scene with the Assistant open and the view being drawn on.
    fn drawing() -> (TequilaApp, egui::Context) {
        let mut app = TequilaApp::for_tests();
        app.show_render_frame = false;
        app.assistant.open = true;
        app.frame(true);
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        frame(&mut app, &ctx, Vec::new());
        let since = Instant::now();
        while app.orchestrator.picker().is_none() {
            assert!(since.elapsed().as_secs() < 30, "the view built nothing to pick");
            std::thread::sleep(Duration::from_millis(5));
        }
        app.sketch.start();
        frame(&mut app, &ctx, Vec::new());
        (app, ctx)
    }

    #[test]
    fn drawing_marks_the_parts_and_leaves_the_view_and_the_scene_alone() {
        let (mut app, ctx) = drawing();
        let (view, depth) = (app.camera.camera, app.project.bus().depth());
        let middle = app.viewport_rect.center();
        app.sketch.tool = Tool::Ring;
        drag(&mut app, &ctx, middle - vec2(150.0, 120.0), middle + vec2(150.0, 120.0));
        assert_eq!(app.sketch.marks().len(), 1);
        assert!(!app.marked().is_empty(), "a ring round the middle of the scene is round nothing");
        // A slip with the ring is no mark; the wheel and the right button
        // move nothing.
        drag(&mut app, &ctx, middle, middle + vec2(2.0, 2.0));
        frame(&mut app, &ctx, vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, 3.0), modifiers: egui::Modifiers::NONE }]);
        assert_eq!(app.sketch.marks().len(), 1);
        assert_eq!((app.camera.camera, app.project.bus().depth()), (view, depth));
        assert_eq!(app.project.selection.nodes().count(), 0);

        // Undo and redo are the marks', and other keys wait.
        press(&mut app, &ctx, egui::Key::Z, egui::Modifiers::COMMAND);
        assert!(app.sketch.marks().is_empty() && app.project.bus().depth() == depth);
        press(&mut app, &ctx, egui::Key::Z, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
        assert_eq!(app.sketch.marks().len(), 1);
        press(&mut app, &ctx, egui::Key::Delete, egui::Modifiers::NONE);
        press(&mut app, &ctx, egui::Key::A, egui::Modifiers::COMMAND);
        assert!(app.project.bus().depth() == depth && app.project.selection.nodes().count() == 0);

        // Typed where it is clicked, and done with Enter.
        app.sketch.tool = Tool::Words;
        let away = middle + vec2(200.0, 0.0);
        frame(&mut app, &ctx, vec![egui::Event::PointerMoved(away)]);
        frame(&mut app, &ctx, vec![button(away, true)]);
        frame(&mut app, &ctx, vec![button(away, false)]);
        frame(&mut app, &ctx, vec![egui::Event::Text("more shine".into())]);
        press(&mut app, &ctx, egui::Key::Enter, egui::Modifiers::NONE);
        assert!(matches!(&app.sketch.marks()[1].shape, Shape::Words(_, text) if text == "more shine"), "{:?}", app.sketch.marks());
        assert!(app.sketch.on() && app.sketch.adding == Adding::No);

        press(&mut app, &ctx, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(!app.sketch.on() && app.sketch.marks().is_empty());
        // And the view is the pointer's again.
        drag(&mut app, &ctx, middle, middle + vec2(60.0, 0.0));
        assert_ne!(app.camera.camera, view);
    }

    #[test]
    fn the_marked_picture_goes_into_the_message_with_the_parts_by_name() {
        let (mut app, ctx) = drawing();
        assert!(!app.add_sketch(), "nothing drawn, and it would be added");
        let middle = app.viewport_rect.center();
        app.sketch.tool = Tool::Ring;
        drag(&mut app, &ctx, middle - vec2(150.0, 120.0), middle + vec2(150.0, 120.0));
        let names = app.marked();
        // Another picture of the window is under way: this one waits.
        app.pending_screenshot = Some("elsewhere.png".into());
        press(&mut app, &ctx, egui::Key::Enter, egui::Modifiers::NONE);
        frame(&mut app, &ctx, Vec::new());
        assert!(matches!(app.sketch.adding, Adding::Wanted(_)));
        app.pending_screenshot = None;
        frame(&mut app, &ctx, Vec::new());
        assert_eq!(app.sketch.adding, Adding::Taking);

        let path = app.pending_screenshot.take().expect("no picture was asked for");
        crate::channel::write_png(&path, &egui::ColorImage::new([8, 6], Color32::RED)).unwrap();
        let mut assistant = std::mem::take(&mut app.assistant);
        assistant.pump(&mut app, &ctx);
        app.assistant = assistant;
        assert!(!app.sketch.on() && !path.exists());
        let attached = &app.assistant.panel.attached;
        let told = attached.items[0].drawn.as_ref().expect("the picture has no marks");
        assert_eq!(told.names, names);
        assert_eq!(attached.items[0].says(), crate::attachments::listed(&names));
        assert!(!app.assistant.is_working(), "it was sent before the person sent it");
    }

    #[test]
    fn marks_wait_for_the_view_they_were_drawn_on() {
        let (mut app, ctx) = drawing();
        let middle = app.viewport_rect.center();
        drag(&mut app, &ctx, middle - vec2(90.0, 0.0), middle + vec2(90.0, 0.0));
        let view = app.camera.camera;
        app.camera.orbit((80.0, 10.0), 480.0);
        assert!(app.sketch.moved(&app.camera) && !app.add_sketch());
        // Nothing is drawn on another view, and nothing is lost.
        drag(&mut app, &ctx, middle, middle + vec2(50.0, 50.0));
        assert_eq!(app.sketch.marks().len(), 1);
        app.camera = app.sketch.view.unwrap();
        assert!(app.camera.camera == view && app.add_sketch());
        // Closing the Assistant puts the drawing away.
        app.assistant.open = false;
        app.sketch_ends();
        assert!(!app.sketch.on());
    }
}
