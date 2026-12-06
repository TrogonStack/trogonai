//! A tmux pane's status, and the tmux version the runtime requires.

use crate::render::{CursorShape, Dimensions};

/// A tmux status line is not the shape `parse_pane` requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a tmux pane's status line")]
pub struct MalformedTmuxPaneError;

use crate::tmux_session::constants::OWNED_WINDOW_NAME;
pub(crate) use crate::tmux_session::constants::PANE_STATUS_FORMAT;

/// A tmux pane's status, as reported by `tmux display-message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pane {
    pub pane_id: String,
    pub pane_pid: String,
    pub dead: bool,
    pub dead_status: Option<u32>,
    pub dimensions: Dimensions,
    pub cursor_row: u16,
    pub cursor_column: u16,
    pub cursor_visible: bool,
    pub cursor_shape: CursorShape,
    pub cursor_blinking: bool,
    pub alternate_screen: bool,
    pub origin: bool,
    pub autowrap: bool,
    pub insert: bool,
    pub mouse_tracking: bool,
    pub application_cursor_keys: bool,
    pub application_keypad: bool,
}

/// A captured screen: the same terminal modes as [`Pane`], plus the captured
/// bytes and whether tmux reported exact mode flags rather than defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCapture {
    /// The captured screen contents.
    pub bytes: Vec<u8>,
    /// The screen's dimensions at the time of capture.
    pub dimensions: Dimensions,
    /// The cursor's row at the time of capture.
    pub cursor_row: u16,
    /// The cursor's column at the time of capture.
    pub cursor_column: u16,
    /// Whether the cursor was visible.
    pub cursor_visible: bool,
    /// The cursor's shape.
    pub cursor_shape: CursorShape,
    /// Whether the cursor was blinking.
    pub cursor_blinking: bool,
    /// Whether the alternate screen was active.
    pub alternate_screen: bool,
    /// Whether origin mode was active.
    pub origin: bool,
    /// Whether autowrap was active.
    pub autowrap: bool,
    /// Whether insert mode was active.
    pub insert: bool,
    /// Whether any flavour of mouse tracking was active.
    pub mouse_tracking: bool,
    /// Whether application cursor keys mode was active.
    pub application_cursor_keys: bool,
    /// Whether application keypad mode was active.
    pub application_keypad: bool,
    /// Whether tmux reported these modes exactly, rather than tmux's
    /// defaults for a version that cannot report them.
    pub exact_modes_available: bool,
}

/// Parses one `tmux display-message -p` reply produced with
/// [`PANE_STATUS_FORMAT`] into a [`Pane`], checking it names the session and
/// window the runtime expects.
///
/// This is the pure remainder of `inspectPane` once its `tmux` call has
/// already returned; see the module docs for exactly where that seam sits.
pub(crate) fn parse_pane(expected_session_name: &str, output: &str) -> Result<Pane, MalformedTmuxPaneError> {
    let trimmed = output.trim_matches(|character| matches!(character, '\r' | '\n'));
    let mut fields = trimmed.split('|');
    let mut next_field = || fields.next().ok_or(MalformedTmuxPaneError);

    let session_name = next_field()?;
    let window_name = next_field()?;
    let pane_id = next_field()?;
    let pane_pid = next_field()?;
    let dead_text = next_field()?;
    let dead_status_text = next_field()?;
    let columns_text = next_field()?;
    let rows_text = next_field()?;
    let cursor_row_text = next_field()?;
    let cursor_column_text = next_field()?;
    let cursor_visible_text = next_field()?;
    let cursor_shape_text = next_field()?;
    let cursor_blinking_text = next_field()?;
    let alternate_screen_text = next_field()?;
    let origin_text = next_field()?;
    let autowrap_text = next_field()?;
    let insert_text = next_field()?;
    let mouse_standard_text = next_field()?;
    let mouse_button_text = next_field()?;
    let mouse_any_text = next_field()?;
    let application_cursor_text = next_field()?;
    let application_keypad_text = next_field()?;

    if fields.next().is_some()
        || session_name != expected_session_name
        || window_name != OWNED_WINDOW_NAME
        || pane_id.len() < 2
        || !pane_id.starts_with('%')
        || pane_pid.is_empty()
    {
        return Err(MalformedTmuxPaneError);
    }

    let dead = parse_tmux_bool(dead_text)?;
    let dead_status = if dead_status_text.is_empty() {
        None
    } else {
        Some(dead_status_text.parse::<u32>().map_err(|_| MalformedTmuxPaneError)?)
    };
    let rows = rows_text.parse::<u16>().map_err(|_| MalformedTmuxPaneError)?;
    let columns = columns_text.parse::<u16>().map_err(|_| MalformedTmuxPaneError)?;
    let dimensions = Dimensions::new(rows, columns).map_err(|_| MalformedTmuxPaneError)?;

    Ok(Pane {
        pane_id: pane_id.to_owned(),
        pane_pid: pane_pid.to_owned(),
        dead,
        dead_status,
        dimensions,
        cursor_row: cursor_row_text.parse().map_err(|_| MalformedTmuxPaneError)?,
        cursor_column: cursor_column_text.parse().map_err(|_| MalformedTmuxPaneError)?,
        cursor_visible: parse_tmux_bool(cursor_visible_text)?,
        cursor_shape: parse_tmux_cursor_shape(cursor_shape_text)?,
        cursor_blinking: parse_tmux_cursor_blinking(cursor_blinking_text)?,
        alternate_screen: parse_tmux_bool(alternate_screen_text)?,
        origin: parse_tmux_bool(origin_text)?,
        autowrap: parse_tmux_bool(autowrap_text)?,
        insert: parse_tmux_bool(insert_text)?,
        mouse_tracking: parse_tmux_bool(mouse_standard_text)?
            || parse_tmux_bool(mouse_button_text)?
            || parse_tmux_bool(mouse_any_text)?,
        application_cursor_keys: parse_tmux_bool(application_cursor_text)?,
        application_keypad: parse_tmux_bool(application_keypad_text)?,
    })
}

pub(crate) fn parse_tmux_bool(text: &str) -> Result<bool, MalformedTmuxPaneError> {
    match text {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(MalformedTmuxPaneError),
    }
}

pub(crate) fn parse_tmux_cursor_shape(text: &str) -> Result<CursorShape, MalformedTmuxPaneError> {
    match text {
        "" | "default" | "block" => Ok(CursorShape::Block),
        "underline" => Ok(CursorShape::Underline),
        "bar" => Ok(CursorShape::Bar),
        _ => Err(MalformedTmuxPaneError),
    }
}

pub(crate) fn parse_tmux_cursor_blinking(text: &str) -> Result<bool, MalformedTmuxPaneError> {
    if text.is_empty() {
        return Ok(false);
    }
    parse_tmux_bool(text)
}

/// A tmux version, as reported by `tmux -V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    pub major: u16,
    pub minor: u16,
}

/// Parses `tmux -V`'s output, tolerating a release suffix after the minor
/// version (`tmux 3.6a` parses the same as `tmux 3.6`).
pub(crate) fn parse_version(output: &str) -> Option<Version> {
    let trimmed = output.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
    let text = trimmed.strip_prefix("tmux ")?;
    let dot = text.find('.')?;
    if dot == 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut end = dot + 1;
    while end < text.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == dot + 1 {
        return None;
    }
    Some(Version {
        major: text[..dot].parse().ok()?,
        minor: text[dot + 1..end].parse().ok()?,
    })
}

impl Version {
    /// Whether this version is at least [`super::MINIMUM_TMUX_MAJOR`].[`super::MINIMUM_TMUX_MINOR`].
    ///
    /// The pure half of `probe`'s minimum-version check, split out so the
    /// impure half only has to run `tmux -V` and parse what came back.
    #[must_use]
    pub(crate) fn meets_minimum(self) -> bool {
        !(self.major < super::MINIMUM_TMUX_MAJOR
            || (self.major == super::MINIMUM_TMUX_MAJOR && self.minor < super::MINIMUM_TMUX_MINOR))
    }
}

#[cfg(test)]
mod tests;
