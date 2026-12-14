//! FreeHand and Pi cuts of long Bash output, with recovery-file markers.

use crate::output_shape::OutputShape;

use super::presentation::BashPresentation;
use super::recovery::Recovery;

/// The body a native presentation shows, and whether a recovery file is needed.
pub(super) struct Shown {
    pub(super) text: String,
    pub(super) truncated: bool,
}

/// Cuts `output` the way `presentation` shows a long command.
pub(super) fn cut(
    presentation: BashPresentation,
    shape: OutputShape,
    output: &str,
    recovery: Option<&Recovery>,
) -> Shown {
    match (presentation, shape) {
        (BashPresentation::FreeHand, OutputShape::Middle { max_chars }) => freehand_middle(output, max_chars, recovery),
        (BashPresentation::Pi, OutputShape::Tail { max_lines, max_bytes }) => {
            pi_tail(output, max_lines, max_bytes, recovery)
        }
        _ => {
            let text = shape.apply(output);
            Shown {
                truncated: text != output,
                text,
            }
        }
    }
}

fn freehand_middle(output: &str, limit: usize, recovery: Option<&Recovery>) -> Shown {
    let total = output.chars().count();
    if limit == 0 || total <= limit {
        return Shown {
            text: output.to_owned(),
            truncated: false,
        };
    }
    let head_chars = limit / 2;
    let tail_chars = limit - head_chars;
    let head_end = byte_offset_of_char(output, head_chars);
    let tail_start = byte_offset_of_char(output, total - tail_chars);
    let head = output.get(..head_end).unwrap_or_default();
    let tail = output.get(tail_start..).unwrap_or_default();
    let removed = total - head_chars - tail_chars;
    let where_saved = match recovery {
        Some(Recovery::Path(path)) => format!("; full output: {path}"),
        Some(Recovery::Failed(_)) | None => String::new(),
    };
    Shown {
        text: format!("{head}\n…[{removed} chars truncated{where_saved}]…\n{tail}"),
        truncated: true,
    }
}

fn pi_tail(output: &str, max_lines: usize, max_bytes: usize, recovery: Option<&Recovery>) -> Shown {
    let truncation = truncate_tail(output, max_lines, max_bytes);
    if !truncation.truncated {
        return Shown {
            text: output.to_owned(),
            truncated: false,
        };
    }
    let full_output = match recovery {
        Some(Recovery::Path(path)) => format!("Full output: {path}"),
        Some(Recovery::Failed(error)) => format!("Could not save the full output: {error}"),
        None => "Full output:".to_owned(),
    };
    let start_line = truncation.total_lines.saturating_sub(truncation.output_lines) + 1;
    let end_line = truncation.total_lines;
    let marker = if truncation.last_line_partial {
        format!(
            "[Showing last {} of line {start_line} (line is {}). {full_output}]",
            format_size(truncation.output_bytes),
            format_size(last_line_bytes(output)),
        )
    } else if truncation.truncated_by_lines {
        format!(
            "[Showing lines {start_line}-{end_line} of {}. {full_output}]",
            truncation.total_lines
        )
    } else {
        format!(
            "[Showing lines {start_line}-{end_line} of {} ({} limit). {full_output}]",
            truncation.total_lines,
            format_size(max_bytes),
        )
    };
    let text = if truncation.content.is_empty() {
        marker
    } else {
        format!("{}\n\n{marker}", truncation.content)
    };
    Shown { text, truncated: true }
}

struct TailCut {
    content: String,
    truncated: bool,
    truncated_by_lines: bool,
    total_lines: usize,
    output_lines: usize,
    output_bytes: usize,
    last_line_partial: bool,
}

fn truncate_tail(content: &str, max_lines: usize, max_bytes: usize) -> TailCut {
    let lines = split_lines(content);
    let total_lines = lines.len();
    let total_bytes = content.len();
    if total_lines <= max_lines && total_bytes <= max_bytes {
        return TailCut {
            content: content.to_owned(),
            truncated: false,
            truncated_by_lines: false,
            total_lines,
            output_lines: total_lines,
            output_bytes: total_bytes,
            last_line_partial: false,
        };
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut output_bytes = 0;
    let mut truncated_by_lines = true;
    let mut last_line_partial = false;
    let mut owned_partial = None;

    for line in lines.iter().rev() {
        if kept.len() >= max_lines && owned_partial.is_none() {
            break;
        }
        let newline = usize::from(!kept.is_empty() || owned_partial.is_some());
        let line_bytes = line.len() + newline;
        if output_bytes + line_bytes > max_bytes {
            truncated_by_lines = false;
            let remaining =
                max_bytes.saturating_sub(output_bytes + usize::from(!kept.is_empty() || owned_partial.is_some()));
            if kept.is_empty() || (!is_blank(line) && kept.iter().all(|kept_line| is_blank(kept_line)) && remaining > 0)
            {
                owned_partial = Some(truncate_from_end(line, remaining));
                last_line_partial = true;
            }
            break;
        }
        kept.insert(0, *line);
        output_bytes += line_bytes;
    }

    if kept.len() >= max_lines && output_bytes <= max_bytes && owned_partial.is_none() {
        truncated_by_lines = true;
    }

    let mut parts: Vec<String> = Vec::new();
    if let Some(partial) = owned_partial {
        parts.push(partial);
    }
    parts.extend(kept.into_iter().map(str::to_owned));
    let content = parts.join("\n");
    TailCut {
        output_bytes: content.len(),
        output_lines: parts.len(),
        content,
        truncated: true,
        truncated_by_lines,
        total_lines,
        last_line_partial,
    }
}

fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn truncate_from_end(line: &str, max_bytes: usize) -> String {
    if line.len() <= max_bytes {
        return line.to_owned();
    }
    let mut start = line.len() - max_bytes;
    while start < line.len() && !line.is_char_boundary(start) {
        start += 1;
    }
    line.get(start..).unwrap_or_default().to_owned()
}

fn last_line_bytes(content: &str) -> usize {
    if content.is_empty() {
        return 0;
    }
    match content.rsplit_once('\n') {
        Some((before, "")) => before.rsplit('\n').next().map_or(0, str::len),
        Some((_, last)) => last.len(),
        None => content.len(),
    }
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn byte_offset_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(offset, _)| offset)
}
