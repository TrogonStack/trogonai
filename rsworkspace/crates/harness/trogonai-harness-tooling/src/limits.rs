//! Output truncation.

use trogonai_harness_text::{Clipped, clip_head_tail};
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
    /// Past the cap the first third and the last two thirds are kept, with a
    /// notice between them saying how much was dropped. Both cuts land on a
    /// UTF-8 boundary, so the result is always valid text.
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

    /// Clamps borrowed output, naming in the notice a tool known only by its
    /// name. Only what is kept is copied.
    #[must_use]
    pub fn apply_named(self, tool: &str, output: &str) -> TruncatedOutput {
        let clipped = self.clip(Some(tool), output);
        TruncatedOutput {
            dropped_bytes: clipped.omitted_bytes,
            text: clipped.text.into_owned(),
        }
    }

    /// Clamps text against a notice the caller wrote.
    ///
    /// A result the model reads inside a larger envelope needs a notice that
    /// names the envelope, not this tool, and the envelope decides how much room
    /// is left for the excerpt. The notice stands between the two ends that are
    /// kept and is still charged against the cap, and a cap with no room for an
    /// excerpt still yields the notice alone.
    #[must_use]
    pub fn apply_with_notice(self, text: &str, notice: &str) -> String {
        clip_head_tail(text, self.max_bytes, |_| notice.to_owned())
            .text
            .into_owned()
    }

    fn clamp(self, tool: Option<&str>, output: String) -> TruncatedOutput {
        if output.len() <= self.max_bytes {
            return TruncatedOutput {
                text: output,
                dropped_bytes: 0,
            };
        }
        let clipped = self.clip(tool, &output);
        TruncatedOutput {
            dropped_bytes: clipped.omitted_bytes,
            text: clipped.text.into_owned(),
        }
    }

    fn clip<'t>(self, tool: Option<&str>, output: &'t str) -> Clipped<'t> {
        // The notice is part of what the model receives, so it is charged
        // against the cap rather than added on top of it. It stands where the
        // middle was dropped: the start of the output says what was asked, and
        // the end usually says how it went.
        let original = output.len();
        let cap = self.max_bytes;
        let for_tool = tool.map(|tool| format!(" for {tool}")).unwrap_or_default();
        clip_head_tail(output, cap, |omitted| {
            format!(
                "\n... [tool result truncated{for_tool}: {omitted} of {original} bytes omitted; cap is {cap} bytes]\n"
            )
        })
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
