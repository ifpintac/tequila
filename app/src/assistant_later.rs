//! Messages written while the Assistant works.
//!
//! They line up over the message box, where they can be put in another
//! order, changed, or taken off. Each goes at the first chance: with the
//! results of the step being carried out, in Tequila's own loop and with an
//! agent that takes more in ([`Agent::takes_more`]); as the next request,
//! when this one is done, with any other. A request that is being stopped
//! takes nothing more in, and what was on its way to it is back in the line
//! ([`Assistant::halt`]). After Stop, or a request that failed, they wait for
//! the person: what comes next was thought of when all was going well.
//!
//! [`Agent::takes_more`]: tequila_ai::acp::Agent::takes_more

use crate::assistant::{Around, Assistant, Backend};
use crate::assistant_chat::line;
use crate::assistant_panel::quiet;
use crate::attachments::Attachments;
use crate::icons::{self, Icon};
use crate::theme;
use tequila_ai::acp::Block;
use tequila_ai::chat::{self, Item, Status};
use tequila_ai::Part;

/// What goes before a message that reaches the model in the middle of a
/// request, so that it does not drop what it was doing.
const MEANWHILE: &str = "(Said while you were working. Take it in from here, and still finish what was asked before, except where this changes it.)";

/// The height of a row, and of the most that show without scrolling.
const ROW: f32 = 30.0;
const MOST: f32 = 4.5;

/// A message waiting for its turn.
pub(crate) struct Later {
    pub id: u64,
    pub text: String,
    /// What the names in it stand for ([`crate::assistant_panel::State::named`]).
    context: String,
    pub attached: Attachments,
    /// Whom it was written to. What is attached goes to nobody else unless
    /// the person sends it.
    to: String,
    /// Handed to the agent, which has yet to say it has it: what the chat
    /// will show of it.
    going: Option<(Vec<chat::Attached>, Vec<String>)>,
}

/// The messages waiting, and what holds them.
#[derive(Default)]
pub(crate) struct Lineup {
    pub items: Vec<Later>,
    next: u64,
    /// They wait for the person, and why.
    pub held: Option<Waits>,
    /// How many reached the request being worked on, or the last one.
    pub joined: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Waits {
    /// The person stopped the request before them.
    Stopped,
    /// It failed.
    Failed,
}

/// What a click on a row asks for.
enum Do {
    Send(u64),
    Edit(u64),
    Remove(u64),
    /// To a place in the line, from 0.
    Move(u64, usize),
}

impl Lineup {
    fn place(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|later| later.id == id && later.going.is_none())
    }

    pub fn remove(&mut self, id: u64) -> Option<Later> {
        let gone = self.place(id).map(|at| self.items.remove(at));
        if self.items.is_empty() {
            self.held = None;
        }
        gone
    }

    /// Put one in another place, from 0; past the end is the end.
    pub fn move_to(&mut self, id: u64, to: usize) -> bool {
        let Some(from) = self.place(id) else { return false };
        let item = self.items.remove(from);
        // Not before one that is on its way.
        let first = self.items.iter().take_while(|later| later.going.is_some()).count();
        self.items.insert(to.clamp(first, self.items.len()), item);
        true
    }

    /// How many at the front can go now, to `reader`: written to it, with
    /// their files read.
    fn ready(&self, reader: &str) -> usize {
        if self.held.is_some() {
            return 0;
        }
        self.items.iter().take_while(|later| later.going.is_none() && later.to == reader && !later.attached.reading() && !later.empty()).count()
    }

    fn going(&self) -> bool {
        self.items.iter().any(|later| later.going.is_some())
    }
}

impl Later {
    /// It as a script reads it.
    pub fn status(&self) -> tequila_format::json::Value {
        let mut row = tequila_format::json_write::Object::new();
        row.set("id", self.id).set("text", self.text.clone());
        if !self.attached.is_empty() {
            row.set("files", self.attached.items.len() as f64);
        }
        if self.going.is_some() {
            row.set("on_its_way", true);
        }
        row.build()
    }

    /// Nothing to send: no words, and files that could not be read.
    fn empty(&self) -> bool {
        self.text.is_empty() && !self.attached.sendable()
    }
}

impl Assistant {
    /// Put what is in the message box in the line.
    pub(crate) fn line_up(&mut self) {
        let Some(backend) = self.backend() else { return };
        let text = std::mem::take(&mut self.input).trim().to_string();
        let attached = std::mem::take(&mut self.panel.attached);
        let context = self.meant(&text, &attached);
        self.later.next += 1;
        let later = Later { id: self.later.next, text, context, attached, to: backend.id(), going: None };
        // Written after Stop, while the agent is still coming to a halt, it
        // is what the person wants now; the rest follows it.
        match self.later.held.take() {
            Some(_) => self.later.items.insert(0, later),
            None => self.later.items.push(later),
        }
    }

    /// Those that can go with the results of the step just carried out, as
    /// Tequila's own loop sends them.
    pub(crate) fn meanwhile(&mut self) -> Vec<Part> {
        let Some(reader) = self.reader() else { return Vec::new() };
        let ready = self.later.ready(&reader.id);
        let mut parts = Vec::new();
        for later in self.later.items.drain(..ready).collect::<Vec<_>>() {
            let (carried, files, notes) = Assistant::composed(&later.attached, &reader);
            let words = format!("{MEANWHILE}\n\n{}", Assistant::worded(&later.text, &later.context));
            parts.extend(Assistant::as_parts(carried, words));
            self.joins(later.text, files, notes);
        }
        parts
    }

    /// Hand them to an agent between two steps, where it takes more in.
    pub(crate) fn say_more(&mut self) {
        // Said in the middle of a step it would push that aside.
        let mid_step = self.chat.items.iter().rev().take_while(|item| !matches!(item, Item::You { .. })).any(|item| matches!(item, Item::Step(step) if step.status == Status::Running));
        if mid_step || self.is_asking() || self.later.going() || !self.takes_more() {
            return;
        }
        let Some(reader) = self.reader() else { return };
        let ready = self.later.ready(&reader.id);
        let mut blocks: Vec<Block> = Vec::new();
        let mut going = Vec::new();
        for later in &self.later.items[..ready] {
            let (carried, files, notes) = Assistant::composed(&later.attached, &reader);
            let words = format!("{MEANWHILE}\n\n{}", Assistant::worded(&later.text, &later.context));
            blocks.extend(Assistant::as_blocks(carried, words));
            going.push((files, notes));
        }
        if ready > 0 && self.agent.as_mut().is_some_and(|(_, agent)| agent.say_more(&blocks)) {
            for (later, going) in self.later.items.iter_mut().zip(going) {
                later.going = Some(going);
            }
        }
    }

    /// The agent has said whether it took in what was handed to it. What it
    /// did not goes as the next request.
    pub(crate) fn said_more(&mut self, taken: bool) {
        let mut kept = Vec::new();
        for mut later in std::mem::take(&mut self.later.items) {
            match later.going.take() {
                Some((files, notes)) if taken => self.joins(later.text, files, notes),
                _ => kept.push(later),
            }
        }
        self.later.items = kept;
    }

    /// The chat shows a message that has reached the request being worked on.
    fn joins(&mut self, text: String, files: Vec<chat::Attached>, notes: Vec<String>) {
        // What came before took until now.
        self.finished();
        self.chat.push(Item::You { text, pictures: Vec::new(), files });
        notes.into_iter().for_each(|note| self.chat.push(Item::Note(note)));
        self.asked = Some(std::time::Instant::now());
        self.later.joined += 1;
    }

    /// Whether what is written now reaches the request being worked on,
    /// rather than wait for its end.
    fn takes_more(&self) -> bool {
        match self.backend() {
            Some(Backend::Provider(_)) => true,
            Some(Backend::Agent(kind)) => self.agent.as_ref().is_some_and(|(running, agent)| *running == kind && agent.takes_more()),
            None => false,
        }
    }

    /// With nothing being worked on, the first in the line is asked.
    pub(crate) fn next_in_line(&mut self, around: &Around) {
        if self.is_working() || self.later.going() || self.later.held.is_some() || self.setup.is_some() || self.sending {
            return;
        }
        let Some(backend) = self.backend() else { return };
        let Some(first) = self.later.items.first().filter(|first| first.to == backend.id() && !first.attached.reading()) else { return };
        if first.empty() {
            // Nothing in it could be read: back in the box, which says why.
            let id = first.id;
            self.take_back(id);
            return;
        }
        let first = self.later.items.remove(0);
        self.ask(first.text, &first.context, first.attached, around);
    }

    /// Send one now, before the rest and whatever is being worked on: that
    /// is stopped where it is, with what it has done so far kept.
    pub(crate) fn send_now(&mut self, id: u64) -> bool {
        let Some(backend) = self.backend() else { return false };
        if self.later.place(id).is_none() {
            return false;
        }
        // First, for one on its way to that request to be back in the line,
        // and this to go before it.
        if self.is_working() {
            self.halt();
        }
        self.later.move_to(id, 0);
        if let Some(later) = self.later.items.iter_mut().find(|later| later.id == id) {
            later.to = backend.id();
        }
        self.later.held = None;
        true
    }

    /// Take one out of the line and put it back in the message box, before
    /// what is there.
    pub(crate) fn take_back(&mut self, id: u64) -> bool {
        let Some(later) = self.later.remove(id) else { return false };
        self.input = [later.text.as_str(), self.input.trim_start()].into_iter().filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n");
        self.panel.recall(&later.context, &self.input);
        self.panel.attached.take_in(later.attached);
        self.focus_input = true;
        true
    }

    /// The chat is being left: nothing written is lost with it.
    pub(crate) fn take_all_back(&mut self) {
        for later in &mut self.later.items {
            later.going = None;
        }
        while let Some(id) = self.later.items.last().map(|later| later.id) {
            self.take_back(id);
        }
        self.later.held = None;
        self.later.joined = 0;
    }

    /// When those in the line go, in a few words.
    pub(crate) fn when(&self) -> String {
        let name = self.backend().map(|backend| backend.name()).unwrap_or_default();
        let elsewhere = self.later.items.first().zip(self.backend()).is_some_and(|(first, backend)| first.to != backend.id());
        match self.later.held {
            Some(Waits::Stopped) => "Waiting for you, since you stopped".into(),
            Some(Waits::Failed) => "Waiting for you, since that didn't work".into(),
            None if elsewhere => format!("Written to someone else. Send it to give it to {name}"),
            None if self.takes_more() => format!("Reaches {name} at its next step"),
            None => format!("Goes when {name} is done"),
        }
    }

    /// The line, over the message box.
    pub(crate) fn lineup(&mut self, ui: &mut egui::Ui) {
        if self.later.items.is_empty() {
            return;
        }
        let p = theme::p();
        let when = self.when();
        let waits = self.later.held.is_some() || self.later.items.first().zip(self.backend()).is_some_and(|(first, backend)| first.to != backend.id());
        let mut wanted = None;
        egui::Frame::none().fill(theme::mix(p.panel, p.control, 0.45)).rounding(12.0).stroke(egui::Stroke::new(1.0_f32, p.line)).inner_margin(egui::Margin { left: 6.0, right: 5.0, top: 5.0, bottom: 5.0 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (head, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
            let mark = egui::pos2(head.left() + 13.0, head.center().y);
            icons::paint(ui.painter(), egui::Rect::from_center_size(mark, egui::Vec2::splat(12.0)), if waits { Icon::Pause } else { Icon::Clock }, if waits { p.accent } else { p.text_dim });
            line(ui, egui::pos2(head.left() + 26.0, head.center().y), head.width() - 30.0, &when, egui::FontId::proportional(11.5), p.text_dim);
            let count = self.later.items.len();
            let tall = ROW * (count as f32).min(MOST);
            egui::ScrollArea::vertical().id_salt("assistant-lineup").max_height(tall).auto_shrink([false, true]).show(ui, |ui| {
                let (all, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW * count as f32), egui::Sense::hover());
                for (at, later) in self.later.items.iter().enumerate() {
                    if let Some(asked) = row(ui, all, at, count, later, waits) {
                        wanted = Some(asked);
                    }
                }
            });
        });
        ui.add_space(6.0);
        match wanted {
            Some(Do::Send(id)) => drop(self.send_now(id)),
            Some(Do::Edit(id)) => drop(self.take_back(id)),
            Some(Do::Remove(id)) => drop(self.later.remove(id)),
            Some(Do::Move(id, to)) => drop(self.later.move_to(id, to)),
            None => {}
        }
    }
}

/// One message of the line, at its place in `all`. What was clicked.
fn row(ui: &mut egui::Ui, all: egui::Rect, at: usize, count: usize, later: &Later, waits: bool) -> Option<Do> {
    let p = theme::p();
    let id = egui::Id::new(("assistant-later", later.id));
    let going = later.going.is_some();
    // It slides to its place when the order changes, and goes with the
    // pointer while it is dragged.
    let home = at as f32 * ROW;
    let held = ui.ctx().is_being_dragged(id);
    let slid = ui.ctx().animate_value_with_time(id.with("y"), home, 0.12);
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let y = match pointer {
        Some(pointer) if held => (pointer.y - all.top() - ROW / 2.0).clamp(0.0, all.height() - ROW),
        _ => slid,
    };
    let rect = egui::Rect::from_min_size(egui::pos2(all.left(), all.top() + y), egui::vec2(all.width(), ROW));
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let mut wanted = None;
    let over = ui.rect_contains_pointer(rect);
    let ease = ui.ctx().animate_bool_with_time(id.with("over"), over || held, 0.1);
    ui.painter().rect_filled(rect.shrink2(egui::vec2(0.0, 1.0)), 7.0, if held { p.hover } else { p.hover.gamma_multiply(ease * 0.8) });

    // Its handle, where there is another to change places with.
    let grip = egui::Rect::from_min_size(rect.min, egui::vec2(26.0, ROW));
    let mark = egui::Rect::from_center_size(grip.center(), egui::Vec2::splat(13.0));
    if count > 1 && !going {
        let handle = ui.interact(grip, id, egui::Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
        icons::paint(ui.painter(), mark, Icon::Grip, theme::mix(p.text_faint, p.text, if handle.hovered() || held { 1.0 } else { ease * 0.5 }));
        if held {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let to = ((y + ROW / 2.0) / ROW) as usize;
            if to != at {
                wanted = Some(Do::Move(later.id, to));
            }
        } else {
            handle.on_hover_text("Drag to change the order");
        }
    } else {
        icons::paint(ui.painter(), mark, Icon::ArrowUp, p.text_faint);
    }

    // The buttons, at the right; all but the last only under the pointer.
    let mut right = rect.right() - 2.0;
    if going {
        right -= 6.0;
        let words = ui.painter().text(egui::pos2(right, rect.center().y), egui::Align2::RIGHT_CENTER, "On its way", egui::FontId::proportional(11.5), p.text_dim);
        right = words.left();
    } else {
        let mut button = |ui: &mut egui::Ui, icon: Icon, name: &str, hint: &str| {
            let place = egui::Rect::from_min_size(egui::pos2(right - 26.0, rect.center().y - 13.0), egui::Vec2::splat(26.0));
            right -= 27.0;
            let mut own = ui.new_child(egui::UiBuilder::new().max_rect(place).id_salt((later.id, name)));
            let clicked = quiet(&mut own, icon, false);
            clicked.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
            clicked.on_hover_text(hint).clicked()
        };
        if button(ui, Icon::Close, "Remove", "Take it off") {
            wanted = Some(Do::Remove(later.id));
        }
        if (over || held) && button(ui, Icon::Pencil, "Edit", "Back in the message box, to change it") {
            wanted = Some(Do::Edit(later.id));
        }
        // While it waits for the person, how to send it is always there.
        if (over || held || waits) && button(ui, Icon::ArrowUp, "Send now", if waits { "Send it now" } else { "Send it now: stops what it is doing, and keeps what is done" }) {
            wanted = Some(Do::Send(later.id));
        }
    }

    // How many files go with it, and its words on one line.
    let files = later.attached.items.len();
    if files > 0 {
        let words = ui.painter().text(egui::pos2(right - 6.0, rect.center().y), egui::Align2::RIGHT_CENTER, if files == 1 { "1 file".to_string() } else { format!("{files} files") }, egui::FontId::proportional(11.5), p.text_dim);
        right = words.left();
    }
    let words = later.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = if words.is_empty() { later.attached.items.iter().map(|item| item.name.as_str()).collect::<Vec<_>>().join(", ") } else { words };
    let from = grip.right() + 1.0;
    let ink = if going { p.text_dim } else { p.text };
    line(ui, egui::pos2(from, rect.center().y), right - from - 6.0, &words, egui::FontId::proportional(13.0), ink);
    let said = egui::Rect::from_min_max(egui::pos2(from, rect.top()), egui::pos2(right.max(from), rect.bottom()));
    if later.text.contains('\n') || later.text.len() > 40 {
        ui.interact(said, id.with("said"), egui::Sense::hover()).on_hover_text(&later.text);
    }
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn later(id: u64) -> Later {
        Later { id, text: format!("{id}"), context: String::new(), attached: Attachments::default(), to: "one".into(), going: None }
    }

    #[test]
    fn the_line_is_put_in_order_behind_what_is_on_its_way() {
        let mut line = Lineup { items: (1..=4).map(later).collect(), ..Lineup::default() };
        let order = |line: &Lineup| line.items.iter().map(|later| later.id).collect::<Vec<_>>();
        assert!(line.move_to(4, 0) && line.move_to(1, 99) && !line.move_to(9, 0));
        assert_eq!(order(&line), [4, 2, 3, 1]);
        line.items[0].going = Some(Default::default());
        assert!(line.move_to(1, 0));
        assert_eq!(order(&line), [4, 1, 2, 3], "not before one that is on its way");
        assert!(line.remove(4).is_none() && !line.move_to(4, 3), "too late to change it");
        assert_eq!((line.ready("one"), line.ready("two")), (0, 0));
        line.items.remove(0);
        line.items[2].to = "two".into();
        assert_eq!(line.ready("one"), 2, "and none past one that must wait");
        line.held = Some(Waits::Stopped);
        assert_eq!(line.ready("one"), 0);
        [1, 2, 3].map(|id| line.remove(id));
        assert!(line.held.is_none(), "nothing left to hold");
    }
}
