//! Submitted user-turn cards and their row wrapping.

use crate::transcript_measure::ansi_sequence_end;
use std::fmt::{self, Write as _};

use trogonai_harness_images::{find_by_id, match_image_placeholder, write_image_badge};
use trogonai_harness_text::theme::{self, Theme};
use trogonai_harness_text::width::display_unit_at;
use trogonai_harness_types::ImageAttachment;

use crate::build_checkpoint::{self, BuildCheckpoint, BuildCheckpointError};
use crate::visual_layout::SkillTokenSpan;

/// An eight-bit-per-channel terminal color.
pub use crate::color::Rgb;

mod constants;
use constants::{
    MAX_IMAGE_PLACEHOLDER_LEN, OSC8_CLOSE, OSC8_PREFIX, OSC8_TERMINATOR, PROMPT_TEXT_STYLE, RESET_STYLE,
    RESTORE_PROMPT_TEXT_STYLE, USER_TURN_RAIL,
};

/// Rendering state for submitted user-turn cards.
///
/// Each renderer owns this value so a theme update cannot change another
/// renderer's card while it is being built.
#[derive(Debug, Clone)]
pub struct UserMessageCard {
    marker_style: Vec<u8>,
    accent_style: Vec<u8>,
}

struct CardBuild<'input> {
    text: &'input [u8],
    images: &'input [ImageAttachment],
    cols: u16,
    skill_tokens: &'input [SkillTokenSpan],
    linked_images: bool,
}

impl Default for UserMessageCard {
    fn default() -> Self {
        Self::new(false, None)
    }
}

impl UserMessageCard {
    /// Creates the card style for the current theme.
    ///
    /// The terminal background is accepted and ignored: the prompt rail is
    /// drawn in the theme's marker color rather than over a painted card.
    #[must_use]
    pub fn new(light: bool, terminal_background: Option<Rgb>) -> Self {
        let mut card = Self {
            marker_style: Vec::new(),
            accent_style: Vec::new(),
        };
        card.set_style(light, terminal_background);
        card
    }

    /// Updates the theme and recomputes the card colors.
    pub fn set_style(&mut self, light: bool, terminal_background: Option<Rgb>) {
        self.apply_theme(&theme::builtin(light), terminal_background);
    }

    /// Applies card colors from a shared theme.
    pub fn apply_theme(&mut self, theme: &Theme, _terminal_background: Option<Rgb>) {
        self.marker_style = theme.user_card_marker_style.as_bytes().to_vec();
        self.accent_style = theme.user_card_accent_style.as_bytes().to_vec();
    }

    /// Escape sequence that colors the prompt rail.
    #[must_use]
    pub fn prompt_marker_style(&self) -> &[u8] {
        &self.marker_style
    }

    /// Builds a card without selected skill tokens.
    #[must_use]
    pub fn build_user_prompt_card(&self, text: &[u8], images: &[ImageAttachment], cols: u16) -> Vec<u8> {
        self.build_user_prompt_card_with_skill_tokens(text, images, cols, &[])
    }

    /// Builds a card with selected skill tokens.
    #[must_use]
    pub fn build_user_prompt_card_with_skill_tokens(
        &self,
        text: &[u8],
        images: &[ImageAttachment],
        cols: u16,
        skill_tokens: &[SkillTokenSpan],
    ) -> Vec<u8> {
        self.build_user_prompt_card_with_skill_tokens_and_links(text, images, cols, skill_tokens, false)
    }

    /// Builds a terminal card whose image badges link to their source files.
    #[must_use]
    pub fn build_user_prompt_card_with_skill_tokens_for_terminal_presentation(
        &self,
        text: &[u8],
        images: &[ImageAttachment],
        cols: u16,
        skill_tokens: &[SkillTokenSpan],
    ) -> Vec<u8> {
        self.build_user_prompt_card_with_skill_tokens_and_links(text, images, cols, skill_tokens, true)
    }

    /// Builds a terminal card and stops when the checkpoint reports pending input.
    pub fn build_user_prompt_card_with_skill_tokens_for_terminal_presentation_interruptible<F>(
        &self,
        text: &[u8],
        images: &[ImageAttachment],
        cols: u16,
        skill_tokens: &[SkillTokenSpan],
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Vec<u8>, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        self.build_user_prompt_card_with_skill_tokens_and_links_interruptible(
            CardBuild {
                text,
                images,
                cols,
                skill_tokens,
                linked_images: true,
            },
            checkpoint,
            None,
        )
    }

    /// Builds only the newest terminal card rows that fit one row budget.
    pub fn build_user_prompt_card_tail_for_terminal_presentation_interruptible<F>(
        &self,
        text: &[u8],
        images: &[ImageAttachment],
        cols: u16,
        skill_tokens: &[SkillTokenSpan],
        max_rows: usize,
        checkpoint: Option<&mut BuildCheckpoint<F>>,
    ) -> Result<Vec<u8>, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        self.build_user_prompt_card_with_skill_tokens_and_links_interruptible(
            CardBuild {
                text,
                images,
                cols,
                skill_tokens,
                linked_images: true,
            },
            checkpoint,
            Some(max_rows),
        )
    }

    fn build_user_prompt_card_with_skill_tokens_and_links(
        &self,
        text: &[u8],
        images: &[ImageAttachment],
        cols: u16,
        skill_tokens: &[SkillTokenSpan],
        linked_images: bool,
    ) -> Vec<u8> {
        self.build_user_prompt_card_with_skill_tokens_and_links_interruptible::<fn() -> bool>(
            CardBuild {
                text,
                images,
                cols,
                skill_tokens,
                linked_images,
            },
            None,
            None,
        )
        .expect("a build without a checkpoint cannot be interrupted")
    }

    fn build_user_prompt_card_with_skill_tokens_and_links_interruptible<F>(
        &self,
        build: CardBuild<'_>,
        mut checkpoint: Option<&mut BuildCheckpoint<F>>,
        max_rows: Option<usize>,
    ) -> Result<Vec<u8>, BuildCheckpointError>
    where
        F: FnMut() -> bool,
    {
        let window = if build.cols > 2 { usize::from(build.cols) - 2 } else { 0 };
        if window == 0 {
            build_checkpoint::consume(
                checkpoint.as_deref_mut(),
                build.text.len().saturating_add(build.images.len()),
            )?;
            return Ok(Vec::new());
        }
        if build.text.is_empty() && build.images.is_empty() {
            return Ok(Vec::new());
        }

        let rendered_tokens = (!build.skill_tokens.is_empty())
            .then(|| render_skill_tokens_for_card(build.text, build.skill_tokens, &self.accent_style));
        let token_text = rendered_tokens.as_deref().unwrap_or(build.text);
        let expanded_images = (!build.images.is_empty())
            .then(|| expand_image_placeholders(token_text, build.images, build.linked_images));
        let display_text = expanded_images.as_deref().unwrap_or(token_text);
        let rows = collect_logical_lines(display_text, window, &self.marker_style, checkpoint, max_rows)?;
        let mut output = Vec::new();
        for row in rows {
            emit_row(&mut output, &row);
        }
        Ok(output)
    }
}

fn emit_row(output: &mut Vec<u8>, content: &[u8]) {
    output.extend_from_slice(content);
    output.extend_from_slice(RESET_STYLE);
    output.push(b'\n');
}

fn last_space_in(slice: &[u8]) -> Option<usize> {
    slice.iter().rposition(|byte| matches!(byte, b' ' | b'\t'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WrapCut {
    keep_bytes: usize,
    skip_bytes: usize,
}

#[derive(Debug, Clone, Copy)]
struct Utf8Run<'text> {
    start: usize,
    end: usize,
    text: &'text str,
}

#[derive(Debug, Clone, Copy)]
struct Utf8RunCache<'text> {
    run: Option<Utf8Run<'text>>,
}

impl<'text> Utf8RunCache<'text> {
    fn new(text: &'text [u8]) -> Self {
        Self {
            run: valid_run_starting_at(text, 0),
        }
    }

    fn run_containing(&mut self, text: &'text [u8], index: usize) -> Option<Utf8Run<'text>> {
        if self.run.is_none_or(|run| index < run.start || index >= run.end) {
            self.run = valid_run_starting_at(text, index);
        }
        self.run.filter(|run| run.start <= index && index < run.end)
    }
}

fn valid_run_starting_at(text: &[u8], start: usize) -> Option<Utf8Run<'_>> {
    let suffix = text.get(start..)?;
    let valid_len = match std::str::from_utf8(suffix) {
        Ok(_) => suffix.len(),
        Err(error) => error.valid_up_to(),
    };
    if valid_len == 0 {
        return None;
    }
    Some(Utf8Run {
        start,
        end: start + valid_len,
        text: std::str::from_utf8(&suffix[..valid_len]).expect("the UTF-8 validator identified this prefix as valid"),
    })
}

fn display_unit_at_bytes<'text>(text: &'text [u8], utf8: &mut Utf8RunCache<'text>, index: usize) -> (usize, usize) {
    if let Some(run) = utf8.run_containing(text, index) {
        let unit = display_unit_at(run.text, index - run.start);
        return (unit.byte_len(), unit.cell_width());
    }
    if index < text.len() { (1, 1) } else { (0, 0) }
}

fn prefix_by_width_ignoring_ansi<'text>(
    text: &'text [u8],
    start: usize,
    max_width: usize,
    utf8: &mut Utf8RunCache<'text>,
) -> usize {
    if max_width == 0 {
        return 0;
    }
    let mut width = 0usize;
    let mut index = start;
    while index < text.len() {
        if text[index] == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        let (byte_len, cell_width) = display_unit_at_bytes(text, utf8, index);
        if cell_width > max_width - width {
            break;
        }
        width += cell_width;
        index += byte_len;
    }
    index - start
}

fn wrap_cut<'text>(text: &'text [u8], start: usize, row_budget: usize, utf8: &mut Utf8RunCache<'text>) -> WrapCut {
    if row_budget == 0 {
        return WrapCut {
            keep_bytes: 0,
            skip_bytes: 0,
        };
    }
    let remaining = &text[start..];
    let prefix_len = prefix_by_width_ignoring_ansi(text, start, row_budget, utf8);
    if prefix_len == remaining.len() {
        return WrapCut {
            keep_bytes: prefix_len,
            skip_bytes: prefix_len,
        };
    }
    if let Some(space) = last_space_in(&remaining[..prefix_len]) {
        return WrapCut {
            keep_bytes: space,
            skip_bytes: space + 1,
        };
    }
    if prefix_len == 0 {
        let mut end = start;
        while end < text.len() && text[end] == 0x1b {
            end = ansi_sequence_end(text, end);
        }
        let (byte_len, _) = display_unit_at_bytes(text, utf8, end);
        if byte_len == 0 {
            return WrapCut {
                keep_bytes: 0,
                skip_bytes: remaining.len(),
            };
        }
        let forced_end = end + byte_len - start;
        return WrapCut {
            keep_bytes: forced_end,
            skip_bytes: forced_end,
        };
    }
    WrapCut {
        keep_bytes: prefix_len,
        skip_bytes: prefix_len,
    }
}

fn render_skill_tokens_for_card(text: &[u8], skill_tokens: &[SkillTokenSpan], accent: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len());
    let mut position = 0usize;
    for token in skill_tokens {
        let token_span = token.span();
        if token_span.start() < position
            || token_span.end() > text.len()
            || token_span.is_empty()
            || token.name().is_empty()
        {
            continue;
        }
        output.extend_from_slice(&text[position..token_span.start()]);
        output.extend_from_slice(accent);
        output.extend_from_slice(token.name().as_bytes());
        output.extend_from_slice(RESTORE_PROMPT_TEXT_STYLE);
        position = token_span.end();
    }
    output.extend_from_slice(&text[position..]);
    output
}

fn image_placeholder_at(text: &[u8], start: usize) -> Option<(usize, usize)> {
    if text.get(start) != Some(&b'[') {
        return None;
    }
    let candidate_limit = start.saturating_add(MAX_IMAGE_PLACEHOLDER_LEN).min(text.len());
    let close = text[start..candidate_limit].iter().position(|byte| *byte == b']')?;
    let candidate = std::str::from_utf8(&text[start..=start + close]).ok()?;
    let found = match_image_placeholder(candidate, 0)?;
    Some((found.id, found.length))
}

fn expand_image_placeholders(text: &[u8], images: &[ImageAttachment], linked_images: bool) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len());
    let mut scan = 0usize;
    while scan < text.len() {
        if let Some((id, length)) = image_placeholder_at(text, scan) {
            if let Some(image) = find_by_id(images, id) {
                if linked_images {
                    let mut badge = String::new();
                    write_image_badge(&mut badge, image.id, &image.path)
                        .expect("writing an image badge into a String cannot fail");
                    output.extend_from_slice(badge.as_bytes());
                } else {
                    write!(&mut ByteWriter(&mut output), "[Image {}]", image.id)
                        .expect("writing an image badge into a Vec cannot fail");
                }
            } else {
                output.extend_from_slice(&text[scan..scan + length]);
            }
            scan += length;
            continue;
        }

        let end = text[scan + 1..]
            .iter()
            .position(|byte| *byte == b'[')
            .map_or(text.len(), |offset| scan + 1 + offset);
        output.extend_from_slice(&text[scan..end]);
        scan = end;
    }
    output
}

struct ByteWriter<'output>(&'output mut Vec<u8>);

impl fmt::Write for ByteWriter<'_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.0.extend_from_slice(value.as_bytes());
        Ok(())
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

fn hyperlink_state_after(fragment: &[u8], initial: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut active = initial.map(<[u8]>::to_vec);
    let mut offset = 0usize;
    while let Some(start) = find_bytes(fragment, OSC8_PREFIX, offset) {
        let target_start = start + OSC8_PREFIX.len();
        let Some(target_end) = find_bytes(fragment, OSC8_TERMINATOR, target_start) else {
            break;
        };
        let sequence_end = target_end + OSC8_TERMINATOR.len();
        active = if target_end == target_start {
            None
        } else {
            Some(fragment[start..sequence_end].to_vec())
        };
        offset = sequence_end;
    }
    active
}

fn write_row_prefix(output: &mut Vec<u8>, marker: &[u8]) {
    output.extend_from_slice(marker);
    output.extend_from_slice(USER_TURN_RAIL);
    output.extend_from_slice(RESET_STYLE);
    output.push(b' ');
    output.extend_from_slice(PROMPT_TEXT_STYLE);
}

fn append_row(rows: &mut Vec<Vec<u8>>, content: &[u8]) {
    rows.push(content.to_vec());
}

fn append_visible_row(rows: &mut Vec<Vec<u8>>, content: &[u8], max_rows: Option<usize>) {
    if let Some(limit) = max_rows {
        if limit == 0 {
            return;
        }
        if rows.len() == limit {
            rows.remove(0);
        }
    }
    append_row(rows, content);
}

fn collect_logical_lines<F>(
    text: &[u8],
    window: usize,
    marker: &[u8],
    mut checkpoint: Option<&mut BuildCheckpoint<F>>,
    max_rows: Option<usize>,
) -> Result<Vec<Vec<u8>>, BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    let mut rows = Vec::new();
    for line in text.split(|byte| *byte == b'\n') {
        build_checkpoint::tick(checkpoint.as_deref_mut())?;
        let mut active_hyperlink: Option<Vec<u8>> = None;
        let mut position = 0usize;
        let mut utf8 = Utf8RunCache::new(line);
        if line.is_empty() {
            let mut row = Vec::new();
            write_row_prefix(&mut row, marker);
            append_visible_row(&mut rows, &row, max_rows);
            continue;
        }
        while position < line.len() {
            let cut = wrap_cut(line, position, window, &mut utf8);
            build_checkpoint::consume(checkpoint.as_deref_mut(), cut.keep_bytes.max(cut.skip_bytes))?;
            let fragment = &line[position..position + cut.keep_bytes];
            let mut row = Vec::new();
            write_row_prefix(&mut row, marker);
            if let Some(opener) = &active_hyperlink {
                row.extend_from_slice(opener);
            }
            row.extend_from_slice(fragment);
            active_hyperlink = hyperlink_state_after(fragment, active_hyperlink.as_deref());
            if active_hyperlink.is_some() {
                row.extend_from_slice(OSC8_CLOSE);
            }
            append_visible_row(&mut rows, &row, max_rows);
            position += cut.skip_bytes;
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests;
