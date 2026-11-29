//! Presentation of an already authorized browser destination.

use crate::terminal::TerminalSafe;
use crate::width::visible_width;

/// A web destination that can be copied verbatim into an OSC 8 target.
///
/// This checks presentation eligibility only. The authentication owner still
/// decides which issuer and destination are authorized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebLinkTarget<'a>(&'a str);

impl<'a> WebLinkTarget<'a> {
    /// Retains the original bytes, without URL normalization.
    #[must_use]
    pub fn new(target: &'a str) -> Option<Self> {
        if target.is_empty() || !target.bytes().all(|byte| byte > b' ' && byte < 0x7f) {
            return None;
        }
        let parsed = url::Url::parse(target).ok()?;
        (matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()).then_some(Self(target))
    }

    /// The authoritative destination, unchanged.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }

    /// An underlined terminal action with a terminal-safe label.
    #[must_use]
    pub fn action(self, label: &str) -> String {
        let label = safe_text(label);
        format!("\x1b]8;;{}\x1b\\\x1b[4m{label}\x1b[24m\x1b]8;;\x1b\\", self.0)
    }
}

/// A concise action when it fits, otherwise the copyable destination.
#[must_use]
pub fn browser_action(target: &str, label: &str, available_columns: usize) -> String {
    if visible_width(&safe_text(label)) <= available_columns
        && let Some(target) = WebLinkTarget::new(target)
    {
        return target.action(label);
    }
    safe_text(target)
}

/// Escapes terminal instructions without losing copyable source text to a cap.
#[must_use]
pub fn safe_text(text: &str) -> String {
    TerminalSafe::encode(text.as_bytes(), usize::MAX).into_string()
}

#[cfg(test)]
mod tests;
