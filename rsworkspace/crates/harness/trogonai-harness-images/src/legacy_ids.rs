//! Giving ids back to images an older runtime wrote down without them.
//!
//! So the repair reads the text first. A placeholder gets to keep its number
//! when nothing can be confused by it: the number appears exactly once in the
//! whole conversation, and no image that still has an id already answers to it.
//! Anything else is given the lowest number nothing else is using, and the text
//! is rewritten to say so, because a placeholder naming an image that is not
//! there is worse than a renumbered one.

use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::history::HistoryTurn;

use crate::history_catalog::history_contains_image_id;
use crate::placeholder::{IMAGE_PLACEHOLDER_PREFIX, image_placeholder, match_image_placeholder};

/// Where an `[Image #` sits in some text, and which image it names.
///
/// The id is absent when the text opens a placeholder it never closes, or
/// closes one around something that is not a number. Those still take a turn:
/// an image is paired with the opening that stands in its position, whether or
/// not that opening turned out to be readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LegacySlot {
    /// The id the placeholder names, when it names one.
    id: Option<usize>,
    /// Byte offset of the opening bracket.
    start: usize,
    /// How many bytes the opening runs for.
    length: usize,
}

/// Every `[Image #` in some text, readable or not.
struct LegacySlots<'text> {
    /// The text being walked.
    text: &'text str,
    /// Where the next walk starts.
    offset: usize,
}

impl<'text> LegacySlots<'text> {
    /// Walks `text` from its beginning.
    const fn over(text: &'text str) -> Self {
        Self { text, offset: 0 }
    }
}

impl Iterator for LegacySlots<'_> {
    type Item = LegacySlot;

    fn next(&mut self) -> Option<LegacySlot> {
        let relative_start = self.text[self.offset..].find(IMAGE_PLACEHOLDER_PREFIX)?;
        let start = self.offset + relative_start;

        if let Some(found) = match_image_placeholder(self.text, start) {
            self.offset = start + found.length;
            return Some(LegacySlot {
                id: Some(found.id),
                start,
                length: found.length,
            });
        }

        let body_start = start + IMAGE_PLACEHOLDER_PREFIX.len();
        self.offset = match self.text[body_start..].find(']') {
            Some(relative_end) => body_start + relative_end + 1,
            None => body_start,
        };
        Some(LegacySlot {
            id: None,
            start,
            length: self.offset - start,
        })
    }
}

/// One image that has no id, and the opening that stood where it was written.
#[derive(Debug, Clone, Copy)]
struct LegacyImageRepair {
    /// Which turn of the history the image belongs to.
    turn_index: usize,
    /// Which of that turn's images it is.
    image_index: usize,
    /// The opening that stands in its position, if the text has one.
    placeholder: Option<LegacySlot>,
    /// The id it is being given. Zero until one is chosen.
    assigned_id: usize,
}

/// One turn whose text has to be rewritten, and what it should say.
struct LegacyTurnTextRepair {
    /// Which turn of the history it is.
    turn_index: usize,
    /// The text that replaces the turn's own.
    text: String,
}

/// Gives ids to images an older runtime recorded without them.
///
/// Answers whether anything changed. A history whose images all have ids is
/// left exactly as it was, text included.
pub fn repair_legacy_zero_image_ids(history: &mut [HistoryTurn]) -> bool {
    let mut repairs = Vec::new();
    for (turn_index, turn) in history.iter().enumerate() {
        let mut placeholders = LegacySlots::over(user_text_of(turn));
        for (image_index, attachment) in images_of(turn).iter().enumerate() {
            let placeholder = placeholders.next();
            if attachment.id != 0 {
                continue;
            }
            repairs.push(LegacyImageRepair {
                turn_index,
                image_index,
                placeholder,
                assigned_id: 0,
            });
        }
    }
    if repairs.is_empty() {
        return false;
    }

    assign_legacy_image_ids(history, &mut repairs);

    let text_repairs: Vec<LegacyTurnTextRepair> = (0..history.len())
        .filter_map(|turn_index| {
            rebuilt_legacy_turn_text(history, turn_index, &repairs)
                .map(|text| LegacyTurnTextRepair { turn_index, text })
        })
        .collect();

    for repair in &repairs {
        if let Some(user) = history[repair.turn_index].user_mut() {
            user.images[repair.image_index].id = repair.assigned_id;
        }
    }
    for repair in text_repairs {
        if let Some(user) = history[repair.turn_index].user_mut() {
            user.text = repair.text;
        }
    }
    true
}

/// Chooses an id for every image that has none.
///
/// A placeholder that can be believed is believed first, so that a turn whose
/// text and images still agree keeps the numbering it was written with. What is
/// left takes the lowest number nothing else in the conversation is using.
fn assign_legacy_image_ids(history: &[HistoryTurn], repairs: &mut [LegacyImageRepair]) {
    for repair in repairs.iter_mut() {
        repair.assigned_id = legacy_placeholder_claim(history, repair.placeholder).unwrap_or(0);
    }

    let mut claimed: Vec<usize> = repairs.iter().map(|repair| repair.assigned_id).collect();
    let mut candidate = 1usize;
    for repair in repairs.iter_mut() {
        if repair.assigned_id != 0 {
            continue;
        }
        while history_contains_image_id(history, candidate) || claimed.contains(&candidate) {
            candidate += 1;
        }
        repair.assigned_id = candidate;
        claimed.push(candidate);
    }
}

/// The id a placeholder may keep, when keeping it confuses nothing.
///
/// Zero is not an id. A number the conversation writes twice cannot say which
/// image it means, and a number an image already answers to is taken.
fn legacy_placeholder_claim(history: &[HistoryTurn], placeholder: Option<LegacySlot>) -> Option<usize> {
    let placeholder_id = placeholder?.id?;
    if placeholder_id == 0 {
        return None;
    }
    if history_placeholder_id_count(history, placeholder_id) != 1 {
        return None;
    }
    if history_contains_image_id(history, placeholder_id) {
        return None;
    }
    Some(placeholder_id)
}

/// How many times the whole conversation writes one placeholder number.
fn history_placeholder_id_count(history: &[HistoryTurn], id: usize) -> usize {
    history
        .iter()
        .flat_map(|turn| LegacySlots::over(user_text_of(turn)))
        .filter(|slot| slot.id == Some(id))
        .count()
}

/// What a turn's text should say once its images have been renumbered.
///
/// Answers nothing when every placeholder in the turn already names the id its
/// image ended up with, so text nobody needs to change is not rewritten.
fn rebuilt_legacy_turn_text(
    history: &[HistoryTurn],
    turn_index: usize,
    repairs: &[LegacyImageRepair],
) -> Option<String> {
    let text = user_text_of(&history[turn_index]);
    let renumbered = || {
        repairs
            .iter()
            .filter(|repair| repair.turn_index == turn_index)
            .filter_map(|repair| {
                let placeholder = repair.placeholder?;
                let legacy_id = placeholder.id?;
                (legacy_id != repair.assigned_id).then_some((placeholder, repair.assigned_id))
            })
    };
    renumbered().next()?;

    let mut rebuilt = String::new();
    let mut cursor = 0usize;
    for (placeholder, assigned_id) in renumbered() {
        rebuilt.push_str(&text[cursor..placeholder.start]);
        rebuilt.push_str(&image_placeholder(assigned_id));
        cursor = placeholder.start + placeholder.length;
    }
    rebuilt.push_str(&text[cursor..]);
    Some(rebuilt)
}

/// What the user typed, and nothing for a turn nobody typed.
fn user_text_of(turn: &HistoryTurn) -> &str {
    turn.user().map_or("", |user| user.text.as_str())
}

/// The images a turn attached, and none for a turn that attached nothing.
fn images_of(turn: &HistoryTurn) -> &[ImageAttachment] {
    turn.user().map_or(&[], |user| user.images.as_slice())
}

#[cfg(test)]
mod tests;
