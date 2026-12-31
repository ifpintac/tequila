//! A conversation, in a shape both wire formats can be written from.

use tequila_format::json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// A request from the model to use one of its tools.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// The provider's id for the call, echoed back with its result.
    pub id: String,
    pub name: String,
    /// The arguments, or why they could not be read.
    pub arguments: Result<Value, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// What a file the person attached says, in words. Written as text, and
    /// kept apart from their own so that it can be left out again when it
    /// was more than the model could take.
    File(String),
    /// A picture the person attached, on its own or out of a file: a PNG,
    /// base64-encoded.
    Image(String),
    Call(Call),
    Result {
        id: String,
        name: String,
        text: String,
        /// A PNG, base64-encoded: a screenshot the tool took.
        image: Option<String>,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Message {
        Message { role: Role::User, parts: vec![Part::Text(text.into())] }
    }
}

/// How many screenshots a request carries. A screenshot is a thousand or so
/// tokens and the conversation is resent in full every step, so after a few
/// checks the older pictures are costing more than they tell; the newest is
/// what the model reasons about.
pub const IMAGES_KEPT: usize = 2;

/// How many attached pictures a request carries: the pages of a
/// specification are read against the scene through every step of the work,
/// so they stay where a screenshot does not. One message's worth and a few
/// from before it; past twenty, services hold every picture to a smaller
/// size.
pub const ATTACHED_KEPT: usize = 18;

/// And how much of a request they may be, base64-encoded: the smallest
/// limit among the services is twenty megabytes for all of it.
pub const ATTACHED_BYTES: usize = 14_000_000;

/// How many pictures go with a request, of each kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pictures {
    /// Screenshots the tools took: the newest.
    pub shots: usize,
    /// Pictures the person attached: the newest message's first.
    pub attached: usize,
    /// Both together, for a model that takes only so many at once.
    pub together: usize,
}

impl Pictures {
    /// For a model that cannot see.
    pub const NONE: Pictures = Pictures { shots: 0, attached: 0, together: 0 };

    pub fn any(&self) -> bool {
        self.together > 0 && self.shots + self.attached > 0
    }
}

/// The conversation with only as many pictures as `keep` allows, the newest
/// first, and a note where each of the others was.
pub fn with_recent_images(messages: &[Message], keep: Pictures) -> Vec<Message> {
    let mut out: Vec<Message> = messages.to_vec();
    let (mut shots, mut attached, mut together, mut bytes) = (0, 0, 0, 0);
    for message in out.iter_mut().rev() {
        for part in message.parts.iter_mut().rev() {
            if let Part::Result { image: image @ Some(_), text, .. } = part {
                if shots < keep.shots && together < keep.together {
                    shots += 1;
                    together += 1;
                } else {
                    *image = None;
                    text.push_str(" [its screenshot has been left out to save space]");
                }
            }
        }
        // A message's own pictures in their order: the first pages of a
        // document before its last.
        for part in message.parts.iter_mut() {
            if let Part::Image(png) = part {
                if attached < keep.attached && together < keep.together && bytes + png.len() <= ATTACHED_BYTES {
                    attached += 1;
                    together += 1;
                    bytes += png.len();
                } else {
                    *part = Part::Text(if keep.any() { LEFT_OUT.into() } else { UNSEEN.into() });
                }
            }
        }
    }
    out
}

const LEFT_OUT: &str = "[this picture was left out to save space]";

/// In place of a picture, for a model that cannot see one: so that it says
/// so rather than describing what it has not seen.
pub const UNSEEN: &str = "[this picture was left out: you cannot see pictures]";

/// How many pictures a conversation holds, screenshots and attached.
pub fn pictures_in(messages: &[Message]) -> usize {
    messages.iter().flat_map(|m| &m.parts).filter(|p| matches!(p, Part::Image(_) | Part::Result { image: Some(_), .. })).count()
}

/// Whether the person has attached anything in the conversation.
pub fn has_files(messages: &[Message]) -> bool {
    messages.iter().flat_map(|m| &m.parts).any(|p| matches!(p, Part::Image(_) | Part::File(_)))
}

/// Take what the person attached back out of the conversation, with a note
/// in its place: for one that a service would not take. True when there was
/// anything.
pub fn leave_files_out(messages: &mut [Message]) -> bool {
    let mut any = false;
    for message in messages {
        let before = message.parts.len();
        message.parts.retain(|p| !matches!(p, Part::Image(_) | Part::File(_)));
        if message.parts.len() < before {
            any = true;
            message.parts.push(Part::Text("[The files attached here were more than one request could take, and have been left out.]".into()));
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(n: u32) -> Part {
        Part::Result { id: n.to_string(), name: "tequila_screenshot".into(), text: format!("shot {n}"), image: Some("PNG".into()), is_error: false }
    }

    #[test]
    fn only_the_newest_images_are_sent() {
        let messages = vec![
            Message { role: Role::User, parts: vec![shot(1)] },
            Message { role: Role::User, parts: vec![shot(2)] },
            Message { role: Role::User, parts: vec![shot(3)] },
        ];
        let pruned = with_recent_images(&messages, Pictures { shots: 2, attached: 0, together: 9 });
        let images: Vec<bool> = pruned
            .iter()
            .map(|m| matches!(&m.parts[0], Part::Result { image: Some(_), .. }))
            .collect();
        assert_eq!(images, [false, true, true]);
        assert!(matches!(&pruned[0].parts[0], Part::Result { text, .. } if text.contains("left out")));
        // The original is untouched: the app still shows every picture.
        assert!(matches!(&messages[0].parts[0], Part::Result { image: Some(_), .. }));
    }

    fn kept(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|m| &m.parts)
            .filter_map(|p| match p {
                Part::Image(png) => Some(png.clone()),
                Part::Result { id, image: Some(_), .. } => Some(format!("shot {id}")),
                _ => None,
            })
            .collect()
    }

    fn attaching(pictures: &[&str]) -> Message {
        let mut parts = vec![Part::File("the words".into())];
        parts.extend(pictures.iter().map(|p| Part::Image(p.to_string())));
        parts.push(Part::Text("the question".into()));
        Message { role: Role::User, parts }
    }

    /// A page of a specification is still there after a dozen screenshots:
    /// the two are counted apart.
    #[test]
    fn attached_pictures_stay_while_screenshots_come_and_go() {
        let mut messages = vec![attaching(&["page 1", "page 2", "page 3"])];
        messages.extend((1..=12).map(|n| Message { role: Role::User, parts: vec![shot(n)] }));
        let service = Pictures { shots: IMAGES_KEPT, attached: ATTACHED_KEPT, together: usize::MAX };
        assert_eq!(kept(&with_recent_images(&messages, service)), ["page 1", "page 2", "page 3", "shot 11", "shot 12"]);

        // The first pages of the newest message, before those of the last.
        messages.push(attaching(&["new 1", "new 2", "new 3"]));
        let few = Pictures { shots: 0, attached: 4, together: usize::MAX };
        assert_eq!(kept(&with_recent_images(&messages, few)), ["page 1", "new 1", "new 2", "new 3"]);

        // A model that takes one picture at a time is given the newest.
        let one = Pictures { shots: 2, attached: 4, together: 1 };
        assert_eq!(kept(&with_recent_images(&messages, one)), ["new 1"]);
        messages.push(Message { role: Role::User, parts: vec![shot(13)] });
        assert_eq!(kept(&with_recent_images(&messages, one)), ["shot 13"]);
        assert_eq!(pictures_in(&messages), 3 + 12 + 3 + 1);
    }

    #[test]
    fn a_model_that_cannot_see_is_told_where_the_pictures_were() {
        let told = with_recent_images(&[attaching(&["page 1"])], Pictures::NONE);
        assert_eq!(told[0].parts, [Part::File("the words".into()), Part::Text(UNSEEN.into()), Part::Text("the question".into())]);
    }

    #[test]
    fn attached_pictures_never_outgrow_a_request() {
        let large = "x".repeat(ATTACHED_BYTES / 3);
        let messages = [attaching(&[&large, &large, &large, &large])];
        let service = Pictures { shots: IMAGES_KEPT, attached: ATTACHED_KEPT, together: usize::MAX };
        assert_eq!(kept(&with_recent_images(&messages, service)).len(), 3);
    }

    #[test]
    fn files_can_be_taken_back_out_of_a_conversation() {
        let mut messages = vec![attaching(&["page 1"]), Message { role: Role::User, parts: vec![shot(1)] }];
        assert!(has_files(&messages) && leave_files_out(&mut messages));
        assert!(!has_files(&messages) && !leave_files_out(&mut messages));
        assert!(matches!(&messages[0].parts[..], [Part::Text(question), Part::Text(note)] if question == "the question" && note.contains("left out")));
        assert_eq!(kept(&messages), ["shot 1"], "a screenshot is not a file");
    }
}
