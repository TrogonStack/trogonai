//! Turning whatever a provider said about a failure into one short line.
//!
//! The text arrives from outside the runtime and ends up on a status line and in the
//! session file, so it is masked for secrets, escaped so a terminal will print
//! it rather than obey it, and capped. A provider that says nothing, or says
//! only escape sequences, still leaves the runtime with something to show, which is why
//! every path ends at the caller's fallback rather than at an empty line.

use trogonai_harness_gateway::{HttpStatus, recovery_diagnostic};
use trogonai_harness_text::{TerminalSafe, mask_secrets};
use trogonai_harness_types::{ModelFailureDiagnostic, ProviderCompletion};

use crate::constants::TRIMMED;
pub use crate::constants::{
    HTTP_ERROR_DETAIL_MAX_BYTES, REPEATED_SCRIPT_REFUSAL_NOTICE, REPEATED_TERMINAL_VALIDATION_NOTICE,
};

/// One line about a failure the runtime did not cause, safe to print anywhere.
///
/// Text that does not already name what failed is prefixed with the fallback,
/// so a bare provider message like `connection reset` still says which stage of
/// the turn reset.
#[must_use]
pub fn external_failure_diagnostic(raw: &str, fallback: &str) -> ModelFailureDiagnostic {
    let trimmed = raw.trim_matches(TRIMMED);
    let labelled =
        (!trimmed.is_empty() && !has_diagnostic_identifier(trimmed)).then(|| format!("{fallback}: {trimmed}"));
    let source = match (&labelled, trimmed.is_empty()) {
        (Some(text), _) => text.as_str(),
        (None, false) => trimmed,
        (None, true) => fallback,
    };

    let masked = mask_secrets(source);
    let encoded = TerminalSafe::encode(masked.as_str().as_bytes(), ModelFailureDiagnostic::MAX_BYTES);
    if encoded.as_str().is_empty() {
        return ModelFailureDiagnostic::new(fallback);
    }
    ModelFailureDiagnostic::new(encoded.as_str())
}

/// Whether text already opens by naming what failed.
///
/// Either an `identifier: message` shape, or an identifier alone. The word
/// before the colon has to be one word, because a sentence that happens to
/// contain a colon is prose and still needs the fallback in front of it.
fn has_diagnostic_identifier(text: &str) -> bool {
    if let Some(separator) = text.find(": ") {
        if separator == 0 {
            return false;
        }
        return !text[..separator].contains(TRIMMED);
    }
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// What a completion said about its own failure, as one line.
#[must_use]
pub fn provider_completion_diagnostic(completion: &ProviderCompletion, fallback: &str) -> ModelFailureDiagnostic {
    external_failure_diagnostic(completion.provider_failure_detail.as_deref().unwrap_or(""), fallback)
}

/// What an HTTP failure said, as one line.
#[must_use]
pub fn http_failure_diagnostic(status: HttpStatus, detail: &str) -> ModelFailureDiagnostic {
    ModelFailureDiagnostic::new(&recovery_diagnostic(status, detail))
}

#[cfg(test)]
mod tests;
