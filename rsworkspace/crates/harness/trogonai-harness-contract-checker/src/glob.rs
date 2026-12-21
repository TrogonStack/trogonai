//! Workspace-relative globs, as task contracts write them.
//!
//! `*` and `?` match within one path segment and `**` matches any number of
//! whole segments, so `tests/**` protects everything under `tests` and
//! `tests/*.rs` only its direct children. Nothing else is special: a contract
//! is written by a person, and a pattern that means something surprising
//! protects the wrong files without anyone noticing.

/// Whether `path`, `/`-separated and workspace-relative, matches `pattern`.
pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = segments(pattern).collect();
    let path: Vec<&str> = segments(path).collect();
    matches_segments(&pattern, &path)
}

/// The leading segments of `pattern` that hold no wildcard: the one directory
/// every match lies under, and so the only one worth walking.
pub fn literal_prefix(pattern: &str) -> Vec<&str> {
    segments(pattern)
        .take_while(|segment| !segment.contains(['*', '?']))
        .collect()
}

/// Whether the pattern names exactly one path, with no wildcard anywhere.
pub fn is_literal(pattern: &str) -> bool {
    !pattern.contains(['*', '?'])
}

fn segments(text: &str) -> impl Iterator<Item = &str> {
    text.split(['/', '\\'])
        .filter(|segment| !segment.is_empty() && *segment != ".")
}

fn matches_segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skipped| matches_segments(rest, &path[skipped..])),
        Some((first, rest)) => match path.split_first() {
            Some((segment, remaining)) => {
                segment_matches(first.as_bytes(), segment.as_bytes()) && matches_segments(rest, remaining)
            }
            None => false,
        },
    }
}

fn segment_matches(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|taken| segment_matches(rest, &text[taken..])),
        Some((b'?', rest)) => !text.is_empty() && segment_matches(rest, &text[1..]),
        Some((byte, rest)) => text.first() == Some(byte) && segment_matches(rest, &text[1..]),
    }
}

#[cfg(test)]
mod tests;
