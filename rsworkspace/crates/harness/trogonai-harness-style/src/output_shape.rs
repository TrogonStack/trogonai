//! How much of a command's output a model is shown.

mod constants;

pub use constants::{FREEHAND_MAX_CHARS, PI_MAX_BYTES, PI_MAX_LINES};

/// Which part of a long output survives, and how long it may be.
///
/// Shaping never splits a UTF-8 character, and every cut says how much it
/// removed. The limits bound the output that is kept; the note naming the cut
/// is written on top of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputShape {
    /// Keeps the first and last characters, dropping the middle.
    ///
    /// A character is one Unicode scalar value. The head keeps half of
    /// `max_chars`, rounded down, and the tail keeps the rest.
    Middle {
        /// The most characters kept, head and tail together.
        max_chars: usize,
    },
    /// Keeps the last lines that fit within both limits.
    ///
    /// When the final line alone is longer than `max_bytes`, its last
    /// `max_bytes` bytes are kept, moved forward to a character boundary.
    Tail {
        /// The most lines kept.
        max_lines: usize,
        /// The most bytes kept.
        max_bytes: usize,
    },
}

impl OutputShape {
    /// The middle cut at [`FREEHAND_MAX_CHARS`].
    #[must_use]
    pub const fn freehand() -> Self {
        Self::Middle {
            max_chars: FREEHAND_MAX_CHARS,
        }
    }

    /// The tail cut at [`PI_MAX_LINES`] lines and [`PI_MAX_BYTES`] bytes.
    #[must_use]
    pub const fn pi() -> Self {
        Self::Tail {
            max_lines: PI_MAX_LINES,
            max_bytes: PI_MAX_BYTES,
        }
    }

    /// `output` as this shape keeps it; output within the limits comes back unchanged.
    #[must_use]
    pub fn apply(self, output: &str) -> String {
        match self {
            Self::Middle { max_chars } => middle(output, max_chars),
            Self::Tail { max_lines, max_bytes } => tail(output, max_lines, max_bytes),
        }
    }
}

/// Pi displays sizes with one decimal place and rounds positive ties up.
pub(crate) fn pi_size(bytes: usize) -> String {
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let (unit, label) = if bytes < 1024 * 1024 {
        (1024, "KB")
    } else {
        (1024 * 1024, "MB")
    };
    let tenths = (bytes as u128 * 10 + unit / 2) / unit;
    format!("{}.{}{label}", tenths / 10, tenths % 10)
}

fn middle(output: &str, max_chars: usize) -> String {
    let total = output.chars().count();
    if total <= max_chars {
        return output.to_owned();
    }
    let head_chars = max_chars / 2;
    let tail_chars = max_chars - head_chars;
    let head_end = byte_offset_of_char(output, head_chars);
    let tail_start = byte_offset_of_char(output, total - tail_chars);
    let head = output.get(..head_end).unwrap_or_default();
    let tail = output.get(tail_start..).unwrap_or_default();
    let omitted = total - max_chars;
    format!("{head}\n[{omitted} {} omitted]\n{tail}", plural(omitted, "character"))
}

fn byte_offset_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(offset, _)| offset)
}

fn tail(output: &str, max_lines: usize, max_bytes: usize) -> String {
    let total_lines = output.split_inclusive('\n').count();
    if total_lines <= max_lines && output.len() <= max_bytes {
        return output.to_owned();
    }
    let mut start = output.len();
    let mut kept_lines = 0;
    for line in output.split_inclusive('\n').rev() {
        let kept_bytes = output.len() - start;
        if kept_lines == max_lines || kept_bytes + line.len() > max_bytes {
            break;
        }
        start -= line.len();
        kept_lines += 1;
    }
    if kept_lines == 0 && max_lines > 0 {
        start = output.len().saturating_sub(max_bytes);
        while !output.is_char_boundary(start) {
            start += 1;
        }
    }
    let dropped = output.get(..start).unwrap_or_default();
    let kept = output.get(start..).unwrap_or_default();
    let dropped_lines = dropped.matches('\n').count();
    format!(
        "[{dropped_lines} {} and {start} {} omitted]\n{kept}",
        plural(dropped_lines, "line"),
        plural(start, "byte"),
    )
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        noun.to_owned()
    } else {
        format!("{noun}s")
    }
}

#[cfg(test)]
mod tests;
