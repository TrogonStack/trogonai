//! Whether an assistant answer matches the language the human asked for.

pub use crate::language_script::{Profile as Evidence, Script};

mod constants;
use constants::{MINIMUM_LETTERS, MINIMUM_UNEXPECTED_PROSE_LETTERS};

/// What to do when a candidate answer's script does not match expectation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The candidate matches the expected script.
    Accept,
    /// Tool calls are present, so prose mismatch is tolerated.
    AcceptWithoutProse,
    /// The candidate may be retried once with a correction overlay.
    RetryOnce,
    /// A correction was already attempted; do not commit this answer.
    FailWithoutCommit,
    /// No decision can be made from the inputs.
    Undecidable,
}

/// Everything the decision function needs to know about one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionInput {
    /// The script the human prompt implied, when one did.
    pub expected: Option<Script>,
    /// What script the candidate prose actually used.
    pub candidate: Evidence,
    /// Whether a correction overlay was already sent.
    pub correction_attempted: bool,
    /// Whether the candidate carries tool calls.
    pub has_tool_calls: bool,
    /// Whether the turn was cancelled before a decision mattered.
    pub cancelled: bool,
}

impl DecisionInput {
    /// Builds the language decision input from the expected script and candidate evidence.
    #[must_use]
    pub fn new(expected: Option<Script>, candidate: Evidence) -> Self {
        Self {
            expected,
            candidate,
            correction_attempted: false,
            has_tool_calls: false,
            cancelled: false,
        }
    }

    /// Records that a correction overlay was already sent.
    #[must_use]
    pub fn after_correction(mut self) -> Self {
        self.correction_attempted = true;
        self
    }

    /// Records that the candidate carries tool calls.
    #[must_use]
    pub fn with_tool_calls(mut self) -> Self {
        self.has_tool_calls = true;
        self
    }

    /// Records that the turn was cancelled.
    #[must_use]
    pub fn cancelled(mut self) -> Self {
        self.cancelled = true;
        self
    }
}

/// Script evidence gathered from assistant prose.
#[must_use]
pub fn evidence(text: &str) -> Evidence {
    evidence_bytes(text.as_bytes())
}

/// Script evidence gathered from assistant prose bytes.
#[must_use]
pub fn evidence_bytes(text: &[u8]) -> Evidence {
    let profiles = crate::language_script::profile_prose_pair_bytes(text);
    let observed = profiles.all;
    let non_latin = profiles.non_latin;
    let minimum_unexpected_share = observed.letters.div_ceil(5);
    if let Some(script) = non_latin.script
        && non_latin.dominant_letters >= MINIMUM_UNEXPECTED_PROSE_LETTERS
        && non_latin.dominant_letters >= minimum_unexpected_share
    {
        return clear_evidence(script, non_latin.letters, non_latin.dominant_letters);
    }
    let Some(script) = observed.script.filter(|_| observed.letters >= MINIMUM_LETTERS) else {
        return Evidence {
            script: None,
            letters: observed.letters,
            dominant_letters: observed.dominant_letters,
        };
    };
    clear_evidence(script, observed.letters, observed.dominant_letters)
}

/// The script the current human prompt implies, when one can be inferred.
#[must_use]
pub fn infer_expectation(prompt: &str) -> Option<Script> {
    if may_request_language_switch(prompt) {
        return None;
    }
    let script = evidence(prompt).script?;
    if script == Script::Latin && has_english_authority_signal(prompt) {
        Some(script)
    } else {
        None
    }
}

/// Whether a candidate answer matches the expected script.
#[must_use]
pub fn decide(input: DecisionInput) -> Decision {
    if input.cancelled {
        return Decision::Undecidable;
    }
    let Some(expected) = input.expected else {
        return Decision::Undecidable;
    };
    let Some(actual) = input.candidate.script else {
        return Decision::Undecidable;
    };
    if actual == expected {
        return Decision::Accept;
    }
    if input.has_tool_calls {
        return Decision::AcceptWithoutProse;
    }
    if input.correction_attempted {
        Decision::FailWithoutCommit
    } else {
        Decision::RetryOnce
    }
}

fn clear_evidence(script: Script, letters: usize, dominant_letters: usize) -> Evidence {
    let required = letters.saturating_mul(3).div_ceil(5);
    Evidence {
        script: if dominant_letters >= required {
            Some(script)
        } else {
            None
        },
        letters,
        dominant_letters,
    }
}

fn may_request_language_switch(prompt: &str) -> bool {
    const SIGNALS: &[&str] = &[
        "answer in ",
        "respond in ",
        "reply in ",
        "write in ",
        "speak in ",
        "translate",
        " language",
        "chinese",
        "mandarin",
        "cantonese",
        "japanese",
        "korean",
        "russian",
        "ukrainian",
        "bulgarian",
        "arabic",
        "persian",
        "farsi",
        "urdu",
        "hebrew",
        "greek",
        "hindi",
        "marathi",
        "nepali",
        "thai",
    ];
    SIGNALS
        .iter()
        .any(|signal| contains_ignore_case(prompt.as_bytes(), signal.as_bytes()))
}

fn contains_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn has_english_authority_signal(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "the", "this", "that", "these", "those", "you", "your", "please", "what", "why", "how", "should", "would",
        "could", "will",
    ];
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        while start < bytes.len() && !bytes[start].is_ascii_alphabetic() {
            start += 1;
        }
        let word_start = start;
        while start < bytes.len() && bytes[start].is_ascii_alphabetic() {
            start += 1;
        }
        if word_start == start {
            continue;
        }
        let word = &bytes[word_start..start];
        if WORDS
            .iter()
            .any(|candidate| word.eq_ignore_ascii_case(candidate.as_bytes()))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
