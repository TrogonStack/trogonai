//! Match a batch of replacements against one original snapshot and produce
//! the bytes that should be written once.

use unicode_normalization::UnicodeNormalization;

/// One replacement in a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditReplacement {
    /// The text to find in the original file.
    pub old_text: String,
    /// The text that takes its place.
    pub new_text: String,
}

/// A replacement of `match_length` bytes at `match_index` in LF-normalized
/// content.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TextReplacement {
    match_index: usize,
    match_length: usize,
    new_text: String,
}

struct LineSpan {
    start: usize,
    end: usize,
}

struct MatchedEdit {
    edit_index: usize,
    match_index: usize,
    match_length: usize,
    new_text: String,
}

/// Apply every replacement in `edits` to `original`, or explain why none of
/// them should be written.
///
/// Matching uses one snapshot of `original`. A leading BOM is kept and is not
/// part of the match. Line endings in the request are treated as LF while
/// matching; untouched bytes keep the file's original endings.
///
/// # Errors
///
/// Fails when the batch is empty, a search string is empty, a search string
/// is missing or matches more than one place, two replacements overlap, or
/// the result would leave the file unchanged.
pub fn apply_edits(original: &str, path: &str, edits: &[EditReplacement]) -> Result<String, String> {
    if edits.is_empty() {
        return Err("`edits` must contain at least one replacement".to_owned());
    }
    let (bom, content) = split_bom(original);
    let normalized = normalize_to_lf(content);
    let replacements = match_edits(&normalized, path, edits)?;
    let new_normalized = apply_replacements(&normalized, &replacements);
    if new_normalized == normalized {
        return Err(format!("the replacements left {path} unchanged"));
    }
    let written = if content == normalized {
        new_normalized
    } else {
        apply_replacements_to_original(content, &replacements)
    };
    Ok(format!("{bom}{written}"))
}

fn split_bom(content: &str) -> (&str, &str) {
    content
        .strip_prefix('\u{feff}')
        .map_or(("", content), |text| ("\u{feff}", text))
}

fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn normalize_for_fuzzy_match(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    let trimmed = nfkc.split('\n').map(str::trim_end).collect::<Vec<_>>().join("\n");
    trimmed
        .chars()
        .map(|ch| match ch {
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' => '"',
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2212}' => '-',
            '\u{00a0}' | '\u{2002}' | '\u{2003}' | '\u{2004}' | '\u{2005}' | '\u{2006}' | '\u{2007}' | '\u{2008}'
            | '\u{2009}' | '\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

fn has_multiple_matches(content: &str, old_text: &str) -> bool {
    let fuzzy_old = normalize_for_fuzzy_match(old_text);
    if fuzzy_old.is_empty() {
        return content.find(old_text) != content.rfind(old_text);
    }
    normalize_for_fuzzy_match(content).matches(&fuzzy_old).nth(1).is_some()
}

struct FuzzyMatch {
    found: bool,
    index: usize,
    match_length: usize,
    used_fuzzy: bool,
}

fn fuzzy_find(content: &str, old_text: &str) -> FuzzyMatch {
    if let Some(index) = content.find(old_text) {
        return FuzzyMatch {
            found: true,
            index,
            match_length: old_text.len(),
            used_fuzzy: false,
        };
    }
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old = normalize_for_fuzzy_match(old_text);
    if fuzzy_old.is_empty() {
        return FuzzyMatch {
            found: false,
            index: 0,
            match_length: 0,
            used_fuzzy: false,
        };
    }
    match fuzzy_content.find(&fuzzy_old) {
        Some(index) => FuzzyMatch {
            found: true,
            index,
            match_length: fuzzy_old.len(),
            used_fuzzy: true,
        },
        None => FuzzyMatch {
            found: false,
            index: 0,
            match_length: 0,
            used_fuzzy: false,
        },
    }
}

fn not_found(path: &str, edit_index: usize, total: usize) -> String {
    if total == 1 {
        format!("`oldText` was not found in {path}")
    } else {
        format!("`edits[{edit_index}].oldText` was not found in {path}")
    }
}

fn duplicate(path: &str, edit_index: usize, total: usize) -> String {
    if total == 1 {
        format!("`oldText` matches more than one place in {path}")
    } else {
        format!("`edits[{edit_index}].oldText` matches more than one place in {path}")
    }
}

fn empty_old(path: &str, edit_index: usize, total: usize) -> String {
    if total == 1 {
        format!("`oldText` must not be empty in {path}")
    } else {
        format!("`edits[{edit_index}].oldText` must not be empty in {path}")
    }
}

fn match_edits(normalized: &str, path: &str, edits: &[EditReplacement]) -> Result<Vec<TextReplacement>, String> {
    let normalized_edits: Vec<EditReplacement> = edits
        .iter()
        .map(|edit| EditReplacement {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();
    for (index, edit) in normalized_edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(empty_old(path, index, normalized_edits.len()));
        }
    }

    let used_fuzzy = normalized_edits
        .iter()
        .any(|edit| fuzzy_find(normalized, &edit.old_text).used_fuzzy);
    let replacement_base = if used_fuzzy {
        normalize_for_fuzzy_match(normalized)
    } else {
        normalized.to_owned()
    };

    let mut matched = Vec::with_capacity(normalized_edits.len());
    for (index, edit) in normalized_edits.iter().enumerate() {
        let found = fuzzy_find(&replacement_base, &edit.old_text);
        if !found.found {
            return Err(not_found(path, index, normalized_edits.len()));
        }
        if has_multiple_matches(&replacement_base, &edit.old_text) {
            return Err(duplicate(path, index, normalized_edits.len()));
        }
        matched.push(MatchedEdit {
            edit_index: index,
            match_index: found.index,
            match_length: found.match_length,
            new_text: edit.new_text.clone(),
        });
    }

    matched.sort_by_key(|edit| edit.match_index);
    for pair in matched.windows(2) {
        let previous = &pair[0];
        let current = &pair[1];
        if previous.match_index + previous.match_length > current.match_index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                previous.edit_index, current.edit_index
            ));
        }
    }

    let replacements: Vec<TextReplacement> = matched
        .iter()
        .map(|edit| TextReplacement {
            match_index: edit.match_index,
            match_length: edit.match_length,
            new_text: edit.new_text.clone(),
        })
        .collect();
    if used_fuzzy {
        widen_replacements_to_lines(normalized, &replacement_base, &replacements)
    } else {
        Ok(replacements)
    }
}

fn line_spans(content: &str) -> Vec<LineSpan> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, ch) in content.char_indices() {
        if ch == '\n' {
            spans.push(LineSpan {
                start,
                end: index + ch.len_utf8(),
            });
            start = index + ch.len_utf8();
        }
    }
    if start < content.len() {
        spans.push(LineSpan {
            start,
            end: content.len(),
        });
    }
    spans
}

fn replacement_line_range(lines: &[LineSpan], replacement: &TextReplacement) -> Result<(usize, usize), String> {
    let replacement_start = replacement.match_index;
    let replacement_end = replacement.match_index + replacement.match_length;
    let Some(start_line) = lines
        .iter()
        .position(|line| replacement_start >= line.start && replacement_start < line.end)
    else {
        return Err("a replacement range is outside the file".to_owned());
    };
    let mut end_line = start_line;
    while end_line < lines.len() && lines[end_line].end < replacement_end {
        end_line += 1;
    }
    if end_line >= lines.len() {
        return Err("a replacement range is outside the file".to_owned());
    }
    Ok((start_line, end_line + 1))
}

fn apply_replacements(content: &str, replacements: &[TextReplacement]) -> String {
    let mut ordered = replacements.to_vec();
    ordered.sort_by_key(|replacement| replacement.match_index);
    let mut result = content.to_owned();
    for replacement in ordered.iter().rev() {
        let start = replacement.match_index;
        let end = start + replacement.match_length;
        result.replace_range(start..end, &replacement.new_text);
    }
    result
}

fn apply_replacements_offset(content: &str, replacements: &[TextReplacement], offset: usize) -> String {
    let shifted: Vec<TextReplacement> = replacements
        .iter()
        .map(|replacement| TextReplacement {
            match_index: replacement.match_index.saturating_sub(offset),
            match_length: replacement.match_length,
            new_text: replacement.new_text.clone(),
        })
        .collect();
    apply_replacements(content, &shifted)
}

fn widen_replacements_to_lines(
    original: &str,
    base: &str,
    replacements: &[TextReplacement],
) -> Result<Vec<TextReplacement>, String> {
    let original_lines = line_spans(original);
    let base_lines = line_spans(base);
    if original_lines.len() != base_lines.len() {
        return Err("unchanged lines cannot be kept because the match used a different line count".to_owned());
    }
    let mut groups: Vec<(usize, usize, Vec<TextReplacement>)> = Vec::new();
    let mut sorted = replacements.to_vec();
    sorted.sort_by_key(|replacement| replacement.match_index);
    for replacement in sorted {
        let (start_line, end_line) = replacement_line_range(&base_lines, &replacement)?;
        if let Some(current) = groups.last_mut()
            && start_line < current.1
        {
            current.1 = current.1.max(end_line);
            current.2.push(replacement);
            continue;
        }
        groups.push((start_line, end_line, vec![replacement]));
    }
    groups
        .into_iter()
        .map(|(start_line, end_line, group)| {
            let group_start = base_lines[start_line].start;
            let group_end = base_lines[end_line - 1].end;
            let original_start = original_lines[start_line].start;
            Ok(TextReplacement {
                match_index: original_start,
                match_length: original_lines[end_line - 1].end - original_start,
                new_text: apply_replacements_offset(&base[group_start..group_end], &group, group_start),
            })
        })
        .collect()
}

fn to_original_offset(original: &str, normalized_offset: usize) -> usize {
    let mut crlf_before = 0;
    let mut next_crlf = original.find("\r\n");
    while let Some(index) = next_crlf {
        if index.saturating_sub(crlf_before) >= normalized_offset {
            break;
        }
        crlf_before += 1;
        next_crlf = original[index + 2..].find("\r\n").map(|found| index + 2 + found);
    }
    normalized_offset + crlf_before
}

fn line_ending_at(content: &str, offset: usize) -> &'static str {
    let line_feed = content[offset.min(content.len())..]
        .find('\n')
        .map(|index| offset.min(content.len()) + index)
        .or_else(|| content[..offset.min(content.len())].rfind('\n'));
    match line_feed {
        None if content.contains('\r') => "\r",
        None => "\n",
        Some(index) if index > 0 && content.as_bytes()[index - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
    }
}

fn apply_replacements_to_original(original: &str, replacements: &[TextReplacement]) -> String {
    let mut ordered = replacements.to_vec();
    ordered.sort_by_key(|replacement| replacement.match_index);
    let mut parts = String::new();
    let mut position = 0;
    let mut ends_with_cr = false;
    let push = |part: &str, parts: &mut String, ends_with_cr: &mut bool| {
        if part.is_empty() {
            return;
        }
        if *ends_with_cr && part.starts_with('\n') {
            parts.push('\n');
        }
        parts.push_str(part);
        *ends_with_cr = part.ends_with('\r');
    };
    for replacement in &ordered {
        let start = to_original_offset(original, replacement.match_index);
        push(
            original.get(position..start).unwrap_or_default(),
            &mut parts,
            &mut ends_with_cr,
        );
        let ending = line_ending_at(original, start);
        let inserted = if ending == "\n" {
            replacement.new_text.clone()
        } else {
            replacement.new_text.replace('\n', ending)
        };
        push(&inserted, &mut parts, &mut ends_with_cr);
        position = to_original_offset(original, replacement.match_index + replacement.match_length);
    }
    push(
        original.get(position..).unwrap_or_default(),
        &mut parts,
        &mut ends_with_cr,
    );
    parts
}
