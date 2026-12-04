//! What a fetched body was taken to be.

use trogonai_harness_text::is_model_safe;
use trogonai_harness_tooling::{Classification, Kind};

mod constants;
use constants::UNKNOWN_MIME_TYPE;

/// Decides how a fetched body will be read.
///
/// A `content_type` of `None` means the response said nothing, not that it said
/// nothing useful: a header that is present but empty is still the server's
/// word, and is classified as declared.
#[must_use]
pub fn classify(content_type: Option<&str>, body: &[u8]) -> Classification {
    if let Some(declared) = content_type {
        let mime_type = normalized_mime(declared);
        return Classification::declared(declared_kind(&mime_type), mime_type);
    }

    if is_model_safe(body) {
        Classification::inferred(Kind::Text, "text/plain")
    } else {
        Classification::inferred(Kind::Binary, UNKNOWN_MIME_TYPE)
    }
}

/// The media type without its parameters, lowercased.
fn normalized_mime(content_type: &str) -> String {
    let essence = match content_type.find(';') {
        Some(parameters) => &content_type[..parameters],
        None => content_type,
    };
    let trimmed = essence.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return UNKNOWN_MIME_TYPE.to_owned();
    }
    trimmed.to_ascii_lowercase()
}

/// How a body of this media type is read.
///
/// The structured-syntax suffixes are what make this a rule rather than a list:
/// `application/activity+json` is nobody's registered text type and is still
/// text, and a media type nobody has invented yet will be too.
fn declared_kind(mime: &str) -> Kind {
    if matches!(mime, "text/html" | "application/xhtml+xml") {
        return Kind::Html;
    }
    if mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/javascript" | "application/x-javascript"
        )
    {
        return Kind::Text;
    }
    if mime.starts_with("application/") && (mime.ends_with("+json") || mime.ends_with("+xml")) {
        return Kind::Text;
    }
    Kind::Binary
}

#[cfg(test)]
mod tests;
