//! Shared vocabulary for footer input and picker presentation.
//!
//! Keeping these shapes in a sibling module lets input and picker code depend downward without
//! either owning the other's contract.

use trogonai_harness_types::Window;

mod constants;
pub use constants::MAX_MODEL_PICKER_ROWS;

/// The picker whose rows are being presented.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerKind {
    /// Model, effort, or fast-mode selection.
    ModelStage,
    /// Provider, method, team, or key-source selection.
    ProviderStage,
    /// Workspace file selection.
    File,
    /// Slash-command or skill completion.
    Slash,
    /// Authentication action selection.
    Auth,
    /// A `$`-mention's dedicated skills picker.
    Skills,
}

/// Chrome painted before each composer row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComposerPrefixStyle {
    /// Prompt arrow on the first row and indentation thereafter.
    Arrow,
    /// Vertical rail used by embedded composers.
    Rail,
}
