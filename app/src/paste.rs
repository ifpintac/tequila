//! Pasting files and pictures into the Assistant's message.
//!
//! egui hands over pasted text and nothing else. Files copied in Finder come
//! as text too - their names, which is no use here - and a picture, or files
//! copied in Explorer, as no event at all: the press of V is swallowed and
//! only its release arrives. So a release with no press before it, just
//! after the command key was down, is a paste of something that was not
//! text, and the clipboard is asked what.
//!
//! The clipboard is only ever looked at when the person pastes.

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What was pasted, other than text.
#[derive(Clone, Debug, PartialEq)]
pub enum Pasted {
    Files(Vec<PathBuf>),
    Picture { width: usize, height: usize, rgba: Vec<u8> },
}

/// Watches the keys for a paste that egui does not say is one.
#[derive(Default)]
pub struct Watch {
    /// V went down as a key like any other.
    pressed: bool,
    /// When the command key was last seen held.
    command: Option<Instant>,
}

/// How long after the command key a release of V still belongs to it: the
/// two are let go of in either order.
const TOGETHER: Duration = Duration::from_millis(600);

impl Watch {
    /// Look through a frame's events, which the message box is about to
    /// read. What was pasted, if it was files or a picture; the text that
    /// came with it is then taken out of the events.
    pub fn frame(&mut self, input: &mut egui::InputState, now: Instant, clipboard: impl FnOnce() -> Option<Pasted>) -> Option<Pasted> {
        if input.modifiers.command {
            self.command = Some(now);
        }
        let mut asked = false;
        let mut text = false;
        for event in &input.events {
            match event {
                egui::Event::Paste(_) => {
                    asked = true;
                    text = true;
                }
                egui::Event::Key { key: egui::Key::V, pressed: true, .. } => self.pressed = true,
                egui::Event::Key { key: egui::Key::V, pressed: false, .. } => {
                    let with_command = self.command.is_some_and(|at| now.saturating_duration_since(at) < TOGETHER);
                    asked |= !std::mem::take(&mut self.pressed) && with_command && !text;
                }
                _ => {}
            }
        }
        if text {
            // Its release is still to come, and is not a second paste.
            self.pressed = true;
        }
        if !asked {
            return None;
        }
        let pasted = clipboard()?;
        // Text beside a picture - cells copied from a spreadsheet, a line
        // copied from a page - is what was meant.
        if text && matches!(pasted, Pasted::Picture { .. }) {
            return None;
        }
        input.events.retain(|event| !matches!(event, egui::Event::Paste(_)));
        Some(pasted)
    }
}

/// What the clipboard holds other than text: files before a picture, since
/// a file copied may bring a picture of itself.
pub fn clipboard() -> Option<Pasted> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    if let Ok(files) = clipboard.get().file_list() {
        if !files.is_empty() {
            return Some(Pasted::Files(files));
        }
    }
    let image = clipboard.get_image().ok()?;
    let whole = image.width.checked_mul(image.height)?.checked_mul(4)? == image.bytes.len();
    (whole && image.width > 0 && image.height > 0).then(|| Pasted::Picture { width: image.width, height: image.height, rgba: image.bytes.into_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pressed: bool) -> egui::Event {
        egui::Event::Key { key: egui::Key::V, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    fn picture() -> Option<Pasted> {
        Some(Pasted::Picture { width: 1, height: 1, rgba: vec![0; 4] })
    }

    /// Give `events` as one frame, with the command key held or not.
    fn frame(watch: &mut Watch, command: bool, events: Vec<egui::Event>, now: Instant, clipboard: impl FnOnce() -> Option<Pasted>) -> (Option<Pasted>, Vec<egui::Event>) {
        let mut input = egui::InputState::default();
        input.events = events;
        input.modifiers.command = command;
        let pasted = watch.frame(&mut input, now, clipboard);
        (pasted, input.events)
    }

    fn never() -> Option<Pasted> {
        panic!("the clipboard is only looked at when something is pasted")
    }

    #[test]
    fn a_picture_is_pasted_on_the_release_that_had_no_press() {
        let (mut watch, start) = (Watch::default(), Instant::now());
        assert_eq!(frame(&mut watch, true, vec![], start, never).0, None);
        // The command key let go of first.
        let later = start + Duration::from_millis(80);
        assert_eq!(frame(&mut watch, false, vec![key(false)], later, picture).0, picture());
        // A V typed is not a paste, nor is one let go of long after.
        assert_eq!(frame(&mut watch, false, vec![key(true)], later, never).0, None);
        assert_eq!(frame(&mut watch, false, vec![key(false)], later, never).0, None);
        assert_eq!(frame(&mut watch, false, vec![key(false)], start + Duration::from_secs(5), never).0, None);
    }

    #[test]
    fn files_are_attached_and_their_names_not_typed() {
        let (mut watch, start) = (Watch::default(), Instant::now());
        let files = || Some(Pasted::Files(vec!["/a/spec.pdf".into()]));
        let (pasted, left) = frame(&mut watch, true, vec![egui::Event::Paste("spec.pdf".into())], start, files);
        assert_eq!((pasted, left.len()), (files(), 0));
        // The release after it is the same paste, not another.
        assert_eq!(frame(&mut watch, true, vec![key(false)], start, never).0, None);
        // Without names, as from Explorer.
        assert_eq!(frame(&mut watch, true, vec![key(false)], start, files).0, files());
    }

    #[test]
    fn text_is_left_to_the_message_box() {
        let (mut watch, start) = (Watch::default(), Instant::now());
        for beside in [None, picture()] {
            let (pasted, left) = frame(&mut watch, true, vec![egui::Event::Paste("words".into()), key(false)], start, || beside);
            assert_eq!(pasted, None);
            assert!(matches!(&left[0], egui::Event::Paste(text) if text == "words"));
        }
    }
}
