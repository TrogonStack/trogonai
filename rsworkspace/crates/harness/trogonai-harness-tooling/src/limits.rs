//! Output truncation.

use trogonai_harness_types::ToolName;

/// How much tool output the model may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputLimit {
    /// Maximum bytes retained.
    pub max_bytes: usize,
}

impl OutputLimit {
    /// The default ceiling applied to built-in tools.
    pub const DEFAULT: Self = Self { max_bytes: 64 * 1024 };

    /// The smallest ceiling a configuration may ask for.
    ///
    /// Below this the truncation notice crowds out the excerpt it introduces,
    /// and the model is left with an explanation and no output.
    pub const MIN_CONFIGURED_BYTES: usize = 1024;

    /// The ceiling a setting asks for, or the default when it asks for nothing.
    #[must_use]
    pub fn resolved(setting: Option<usize>) -> Self {
        Self {
            max_bytes: setting.unwrap_or(Self::DEFAULT.max_bytes),
        }
    }

    /// Clamps output, reporting whether anything was dropped.
    ///
    /// Truncation lands on a UTF-8 boundary, so the result is always valid text
    /// even when the cut falls inside a multi-byte character.
    #[must_use]
    pub fn apply(self, output: String) -> TruncatedOutput {
        self.clamp(None, output)
    }

    /// Clamps output, naming the tool that produced it in the notice.
    ///
    /// A transcript carries many results, and a model that can see which tool
    /// was cut off can decide whether to ask that one for less.
    #[must_use]
    pub fn apply_for(self, tool: &ToolName, output: String) -> TruncatedOutput {
        self.clamp(Some(tool.as_str()), output)
    }

    /// Clamps text against a notice the caller wrote.
    ///
    /// A result the model reads inside a larger envelope needs a notice that
    /// names the envelope, not this tool, and the envelope decides how much room
    /// is left for the excerpt. The notice is still charged against the cap, and
    /// a cap with no room for an excerpt still yields the notice alone.
    #[must_use]
    pub fn apply_with_notice(self, text: &str, notice: &str) -> String {
        if text.len() <= self.max_bytes {
            return text.to_owned();
        }
        let room = self.max_bytes.saturating_sub(notice.len());
        let end = trogonai_harness_text::backward_boundary(text, room);
        if end == 0 {
            return notice.to_owned();
        }
        let mut out = String::with_capacity(end + notice.len());
        out.push_str(&text[..end]);
        out.push_str(notice);
        out
    }

    fn clamp(self, tool: Option<&str>, output: String) -> TruncatedOutput {
        if output.len() <= self.max_bytes {
            return TruncatedOutput {
                text: output,
                dropped_bytes: 0,
            };
        }

        // The notice is part of what the model receives, so it is charged
        // against the cap rather than added on top of it. Appending it after
        // truncating to `max_bytes` would put the caller back over the limit the
        // cap exists to hold.
        // Quoting the original size and the cap keeps the notice's length
        // independent of where the cut lands. Quoting the dropped count instead
        // would be circular: the count moves the cut, and the cut moves the
        // count.
        let notice = match tool {
            Some(tool) => format!(
                "\n... [tool result truncated for {tool}: original {} bytes; cap is {} bytes]\n",
                output.len(),
                self.max_bytes
            ),
            None => format!(
                "\n... [tool result truncated: original {} bytes; cap is {} bytes]\n",
                output.len(),
                self.max_bytes
            ),
        };
        let room = self.max_bytes.saturating_sub(notice.len());
        let end = trogonai_harness_text::backward_boundary(&output, room);
        let dropped_bytes = output.len() - end;
        let mut text = output;
        text.truncate(end);
        text.push_str(&notice);
        TruncatedOutput { text, dropped_bytes }
    }
}

impl Default for OutputLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Output after clamping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncatedOutput {
    /// What the model sees, including the truncation notice when one applies.
    pub text: String,
    /// Bytes withheld, zero when the output fit.
    pub dropped_bytes: usize,
}

impl TruncatedOutput {
    /// Whether anything was withheld.
    #[must_use]
    pub fn was_truncated(&self) -> bool {
        self.dropped_bytes > 0
    }
}

#[cfg(test)]
mod tests;
