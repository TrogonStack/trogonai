//! What a file would hold afterwards, worked out before anything is written.
//!
//! Every failure here is a sentence for the model rather than an error for the
//! turn, because each one is something the next call can do differently: an
//! `old_string` that matches twice needs more context around it, and a postimage
//! over the limit needs a smaller edit. [`SemanticError`] is that sentence.

use crate::mutation::{PreparedContent, SemanticError};
use trogonai_harness_contracts::mutation::{MutationInput, Preimage};
use trogonai_harness_text::{
    FileChangePreview, FileReview, MAX_REQUEST_PROJECTION_BYTES, PathTail, PreviewOptions, PreviewPath, PreviewRow,
    PreviewSummary, ProjectedLine, build_bounded_preview,
};

mod constants;
pub(crate) use constants::IDENTITY_CHANGED;
pub use constants::{MAX_CONTENT_BYTES, MAX_TOTAL_CONTENT_BYTES};
use constants::{POSTIMAGE_TOO_LARGE, PREVIEW_TOO_LARGE, TOTAL_CONTENT_TOO_LARGE};

/// The two texts a mutation is between, and the change from one to the other.
///
/// Constructing one is where a call stops being a request and becomes a change
/// somebody can be shown: the postimage is derived, both preparation limits are
/// charged, and what comes out is either the change or the sentence explaining
/// why there is not one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationChange {
    preimage: Preimage<String>,
    after_content: String,
}

impl MutationChange {
    /// Works out what the call would leave at the target.
    ///
    /// # Errors
    ///
    /// Returns [`SemanticError`] with the sentence the model is told: the two
    /// strings of an edit are the same, the text to replace is missing or
    /// appears more than once, the file the edit was approved for is no longer
    /// there, or the result is past a preparation limit.
    pub fn derive(input: &MutationInput, preimage: Preimage<String>) -> Result<Self, SemanticError> {
        let after_content = match input {
            MutationInput::Write { content, .. } => content.clone(),
            MutationInput::Edit {
                old_string, new_string, ..
            } => edited(&preimage, old_string, new_string)?,
        };

        let before_content = match &preimage {
            Preimage::Absent => "",
            Preimage::Present { content, .. } => content.as_str(),
        };
        let total = before_content
            .len()
            .checked_add(after_content.len())
            .ok_or_else(|| SemanticError::new(TOTAL_CONTENT_TOO_LARGE))?;
        if total > MAX_TOTAL_CONTENT_BYTES {
            return Err(SemanticError::new(TOTAL_CONTENT_TOO_LARGE));
        }

        Ok(Self {
            preimage,
            after_content,
        })
    }

    /// What was at the target before.
    #[must_use]
    pub const fn preimage(&self) -> &Preimage<String> {
        &self.preimage
    }

    /// What the target held before, empty when nothing was there.
    #[must_use]
    pub fn before_content(&self) -> &str {
        match &self.preimage {
            Preimage::Absent => "",
            Preimage::Present { content, .. } => content.as_str(),
        }
    }

    /// What the target would hold afterwards.
    #[must_use]
    pub fn after_content(&self) -> &str {
        &self.after_content
    }

    /// Whether applying it would leave the file exactly as it is.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.preimage.is_noop(&self.after_content)
    }

    /// The change as a prepared mutation carries it, shown under `display_path`.
    ///
    /// # Errors
    ///
    /// Returns [`SemanticError`] when the change cannot be described within
    /// what a prompt and a request may carry.
    pub fn prepared_content(&self, display_path: &PathTail) -> Result<PreparedContent<'_>, SemanticError> {
        let preview = self.preview(display_path)?;
        let review = FileReview::new(self.before_content().as_bytes(), self.after_content.as_bytes())
            .map_err(|_| SemanticError::new(PREVIEW_TOO_LARGE))?;
        Ok(PreparedContent {
            preimage: self.borrowed_preimage(),
            after_content: &self.after_content,
            preview,
            review,
        })
    }

    /// The change in the few rows a prompt has room for.
    ///
    /// # Errors
    ///
    /// Returns [`SemanticError`] when the rows, the path, or the two together
    /// exceed what a request may carry.
    pub fn preview(&self, display_path: &PathTail) -> Result<FileChangePreview<String>, SemanticError> {
        let too_large = || SemanticError::new(PREVIEW_TOO_LARGE);
        let projection = build_bounded_preview(
            self.before_content().as_bytes(),
            self.after_content.as_bytes(),
            &PreviewOptions::default(),
        )
        .map_err(|_| too_large())?;

        let summary = PreviewSummary {
            additions: projection.additions(),
            deletions: projection.deletions(),
            truncated: projection.truncated(),
        };
        let lines = if summary.additions == 0 && summary.deletions == 0 {
            vec![PreviewRow::Notice {
                text: self.unchanged_notice().to_owned(),
            }]
        } else {
            projection.lines().to_vec()
        };

        let path = PreviewPath::new(
            display_path.as_str().to_owned(),
            display_path.basename_start(),
            display_path.was_truncated(),
        )
        .map_err(|_| too_large())?;
        let preview = FileChangePreview::new(path, lines, summary).map_err(|_| too_large())?;

        if projection_charge(&preview).is_none_or(|charge| charge > MAX_REQUEST_PROJECTION_BYTES) {
            return Err(too_large());
        }
        Ok(preview)
    }

    fn unchanged_notice(&self) -> &'static str {
        match &self.preimage {
            Preimage::Absent if self.after_content.is_empty() => "empty file",
            Preimage::Absent | Preimage::Present { .. } => "no content changes",
        }
    }

    fn borrowed_preimage(&self) -> Preimage<&str> {
        match &self.preimage {
            Preimage::Absent => Preimage::Absent,
            Preimage::Present { content, content_hash } => Preimage::Present {
                content: content.as_str(),
                content_hash: *content_hash,
            },
        }
    }
}

fn edited(preimage: &Preimage<String>, old_string: &str, new_string: &str) -> Result<String, SemanticError> {
    if old_string == new_string {
        return Err(SemanticError::new(
            "edit_file failed: old_string and new_string are identical",
        ));
    }
    let Preimage::Present { content, .. } = preimage else {
        return Err(SemanticError::new(IDENTITY_CHANGED));
    };

    let occurrences = occurrences_of(content, old_string);
    if occurrences == 0 {
        return Err(SemanticError::new("edit_file failed: old_string not found in file"));
    }
    if occurrences > 1 {
        return Err(SemanticError::new(format!(
            "edit_file failed: old_string is not unique (found {occurrences} occurrences), provide more context"
        )));
    }

    let start = content
        .find(old_string)
        .expect("a string counted once is a string that is there");
    let rest = start + old_string.len();
    let length = start
        .checked_add(new_string.len())
        .and_then(|length| length.checked_add(content.len() - rest))
        .filter(|length| *length <= MAX_CONTENT_BYTES)
        .ok_or_else(|| SemanticError::new(POSTIMAGE_TOO_LARGE))?;

    let mut edited = String::with_capacity(length);
    edited.push_str(&content[..start]);
    edited.push_str(new_string);
    edited.push_str(&content[rest..]);
    Ok(edited)
}

/// How many times `needle` occurs in `haystack`, counting no overlaps.
///
/// A needle of nothing occurs nowhere, which is what makes an edit with an empty
/// `old_string` a call the model is told to fix rather than an insertion at the
/// front of the file.
fn occurrences_of(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.matches(needle).count()
}

fn projection_charge(preview: &FileChangePreview<String>) -> Option<usize> {
    preview
        .lines()
        .iter()
        .try_fold(preview.path().as_str().len(), |charge, line| {
            charge
                .checked_add(size_of::<ProjectedLine>())?
                .checked_add(line.text().len())
        })
}
