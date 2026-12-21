//! Tells the model where each attached image is saved.

use std::fmt::Write as _;
use std::path::Path;

use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_types::{ImageAttachment, Message};

use crate::constants::READ_FILE_TOOL;

/// Whether the request lets the model open a file.
///
/// A location is only worth naming to a model that can act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileReadAccess {
    /// The request advertises a tool that reads files.
    Advertised,
    /// It does not, so a path would be noise.
    NotAdvertised,
}

impl FileReadAccess {
    /// What `advertised` gives the model to read files with.
    #[must_use]
    pub fn of(advertised: &[ToolSpec]) -> Self {
        if advertised.iter().any(|spec| spec.name.as_str() == READ_FILE_TOOL) {
            Self::Advertised
        } else {
            Self::NotAdvertised
        }
    }
}

/// A saved copy of an image that this machine's filesystem can open.
///
/// The terminal guest has no filesystem and records an opaque artifact
/// reference where the CLI records a path, so only an absolute path is one a
/// file tool could be pointed at.
struct HostFilePath<'a>(&'a str);

impl<'a> HostFilePath<'a> {
    fn of(image: &'a ImageAttachment) -> Option<Self> {
        let saved = image.snapshot_path.as_deref()?;
        Path::new(saved).is_absolute().then_some(Self(saved))
    }
}

/// `messages` with the saved location of every attached image written ahead of
/// the text of the message that carries it.
///
/// A message whose images have no saved copy on the host filesystem is left as
/// it is, and so is every message when the request advertises no way to read
/// a file.
#[must_use]
pub fn note_attachment_locations(messages: Vec<Message>, reading: FileReadAccess) -> Vec<Message> {
    if reading == FileReadAccess::NotAdvertised {
        return messages;
    }
    messages
        .into_iter()
        .map(|message| match message {
            Message::User { content, images } => {
                let mut notes = String::new();
                for image in &images {
                    write_location_note(&mut notes, image);
                }
                Message::User {
                    content: if notes.is_empty() { content } else { notes + &content },
                    images,
                }
            }
            other => other,
        })
        .collect()
}

#[expect(clippy::expect_used, reason = "a string always serializes as JSON")]
fn write_location_note(out: &mut String, image: &ImageAttachment) {
    let Some(HostFilePath(saved)) = HostFilePath::of(image) else {
        return;
    };
    let quoted = serde_json::to_string(saved).expect("a string is always json");
    let _ = writeln!(
        out,
        "[Image #{} ({}) is saved at {quoted}.]",
        image.id, image.media_type
    );
}

#[cfg(test)]
mod tests;
