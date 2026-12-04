/// Escape HTML entities (`&`, `<`, `>`) for Slack's mrkdwn text fields.
fn escape_entities_to(output: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(c),
        }
    }
}

/// Convert a subset of Markdown to Slack mrkdwn format.
///
/// Handles:
/// - `**bold**` → `*bold*`
/// - `*italic*` → `_italic_`
/// - `~~strikethrough~~` → `~strikethrough~`
/// - `` `code` `` → `` `code` `` (unchanged, no entity escaping)
/// - ```` ```block``` ```` → ```` ```block``` ```` (unchanged, no entity escaping)
/// - `[text](url)` → `<url|text>` (text is escaped, url is not)
/// - `# Heading` / `## Heading` etc. → `*Heading*`
/// - `- item` / `* item` preserved
/// - `&`, `<`, `>` in plain text are escaped to `&amp;`, `&lt;`, `&gt;`
pub fn markdown_to_mrkdwn(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        // Fenced code block: ```...```
        if i + 2 < len && chars[i] == '`' && chars[i + 1] == '`' && chars[i + 2] == '`' {
            // Find closing ```
            let start = i;
            i += 3;
            while i + 2 < len {
                if chars[i] == '`' && chars[i + 1] == '`' && chars[i + 2] == '`' {
                    i += 3;
                    break;
                }
                i += 1;
            }
            // Code blocks are shown verbatim — do NOT escape entities.
            output.extend(&chars[start..i]);
            continue;
        }

        // Inline code: `...`
        if chars[i] == '`' {
            let start = i;
            i += 1;
            while i < len && chars[i] != '`' {
                i += 1;
            }
            if i < len {
                i += 1; // consume closing `
            }
            // Inline code is shown verbatim — do NOT escape entities.
            output.extend(&chars[start..i]);
            continue;
        }

        // Strikethrough: ~~text~~
        if i + 1 < len
            && chars[i] == '~'
            && chars[i + 1] == '~'
            && let Some(end) = find_closing(&chars, i + 2, "~~")
        {
            output.push('~');
            escape_entities_to(&mut output, &chars[i + 2..end].iter().collect::<String>());
            output.push('~');
            i = end + 2;
            continue;
        }

        // Bold: **text**
        if i + 1 < len
            && chars[i] == '*'
            && chars[i + 1] == '*'
            && let Some(end) = find_closing(&chars, i + 2, "**")
        {
            output.push('*');
            escape_entities_to(&mut output, &chars[i + 2..end].iter().collect::<String>());
            output.push('*');
            i = end + 2;
            continue;
        }

        // Italic: *text* (but not **)
        if chars[i] == '*'
            && (i + 1 >= len || chars[i + 1] != '*')
            && let Some(end) = find_closing_char(&chars, i + 1, '*')
        {
            output.push('_');
            escape_entities_to(&mut output, &chars[i + 1..end].iter().collect::<String>());
            output.push('_');
            i = end + 1;
            continue;
        }

        // Markdown link: [text](url)
        if chars[i] == '['
            && let Some(bracket_end) = find_closing_char(&chars, i + 1, ']')
            && bracket_end + 1 < len
            && chars[bracket_end + 1] == '('
            && let Some(paren_end) = find_closing_char(&chars, bracket_end + 2, ')')
        {
            let link_text: String = chars[i + 1..bracket_end].iter().collect();
            let url: String = chars[bracket_end + 2..paren_end].iter().collect();
            output.push('<');
            output.push_str(&url); // URL unchanged — do NOT escape entities
            output.push('|');
            escape_entities_to(&mut output, &link_text); // link text is escaped
            output.push('>');
            i = paren_end + 1;
            continue;
        }

        // Blockquote: > at the start of a line → preserve as Slack mrkdwn blockquote.
        if (i == 0 || chars[i - 1] == '\n') && chars[i] == '>' {
            output.push('>');
            i += 1;
            continue;
        }

        // Headings at start of line: # / ## / ### etc.
        if (i == 0 || chars[i - 1] == '\n') && chars[i] == '#' {
            // Count leading #
            let mut j = i;
            while j < len && chars[j] == '#' {
                j += 1;
            }
            // Skip space after #
            if j < len && chars[j] == ' ' {
                j += 1;
            }
            // Find end of line
            let line_start = j;
            let mut line_end = j;
            while line_end < len && chars[line_end] != '\n' {
                line_end += 1;
            }
            let heading: String = chars[line_start..line_end].iter().collect();
            output.push('*');
            escape_entities_to(&mut output, &heading);
            output.push('*');
            i = line_end;
            continue;
        }

        // Fallthrough: escape entities in plain text characters.
        match chars[i] {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            _ => output.push(chars[i]),
        }
        i += 1;
    }

    output
}

fn find_closing(chars: &[char], start: usize, pattern: &str) -> Option<usize> {
    let pat: Vec<char> = pattern.chars().collect();
    let plen = pat.len();
    let mut i = start;
    while i + plen <= chars.len() {
        if &chars[i..i + plen] == pat.as_slice() {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_closing_char(chars: &[char], start: usize, target: char) -> Option<usize> {
    chars[start..].iter().position(|&c| c == target).map(|p| p + start)
}

/// Split `text` into chunks of at most `limit` characters.
///
/// When `newline_mode` is `true`, the splitter prefers to break on paragraph
/// boundaries (`\n\n`) before falling back to single newlines, then hard
/// character limit. When `newline_mode` is `false`, a pure hard character
/// split is performed (no newline preference).
pub fn chunk_text(text: &str, limit: usize, newline_mode: bool) -> Vec<String> {
    if limit == 0 {
        return vec![];
    }
    let mut chunks = Vec::new();
    let mut remaining = text;

    while remaining.len() > limit {
        let slice = &remaining[..limit];
        let break_pos = if newline_mode {
            // Prefer paragraph boundary (\n\n), then newline, then hard split.
            if let Some(p) = slice.rfind("\n\n") {
                p + 2
            } else if let Some(p) = slice.rfind('\n') {
                p + 1
            } else {
                limit
            }
        } else {
            // Chars mode: hard split at limit.
            limit
        };
        chunks.push(remaining[..break_pos].to_string());
        remaining = &remaining[break_pos..];
    }

    if !remaining.is_empty() {
        chunks.push(remaining.to_string());
    }

    chunks
}

#[cfg(test)]
mod tests;
