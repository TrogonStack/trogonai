//! What a fetched page turned out to be, and how much of it the runtime will convert.

use std::fmt;

mod constants;
pub use constants::MAX_CONVERTED_CONTENT_BYTES;

/// How the runtime will read a fetched body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    /// Text that is already what the model should read.
    Text,
    /// Markup the runtime converts before the model reads it.
    Html,
    /// Bytes the runtime will not convert.
    #[default]
    Binary,
}

/// What a fetched body was taken to be.
///
/// `declared` separates a media type the response stated from one the runtime inferred, so a caller that
/// only trusts the server's word can tell the two apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Classification {
    kind: Kind,
    mime_type: String,
    declared: bool,
}

impl Classification {
    /// A classification the response stated for itself.
    #[must_use]
    pub fn declared(kind: Kind, mime_type: impl Into<String>) -> Self {
        Self {
            kind,
            mime_type: mime_type.into(),
            declared: true,
        }
    }

    /// A classification the runtime inferred, with no media type stated anywhere.
    #[must_use]
    pub fn inferred(kind: Kind, mime_type: impl Into<String>) -> Self {
        Self {
            kind,
            mime_type: mime_type.into(),
            declared: false,
        }
    }

    /// How the runtime will read this body.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// The media type this body was classified under.
    #[must_use]
    pub fn mime_type(&self) -> &str {
        &self.mime_type
    }

    /// Whether the response stated this media type itself.
    #[must_use]
    pub const fn is_declared(&self) -> bool {
        self.declared
    }
}

impl Default for Classification {
    fn default() -> Self {
        Self::inferred(Kind::Binary, String::new())
    }
}

impl fmt::Display for Kind {
    /// The name a fetch result reports the kind under.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text => "text",
            Self::Html => "html",
            Self::Binary => "binary",
        })
    }
}

impl fmt::Display for Classification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.mime_type)
    }
}

#[cfg(test)]
mod tests;
