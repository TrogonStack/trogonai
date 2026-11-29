//! What a finished search reads like once the model sees it.
//!
//! Everything is written through one bounded append, so a provider that answers
//! at length cannot spend more of the context window than the ceiling here
//! allows. The closing reminder is subtracted from the ceiling before the body
//! is written rather than trimmed afterwards, which is what keeps the last
//! sentence from being the one that gets cut.

use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_tooling::{Output, ResultItem};

mod constants;
pub use constants::MAX_OUTPUT_CHARS;
use constants::{CITATION_REMINDER, UNTRUSTED_CONTENT_WARNING};

/// The text a model reads in place of the search it asked for.
///
/// The query is given less room than the body so that the untrusted-content
/// warning cannot be crowded out by the query itself: a caller who asks a
/// hundred thousand characters' worth of question still gets told that what
/// follows is not to be obeyed.
#[must_use]
pub fn format_output(output: &Output) -> String {
    let body_limit = MAX_OUTPUT_CHARS - CITATION_REMINDER.len();
    let query_limit = body_limit - UNTRUSTED_CONTENT_WARNING.len();

    let mut out = String::new();
    append_bounded(&mut out, "Web search results for query: ", body_limit);
    append_bounded(&mut out, &output.query, query_limit);
    append_bounded(&mut out, UNTRUSTED_CONTENT_WARNING, body_limit);

    for item in &output.results {
        match item {
            ResultItem::Commentary(text) => {
                append_bounded(&mut out, "\n\n", body_limit);
                append_bounded(&mut out, text, body_limit);
            }
            ResultItem::Search(search) => {
                append_bounded(&mut out, "\n\nSearch results from ", body_limit);
                append_bounded(&mut out, &search.tool_use_id, body_limit);
                append_bounded(&mut out, ":\n", body_limit);
                for source in &search.content {
                    append_bounded(&mut out, "- [", body_limit);
                    append_markdown_title(&mut out, &source.title, body_limit);
                    append_bounded(&mut out, "](", body_limit);
                    append_markdown_url(&mut out, &source.url, body_limit);
                    append_bounded(&mut out, ")\n", body_limit);
                }
            }
            ResultItem::ErrorText(text) => {
                append_bounded(&mut out, "\n\nSearch error: ", body_limit);
                append_bounded(&mut out, text, body_limit);
            }
            ResultItem::TerminalIncomplete(incomplete) => {
                append_bounded(&mut out, "\n\nIncomplete search result (", body_limit);
                append_bounded(&mut out, &incomplete.stop_reason, body_limit);
                append_bounded(&mut out, "): ", body_limit);
                append_bounded(&mut out, &incomplete.message, body_limit);
            }
        }
    }

    out.push_str(CITATION_REMINDER);
    out
}

/// Writes a title as link text that cannot end the link early.
///
/// A title is a stranger's words in a position where markdown syntax matters, so
/// the three characters that could close the label or escape it are escaped, and
/// the line breaks that would end the list item become spaces.
fn append_markdown_title(out: &mut String, title: &str, limit: usize) {
    for character in title.chars() {
        match character {
            '\\' | '[' | ']' => {
                append_bounded(out, "\\", limit);
                append_character(out, character, limit);
            }
            '\r' | '\n' => append_bounded(out, " ", limit),
            _ => append_character(out, character, limit),
        }
    }
}

/// Writes a url as a link target that cannot end the link early.
///
/// Only the three characters markdown reads inside a target are encoded. The
/// rest is left as the provider gave it, because a url that has been helpfully
/// rewritten is a url that may no longer resolve.
fn append_markdown_url(out: &mut String, url: &str, limit: usize) {
    for character in url.chars() {
        match character {
            '(' => append_bounded(out, "%28", limit),
            ')' => append_bounded(out, "%29", limit),
            '\\' => append_bounded(out, "%5C", limit),
            _ => append_character(out, character, limit),
        }
    }
}

fn append_character(out: &mut String, character: char, limit: usize) {
    let mut encoded = [0u8; 4];
    append_bounded(out, character.encode_utf8(&mut encoded), limit);
}

/// Appends as much of `text` as the limit still allows, whole characters only.
fn append_bounded(out: &mut String, text: &str, limit: usize) {
    if out.len() >= limit {
        return;
    }
    out.push_str(prefix_by_bytes(text, limit - out.len()));
}

#[cfg(test)]
mod tests;
