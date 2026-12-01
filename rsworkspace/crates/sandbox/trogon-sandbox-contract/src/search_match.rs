use serde::{Deserialize, Serialize};

use crate::FileOpErrorKind;

/// One result of a file search. A glob-only search yields matches with no line.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SearchMatch {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A file a content search could not read. It is reported instead of being counted as scanned, so
/// a caller never mistakes an unread file for one with no matches.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub kind: FileOpErrorKind,
    pub message: String,
}
