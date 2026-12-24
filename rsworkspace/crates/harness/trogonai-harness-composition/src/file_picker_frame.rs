//! What the composer's `@` file picker hands the frame renderer.

use trogonai_harness_workspace::FileCompletion;

/// Whether the picker has answers to show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilePickerStatus {
    /// Candidates are ranked and ready to show.
    Ready,
    /// The workspace index is still loading.
    Loading,
    /// The workspace could not be listed.
    Failed,
}

/// The picker rows and highlight for one composer state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilePickerFrame {
    /// Ranked candidates for the query under the cursor.
    pub completions: Vec<FileCompletion>,
    /// Highlighted candidate.
    pub selected: usize,
    /// First candidate the picker last scrolled to.
    pub window_start: usize,
    /// The query under the cursor.
    pub query: String,
    /// Byte offset of the `@` that opened the picker.
    pub anchor: usize,
    /// Whether the candidates are final.
    pub status: FilePickerStatus,
}
